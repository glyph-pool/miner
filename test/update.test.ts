import { chmod, mkdtemp, readdir, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  checkForUpdate,
  compareVersions,
  type FetchLike,
  parseManifest,
  parseSemver,
  performUpdate,
  platformKey,
  selectRelease,
  sha256Hex,
  UpdateError,
  verifyChecksum,
} from "../src/lib/update";
import { runUpdateCommand as runUpdate } from "../src/lib/update/cli";

const MANIFEST_URL = "https://releases.example.test/manifest.json";
const ASSET_URL = "https://releases.example.test/glyph-miner-linux-x64";
const VERSION = "0.2.0";
const ASSET_BYTES = new TextEncoder().encode("new-binary");
const ASSET_SHA = sha256Hex(ASSET_BYTES);

const temporaryDirectories: string[] = [];

async function temporaryDirectory(): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), "glyph-miner-update-"));
  temporaryDirectories.push(directory);
  return directory;
}

afterEach(async () => {
  await Promise.all(
    temporaryDirectories
      .splice(0)
      .map((directory) => rm(directory, { recursive: true, force: true })),
  );
});

function release(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    version: VERSION,
    channel: "stable",
    publishedAt: "2026-12-09T00:00:00Z",
    assets: {
      "linux-x64": { url: ASSET_URL, sha256: ASSET_SHA },
      "linux-arm64": { url: `${ASSET_URL}-arm64`, sha256: ASSET_SHA },
      "darwin-arm64": { url: `${ASSET_URL}-darwin`, sha256: ASSET_SHA },
    },
    ...overrides,
  };
}

