import { z } from "zod";
import { CHANNELS, type Channel, channelAcceptsVersion } from "./channels";
import { UpdateError } from "./errors";
import { compareVersions, parseSemver } from "./semver";

export interface ScorerAsset {
  readonly url: string;
  readonly sha256: string;
  readonly size: number | null;
  readonly version: string;
  readonly abi: number;
  readonly file: string | null;
}

export interface ReleaseAsset {
  readonly url: string;
  readonly sha256: string;
  readonly size: number | null;
  readonly scorer: ScorerAsset | null;
}

export interface Release {
  readonly version: string;
  readonly channel: Channel;
  readonly publishedAt: string | null;
  readonly scorerVersion: string | null;
  readonly scorerAbi: number | null;
  readonly assets: Readonly<Record<string, ReleaseAsset>>;
}

export interface Manifest {
  readonly releases: readonly Release[];
}

const scorerAssetSchema = z
  .object({
    url: z.string().min(1),
    sha256: z.string().regex(/^[0-9a-fA-F]{64}$/),
    size: z.number().int().positive().optional(),
    version: z.string().min(1),
    abi: z.number().int().positive(),
    file: z.string().min(1).optional(),
  })
  .strict();

const assetSchema = z
  .object({
    url: z.string().min(1),
    sha256: z.string().regex(/^[0-9a-fA-F]{64}$/),
    size: z.number().int().positive().optional(),
    scorer: scorerAssetSchema.optional(),
  })
  .strict();

const releaseSchema = z
  .object({
    version: z.string().min(1),
    channel: z.enum(CHANNELS),
    publishedAt: z.string().min(1).optional(),
    scorerVersion: z.string().min(1).optional(),
    scorerAbi: z.number().int().positive().optional(),
    assets: z.record(z.string().min(1), assetSchema),
  })
  .strict();

const manifestSchema = z.union([
  z.object({ releases: z.array(releaseSchema).min(1) }).strict(),
  releaseSchema,
]);

const LOOPBACK_HOSTS: Record<string, true> = {
  localhost: true,
  "127.0.0.1": true,
  "::1": true,
  "[::1]": true,
};

export function validateRemoteUrl(raw: string, code: string, label: string): string {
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

function manifestInvalid(message: string): UpdateError {
  return new UpdateError("update.manifest_invalid", message);
}

export function parseManifest(raw: unknown): Manifest {
  const result = manifestSchema.safeParse(raw);
  if (!result.success) {
    const issue = result.error.issues[0];
    const path = issue === undefined || issue.path.length === 0 ? "manifest" : issue.path.join(".");
    throw manifestInvalid(`${path}: ${issue?.message ?? "invalid manifest"}`);
  }

  const document = result.data;
  const rawReleases = "releases" in document ? document.releases : [document];
  const releases: Release[] = [];

  for (const rawRelease of rawReleases) {
    let version: string;
    try {
      version = parseSemver(rawRelease.version).raw;
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      throw manifestInvalid(`version: ${message}`);
    }

    if (rawRelease.publishedAt !== undefined && Number.isNaN(Date.parse(rawRelease.publishedAt))) {
      throw manifestInvalid(`publishedAt: not a valid date: ${rawRelease.publishedAt}`);
    }

    let scorerVersion: string | null = null;
    if (rawRelease.scorerVersion !== undefined) {
      try {
        scorerVersion = parseSemver(rawRelease.scorerVersion).raw;
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        throw manifestInvalid(`scorerVersion: ${message}`);
      }
    }

    const assets: Record<string, ReleaseAsset> = {};
    const assetEntries = Object.entries(rawRelease.assets);
    if (assetEntries.length === 0) throw manifestInvalid("assets: at least one asset is required");
    for (const [key, asset] of assetEntries) {
      let scorer: ScorerAsset | null = null;
      if (asset.scorer !== undefined) {
        let scorerVersion: string;
        try {
          scorerVersion = parseSemver(asset.scorer.version).raw;
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          throw manifestInvalid(`asset ${key}.scorer.version: ${message}`);
        }
        scorer = {
          url: validateRemoteUrl(
            asset.scorer.url,
            "update.manifest_invalid",
            `asset ${key}.scorer`,
          ),
          sha256: asset.scorer.sha256.toLowerCase(),
          size: asset.scorer.size ?? null,
          version: scorerVersion,
          abi: asset.scorer.abi,
          file: asset.scorer.file ?? null,
        };
      }
      assets[key] = {
        url: validateRemoteUrl(asset.url, "update.manifest_invalid", `asset ${key}`),
        sha256: asset.sha256.toLowerCase(),
        size: asset.size ?? null,
        scorer,
      };
    }

    releases.push({
      version,
      channel: rawRelease.channel,
      publishedAt: rawRelease.publishedAt ?? null,
      scorerVersion,
      scorerAbi: rawRelease.scorerAbi ?? null,
      assets,
    });
  }

  return { releases };
}

export function parseManifestJson(text: string): Manifest {
  let document: unknown;
  try {
    document = JSON.parse(text);
  } catch {
    throw manifestInvalid("response is not valid JSON");
  }
  return parseManifest(document);
}

export function releaseMatchesChannel(release: Release, channel: Channel): boolean {
  return (
    release.channel === channel && channelAcceptsVersion(channel, parseSemver(release.version))
  );
}

export function selectRelease(manifest: Manifest, channel: Channel): Release {
  let selected: Release | null = null;
  for (const release of manifest.releases) {
    if (!releaseMatchesChannel(release, channel)) continue;
    if (selected === null || compareVersions(release.version, selected.version) > 0) {
      selected = release;
    }
  }
  if (selected === null) {
    throw new UpdateError("update.no_release", `manifest has no ${channel} release`);
  }
  return selected;
}
