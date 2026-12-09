import type { Channel } from "./channels";
import { verifyChecksum } from "./checksum";
import { UpdateError } from "./errors";
import { nodeUpdateFs, type UpdateFs } from "./fs";
import { applyUpdateBytes } from "./install";
import {
  type Manifest,
  parseManifestJson,
  type Release,
  type ReleaseAsset,
  selectRelease,
} from "./manifest";
import { type PlatformAsset, platformAsset } from "./platform";
import { compareSemver, parseSemver } from "./semver";

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export const DEFAULT_RELEASES_BASE = "https://github.com/glyph-pool/miner/releases";
const JSON_HEADERS = { accept: "application/json" };
const DOWNLOAD_TIMEOUT_MS = 60_000;
const MANIFEST_TIMEOUT_MS = 15_000;

const LOOPBACK_HOSTS: Record<string, true> = {
  localhost: true,
  "127.0.0.1": true,
  "::1": true,
  "[::1]": true,
};

function secureUrl(raw: string, code: string, label: string): string {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    throw new UpdateError(code, `${label} URL is invalid: ${raw}`);
  }
  const loopback = LOOPBACK_HOSTS[url.hostname] === true;
  if (url.protocol !== "https:" && !(url.protocol === "http:" && loopback)) {
    throw new UpdateError(
      code,
      `${label} URL must use https (http is allowed only for loopback): ${raw}`,
    );
  }
  if (url.username !== "" || url.password !== "") {
    throw new UpdateError(code, `${label} URL must not contain credentials`);
  }
  return url.toString();
}

export function resolveManifestUrl(
  env: Record<string, string | undefined>,
  channel: Channel,
): string {
  const override = env.GLYPH_MINER_MANIFEST_URL?.trim();
  if (override !== undefined && override.length > 0) {
    return secureUrl(override, "update.manifest_url_insecure", "manifest");
  }
  const base = (env.GLYPH_MINER_RELEASES_BASE_URL?.trim() || DEFAULT_RELEASES_BASE).replace(
    /\/+$/,
    "",
  );
  const url =
    channel === "stable"
      ? `${base}/latest/download/manifest.json`
      : `${base}/download/${channel}/manifest.json`;
  return secureUrl(url, "update.manifest_url_insecure", "manifest");
}

function requestInit(timeoutMs: number): RequestInit {
  const init: RequestInit = { redirect: "follow" };
  if (typeof AbortSignal.timeout === "function") {
    init.signal = AbortSignal.timeout(timeoutMs);
  }
  return init;
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export async function fetchManifest(url: string, fetchImpl: FetchLike): Promise<Manifest> {
  secureUrl(url, "update.manifest_url_insecure", "manifest");
  let response: Response;
  try {
    response = await fetchImpl(url, {
      ...requestInit(MANIFEST_TIMEOUT_MS),
      headers: JSON_HEADERS,
    });
  } catch (error) {
    throw new UpdateError(
      "update.manifest_unreachable",
      `cannot fetch manifest: ${errorMessage(error)}`,
    );
  }
  if (!response.ok) {
    throw new UpdateError(
      "update.manifest_unreachable",
      `manifest request failed: HTTP ${response.status}`,
    );
  }
  let text: string;
  try {
    text = await response.text();
  } catch (error) {
    throw new UpdateError(
      "update.manifest_unreachable",
      `cannot read manifest: ${errorMessage(error)}`,
    );
  }
  return parseManifestJson(text);
}

export interface CheckOptions {
  manifestUrl: string;
  channel: Channel;
  currentVersion: string;
  platform?: string;
  arch?: string;
  fetchImpl?: FetchLike;
}

export interface UpdateCheck {
  readonly currentVersion: string;
  readonly channel: Channel;
  readonly manifestUrl: string;
  readonly release: Release;
  readonly platform: PlatformAsset;
  readonly comparison: -1 | 0 | 1;
  readonly updateAvailable: boolean;
  readonly downgrade: boolean;
}

async function downloadAsset(asset: ReleaseAsset, fetchImpl: FetchLike): Promise<Uint8Array> {
  const url = secureUrl(asset.url, "update.asset_insecure", "asset");
  let response: Response;
  try {
    response = await fetchImpl(url, requestInit(DOWNLOAD_TIMEOUT_MS));
  } catch (error) {
    throw new UpdateError(
      "update.download_failed",
      `cannot download release: ${errorMessage(error)}`,
    );
  }
  if (!response.ok) {
    throw new UpdateError(
      "update.download_failed",
      `release download failed: HTTP ${response.status}`,
    );
  }
  try {
    return new Uint8Array(await response.arrayBuffer());
  } catch (error) {
    throw new UpdateError("update.download_failed", `cannot read release: ${errorMessage(error)}`);
  }
}

export async function checkForUpdate(options: CheckOptions): Promise<UpdateCheck> {
  const currentVersion = parseSemver(options.currentVersion);
  const manifest = await fetchManifest(
    options.manifestUrl,
    options.fetchImpl ?? ((input, init) => globalThis.fetch(input, init)),
  );
  const release = selectRelease(manifest, options.channel);
  const platform = platformAsset(
    release,
    options.platform ?? process.platform,
    options.arch ?? process.arch,
  );
  const remoteVersion = parseSemver(release.version);
  const comparison = compareSemver(remoteVersion, currentVersion);
  return {
    currentVersion: options.currentVersion,
    channel: options.channel,
    manifestUrl: options.manifestUrl,
    release,
    platform,
    comparison,
    updateAvailable: comparison > 0,
    downgrade: comparison < 0,
  };
}

export interface PerformOptions extends CheckOptions {
  installPath: string;
  allowDowngrade?: boolean;
  dryRun?: boolean;
  fs?: UpdateFs;
}

export type UpdateResult =
  | { status: "up-to-date"; check: UpdateCheck }
  | { status: "would-update"; check: UpdateCheck; installPath: string }
  | {
      status: "updated";
      check: UpdateCheck;
      installPath: string;
      previousVersion: string;
      mode: number;
    };

export async function performUpdate(options: PerformOptions): Promise<UpdateResult> {
  const check = await checkForUpdate(options);
  if (check.comparison === 0) return { status: "up-to-date", check };
  if (check.comparison < 0 && options.allowDowngrade !== true) {
    throw new UpdateError(
      "update.downgrade_refused",
      `installed ${check.currentVersion} is newer than ${check.channel} ${check.release.version}; use --allow-downgrade to install it`,
    );
  }
  if (options.dryRun === true) {
    return { status: "would-update", check, installPath: options.installPath };
  }

  const fs = options.fs ?? nodeUpdateFs;
  const existing = await fs.stat(options.installPath);
  if (existing === null) {
    throw new UpdateError(
      "update.not_installed",
      `installed binary not found: ${options.installPath}`,
    );
  }

  const fetchImpl = options.fetchImpl ?? ((input, init) => globalThis.fetch(input, init));
  const bytes = await downloadAsset(check.platform.asset, fetchImpl);
  verifyChecksum(bytes, check.platform.asset.sha256);
  const applied = await applyUpdateBytes({
    installPath: options.installPath,
    bytes,
    expectedSha256: check.platform.asset.sha256,
    fs,
  });

  return {
    status: "updated",
    check,
    installPath: options.installPath,
    previousVersion: options.currentVersion,
    mode: applied.mode,
  };
}
