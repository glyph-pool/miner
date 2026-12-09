import { parse as parseToml } from "smol-toml";
import { z } from "zod";

export const THEMES = ["graphite", "monochrome", "high-contrast"] as const;
export type ThemeName = (typeof THEMES)[number];

export type ConfigSource = "cli" | "env" | "file" | "default";

export type ConfigKey =
  | "apiUrl"
  | "wsUrl"
  | "scorerPath"
  | "username"
  | "theme"
  | "ascii"
  | "color"
  | "reducedMotion";

export interface ConfigValues {
  apiUrl: string;
  wsUrl: string;
  scorerPath: string;
  username: string;
  theme: ThemeName;
  ascii: boolean;
  color: boolean;
  reducedMotion: boolean;
}

export interface ResolvedConfig extends ConfigValues {
  username: string;
  configPath: string;
  configFileLoaded: boolean;
  sources: Record<ConfigKey, ConfigSource>;
}

export class ConfigError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.name = "ConfigError";
    this.code = code;
  }
}

const DEFAULTS: ConfigValues = {
  apiUrl: "https://api.pool.glyphq.org",
  wsUrl: "wss://api.pool.glyphq.org",
  scorerPath: "glyph-scorer",
  username: "",
  theme: "graphite",
  ascii: false,
  color: true,
  reducedMotion: false,
};

const fileSchema = z
  .object({
    api_url: z.string().optional(),
    ws_url: z.string().optional(),
    scorer_path: z.string().min(1).optional(),
    username: z.string().min(1).max(64).optional(),
    theme: z.enum(THEMES).optional(),
    ascii: z.boolean().optional(),
    color: z.boolean().optional(),
    reduced_motion: z.boolean().optional(),
  })
  .strict();

const FORBIDDEN_FILE_KEYS: Record<string, true> = {
  password: true,
  token: true,
  bearer: true,
  cookie: true,
  "set-auth-token": true,
  api_key: true,
  secret: true,
  session_token: true,
};

const SECRET_FLAG_PREFIXES = ["--password", "--token", "--secret", "--bearer"];

export interface ParsedCli {
  values: Partial<ConfigValues>;
  configPath: string | null;
  help: boolean;
  version: boolean;
}

export interface ConfigInput {
  argv: string[];
  env: Record<string, string | undefined>;
  home: string;
  readFile?: (path: string) => string | null;
}

export function parseCliArgs(argv: string[]): ParsedCli {
  const values: Partial<ConfigValues> = {};
  let configPath: string | null = null;
  let help = false;
  let version = false;

  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === undefined) continue;

    if (SECRET_FLAG_PREFIXES.some((prefix) => arg.startsWith(prefix))) {
      throw new ConfigError(
        "config.secret_on_cli",
        `secrets are not accepted on the command line: ${arg}`,
      );
    }
    if (!arg.startsWith("--")) {
      throw new ConfigError("config.unknown_argument", `unexpected argument: ${arg}`);
    }

    const equals = arg.indexOf("=");
    const name = equals === -1 ? arg : arg.slice(0, equals);
    const inlineValue = equals === -1 ? undefined : arg.slice(equals + 1);

    const takeValue = (): string => {
      if (inlineValue !== undefined) {
        if (inlineValue.length === 0) {
          throw new ConfigError("config.missing_value", `${name} requires a value`);
        }
        return inlineValue;
      }
      const next = argv[index + 1];
      if (next === undefined || next.startsWith("--")) {
        throw new ConfigError("config.missing_value", `${name} requires a value`);
      }
      index += 1;
      return next;
    };

    switch (name) {
      case "--help":
        help = true;
        break;
      case "--version":
        version = true;
        break;
      case "--config":
        configPath = takeValue();
        break;
      case "--api-url":
        values.apiUrl = takeValue();
        break;
      case "--ws-url":
        values.wsUrl = takeValue();
        break;
      case "--scorer":
        values.scorerPath = takeValue();
        break;
      case "--username":
        values.username = takeValue();
        break;
      case "--theme": {
        const theme = takeValue();
        if (!THEMES.includes(theme as ThemeName)) {
          throw new ConfigError("config.invalid_theme", `unknown theme: ${theme}`);
        }
        values.theme = theme as ThemeName;
        break;
      }
      case "--ascii":
        values.ascii = true;
        break;
      case "--no-color":
        values.color = false;
        values.theme = "monochrome";
        break;
      case "--reduced-motion":
        values.reducedMotion = true;
        break;
      default:
        throw new ConfigError("config.unknown_flag", `unknown flag: ${name}`);
    }
  }

  return { values, configPath, help, version };
}

export function defaultConfigPath(env: Record<string, string | undefined>, home: string): string {
  const xdg = env.XDG_CONFIG_HOME;
  const base = xdg?.startsWith("/") ? xdg : `${home}/.config`;
  return `${base}/glyph-pool/config.toml`;
}

