import { describe, expect, it } from "vitest";
import {
  ConfigError,
  type ConfigInput,
  defaultConfigPath,
  parseCliArgs,
  resolveConfig,
} from "../src/lib/config";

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
    expect(config.scorerPath).toBe("glyph-scorer");
    expect(config.username).toBe("");
    expect(config.theme).toBe("graphite");
    expect(config.configFileLoaded).toBe(false);
    expect(config.configPath).toBe("/home/tester/.config/glyph-pool/config.toml");
    expect(config.sources.apiUrl).toBe("default");
  });

  it("applies cli over env over file over defaults and records the source", () => {
    const file = [
      'api_url = "http://localhost:4000"',
      'ws_url = "ws://localhost:4000"',
      'theme = "high-contrast"',
      'scorer_path = "/file/scorer"',
    ].join("\n");

    const config = resolve({
      argv: ["--api-url", "http://localhost:4100", "--theme", "monochrome"],
      env: {
        GLYPH_POOL_API_URL: "http://127.0.0.1:4200",
        GLYPH_SCORER_PATH: "/env/scorer",
      },
      readFile: (path) => (path.endsWith("config.toml") ? file : null),
    });

    expect(config.apiUrl).toBe("http://localhost:4100");
    expect(config.wsUrl).toBe("ws://localhost:4000");
    expect(config.scorerPath).toBe("/env/scorer");
    expect(config.theme).toBe("monochrome");
    expect(config.sources.apiUrl).toBe("cli");
    expect(config.sources.wsUrl).toBe("file");
    expect(config.sources.scorerPath).toBe("env");
    expect(config.sources.theme).toBe("cli");
    expect(config.configFileLoaded).toBe(true);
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
    const config = resolve({ argv: ["--ascii", "--reduced-motion", "--username", "miner"] });
    expect(config.ascii).toBe(true);
    expect(config.reducedMotion).toBe(true);
    expect(config.username).toBe("miner");
    expect(config.sources.username).toBe("cli");
  });
});
