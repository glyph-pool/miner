import { describe, expect, it } from "vitest";
import {
  ConfigError,
  type ConfigInput,
  defaultConfigPath,
  parseCliArgs,
  resolveConfig,
} from "../src/lib/config";
import {
  DEVICE_MODES,
  deviceRequestMask,
  isDeviceMode,
  SCORER_BACKEND_CPU,
  SCORER_BACKEND_GPU,
} from "../src/lib/scorer/device";

const HOME = "/home/tester";

function resolve(overrides: Partial<ConfigInput> = {}) {
  return resolveConfig({
    argv: [],
    env: {},
    home: HOME,
    readFile: () => null,
    ...overrides,
  });
}

describe("config resolution", () => {
  it("uses built-in defaults without a file or environment", () => {
    const config = resolve();
    expect(config.apiUrl).toBe("https://api.pool.glyphq.org");
    expect(config.wsUrl).toBe("wss://api.pool.glyphq.org");
    expect(config.scorerPath).toBe("");
    expect(config.device).toBe("cpu");
    expect(config.rigId).toBe("");
    expect(config.accountingMode).toBeNull();
    expect(config.theme).toBe("graphite");
    expect(config.channel).toBe("stable");
    expect(config.autoUpdate).toBe("notify");
    expect(config.configFileLoaded).toBe(false);
    expect(config.configPath).toBe("/home/tester/.config/glyph-pool/config.toml");
    expect(config.sources.apiUrl).toBe("default");
    expect(config.sources.channel).toBe("default");
    expect(config.sources.autoUpdate).toBe("default");
    expect(config.sources.accountingMode).toBe("default");
  });

  it("applies cli over env over file over defaults and records the source", () => {
    const file = [
      'api_url = "http://localhost:4000"',
      'ws_url = "ws://localhost:4000"',
      'theme = "high-contrast"',
      'scorer_path = "/file/scorer"',
      'channel = "beta"',
      'auto_update = "off"',
      'accounting_mode = "solo"',
    ].join("\n");

    const config = resolve({
      argv: [
        "--api-url",
        "http://localhost:4100",
        "--theme",
        "monochrome",
        "--channel",
        "nightly",
        "--auto-update",
        "notify",
        "--accounting-mode",
        "pplns",
      ],
      env: {
        GLYPH_POOL_API_URL: "http://127.0.0.1:4200",
        GLYPH_SCORER_PATH: "/env/scorer",
        GLYPH_RIG_ID: "rig-env",
        GLYPH_ACCOUNTING_MODE: "solo",
        GLYPH_MINER_CHANNEL: "stable",
        GLYPH_MINER_AUTO_UPDATE: "off",
      },
      readFile: (path) => (path.endsWith("config.toml") ? file : null),
    });

    expect(config.apiUrl).toBe("http://localhost:4100");
    expect(config.wsUrl).toBe("ws://localhost:4000");
    expect(config.scorerPath).toBe("/env/scorer");
    expect(config.theme).toBe("monochrome");
    expect(config.channel).toBe("nightly");
    expect(config.autoUpdate).toBe("notify");
    expect(config.rigId).toBe("rig-env");
    expect(config.accountingMode).toBe("pplns");
    expect(config.sources.apiUrl).toBe("cli");
    expect(config.sources.wsUrl).toBe("file");
    expect(config.sources.scorerPath).toBe("env");
    expect(config.sources.theme).toBe("cli");
    expect(config.sources.channel).toBe("cli");
    expect(config.sources.autoUpdate).toBe("cli");
    expect(config.sources.rigId).toBe("env");
    expect(config.sources.accountingMode).toBe("cli");
    expect(config.configFileLoaded).toBe(true);
  });

  it("accepts a rig credential only from cli or environment", () => {
    const cli = resolve({ argv: ["--rig", "rig-cli"] });
    expect(cli.rigId).toBe("rig-cli");
    expect(cli.sources.rigId).toBe("cli");

    const env = resolve({ env: { GLYPH_RIG_ID: "rig-env" } });
    expect(env.rigId).toBe("rig-env");
    expect(env.sources.rigId).toBe("env");
  });

  it("rejects invalid rig credentials from cli and environment", () => {
    expect(() => resolve({ argv: ["--rig", "has space"] })).toThrowError(ConfigError);
    expect(() => resolve({ argv: ["--rig", "x".repeat(4097)] })).toThrowError(/at most 4096 bytes/);
    expect(() => resolve({ env: { GLYPH_RIG_ID: " " } })).toThrowError(/rig ID is required/);
  });

  it("rejects invalid channel and auto-update values from every source", () => {
    expect(() => parseCliArgs(["--channel", "canary"])).toThrowError(/unknown channel/);
    expect(() => parseCliArgs(["--auto-update", "auto"])).toThrowError(/unknown auto-update/);
    expect(() => resolve({ env: { GLYPH_MINER_CHANNEL: "canary" } })).toThrowError(
      /GLYPH_MINER_CHANNEL/,
    );
    expect(() => resolve({ env: { GLYPH_MINER_AUTO_UPDATE: "auto" } })).toThrowError(
      /GLYPH_MINER_AUTO_UPDATE/,
    );
    expect(() => resolve({ readFile: () => 'channel = "canary"' })).toThrowError(ConfigError);
    expect(() => resolve({ readFile: () => 'auto_update = "auto"' })).toThrowError(ConfigError);
  });

  it("accepts only solo or pplns accounting modes from every source", () => {
    expect(resolve({ argv: ["--accounting-mode", "solo"] }).accountingMode).toBe("solo");
    expect(resolve({ env: { GLYPH_ACCOUNTING_MODE: "pplns" } }).accountingMode).toBe("pplns");
    expect(resolve({ readFile: () => 'accounting_mode = "solo"' }).accountingMode).toBe("solo");

    expect(() => parseCliArgs(["--accounting-mode", "mixed"])).toThrowError(
      /unknown accounting mode/,
    );
    expect(() => resolve({ env: { GLYPH_ACCOUNTING_MODE: "mixed" } })).toThrowError(
      /GLYPH_ACCOUNTING_MODE/,
    );
    expect(() => resolve({ readFile: () => 'accounting_mode = "mixed"' })).toThrowError(
      ConfigError,
    );
  });

  it("honours XDG_CONFIG_HOME only when absolute", () => {
    expect(defaultConfigPath({ XDG_CONFIG_HOME: "/tmp/xdg" }, HOME)).toBe(
      "/tmp/xdg/glyph-pool/config.toml",
    );
    expect(defaultConfigPath({ XDG_CONFIG_HOME: "relative" }, HOME)).toBe(
      "/home/tester/.config/glyph-pool/config.toml",
    );
  });

  it("rejects a missing explicitly selected config file", () => {
    expect(() => resolve({ argv: ["--config", "/tmp/missing.toml"] })).toThrowError(
      /config file not found/,
    );
  });

  it("rejects unknown config keys", () => {
    expect(() =>
      resolve({
        readFile: () => 'api_url = "http://localhost:4000"\nunknown = true',
      }),
    ).toThrowError(ConfigError);
  });

  it("rejects secrets in the config file", () => {
    expect(() =>
      resolve({
        readFile: () => 'token = "secret-value"',
      }),
    ).toThrowError(/secret field is not allowed/);
    expect(() =>
      resolve({
        readFile: () => 'rig_id = "rig-secret"',
      }),
    ).toThrowError(/secret field is not allowed/);
  });

  it("rejects non-origin and insecure URLs", () => {
    expect(() => resolve({ argv: ["--api-url", "http://localhost:4000/api"] })).toThrowError(
      /must be an origin/,
    );
    expect(() => resolve({ argv: ["--api-url", "http://pool.example.com"] })).toThrowError(
      /must use https/,
    );
    expect(() => resolve({ argv: ["--ws-url", "ws://pool.example.com"] })).toThrowError(
      /must use wss/,
    );
    expect(() => resolve({ argv: ["--api-url", "http://127.0.0.1:4000"] })).not.toThrow();
  });

  it("rejects secret-bearing command line flags", () => {
    expect(() => parseCliArgs(["--token", "abc"])).toThrowError(/secrets are not accepted/);
    expect(() => parseCliArgs(["--password=abc"])).toThrowError(/secrets are not accepted/);
    expect(() => parseCliArgs(["--bearer", "abc"])).toThrowError(/secrets are not accepted/);
  });

  it("rejects the removed username flag with an actionable error", () => {
    expect(() => parseCliArgs(["--username", "miner"])).toThrowError(/use --rig/);
  });

  it("maps NO_COLOR to monochrome unless the cli overrides the theme", () => {
    const config = resolve({ env: { NO_COLOR: "1" } });
    expect(config.color).toBe(false);
    expect(config.theme).toBe("monochrome");
    expect(config.sources.color).toBe("env");

    const cli = resolve({ env: { NO_COLOR: "1" }, argv: ["--theme", "graphite"] });
    expect(cli.theme).toBe("graphite");
    expect(cli.color).toBe(false);
  });

  it("supports ascii and reduced-motion flags", () => {
    const config = resolve({ argv: ["--ascii", "--reduced-motion"] });
    expect(config.ascii).toBe(true);
    expect(config.reducedMotion).toBe(true);
  });
});