export function resolveConfig(input: ConfigInput): ResolvedConfig {
  const parsed = parseCliArgs(input.argv);
  const sources = {} as Record<ConfigKey, ConfigSource>;
  const values: ConfigValues = { ...DEFAULTS };
  for (const key of Object.keys(values) as ConfigKey[]) {
    sources[key] = "default";
  }

  const apply = <K extends ConfigKey>(
    key: K,
    value: ConfigValues[K] | undefined,
    source: ConfigSource,
  ): void => {
    if (value === undefined) return;
    values[key] = value;
    sources[key] = source;
  };

  const configPath = parsed.configPath ?? defaultConfigPath(input.env, input.home);
  let configFileLoaded = false;
  const readFile = input.readFile ?? (() => null);
  const raw = readFile(configPath);
  if (raw === null) {
    if (parsed.configPath !== null) {
      throw new ConfigError("config.config_missing", `config file not found: ${configPath}`);
    }
  } else {
    configFileLoaded = true;
    applyFile(raw, configPath, apply);
  }

  const env = input.env;
  apply("apiUrl", env.GLYPH_POOL_API_URL, "env");
  apply("wsUrl", env.GLYPH_POOL_WS_URL, "env");
  apply("scorerPath", env.GLYPH_SCORER_PATH, "env");

  if (env.NO_COLOR !== undefined) {
    apply("color", false, "env");
    apply("theme", "monochrome", "env");
  }

  apply("apiUrl", parsed.values.apiUrl, "cli");
  apply("wsUrl", parsed.values.wsUrl, "cli");
  apply("scorerPath", parsed.values.scorerPath, "cli");
  apply("username", parsed.values.username, "cli");
  apply("theme", parsed.values.theme, "cli");
  apply("ascii", parsed.values.ascii, "cli");
  apply("color", parsed.values.color, "cli");
  apply("reducedMotion", parsed.values.reducedMotion, "cli");

  const apiUrl = normalizeUrl(values.apiUrl, "api");
  const wsUrl = normalizeUrl(values.wsUrl, "ws");

  if (values.username.length > 64) {
    throw new ConfigError("config.invalid_username", "username must be at most 64 bytes");
  }
  if (values.scorerPath.trim().length === 0) {
    throw new ConfigError("config.invalid_scorer", "scorer path must not be empty");
  }

  return {
    ...values,
    apiUrl,
    wsUrl,
    configPath,
    configFileLoaded,
    sources,
  };
}

function applyFile(
  raw: string,
  configPath: string,
  apply: <K extends ConfigKey>(
    key: K,
    value: ConfigValues[K] | undefined,
    source: ConfigSource,
  ) => void,
): void {
  let document: unknown;
  try {
    document = parseToml(raw);
  } catch (error) {
    const message = error instanceof Error ? error.message : "invalid TOML";
    throw new ConfigError("config.toml_invalid", `${configPath}: ${message}`);
  }

  if (typeof document !== "object" || document === null || Array.isArray(document)) {
    throw new ConfigError("config.toml_invalid", `${configPath}: expected a TOML table`);
  }

  for (const key of Object.keys(document)) {
    if (FORBIDDEN_FILE_KEYS[key]) {
      throw new ConfigError(
        "config.secret_forbidden",
        `${configPath}: secret field is not allowed: ${key}`,
      );
    }
  }

  const result = fileSchema.safeParse(document);
  if (!result.success) {
    const issue = result.error.issues[0];
    const path = issue?.path.join(".") ?? "config";
    throw new ConfigError(
      "config.invalid",
      `${configPath}: ${path}: ${issue?.message ?? "invalid value"}`,
    );
  }

  const file = result.data;
  apply("apiUrl", file.api_url, "file");
  apply("wsUrl", file.ws_url, "file");
  apply("scorerPath", file.scorer_path, "file");
  apply("username", file.username, "file");
  apply("theme", file.theme, "file");
  apply("ascii", file.ascii, "file");
  apply("color", file.color, "file");
  apply("reducedMotion", file.reduced_motion, "file");
}

const LOOPBACK_HOSTS: Record<string, true> = {
  localhost: true,
  "127.0.0.1": true,
  "::1": true,
  "[::1]": true,
};

function normalizeUrl(raw: string, kind: "api" | "ws"): string {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    throw new ConfigError(`config.url_invalid_${kind}`, `${kind} URL is not a valid URL: ${raw}`);
  }

  if (
    url.pathname !== "/" ||
    url.search !== "" ||
    url.hash !== "" ||
    url.username !== "" ||
    url.password !== ""
  ) {
    throw new ConfigError(
      `config.url_not_origin_${kind}`,
      `${kind} URL must be an origin without path, credentials, query, or fragment: ${raw}`,
    );
  }

  const loopback = LOOPBACK_HOSTS[url.hostname] === true;
  if (kind === "api") {
    if (url.protocol !== "https:" && !(url.protocol === "http:" && loopback)) {
      throw new ConfigError(
        "config.url_insecure_api",
        `api URL must use https (http is allowed only for loopback): ${raw}`,
      );
    }
  } else if (url.protocol !== "wss:" && !(url.protocol === "ws:" && loopback)) {
    throw new ConfigError(
      "config.url_insecure_ws",
      `ws URL must use wss (ws is allowed only for loopback): ${raw}`,
    );
  }

  return `${url.protocol}//${url.host}`;
}

export function configHelp(): string {
  return [
    "glyph-miner [options]",
    "",
    "  --config <path>          Config TOML path (default: XDG config path)",
    "  --api-url <url>          Pool HTTP API origin",
    "  --ws-url <url>           GPP/1 WebSocket origin",
    "  --scorer <path>          glyph-scorer binary or PATH name",
    "  --username <name>        Prefill the login username",
    "  --theme <name>           graphite | monochrome | high-contrast",
    "  --ascii                  ASCII-only borders and glyphs",
    "  --no-color               Disable ANSI color",
    "  --reduced-motion         Freeze animated views",
    "  --help                   Print usage and exit",
    "  --version                Print version and exit",
  ].join("\n");
}
