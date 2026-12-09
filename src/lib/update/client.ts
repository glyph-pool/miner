import { dirname, join } from "node:path";
import { SCORER_ABI_VERSION } from "../scorer/constants";
import type { Channel } from "./channels";
import { verifyChecksum } from "./checksum";
import { UpdateError } from "./errors";
import { nodeUpdateFs, type UpdateFs } from "./fs";
import { applyBundleUpdate, rollbackBundle } from "./install";
import {
  type Manifest,
  parseManifestJson,
  type Release,
  type ReleaseAsset,
  selectRelease,
} from "./manifest";
import { type PlatformAsset, platformAsset, platformKey, scorerLibraryFileName } from "./platform";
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

async function downloadAsset(
  asset: Pick<ReleaseAsset, "url" | "sha256">,
  fetchImpl: FetchLike,
): Promise<Uint8Array> {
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
  rollback?: boolean;
  fs?: UpdateFs;
}

export type UpdateResult =
  | { status: "up-to-date"; check: UpdateCheck }
  | { status: "would-update"; check: UpdateCheck; installPath: string }
  | {
      status: "updated";
      check: UpdateCheck;
      installPath: string;
      libraryPath: string;
      previousVersion: string;
      binaryMode: number;
      libraryMode: number;
    }
  | {
      status: "rolled-back";
      installPath: string;
      libraryPath: string;
      binaryMode: number;
      libraryMode: number;
    };

export async function performUpdate(options: PerformOptions): Promise<UpdateResult> {
  const fs = options.fs ?? nodeUpdateFs;
  const libraryPath = join(
    dirname(options.installPath),
    scorerLibraryFileName(
      platformKey(options.platform ?? process.platform, options.arch ?? process.arch),
    ),
  );

  if (options.rollback === true) {
    const restored = await rollbackBundle({
      installPath: options.installPath,
      libraryPath,
      fs,
    });
    return { status: "rolled-back", installPath: options.installPath, libraryPath, ...restored };
  }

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

  const existing = await fs.stat(options.installPath);
  if (existing === null) {
    throw new UpdateError(
      "update.not_installed",
      `installed binary not found: ${options.installPath}`,
    );
  }

  const scorerAsset = check.platform.asset.scorer;
  if (scorerAsset === null) {
    throw new UpdateError(
      "update.scorer_missing",
      `release ${check.release.version} has no scorer library asset for ${check.platform.key}; refusing to install a binary without its scorer`,
    );
  }
  if (scorerAsset.abi !== SCORER_ABI_VERSION) {
    throw new UpdateError(
      "update.scorer_abi_mismatch",
      `scorer ${scorerAsset.version} has ABI ${scorerAsset.abi}; this miner requires ABI ${SCORER_ABI_VERSION}`,
    );
  }
  try {
    parseSemver(scorerAsset.version);
  } catch (error) {
    throw new UpdateError(
      "update.scorer_version_invalid",
      error instanceof Error ? error.message : "invalid scorer version",
    );
  }

  const fetchImpl = options.fetchImpl ?? ((input, init) => globalThis.fetch(input, init));
  const [binaryBytes, libraryBytes] = await Promise.all([
    downloadAsset(check.platform.asset, fetchImpl),
    downloadAsset(scorerAsset, fetchImpl),
  ]);
  verifyChecksum(binaryBytes, check.platform.asset.sha256);
  verifyChecksum(libraryBytes, scorerAsset.sha256);
  const applied = await applyBundleUpdate({
    installPath: options.installPath,
    libraryPath,
    binary: { bytes: binaryBytes, expectedSha256: check.platform.asset.sha256 },
    library: { bytes: libraryBytes, expectedSha256: scorerAsset.sha256 },
    fs,
  });

  return {
    status: "updated",
    check,
    installPath: options.installPath,
    libraryPath,
    previousVersion: options.currentVersion,
    binaryMode: applied.binaryMode,
    libraryMode: applied.libraryMode,
  };
}
