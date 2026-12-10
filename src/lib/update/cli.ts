import { type ConfigInput, resolveConfig } from "../config";
import { type Channel, isChannel } from "./channels";
import {
  type CheckOptions,
  checkForUpdate,
  type FetchLike,
  performUpdate,
  resolveManifestUrl,
} from "./client";
import { UpdateError } from "./errors";
import { resolveInstallPath } from "./install-path";

export interface UpdateCliOptions {
  channel: Channel | null;
  configPath: string | null;
  check: boolean;
  allowDowngrade: boolean;
  rollback: boolean;
  help: boolean;
  version: boolean;
}

const SECRET_FLAG_PREFIXES = ["--password", "--token", "--secret", "--bearer"];

export function parseUpdateArgs(argv: string[]): UpdateCliOptions {
  const options: UpdateCliOptions = {
    channel: null,
    configPath: null,
    check: false,
    allowDowngrade: false,
    rollback: false,
    help: false,
    version: false,
  };

  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === undefined) continue;
    if (SECRET_FLAG_PREFIXES.some((prefix) => arg.startsWith(prefix))) {
      throw new UpdateError(
        "update.secret_on_cli",
        `secrets are not accepted on the command line: ${arg}`,
      );
    }
    if (!arg.startsWith("--")) {
      throw new UpdateError("update.unknown_argument", `unexpected argument: ${arg}`);
    }

    const equals = arg.indexOf("=");
    const name = equals === -1 ? arg : arg.slice(0, equals);
    const inlineValue = equals === -1 ? undefined : arg.slice(equals + 1);
    const takeValue = (): string => {
      if (inlineValue !== undefined) {
        if (inlineValue.length === 0) {
          throw new UpdateError("update.missing_value", `${name} requires a value`);
        }
        return inlineValue;
      }
      const next = argv[index + 1];
      if (next === undefined || next.startsWith("--")) {
        throw new UpdateError("update.missing_value", `${name} requires a value`);
      }
      index += 1;
      return next;
    };
    const rejectValue = (): void => {
      if (inlineValue !== undefined) {
        throw new UpdateError(
          "update.unexpected_value",
          `${name} does not take a value${inlineValue.length === 0 ? "" : `: ${inlineValue}`}`,
        );
      }
    };

    switch (name) {
      case "--channel": {
        const value = takeValue();
        if (!isChannel(value)) {
          throw new UpdateError(
            "update.invalid_channel",
            `unknown channel: ${value} (use stable, beta, or nightly)`,
          );
        }
        options.channel = value;
        break;
      }
      case "--config":
        options.configPath = takeValue();
        break;
      case "--check":
        rejectValue();
        options.check = true;
        break;
      case "--allow-downgrade":
        rejectValue();
        options.allowDowngrade = true;
        break;
      case "--rollback":
        rejectValue();
        options.rollback = true;
        break;
      case "--help":
        rejectValue();
        options.help = true;
        break;
      case "--version":
        rejectValue();
        options.version = true;
        break;
      default:
        throw new UpdateError("update.unknown_flag", `unknown flag: ${name}`);
    }
  }

  return options;
}

export function updateHelp(): string {
  return [
    "glyph-miner update [options]",
    "",
    "  --channel <name>     stable | beta | nightly (default: config channel)",
    "  --check              Check for an update without downloading",
    "  --allow-downgrade    Allow installing an older release",
    "  --rollback           Restore the binary and scorer library from the previous update",
    "  --config <path>      Config TOML path (default: XDG config path)",
    "  --help               Print usage and exit",
    "  --version            Print installed version and exit",
    "",
    "The update verifies both the miner binary and the scorer library SHA-256",
    "and installs them together atomically. Set GLYPH_MINER_MANIFEST_URL to use",
    "a hosted manifest instead of GitHub Releases.",
  ].join("\n");
}

export interface UpdateCommandDeps {
  env: Record<string, string | undefined>;
  execPath: string;
  home: string;
  currentVersion: string;
  stdout: (line: string) => void;
  fetchImpl?: FetchLike;
  readFile?: (path: string) => string | null;
  platform?: string;
  arch?: string;
}