function manifestJson(releases: Array<Record<string, unknown>> = [release()]): string {
  return JSON.stringify(releases.length === 1 ? releases[0] : { releases });
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function routes(overrides: Record<string, () => Response> = {}): FetchLike {
  const table: Record<string, () => Response> = {
    [MANIFEST_URL]: () => jsonResponse(JSON.parse(manifestJson())),
    [ASSET_URL]: () => new Response(ASSET_BYTES, { status: 200 }),
    ...overrides,
  };
  return (input) => {
    const make = table[input];
    return Promise.resolve(make === undefined ? new Response("missing", { status: 404 }) : make());
  };
}

describe("semantic versions", () => {
  it("orders release and prerelease versions", () => {
    expect(compareVersions("0.2.0", "0.1.9")).toBe(1);
    expect(compareVersions("0.2.0", "0.2.0-beta.1")).toBe(1);
    expect(compareVersions("0.2.0-beta.1", "0.2.0-beta.2")).toBe(-1);
    expect(compareVersions("0.2.0-beta.10", "0.2.0-beta.9")).toBe(1);
    expect(compareVersions("0.2.0+build.1", "0.2.0+build.2")).toBe(0);
    expect(compareVersions("v1.0.0", "1.0.0")).toBe(0);
  });

  it("rejects malformed versions", () => {
    expect(() => parseSemver("1.2")).toThrowError(UpdateError);
    expect(() => parseSemver("01.2.3")).toThrowError(UpdateError);
    expect(() => parseSemver("1.2.3-01")).toThrowError(UpdateError);
  });
});

describe("manifest and channel selection", () => {
  it("parses a single manifest and an aggregated channel manifest", () => {
    const single = parseManifest(JSON.parse(manifestJson()));
    expect(single.releases[0]?.version).toBe(VERSION);

    const aggregated = parseManifest({
      releases: [
        release({ channel: "stable", version: "0.2.0" }),
        release({ channel: "beta", version: "0.3.0-beta.2" }),
      ],
    });
    expect(aggregated.releases).toHaveLength(2);
  });

  it("selects stable non-prerelease, beta prerelease, and nightly", () => {
    const manifest = parseManifest({
      releases: [
        release({ channel: "stable", version: "0.2.0" }),
        release({ channel: "stable", version: "0.1.9" }),
        release({ channel: "beta", version: "0.3.0-beta.1" }),
        release({ channel: "beta", version: "0.3.0-beta.2" }),
        release({ channel: "nightly", version: "0.4.0-nightly.20261209" }),
        release({ channel: "stable", version: "9.9.9-beta.1" }),
      ],
    });

    expect(selectRelease(manifest, "stable").version).toBe("0.2.0");
    expect(selectRelease(manifest, "beta").version).toBe("0.3.0-beta.2");
    expect(selectRelease(manifest, "nightly").version).toBe("0.4.0-nightly.20261209");
    expect(() => selectRelease(parseManifest(release({ channel: "stable" })), "beta")).toThrowError(
      /no beta release/,
    );
  });

  it("rejects malformed manifests and insecure asset URLs", () => {
    expect(() => parseManifest({ version: "1.0.0", channel: "stable", assets: {} })).toThrowError(
      /at least one asset/,
    );
    expect(() =>
      parseManifest(
        release({
          assets: { "linux-x64": { url: "http://example.test/x", sha256: ASSET_SHA } },
        }),
      ),
    ).toThrowError(/https/);
    expect(() =>
      parseManifest(release({ assets: { "linux-x64": { url: ASSET_URL, sha256: "not-a-hash" } } })),
    ).toThrowError(/sha256|invalid/i);
  });

  it("maps supported platforms and rejects others", () => {
    expect(platformKey("linux", "x64")).toBe("linux-x64");
    expect(platformKey("linux", "aarch64")).toBe("linux-arm64");
    expect(platformKey("darwin", "arm64")).toBe("darwin-arm64");
    expect(() => platformKey("darwin", "x64")).toThrowError(/unsupported platform/);
    expect(() => platformKey("win32", "x64")).toThrowError(/unsupported platform/);
  });
});

describe("checksum verification", () => {
  it("accepts the expected digest and rejects a mismatch", () => {
    expect(() => verifyChecksum(ASSET_BYTES, ASSET_SHA)).not.toThrow();
    expect(() => verifyChecksum(ASSET_BYTES, "0".repeat(64))).toThrowError(/SHA-256 mismatch/);
  });
});

describe("update check", () => {
  it("finds a newer release and selects the platform asset without writing", async () => {
    const check = await checkForUpdate({
      manifestUrl: MANIFEST_URL,
      channel: "stable",
      currentVersion: "0.1.0",
      platform: "linux",
      arch: "x64",
      fetchImpl: routes(),
    });
    expect(check.updateAvailable).toBe(true);
    expect(check.comparison).toBe(1);
    expect(check.release.version).toBe(VERSION);
    expect(check.platform.key).toBe("linux-x64");
    expect(check.platform.asset.sha256).toBe(ASSET_SHA);
  });

  it("reports up-to-date and refuses an absent channel", async () => {
    const check = await checkForUpdate({
      manifestUrl: MANIFEST_URL,
      channel: "stable",
      currentVersion: VERSION,
      platform: "linux",
      arch: "x64",
      fetchImpl: routes(),
    });
    expect(check.updateAvailable).toBe(false);
    expect(check.comparison).toBe(0);

    await expect(
      checkForUpdate({
        manifestUrl: MANIFEST_URL,
        channel: "beta",
        currentVersion: VERSION,
        platform: "linux",
        arch: "x64",
        fetchImpl: routes(),
      }),
    ).rejects.toThrowError(/no beta release/);
  });

  it("surfaces manifest transport failures without touching the filesystem", async () => {
    await expect(
      checkForUpdate({
        manifestUrl: MANIFEST_URL,
        channel: "stable",
        currentVersion: "0.1.0",
        platform: "linux",
        arch: "x64",
        fetchImpl: () => Promise.resolve(new Response("down", { status: 503 })),
      }),
    ).rejects.toThrowError(/HTTP 503/);
  });
});

describe("atomic update", () => {
  async function installedBinary(mode = 0o755): Promise<{ directory: string; path: string }> {
    const directory = await temporaryDirectory();
    const path = join(directory, "glyph-miner");
    await writeFile(path, "old-binary", { mode });
    await chmod(path, mode);
    return { directory, path };
  }

  it("replaces the binary atomically and preserves its mode", async () => {
    const { directory, path } = await installedBinary(0o751);
    const result = await performUpdate({
      manifestUrl: MANIFEST_URL,
      channel: "stable",
      currentVersion: "0.1.0",
      platform: "linux",
      arch: "x64",
      installPath: path,
      fetchImpl: routes(),
    });

    expect(result.status).toBe("updated");
    expect(new TextDecoder().decode(await readFile(path))).toBe("new-binary");
    expect((await stat(path)).mode & 0o777).toBe(0o751);
    expect((await readdir(directory)).filter((name) => name.includes(".update-"))).toHaveLength(0);
  });

  it("does not download or write in dry-run mode", async () => {
    const { path } = await installedBinary();
    const calls: string[] = [];
    const result = await performUpdate({
      manifestUrl: MANIFEST_URL,
      channel: "stable",
      currentVersion: "0.1.0",
      platform: "linux",
      arch: "x64",
      installPath: path,
      dryRun: true,
      fetchImpl: (input) => {
        calls.push(input);
        return routes()(input);
      },
    });

    expect(result.status).toBe("would-update");
    expect(calls).toEqual([MANIFEST_URL]);
    expect(await readFile(path, "utf8")).toBe("old-binary");
  });

  it("refuses a checksum mismatch before replacing the installed binary", async () => {
    const { directory, path } = await installedBinary();
    const badBytes = new TextEncoder().encode("tampered");
    const fetchImpl = routes({
      [ASSET_URL]: () => new Response(badBytes, { status: 200 }),
    });

    await expect(
      performUpdate({
        manifestUrl: MANIFEST_URL,
        channel: "stable",
        currentVersion: "0.1.0",
        platform: "linux",
        arch: "x64",
        installPath: path,
        fetchImpl,
      }),
    ).rejects.toThrowError(/SHA-256 mismatch/);
    expect(await readFile(path, "utf8")).toBe("old-binary");
    expect((await readdir(directory)).filter((name) => name.includes(".update-"))).toHaveLength(0);
  });

  it("refuses a downgrade unless explicitly allowed", async () => {
    const { path } = await installedBinary();
    const options = {
      manifestUrl: MANIFEST_URL,
      channel: "stable" as const,
      currentVersion: "0.3.0",
      platform: "linux",
      arch: "x64",
      installPath: path,
      fetchImpl: routes(),
    };

    await expect(performUpdate(options)).rejects.toThrowError(/--allow-downgrade/);
    expect(await readFile(path, "utf8")).toBe("old-binary");

    const result = await performUpdate({ ...options, allowDowngrade: true });
    expect(result.status).toBe("updated");
    expect(await readFile(path, "utf8")).toBe("new-binary");
  });

  it("requires an installed binary for update", async () => {
    const directory = await temporaryDirectory();
    await expect(
      performUpdate({
        manifestUrl: MANIFEST_URL,
        channel: "stable",
        currentVersion: "0.1.0",
        platform: "linux",
        arch: "x64",
        installPath: join(directory, "missing"),
        fetchImpl: routes(),
      }),
    ).rejects.toThrowError(/installed binary not found/);
  });
});

describe("update command", () => {
  it("prints the installed version for --version without network access", async () => {
    const lines: string[] = [];
    const code = await runUpdate(["--version"], {
      env: {},
      execPath: "/usr/local/bin/bun",
      home: "/home/tester",
      currentVersion: "0.1.0",
      stdout: (line) => lines.push(line),
      fetchImpl: () => Promise.reject(new Error("network must not be used")),
    });

    expect(code).toBe(0);
    expect(lines).toEqual(["glyph-miner 0.1.0"]);
  });

  it("prints an available update for --check without requiring an install path", async () => {
    const lines: string[] = [];
    const code = await runUpdate(["--check"], {
      env: {
        GLYPH_MINER_MANIFEST_URL: MANIFEST_URL,
        GLYPH_MINER_CHANNEL: "stable",
      },
      execPath: "/usr/local/bin/bun",
      home: "/home/tester",
      currentVersion: "0.1.0",
      platform: "linux",
      arch: "x64",
      fetchImpl: routes(),
      readFile: () => null,
      stdout: (line) => lines.push(line),
    });

    expect(code).toBe(0);
    expect(lines.join("\n")).toContain(`0.1.0 -> ${VERSION}`);
  });

  it("updates the path from GLYPH_MINER_INSTALL_PATH", async () => {
    const { path } = await temporaryDirectory().then(async (directory) => {
      const binary = join(directory, "glyph-miner");
      await writeFile(binary, "old-binary", { mode: 0o755 });
      return { path: binary };
    });
    const lines: string[] = [];
    const code = await runUpdate([], {
      env: {
        GLYPH_MINER_MANIFEST_URL: MANIFEST_URL,
        GLYPH_MINER_INSTALL_PATH: path,
      },
      execPath: "/usr/local/bin/bun",
      home: "/home/tester",
      currentVersion: "0.1.0",
      platform: "linux",
      arch: "x64",
      fetchImpl: routes(),
      readFile: () => null,
      stdout: (line) => lines.push(line),
    });

    expect(code).toBe(0);
    expect(lines.join("\n")).toContain(`0.1.0 -> ${VERSION}`);
    expect(await readFile(path, "utf8")).toBe("new-binary");
  });
});
