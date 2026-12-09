import { createHash } from "node:crypto";
import { chmod, mkdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { GppError } from "./errors";
import type { TaskDescriptor } from "./messages";

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export interface ArtifactFetchOptions {
  fetchImpl?: FetchLike;
  cacheDir?: string;
  timeoutMs?: number;
  signal?: AbortSignal;
}

export interface VerifiedArtifact {
  bytes: Uint8Array;
  sha256Hex: string;
  fromCache: boolean;
}

const MAX_REDIRECTS = 3;
const DEFAULT_TIMEOUT_MS = 30_000;

export function artifactCacheDir(
  env: Record<string, string | undefined> = process.env,
  home = homedir(),
): string {
  const xdg = env.XDG_CACHE_HOME;
  const base = xdg?.startsWith("/") ? xdg : join(home, ".cache");
  return join(base, "glyph-pool", "artifacts");
}

export function bytesToHex(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString("hex");
}

function sha256(bytes: Uint8Array): Uint8Array {
  return new Uint8Array(createHash("sha256").update(bytes).digest());
}

function sameBytes(left: Uint8Array, right: Uint8Array): boolean {
  if (left.length !== right.length) return false;
  let difference = 0;
  for (let index = 0; index < left.length; index += 1) {
    difference |= (left[index] ?? 0) ^ (right[index] ?? 0);
  }
  return difference === 0;
}

function fail(code: string, message: string, retryable: boolean, cause?: unknown): never {
  throw new GppError(code, message, {
    category: "artifact",
    retryable,
    ...(cause === undefined ? {} : { cause }),
  });
}

async function readCached(path: string, descriptor: TaskDescriptor): Promise<Uint8Array | null> {
  let bytes: Uint8Array;
  try {
    bytes = new Uint8Array(await readFile(path));
  } catch {
    return null;
  }
  if (
    bytes.length !== descriptor.sizeBytes ||
    !sameBytes(sha256(bytes), descriptor.artifactSha256)
  ) {
    await rm(path, { force: true }).catch(() => undefined);
    return null;
  }
  return bytes;
}

async function storeCached(path: string, bytes: Uint8Array): Promise<void> {
  await mkdir(dirname(path), { recursive: true, mode: 0o700 }).catch(() => undefined);
  const temporary = `${path}.${process.pid}.${Date.now()}.tmp`;
  try {
    await writeFile(temporary, bytes, { mode: 0o600 });
    await chmod(temporary, 0o600);
    await rename(temporary, path);
    await chmod(path, 0o600);
  } catch {
    await rm(temporary, { force: true }).catch(() => undefined);
  }
}

function checkArtifactUrl(raw: string): URL {
  let url: URL;
  try {
    url = new URL(raw);
  } catch (error) {
    fail("artifact.invalid_url", "the task artifact URL is not a URL", false, error);
  }
  if (url.protocol !== "https:" || url.username.length > 0 || url.password.length > 0) {
    fail(
      "artifact.invalid_url",
      "task artifacts must be fetched from a credential-free https URL",
      false,
    );
  }
  return url;
}

function responseForRedirect(status: number): boolean {
  return status === 301 || status === 302 || status === 303 || status === 307 || status === 308;
}

async function download(
  url: URL,
  descriptor: TaskDescriptor,
  options: ArtifactFetchOptions,
): Promise<Uint8Array> {
  const fetchImpl = options.fetchImpl ?? fetch;
  let current = url;
  let redirects = 0;
  while (true) {
    const signal = options.signal ?? AbortSignal.timeout(options.timeoutMs ?? DEFAULT_TIMEOUT_MS);
    let response: Response;
    try {
      response = await fetchImpl(current.toString(), {
        redirect: "manual",
        headers: { accept: "application/octet-stream" },
        signal,
      });
    } catch (error) {
      fail("artifact.fetch", "cannot download the task artifact", true, error);
    }
    if (responseForRedirect(response.status)) {
      if (redirects >= MAX_REDIRECTS) {
        fail("artifact.redirect_limit", "the task artifact redirected too many times", false);
      }
      const location = response.headers.get("location");
      if (location === null) {
        fail("artifact.fetch", "the task artifact redirect has no location", false);
      }
      let next: URL;
      try {
        next = new URL(location, current);
      } catch (error) {
        fail("artifact.fetch", "the task artifact redirect is not a URL", false, error);
      }
      current = checkArtifactUrl(next.toString());
      redirects += 1;
      continue;
    }
    if (!response.ok) {
      const retryable =
        response.status === 408 ||
        response.status === 425 ||
        response.status >= 500 ||
        response.status === 429;
      fail(
        response.status === 404 ? "artifact.missing" : "artifact.http",
        `the task artifact request failed with HTTP ${response.status}`,
        retryable,
      );
    }
    const lengthHeader = response.headers.get("content-length");
    if (lengthHeader !== null) {
      const expected = Number(lengthHeader);
      if (!Number.isSafeInteger(expected) || expected > descriptor.sizeBytes) {
        fail("artifact.size_mismatch", "the artifact content-length exceeds sizeBytes", false);
      }
    }
    const declared = response.headers.get("content-length");
    const declaredBytes = declared === null ? descriptor.sizeBytes : Number(declared);
    return await readBounded(response, Math.min(declaredBytes, descriptor.sizeBytes));
  }
}

async function readBounded(response: Response, limit: number): Promise<Uint8Array> {
  if (response.body === null) {
    const bytes = new Uint8Array(await response.arrayBuffer());
    if (bytes.length > limit) {
      fail("artifact.size_mismatch", "the artifact exceeds sizeBytes", false);
    }
    return bytes;
  }
  const reader = response.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.length;
      if (total > limit) {
        fail("artifact.size_mismatch", "the artifact exceeds sizeBytes", false);
      }
      chunks.push(value);
    }
  } finally {
    await reader.cancel().catch(() => undefined);
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.length;
  }
  return out;
}

export async function loadVerifiedTaskArtifact(
  descriptor: TaskDescriptor,
  options: ArtifactFetchOptions = {},
): Promise<VerifiedArtifact> {
  const cacheDir = options.cacheDir ?? artifactCacheDir();
  const expected = bytesToHex(descriptor.artifactSha256);
  const cachePath = join(cacheDir, expected);
  const cached = await readCached(cachePath, descriptor);
  if (cached !== null) {
    return { bytes: cached, sha256Hex: expected, fromCache: true };
  }

  const url = checkArtifactUrl(descriptor.artifactUrl);
  const bytes = await download(url, descriptor, options);
  if (bytes.length !== descriptor.sizeBytes) {
    fail(
      "artifact.size_mismatch",
      `artifact length ${bytes.length} does not match sizeBytes ${descriptor.sizeBytes}`,
      false,
    );
  }
  const actual = sha256(bytes);
  if (!sameBytes(actual, descriptor.artifactSha256)) {
    throw new GppError(
      "artifact.hash_mismatch",
      "the artifact SHA-256 does not match artifactSha256",
      {
        category: "artifact",
        detail: { expected, actual: bytesToHex(actual) },
      },
    );
  }
  await storeCached(cachePath, bytes);
  return { bytes, sha256Hex: expected, fromCache: false };
}