export async function runUpdateCommand(argv: string[], deps: UpdateCommandDeps): Promise<number> {
  const parsed = parseUpdateArgs(argv);
  if (parsed.help) {
    deps.stdout(updateHelp());
    return 0;
  }
  if (parsed.version) {
    deps.stdout(`glyph-miner ${deps.currentVersion}`);
    return 0;
  }

  if (parsed.rollback) {
    const installPath = resolveInstallPath({ env: deps.env, execPath: deps.execPath });
    const result = await performUpdate({
      manifestUrl: "",
      channel: parsed.channel ?? "stable",
      currentVersion: deps.currentVersion,
      installPath,
      rollback: true,
      platform: deps.platform ?? process.platform,
      arch: deps.arch ?? process.arch,
    });
    if (result.status !== "rolled-back") {
      throw new UpdateError("update.rollback_failed", "rollback did not restore the pair");
    }
    deps.stdout(`rolled back ${result.installPath}`);
    deps.stdout(
      `installed ${result.installPath} (mode ${result.binaryMode.toString(8).padStart(4, "0")})`,
    );
    deps.stdout(
      `installed ${result.libraryPath} (mode ${result.libraryMode.toString(8).padStart(4, "0")})`,
    );
    return 0;
  }

  const configArgv: string[] = [];
  if (parsed.configPath !== null) configArgv.push("--config", parsed.configPath);
  if (parsed.channel !== null) configArgv.push("--channel", parsed.channel);
  const configInput: ConfigInput = {
    argv: configArgv,
    env: deps.env,
    home: deps.home,
    readFile: deps.readFile ?? (() => null),
  };
  const config = resolveConfig(configInput);
  const channel = parsed.channel ?? config.channel;
  const manifestUrl = resolveManifestUrl(deps.env, channel);
  const checkOptions: CheckOptions = {
    manifestUrl,
    channel,
    currentVersion: deps.currentVersion,
    platform: deps.platform ?? process.platform,
    arch: deps.arch ?? process.arch,
    fetchImpl: deps.fetchImpl ?? ((input, init) => globalThis.fetch(input, init)),
  };

  if (parsed.check) {
    const check = await checkForUpdate(checkOptions);
    if (check.comparison > 0) {
      deps.stdout(
        `update available: ${check.currentVersion} -> ${check.release.version} (${channel}, ${check.platform.key})`,
      );
      deps.stdout("run glyph-miner update to install it");
    } else if (check.comparison < 0) {
      deps.stdout(
        `installed ${check.currentVersion} is newer than ${channel} ${check.release.version}; use --allow-downgrade to install it`,
      );
    } else {
      deps.stdout(`glyph-miner ${check.currentVersion} is up to date (${channel})`);
    }
    return 0;
  }

  const installPath = resolveInstallPath({ env: deps.env, execPath: deps.execPath });
  const result = await performUpdate({
    ...checkOptions,
    installPath,
    allowDowngrade: parsed.allowDowngrade,
  });

  if (result.status === "rolled-back") {
    throw new UpdateError("update.rollback_failed", "rollback did not restore the pair");
  }

  if (result.status === "up-to-date") {
    deps.stdout(`glyph-miner ${result.check.currentVersion} is up to date (${channel})`);
  } else if (result.status === "updated") {
    deps.stdout(
      `updated glyph-miner ${result.previousVersion} -> ${result.check.release.version} (${channel})`,
    );
    deps.stdout(
      `installed ${result.installPath} (mode ${result.binaryMode.toString(8).padStart(4, "0")})`,
    );
    deps.stdout(
      `installed ${result.libraryPath} (mode ${result.libraryMode.toString(8).padStart(4, "0")})`,
    );
  } else {
    deps.stdout(
      `would update ${result.check.currentVersion} -> ${result.check.release.version} (${result.installPath})`,
    );
  }
  return 0;
}
