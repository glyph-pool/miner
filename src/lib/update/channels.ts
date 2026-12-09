import type { Semver } from "./semver";

export const CHANNELS = ["stable", "beta", "nightly"] as const;
export type Channel = (typeof CHANNELS)[number];

export const AUTO_UPDATE_MODES = ["notify", "off"] as const;
export type AutoUpdateMode = (typeof AUTO_UPDATE_MODES)[number];

export function isChannel(value: string): value is Channel {
  return (CHANNELS as readonly string[]).includes(value);
}

export function isAutoUpdateMode(value: string): value is AutoUpdateMode {
  return (AUTO_UPDATE_MODES as readonly string[]).includes(value);
}

function isNightlyVersion(version: Semver): boolean {
  const first = version.prerelease[0];
  return first?.startsWith("nightly") ?? false;
}

export function channelAcceptsVersion(channel: Channel, version: Semver): boolean {
  switch (channel) {
    case "stable":
      return version.prerelease.length === 0;
    case "beta":
      return version.prerelease.length > 0 && !isNightlyVersion(version);
    case "nightly":
      return isNightlyVersion(version);
  }
}
