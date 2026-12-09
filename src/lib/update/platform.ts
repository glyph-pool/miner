import { UpdateError } from "./errors";
import type { Release, ReleaseAsset } from "./manifest";

export const PLATFORM_KEYS = ["linux-x64", "linux-arm64", "darwin-arm64"] as const;
export type PlatformKey = (typeof PLATFORM_KEYS)[number];

export interface PlatformAsset {
  readonly key: PlatformKey;
  readonly asset: ReleaseAsset;
}

function normalizeArch(arch: string): "x64" | "arm64" | null {
  switch (arch) {
    case "x64":
    case "x86_64":
    case "amd64":
      return "x64";
    case "arm64":
    case "aarch64":
      return "arm64";
    default:
      return null;
  }
}

export function platformKey(platform: string, arch: string): PlatformKey {
  const normalized = normalizeArch(arch);
  if (platform === "linux" && normalized === "x64") return "linux-x64";
  if (platform === "linux" && normalized === "arm64") return "linux-arm64";
  if (platform === "darwin" && normalized === "arm64") return "darwin-arm64";
  throw new UpdateError(
    "update.unsupported_platform",
    `unsupported platform: ${platform}/${arch} (supported: ${PLATFORM_KEYS.join(", ")})`,
  );
}

export function platformAsset(release: Release, platform: string, arch: string): PlatformAsset {
  const key = platformKey(platform, arch);
  const asset = release.assets[key];
  if (asset === undefined) {
    throw new UpdateError(
      "update.asset_missing",
      `release ${release.version} has no asset for ${key}`,
    );
  }
  return { key, asset };
}

/** Platform-local file name installed beside the miner binary. */
export function scorerLibraryFileName(key: PlatformKey): string {
  return key.startsWith("darwin-") ? "libglyph_scorer.dylib" : "libglyph_scorer.so";
}
