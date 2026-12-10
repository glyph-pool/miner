import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";

const INSTALL_SCRIPT = fileURLToPath(new URL("../install.sh", import.meta.url));

interface Platform {
  readonly os: string;
  readonly arch: string;
}

interface InstallerRun {
  readonly status: number | null;
  readonly stdout: string;
  readonly stderr: string;
  readonly home: string;
  readonly prefix: string;
  readonly binDir: string;
}

interface RunOptions {
  readonly platform?: Platform;
  readonly env?: Record<string, string>;
  /** `null` omits --prefix so the installer resolves the HOME default. */
  readonly prefix?: string | null;
  /** Serve these files from a fake curl instead of recording a network call. */
  readonly downloads?: DownloadFixture;
}

interface DownloadFixture {
  readonly binary: string;
  readonly library: string;
  readonly sums: string;
}

const temporaryDirectories: string[] = [];

function temporaryDirectory(): string {
  const directory = mkdtempSync(join(tmpdir(), "glyph-install-"));
  temporaryDirectories.push(directory);
  return directory;
}

afterEach(() => {
  for (const directory of temporaryDirectories.splice(0)) {
    rmSync(directory, { recursive: true, force: true });
  }
});

function writeExecutable(path: string, contents: string): void {
  writeFileSync(path, contents);
  chmodSync(path, 0o755);
}