describe("scorer device configuration", () => {
  it("resolves device from cli over env over file over default", () => {
    const file = resolve({ readFile: () => 'device = "gpu"' });
    expect(file.device).toBe("gpu");
    expect(file.sources.device).toBe("file");

    const env = resolve({
      env: { GLYPH_SCORER_DEVICE: "auto" },
      readFile: () => 'device = "gpu"',
    });
    expect(env.device).toBe("auto");
    expect(env.sources.device).toBe("env");

    const cli = resolve({
      argv: ["--device", "cpu"],
      env: { GLYPH_SCORER_DEVICE: "auto" },
      readFile: () => 'device = "gpu"',
    });
    expect(cli.device).toBe("cpu");
    expect(cli.sources.device).toBe("cli");
  });

  it("rejects unknown device values from every source", () => {
    expect(() => parseCliArgs(["--device", "tpu"])).toThrowError(/unknown device/);
    expect(() => resolve({ env: { GLYPH_SCORER_DEVICE: "tpu" } })).toThrowError(
      /GLYPH_SCORER_DEVICE/,
    );
    expect(() => resolve({ readFile: () => 'device = "tpu"' })).toThrowError(ConfigError);
  });

  it("maps modes to the explicit ABI device mask", () => {
    expect(DEVICE_MODES).toEqual(["cpu", "gpu", "auto"]);
    expect(isDeviceMode("cpu")).toBe(true);
    expect(isDeviceMode("tpu")).toBe(false);
    expect(deviceRequestMask("cpu")).toBe(SCORER_BACKEND_CPU);
    expect(deviceRequestMask("gpu")).toBe(SCORER_BACKEND_GPU);
    expect(deviceRequestMask("auto")).toBe(SCORER_BACKEND_CPU | SCORER_BACKEND_GPU);
  });
});