function sha256File(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

/**
 * A verified release payload: an executable that reports `version`, an
 * arbitrary library blob, and a matching SHA256SUMS file. `corruptBinary`
 * flips the binary digest to exercise checksum refusal.
 */
function fixture(
  version: string,
  marker: string,
  libraryContents: string,
  corruptBinary = false,
): DownloadFixture {
  const directory = temporaryDirectory();
  const binary = join(directory, "glyph-miner");
  writeExecutable(
    binary,
    `#!/bin/sh\n# marker: ${marker}\nprintf '%s\\n' 'glyph-miner ${version}'\n`,
  );
  const library = join(directory, "libglyph_scorer.so");
  writeFileSync(library, libraryContents);
  const sums = join(directory, "SHA256SUMS");
  writeFileSync(
    sums,
    `${corruptBinary ? "0".repeat(64) : sha256File(binary)}  glyph-miner-linux-x64\n` +
      `${sha256File(library)}  libglyph_scorer-linux-x64.so\n`,
  );
  return { binary, library, sums };
}

/**
 * A PATH entry that records any curl/wget invocation and reports a fixed
 * `uname`, so the dry-run tests never depend on the host platform or network.
 * With `downloads`, curl serves the fixture files instead.
 */
function fakeTools(platform: Platform, downloads?: DownloadFixture): string {
  const binDir = join(temporaryDirectory(), "bin");
  mkdirSync(binDir);
  for (const tool of ["curl", "wget"]) {
    writeExecutable(
      join(binDir, tool),
      `#!/bin/sh\n: > "${join(binDir, `${tool}.called`)}"\nexit 99\n`,
    );
  }
  if (downloads !== undefined) {
    writeExecutable(
      join(binDir, "curl"),
      [
        "#!/bin/sh",
        "set -eu",
        'out=""',
        'url=""',
        'while [ "$#" -gt 0 ]; do',
        '  case "$1" in',
        '    -o) out="$2"; shift 2 ;;',
        "    --retry|--connect-timeout) shift 2 ;;",
        "    -*) shift ;;",
        '    *) url="$1"; shift ;;',
        "  esac",
        "done",
        '[ -n "$out" ] || exit 2',
        'case "$url" in',
        `  */SHA256SUMS) cp "${downloads.sums}" "$out" ;;`,
        `  */glyph-miner-*) cp "${downloads.binary}" "$out" ;;`,
        `  */libglyph_scorer-*) cp "${downloads.library}" "$out" ;;`,
        "  *) exit 22 ;;",
        "esac",
        "",
      ].join("\n"),
    );
  }
  writeExecutable(
    join(binDir, "uname"),
    [
      "#!/bin/sh",
      'case "$1" in',
      `  -s) printf '%s\\n' "${platform.os}" ;;`,
      `  -m) printf '%s\\n' "${platform.arch}" ;;`,
      "  *) exit 1 ;;",
      "esac",
      "",
    ].join("\n"),
  );
  return binDir;
}

function runInstaller(args: string[], options: RunOptions = {}): InstallerRun {
  const base = temporaryDirectory();
  const home = join(base, "home");
  const prefix = join(base, "prefix");
  mkdirSync(home);
  const binDir = fakeTools(options.platform ?? { os: "Linux", arch: "x86_64" }, options.downloads);
  const hasPrefix = args.some((arg) => arg === "--prefix" || arg.startsWith("--prefix="));
  const argv =
    options.prefix === null || hasPrefix ? args : [...args, "--prefix", options.prefix ?? prefix];
  const result = spawnSync("/bin/sh", [INSTALL_SCRIPT, ...argv], {
    encoding: "utf8",
    env: {
      ...process.env,
      HOME: home,
      XDG_CACHE_HOME: join(base, "cache"),
      PATH: `${binDir}:${process.env.PATH ?? ""}`,
      ...options.env,
    },
  });
  return {
    status: result.status,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
    home,
    prefix,
    binDir,
  };
}

function expectNoNetwork(run: InstallerRun): void {
  expect(existsSync(join(run.binDir, "curl.called"))).toBe(false);
  expect(existsSync(join(run.binDir, "wget.called"))).toBe(false);
}

const describeInstall = process.platform === "win32" ? describe.skip : describe;

describeInstall("install.sh", () => {
  it("passes a shell syntax check", () => {
    const result = spawnSync("/bin/sh", ["-n", INSTALL_SCRIPT], { encoding: "utf8" });
    expect(result.status).toBe(0);
    expect(result.stderr).toBe("");
  });

  it("documents every supported option", () => {
    const run = runInstaller(["--help"]);
    expect(run.status).toBe(0);
    for (const option of [
      "--channel",
      "--version",
      "--prefix",
      "--dry-run",
      "--rollback",
      "--no-sudo",
      "--help",
    ]) {
      expect(run.stdout).toContain(option);
    }
  });

  it("rejects unknown arguments and channels", () => {
    const unknown = runInstaller(["--nope"]);
    expect(unknown.status).toBe(1);
    expect(unknown.stderr).toContain("unknown argument");

    const channel = runInstaller(["--channel", "canary"]);
    expect(channel.status).toBe(1);
    expect(channel.stderr).toContain("unsupported channel");

    const emptyPrefix = runInstaller(["--prefix", ""]);
    expect(emptyPrefix.status).toBe(1);
    expect(emptyPrefix.stderr).toContain("--prefix must not be empty");
  });

  it("rejects malformed pinned versions", () => {
    for (const version of ["1.2", "0.1.0-", "v01.2.3", "v", "1.2.3-01"]) {
      const run = runInstaller(["--version", version, "--dry-run"]);
      expect(run.status, version).toBe(1);
      expect(run.stderr, version).toContain("semantic version");
    }
  });

  it("resolves the stable channel without network access or writes", () => {
    const run = runInstaller(["--dry-run"]);
    expect(run.status).toBe(0);
    expect(run.stdout).toContain("channel    stable");
    expect(run.stdout).toContain("latest/download/glyph-miner-linux-x64");
    expect(run.stdout).toContain("latest/download/libglyph_scorer-linux-x64.so");
    expect(run.stdout).toContain("latest/download/SHA256SUMS");
    expect(run.stdout).toContain("nothing downloaded; nothing written");
    expect(existsSync(run.prefix)).toBe(false);
    expectNoNetwork(run);
  });

  it("resolves beta, nightly, and pinned release paths", () => {
    const beta = runInstaller(["--channel", "beta", "--dry-run"]);
    expect(beta.status).toBe(0);
    expect(beta.stdout).toContain("download/beta/glyph-miner-linux-x64");

    const nightly = runInstaller(["--channel", "nightly", "--dry-run"]);
    expect(nightly.status).toBe(0);
    expect(nightly.stdout).toContain("download/nightly/glyph-miner-linux-x64");

    const pinned = runInstaller(["--version", "v0.1.0", "--dry-run"]);
    expect(pinned.status).toBe(0);
    expect(pinned.stdout).toContain("download/v0.1.0/glyph-miner-linux-x64");
  });

  it("normalizes a trailing slash in the release base URL", () => {
    const run = runInstaller(["--dry-run"], {
      env: { GLYPH_MINER_RELEASES_BASE_URL: "https://releases.example.test/glyph/" },
    });
    expect(run.status).toBe(0);
    expect(run.stdout).toContain(
      "https://releases.example.test/glyph/latest/download/glyph-miner-linux-x64",
    );
    expect(run.stdout).not.toContain("glyph//");
  });

  it("resolves darwin arm64 and rejects darwin x64", () => {
    const arm = runInstaller(["--dry-run"], {
      platform: { os: "Darwin", arch: "arm64" },
    });
    expect(arm.status).toBe(0);
    expect(arm.stdout).toContain("platform   darwin-arm64");
    expect(arm.stdout).toContain("libglyph_scorer.dylib");

    const intel = runInstaller(["--dry-run"], {
      platform: { os: "Darwin", arch: "x86_64" },
    });
    expect(intel.status).toBe(1);
    expect(intel.stderr).toContain("unsupported platform");
  });

  it("uses the default prefix from HOME", () => {
    const run = runInstaller(["--dry-run"], { prefix: null });
    expect(run.status).toBe(0);
    expect(run.stdout).toContain(join(run.home, ".local/bin/glyph-miner"));
    expect(existsSync(join(run.home, ".local/bin"))).toBe(false);
    expectNoNetwork(run);
  });

  it("honors PREFIX from the environment", () => {
    const prefix = join(temporaryDirectory(), "custom-prefix");
    const run = runInstaller(["--dry-run"], { prefix: null, env: { PREFIX: prefix } });
    expect(run.status).toBe(0);
    expect(run.stdout).toContain(join(prefix, "glyph-miner"));
    expect(existsSync(prefix)).toBe(false);
    expectNoNetwork(run);
  });

  it("describes rollback without touching the filesystem", () => {
    const run = runInstaller(["--rollback", "--dry-run"]);
    expect(run.status).toBe(0);
    expect(run.stdout).toContain("rollback (dry run)");
    expect(run.stdout).toContain("nothing restored; no network used");
    expect(existsSync(run.prefix)).toBe(false);
    expectNoNetwork(run);
  });

  it("installs a checksum-verified pair and preserves modes across an update", () => {
    const first = runInstaller(["--version", "0.1.0"], {
      downloads: fixture("0.1.0", "old-binary", "old-library"),
    });
    expect(first.status, first.stderr).toBe(0);
    const binary = join(first.prefix, "glyph-miner");
    const library = join(first.prefix, "libglyph_scorer.so");
    expect(readFileSync(binary, "utf8")).toContain("marker: old-binary");
    expect(readFileSync(library, "utf8")).toBe("old-library");
    expect(statSync(binary).mode & 0o777).toBe(0o755);
    expect(statSync(library).mode & 0o777).toBe(0o755);
    expect(existsSync(`${binary}.rollback`)).toBe(false);

    chmodSync(binary, 0o701);
    chmodSync(library, 0o700);
    const second = runInstaller(["--version", "0.2.0"], {
      prefix: first.prefix,
      downloads: fixture("0.2.0", "new-binary", "new-library"),
    });
    expect(second.status, second.stderr).toBe(0);
    expect(readFileSync(binary, "utf8")).toContain("marker: new-binary");
    expect(readFileSync(library, "utf8")).toBe("new-library");
    expect(readFileSync(`${binary}.rollback`, "utf8")).toContain("marker: old-binary");
    expect(readFileSync(`${library}.rollback`, "utf8")).toBe("old-library");
    expect(statSync(binary).mode & 0o777).toBe(0o701);
    expect(statSync(library).mode & 0o777).toBe(0o700);
  });

  it("refuses a checksum mismatch without touching the installed pair", () => {
    const first = runInstaller(["--version", "0.1.0"], {
      downloads: fixture("0.1.0", "old-binary", "old-library"),
    });
    expect(first.status, first.stderr).toBe(0);
    const binary = join(first.prefix, "glyph-miner");
    const library = join(first.prefix, "libglyph_scorer.so");

    const second = runInstaller([], {
      prefix: first.prefix,
      downloads: fixture("0.2.0", "new-binary", "new-library", true),
    });
    expect(second.status).toBe(1);
    expect(second.stderr).toContain("SHA-256 mismatch");
    expect(readFileSync(binary, "utf8")).toContain("marker: old-binary");
    expect(readFileSync(library, "utf8")).toBe("old-library");
    expect(existsSync(`${binary}.rollback`)).toBe(false);
  });

  it("removes a first install whose binary reports the wrong pinned version", () => {
    const run = runInstaller(["--version", "0.1.0"], {
      downloads: fixture("9.9.9", "wrong-binary", "wrong-library"),
    });
    expect(run.status).toBe(1);
    expect(run.stderr).toContain("reported 'glyph-miner 9.9.9'");
    expect(run.stderr).toContain("removed the failed install");
    expect(existsSync(join(run.prefix, "glyph-miner"))).toBe(false);
    expect(existsSync(join(run.prefix, "libglyph_scorer.so"))).toBe(false);
  });

  it("restores the previous pair with --rollback", () => {
    const first = runInstaller(["--version", "0.1.0"], {
      downloads: fixture("0.1.0", "old-binary", "old-library"),
    });
    expect(first.status, first.stderr).toBe(0);
    const second = runInstaller(["--version", "0.2.0"], {
      prefix: first.prefix,
      downloads: fixture("0.2.0", "new-binary", "new-library"),
    });
    expect(second.status, second.stderr).toBe(0);

    const rollback = runInstaller(["--rollback"], { prefix: first.prefix });
    expect(rollback.status, rollback.stderr).toBe(0);
    expect(rollback.stdout).toContain("rolled back glyph-miner");
    const binary = join(first.prefix, "glyph-miner");
    const library = join(first.prefix, "libglyph_scorer.so");
    expect(readFileSync(binary, "utf8")).toContain("marker: old-binary");
    expect(readFileSync(library, "utf8")).toBe("old-library");
    expect(existsSync(`${binary}.rollback`)).toBe(false);
    expect(existsSync(`${library}.rollback`)).toBe(false);
  });

  it("refuses a rollback with only one backed-up file", () => {
    const installed = runInstaller(["--version", "0.1.0"], {
      downloads: fixture("0.1.0", "current-binary", "current-library"),
    });
    expect(installed.status, installed.stderr).toBe(0);
    const binary = join(installed.prefix, "glyph-miner");
    writeFileSync(`${binary}.rollback`, "stray-binary", { mode: 0o755 });

    const rollback = runInstaller(["--rollback"], { prefix: installed.prefix });
    expect(rollback.status).toBe(1);
    expect(rollback.stderr).toContain("refusing to restore a mismatched pair");
    expect(readFileSync(binary, "utf8")).toContain("marker: current-binary");
  });
});
