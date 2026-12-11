//! Configuration and credential handling for the Glyph miner.
//!
//! Values resolve with the precedence `cli > env > file > default`, exactly like
//! the TypeScript miner this crate replaces. The TOML file is a strict schema:
//! unknown keys and any secret-bearing key are rejected. The rig credential
//! never lives in the TOML file; it is stored in a separate `0600` file.
//!
//! The public seam is described in `docs/designs/miner-rust/CONTRACTS.md`.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Longest accepted rig credential, in bytes.
pub const RIG_ID_MAX_LENGTH: usize = 4096;
/// Permission bits written for the credential file on Unix.
pub const RIG_FILE_MODE: u32 = 0o600;

pub const DEFAULT_API_URL: &str = "https://api.pool.glyphq.org";
pub const DEFAULT_WS_URL: &str = "wss://api.pool.glyphq.org";
pub const DEFAULT_DEVICE: &str = "cpu";
pub const DEFAULT_CHANNEL: &str = "stable";

pub const DEVICE_MODES: [&str; 3] = ["cpu", "gpu", "auto"];
pub const MAX_THREADS: usize = 256;

/// Default scoring threads: every available CPU except one, leaving a core for
/// the UI, network and artifact work. Operators can override with `--threads`.
pub fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map(|value| value.get().saturating_sub(1))
        .unwrap_or(1)
        .max(1)
}

pub fn is_thread_count(value: usize) -> bool {
    (1..=MAX_THREADS).contains(&value)
}
pub const CHANNELS: [&str; 3] = ["stable", "beta", "nightly"];
pub const ACCOUNTING_MODES: [&str; 2] = ["solo", "pplns"];
pub const AUTO_UPDATE_MODES: [&str; 2] = ["notify", "off"];

const FORBIDDEN_FILE_KEYS: [&str; 10] = [
    "password",
    "token",
    "bearer",
    "cookie",
    "set-auth-token",
    "api_key",
    "secret",
    "session_token",
    "rig",
    "rig_id",
];

const SECRET_FLAG_PREFIXES: [&str; 4] = ["--password", "--token", "--secret", "--bearer"];

const LOOPBACK_HOSTS: [&str; 4] = ["localhost", "127.0.0.1", "::1", "[::1]"];

/// A typed configuration failure. `code` is stable and machine readable;
/// `message` is the operator-facing description.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ConfigError {
    pub code: String,
    pub message: String,
}

impl ConfigError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// Which layer supplied a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Cli,
    Env,
    File,
    Default,
}

impl Source {
    pub const fn as_str(self) -> &'static str {
        match self {
            Source::Cli => "cli",
            Source::Env => "env",
            Source::File => "file",
            Source::Default => "default",
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Every resolved configuration field, for source attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConfigKey {
    ApiUrl,
    WsUrl,
    RigId,
    ScorerPath,
    Device,
    Threads,
    AccountingMode,
    Channel,
    UpdateCheck,
}

impl ConfigKey {
    pub const ALL: [ConfigKey; 9] = [
        ConfigKey::ApiUrl,
        ConfigKey::WsUrl,
        ConfigKey::RigId,
        ConfigKey::ScorerPath,
        ConfigKey::Device,
        ConfigKey::Threads,
        ConfigKey::AccountingMode,
        ConfigKey::Channel,
        ConfigKey::UpdateCheck,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ConfigKey::ApiUrl => "api_url",
            ConfigKey::WsUrl => "ws_url",
            ConfigKey::RigId => "rig_id",
            ConfigKey::ScorerPath => "scorer_path",
            ConfigKey::Device => "device",
            ConfigKey::Threads => "threads",
            ConfigKey::AccountingMode => "accounting_mode",
            ConfigKey::Channel => "channel",
            ConfigKey::UpdateCheck => "update_check",
        }
    }
}

impl fmt::Display for ConfigKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Per-key provenance, in resolution order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources {
    entries: BTreeMap<ConfigKey, Source>,
    file_loaded: bool,
}

impl Sources {
    pub fn get(&self, key: ConfigKey) -> Source {
        self.entries.get(&key).copied().unwrap_or(Source::Default)
    }

    /// Whether an existing config file was read (an explicit `--config` that
    /// does not exist is an error, not `false`).
    pub fn file_loaded(&self) -> bool {
        self.file_loaded
    }

    pub fn iter(&self) -> impl Iterator<Item = (ConfigKey, Source)> + '_ {
        self.entries.iter().map(|(key, source)| (*key, *source))
    }
}

/// Resolved configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub api_url: String,
    pub ws_url: String,
    pub rig_id: Option<String>,
    pub config_path: PathBuf,
    pub scorer_path: Option<PathBuf>,
    pub device: String,
    /// Number of scoring threads. Bounded by validation to 1..=256.
    pub threads: usize,
    pub lane: Option<u32>,
    pub accounting_mode: Option<String>,
    pub channel: String,
    pub update_check: bool,
}

/// A resolved configuration plus where each value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub config: Config,
    pub sources: Sources,
}

/// Values parsed off the command line. Each is `None` when the flag was absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigValues {
    pub api_url: Option<String>,
    pub ws_url: Option<String>,
    pub scorer_path: Option<PathBuf>,
    pub device: Option<String>,
    pub threads: Option<usize>,
    pub lane: Option<u32>,
    pub accounting_mode: Option<String>,
    pub channel: Option<String>,
    pub update_check: Option<bool>,
    pub no_tui: Option<bool>,
    pub rig_id: Option<String>,
}

/// Command line parse result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedCli {
    pub values: ConfigValues,
    pub config_path: Option<PathBuf>,
    pub help: bool,
    pub version: bool,
}

pub fn is_device_mode(value: &str) -> bool {
    matches!(value, "cpu" | "gpu" | "auto")
}

pub fn is_channel(value: &str) -> bool {
    matches!(value, "stable" | "beta" | "nightly")
}

pub fn is_accounting_mode(value: &str) -> bool {
    matches!(value, "solo" | "pplns")
}

pub fn is_auto_update_mode(value: &str) -> bool {
    matches!(value, "notify" | "off")
}

/// Resolve the config TOML path. `XDG_CONFIG_HOME` applies only when absolute.
pub fn default_config_path(env: &HashMap<String, String>, home: &Path) -> PathBuf {
    let base = match env.get("XDG_CONFIG_HOME") {
        Some(xdg) if xdg.starts_with('/') => PathBuf::from(xdg),
        _ => home.join(".config"),
    };
    base.join("glyph-pool").join("config.toml")
}

/// Resolve the credential file path: `~/.config/glyph-pool/credentials`.
pub fn default_credentials_path(home: &Path) -> PathBuf {
    home.join(".config").join("glyph-pool").join("credentials")
}

pub fn config_help() -> String {
    [
        "glyph-miner [options]",
        "",
        "  --config <path>          Config TOML path (default: XDG config path)",
        "  --api-url <url>          Pool HTTP API origin",
        "  --ws-url <url>           GPP/1 WebSocket origin",
        "  --scorer <path>          Scorer shared-library path (default: bundled)",
        "  --device <mode>          cpu | gpu | auto (default: cpu; gpu fails closed)",
        "  --threads <n>            scoring threads (1-256; default: available CPUs - 1)",
        "  --lane <n>               GPU index override (pool assigns lease lanes)",
        "  --rig <id>               Rig ID credential (or GLYPH_RIG_ID)",
        "  --accounting-mode <mode> solo | pplns (default: keep the pool's mode)",
        "  --channel <name>         stable | beta | nightly (default: stable)",
        "  --auto-update <mode>     notify | off (default: notify)",
        "  --no-tui                 accepted for compatibility; line-oriented output is the default",
        "  --help                   Print usage and exit",
        "  --version                Print version and exit",
        "",
        "  glyph-miner update [--channel <name>] [--check] [--allow-downgrade] [--rollback]",
    ]
    .join("\n")
}

/// Parse the operator arguments (no `argv[0]`). `help`/`version` are recorded
/// but never printed or short-circuited here.
pub fn parse_cli_args(argv: &[String]) -> Result<ParsedCli, ConfigError> {
    let mut parsed = ParsedCli::default();
    let mut index = 0usize;

    while index < argv.len() {
        let arg = &argv[index];

        if SECRET_FLAG_PREFIXES
            .iter()
            .any(|prefix| arg.starts_with(prefix))
        {
            return Err(ConfigError::new(
                "config.secret_on_cli",
                format!("secrets are not accepted on the command line: {arg}"),
            ));
        }
        if !arg.starts_with("--") {
            return Err(ConfigError::new(
                "config.unknown_argument",
                format!("unexpected argument: {arg}"),
            ));
        }

        let (name, inline_value) = match arg.find('=') {
            Some(equals) => (&arg[..equals], Some(arg[equals + 1..].to_string())),
            None => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();

        match name {
            "--help" => parsed.help = true,
            "--version" => parsed.version = true,
            "--config" => {
                parsed.config_path =
                    Some(PathBuf::from(take_value(name, inline, argv, &mut index)?));
            }
            "--api-url" => {
                parsed.values.api_url = Some(take_value(name, inline, argv, &mut index)?);
            }
            "--ws-url" => {
                parsed.values.ws_url = Some(take_value(name, inline, argv, &mut index)?);
            }
            "--scorer" => {
                parsed.values.scorer_path =
                    Some(PathBuf::from(take_value(name, inline, argv, &mut index)?));
            }
            "--device" => {
                let value = take_value(name, inline, argv, &mut index)?;
                if !is_device_mode(&value) {
                    return Err(ConfigError::new(
                        "config.invalid_device",
                        format!("unknown device: {value} (use cpu, gpu, or auto)"),
                    ));
                }
                parsed.values.device = Some(value);
            }
            "--username" => {
                return Err(ConfigError::new(
                    "config.unknown_flag",
                    "username/password auth was removed; use --rig <id>",
                ));
            }
            "--rig" => {
                parsed.values.rig_id = Some(take_value(name, inline, argv, &mut index)?);
            }
            "--threads" => {
                let value = take_value(name, inline, argv, &mut index)?;
                let threads = value.parse::<usize>().map_err(|_| {
                    ConfigError::new(
                        "config.invalid_threads",
                        format!("invalid thread count: {value} (use 1-{MAX_THREADS})"),
                    )
                })?;
                if !is_thread_count(threads) {
                    return Err(ConfigError::new(
                        "config.invalid_threads",
                        format!("invalid thread count: {value} (use 1-{MAX_THREADS})"),
                    ));
                }
                parsed.values.threads = Some(threads);
            }
            "--lane" => {
                let value = take_value(name, inline, argv, &mut index)?;
                let lane = value.parse::<u32>().map_err(|_| {
                    ConfigError::new(
                        "config.invalid_lane",
                        format!("invalid lane: {value} (use 0-31)"),
                    )
                })?;
                if lane > 31 {
                    return Err(ConfigError::new(
                        "config.invalid_lane",
                        format!("invalid lane: {value} (use 0-31)"),
                    ));
                }
                parsed.values.lane = Some(lane);
            }
            "--accounting-mode" => {
                let value = take_value(name, inline, argv, &mut index)?;
                if !is_accounting_mode(&value) {
                    return Err(ConfigError::new(
                        "config.invalid_accounting_mode",
                        format!("unknown accounting mode: {value} (use solo or pplns)"),
                    ));
                }
                parsed.values.accounting_mode = Some(value);
            }
            "--channel" => {
                let value = take_value(name, inline, argv, &mut index)?;
                if !is_channel(&value) {
                    return Err(ConfigError::new(
                        "config.invalid_channel",
                        format!("unknown channel: {value} (use stable, beta, or nightly)"),
                    ));
                }
                parsed.values.channel = Some(value);
            }
            "--no-tui" => parsed.values.no_tui = Some(true),
            "--auto-update" => {
                let value = take_value(name, inline, argv, &mut index)?;
                if !is_auto_update_mode(&value) {
                    return Err(ConfigError::new(
                        "config.invalid_auto_update",
                        format!("unknown auto-update mode: {value} (use notify or off)"),
                    ));
                }
                parsed.values.update_check = Some(value == "notify");
            }
            _ => {
                return Err(ConfigError::new(
                    "config.unknown_flag",
                    format!("unknown flag: {name}"),
                ));
            }
        }

        index += 1;
    }

    Ok(parsed)
}

fn take_value(
    name: &str,
    inline: Option<&str>,
    argv: &[String],
    index: &mut usize,
) -> Result<String, ConfigError> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(ConfigError::new(
                "config.missing_value",
                format!("{name} requires a value"),
            ));
        }
        return Ok(value.to_string());
    }
    match argv.get(*index + 1) {
        Some(next) if !next.starts_with("--") => {
            *index += 1;
            Ok(next.clone())
        }
        _ => Err(ConfigError::new(
            "config.missing_value",
            format!("{name} requires a value"),
        )),
    }
}

/// Load the configuration from `args` (without `argv[0]`), the environment, and
/// `home`, reading `<config path>` from the filesystem.
pub fn load(
    args: &[String],
    env: &HashMap<String, String>,
    home: PathBuf,
) -> Result<Loaded, ConfigError> {
    load_inner(args, env, &home, &read_config_file)
}

/// Like [`load`] but with an injected config-file reader. `None` means the file
/// does not exist.
pub fn load_with(
    args: &[String],
    env: &HashMap<String, String>,
    home: PathBuf,
    read_file: impl Fn(&Path) -> Option<String>,
) -> Result<Loaded, ConfigError> {
    load_inner(args, env, &home, &|path| Ok(read_file(path)))
}

fn read_config_file(path: &Path) -> Result<Option<String>, ConfigError> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(ConfigError::new(
            "config.unreadable",
            format!("cannot read config file {}", path.display()),
        )),
    }
}

type FileReader<'a> = dyn Fn(&Path) -> Result<Option<String>, ConfigError> + 'a;

fn load_inner(
    args: &[String],
    env: &HashMap<String, String>,
    home: &Path,
    read_file: &FileReader<'_>,
) -> Result<Loaded, ConfigError> {
    let parsed = parse_cli_args(args)?;

    let config_path = match &parsed.config_path {
        Some(path) => path.clone(),
        None => default_config_path(env, home),
    };

    let mut config = Config {
        api_url: DEFAULT_API_URL.to_string(),
        ws_url: DEFAULT_WS_URL.to_string(),
        rig_id: None,
        config_path: config_path.clone(),
        scorer_path: None,
        device: DEFAULT_DEVICE.to_string(),
        threads: default_threads(),
        lane: None,
        accounting_mode: None,
        channel: DEFAULT_CHANNEL.to_string(),
        update_check: true,
    };

    let mut sources = Sources {
        entries: ConfigKey::ALL
            .into_iter()
            .map(|key| (key, Source::Default))
            .collect(),
        file_loaded: false,
    };

    match read_file(&config_path)? {
        None => {
            if parsed.config_path.is_some() {
                return Err(ConfigError::new(
                    "config.config_missing",
                    format!("config file not found: {}", config_path.display()),
                ));
            }
        }
        Some(raw) => {
            sources.file_loaded = true;
            apply_file(&raw, &config_path, &mut config, &mut sources)?;
        }
    }

    apply_env(env, &mut config, &mut sources)?;
    apply_cli(&parsed.values, &mut config, &mut sources);

    if config.lane.is_some() && config.device == "cpu" {
        return Err(ConfigError::new(
            "config.invalid_lane",
            "a lane requires a GPU device; CPU rigs hold one lease".to_string(),
        ));
    }

    config.api_url = normalize_url(&config.api_url, UrlKind::Api)?;
    config.ws_url = normalize_url(&config.ws_url, UrlKind::Ws)?;

    if let Some(raw) = config.rig_id.take() {
        if raw.len() > RIG_ID_MAX_LENGTH {
            return Err(ConfigError::new(
                "config.invalid_rig",
                format!("rig ID must be at most {RIG_ID_MAX_LENGTH} bytes"),
            ));
        }
        config.rig_id = Some(
            normalize_rig_id(&raw)
                .map_err(|error| ConfigError::new("config.invalid_rig", error.message))?,
        );
    }

    Ok(Loaded { config, sources })
}

fn apply_env(
    env: &HashMap<String, String>,
    config: &mut Config,
    sources: &mut Sources,
) -> Result<(), ConfigError> {
    if let Some(value) = env.get("GLYPH_POOL_API_URL") {
        config.api_url = value.clone();
        sources.entries.insert(ConfigKey::ApiUrl, Source::Env);
    }
    if let Some(value) = env.get("GLYPH_POOL_WS_URL") {
        config.ws_url = value.clone();
        sources.entries.insert(ConfigKey::WsUrl, Source::Env);
    }
    if let Some(value) = env.get("GLYPH_SCORER_PATH") {
        config.scorer_path = path_from_str(value);
        sources.entries.insert(ConfigKey::ScorerPath, Source::Env);
    }
    if let Some(value) = env.get("GLYPH_LANE") {
        let lane = value.parse::<u32>().map_err(|_| {
            ConfigError::new(
                "config.invalid_lane",
                format!("invalid GLYPH_LANE: {value}"),
            )
        })?;
        if lane > 31 {
            return Err(ConfigError::new(
                "config.invalid_lane",
                format!("invalid GLYPH_LANE: {value} (use 0-31)"),
            ));
        }
        config.lane = Some(lane);
    }
    if let Some(value) = env.get("GLYPH_SCORER_THREADS") {
        let parsed = value.trim().parse::<usize>().map_err(|_| {
            ConfigError::new(
                "config.invalid_threads",
                format!("invalid GLYPH_SCORER_THREADS: {value} (use 1-{MAX_THREADS})"),
            )
        })?;
        if !is_thread_count(parsed) {
            return Err(ConfigError::new(
                "config.invalid_threads",
                format!("invalid GLYPH_SCORER_THREADS: {value} (use 1-{MAX_THREADS})"),
            ));
        }
        config.threads = parsed;
        sources.entries.insert(ConfigKey::Threads, Source::Env);
    }
    if let Some(value) = env.get("GLYPH_RIG_ID") {
        config.rig_id = Some(value.clone());
        sources.entries.insert(ConfigKey::RigId, Source::Env);
    }
    if let Some(value) = env.get("GLYPH_ACCOUNTING_MODE") {
        if !is_accounting_mode(value) {
            return Err(ConfigError::new(
                "config.invalid_accounting_mode",
                format!("unknown GLYPH_ACCOUNTING_MODE: {value} (use solo or pplns)"),
            ));
        }
        config.accounting_mode = Some(value.clone());
        sources
            .entries
            .insert(ConfigKey::AccountingMode, Source::Env);
    }
    if let Some(value) = env.get("GLYPH_SCORER_DEVICE") {
        if !is_device_mode(value) {
            return Err(ConfigError::new(
                "config.invalid_device",
                format!("unknown GLYPH_SCORER_DEVICE: {value} (use cpu, gpu, or auto)"),
            ));
        }
        config.device = value.clone();
        sources.entries.insert(ConfigKey::Device, Source::Env);
    }
    if let Some(value) = env.get("GLYPH_MINER_CHANNEL") {
        if !is_channel(value) {
            return Err(ConfigError::new(
                "config.invalid_channel",
                format!("unknown GLYPH_MINER_CHANNEL: {value} (use stable, beta, or nightly)"),
            ));
        }
        config.channel = value.clone();
        sources.entries.insert(ConfigKey::Channel, Source::Env);
    }
    if let Some(value) = env.get("GLYPH_MINER_AUTO_UPDATE") {
        if !is_auto_update_mode(value) {
            return Err(ConfigError::new(
                "config.invalid_auto_update",
                format!("unknown GLYPH_MINER_AUTO_UPDATE: {value} (use notify or off)"),
            ));
        }
        config.update_check = value == "notify";
        sources.entries.insert(ConfigKey::UpdateCheck, Source::Env);
    }
    Ok(())
}

fn apply_cli(values: &ConfigValues, config: &mut Config, sources: &mut Sources) {
    if let Some(value) = &values.api_url {
        config.api_url = value.clone();
        sources.entries.insert(ConfigKey::ApiUrl, Source::Cli);
    }
    if let Some(value) = &values.ws_url {
        config.ws_url = value.clone();
        sources.entries.insert(ConfigKey::WsUrl, Source::Cli);
    }
    if let Some(value) = &values.scorer_path {
        config.scorer_path = path_from_path(value);
        sources.entries.insert(ConfigKey::ScorerPath, Source::Cli);
    }
    if let Some(value) = &values.device {
        config.device = value.clone();
        sources.entries.insert(ConfigKey::Device, Source::Cli);
    }
    if let Some(value) = &values.rig_id {
        config.rig_id = Some(value.clone());
        sources.entries.insert(ConfigKey::RigId, Source::Cli);
    }
    if let Some(value) = values.lane {
        config.lane = Some(value);
    }
    if let Some(value) = values.threads {
        config.threads = value;
        sources.entries.insert(ConfigKey::Threads, Source::Cli);
    }
    if let Some(value) = &values.accounting_mode {
        config.accounting_mode = Some(value.clone());
        sources
            .entries
            .insert(ConfigKey::AccountingMode, Source::Cli);
    }
    if let Some(value) = &values.channel {
        config.channel = value.clone();
        sources.entries.insert(ConfigKey::Channel, Source::Cli);
    }
    if let Some(value) = values.update_check {
        config.update_check = value;
        sources.entries.insert(ConfigKey::UpdateCheck, Source::Cli);
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    api_url: Option<String>,
    ws_url: Option<String>,
    scorer_path: Option<String>,
    device: Option<String>,
    threads: Option<usize>,
    lane: Option<u32>,
    accounting_mode: Option<String>,
    channel: Option<String>,
    auto_update: Option<String>,
}

fn apply_file(
    raw: &str,
    config_path: &Path,
    config: &mut Config,
    sources: &mut Sources,
) -> Result<(), ConfigError> {
    let table: toml::Table = toml::from_str(raw).map_err(|error: toml::de::Error| {
        ConfigError::new(
            "config.toml_invalid",
            format!("{}: {}", config_path.display(), error.message()),
        )
    })?;

    for key in table.keys() {
        if FORBIDDEN_FILE_KEYS.contains(&key.as_str()) {
            return Err(ConfigError::new(
                "config.secret_forbidden",
                format!(
                    "{}: secret field is not allowed: {key}",
                    config_path.display()
                ),
            ));
        }
    }

    let file: FileConfig = toml::from_str(raw).map_err(|error| {
        ConfigError::new(
            "config.invalid",
            format!("{}: {}", config_path.display(), error.message()),
        )
    })?;

    let invalid = |message: String| {
        ConfigError::new(
            "config.invalid",
            format!("{}: {message}", config_path.display()),
        )
    };

    if let Some(value) = file.api_url {
        config.api_url = value;
        sources.entries.insert(ConfigKey::ApiUrl, Source::File);
    }
    if let Some(value) = file.ws_url {
        config.ws_url = value;
        sources.entries.insert(ConfigKey::WsUrl, Source::File);
    }
    if let Some(value) = file.scorer_path {
        if value.is_empty() {
            return Err(invalid("scorer_path: must not be empty".to_string()));
        }
        config.scorer_path = Some(PathBuf::from(value));
        sources.entries.insert(ConfigKey::ScorerPath, Source::File);
    }
    if let Some(value) = file.device {
        if !is_device_mode(&value) {
            return Err(invalid(format!(
                "device: unknown device: {value} (use cpu, gpu, or auto)"
            )));
        }
        config.device = value;
        sources.entries.insert(ConfigKey::Device, Source::File);
    }
    if let Some(lane) = file.lane {
        if lane > 31 {
            return Err(invalid("lane: must be between 0 and 31".to_string()));
        }
        config.lane = Some(lane);
    }
    if let Some(threads) = file.threads {
        if !is_thread_count(threads) {
            return Err(invalid(format!(
                "threads: must be between 1 and {MAX_THREADS}"
            )));
        }
        config.threads = threads;
        sources.entries.insert(ConfigKey::Threads, Source::File);
    }
    if let Some(value) = file.accounting_mode {
        if !is_accounting_mode(&value) {
            return Err(invalid(format!(
                "accounting_mode: unknown accounting mode: {value} (use solo or pplns)"
            )));
        }
        config.accounting_mode = Some(value);
        sources
            .entries
            .insert(ConfigKey::AccountingMode, Source::File);
    }
    if let Some(value) = file.channel {
        if !is_channel(&value) {
            return Err(invalid(format!("channel: unknown channel: {value}")));
        }
        config.channel = value;
        sources.entries.insert(ConfigKey::Channel, Source::File);
    }
    if let Some(value) = file.auto_update {
        if !is_auto_update_mode(&value) {
            return Err(invalid(format!(
                "auto_update: unknown auto-update mode: {value} (use notify or off)"
            )));
        }
        config.update_check = value == "notify";
        sources.entries.insert(ConfigKey::UpdateCheck, Source::File);
    }

    Ok(())
}

fn path_from_str(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() {
        None
    } else {
        Some(PathBuf::from(raw))
    }
}

fn path_from_path(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        None
    } else {
        Some(path.to_path_buf())
    }
}

#[derive(Debug, Clone, Copy)]
enum UrlKind {
    Api,
    Ws,
}

impl UrlKind {
    const fn as_str(self) -> &'static str {
        match self {
            UrlKind::Api => "api",
            UrlKind::Ws => "ws",
        }
    }
}

fn normalize_url(raw: &str, kind: UrlKind) -> Result<String, ConfigError> {
    let label = kind.as_str();
    let url = url::Url::parse(raw).map_err(|_| {
        ConfigError::new(
            format!("config.url_invalid_{label}"),
            format!("{label} URL is not a valid URL: {raw}"),
        )
    })?;

    if url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ConfigError::new(
            format!("config.url_not_origin_{label}"),
            format!(
                "{label} URL must be an origin without path, credentials, query, or fragment: {raw}"
            ),
        ));
    }

    let host = url.host_str().unwrap_or_default();
    let loopback = LOOPBACK_HOSTS.contains(&host);

    match kind {
        UrlKind::Api => {
            if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
                return Err(ConfigError::new(
                    "config.url_insecure_api",
                    format!("api URL must use https (http is allowed only for loopback): {raw}"),
                ));
            }
        }
        UrlKind::Ws => {
            if url.scheme() != "wss" && !(url.scheme() == "ws" && loopback) {
                return Err(ConfigError::new(
                    "config.url_insecure_ws",
                    format!("ws URL must use wss (ws is allowed only for loopback): {raw}"),
                ));
            }
        }
    }

    let mut origin = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        origin.push(':');
        origin.push_str(&port.to_string());
    }
    Ok(origin)
}

#[derive(Debug, Serialize)]
struct StoredConfig {
    api_url: String,
    ws_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    scorer_path: Option<String>,
    device: String,
    threads: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    lane: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accounting_mode: Option<String>,
    channel: String,
    auto_update: String,
}

/// Write `config` to `path` in the canonical TOML shape. The rig credential is
/// never written; store it with [`write_credentials`].
pub fn save(path: &Path, config: &Config) -> Result<(), ConfigError> {
    let api_url = normalize_url(&config.api_url, UrlKind::Api)?;
    let ws_url = normalize_url(&config.ws_url, UrlKind::Ws)?;
    if !is_device_mode(&config.device) {
        return Err(ConfigError::new(
            "config.invalid_device",
            format!("unknown device: {} (use cpu, gpu, or auto)", config.device),
        ));
    }
    if !is_thread_count(config.threads) {
        return Err(ConfigError::new(
            "config.invalid_threads",
            format!("threads: must be between 1 and {MAX_THREADS}"),
        ));
    }
    if !is_channel(&config.channel) {
        return Err(ConfigError::new(
            "config.invalid_channel",
            format!("unknown channel: {}", config.channel),
        ));
    }
    if let Some(mode) = &config.accounting_mode
        && !is_accounting_mode(mode)
    {
        return Err(ConfigError::new(
            "config.invalid_accounting_mode",
            format!("unknown accounting mode: {mode} (use solo or pplns)"),
        ));
    }
    if let Some(scorer_path) = &config.scorer_path
        && scorer_path.as_os_str().is_empty()
    {
        return Err(ConfigError::new(
            "config.invalid",
            "scorer_path: must not be empty".to_string(),
        ));
    }

    let stored = StoredConfig {
        api_url,
        ws_url,
        scorer_path: config
            .scorer_path
            .as_ref()
            .map(|value| value.to_string_lossy().into_owned()),
        device: config.device.clone(),
        threads: config.threads,
        lane: config.lane,
        accounting_mode: config.accounting_mode.clone(),
        channel: config.channel.clone(),
        auto_update: if config.update_check { "notify" } else { "off" }.to_string(),
    };

    let body = toml::to_string_pretty(&stored).map_err(|error| {
        ConfigError::new(
            "config.save_failed",
            format!("cannot serialize configuration: {error}"),
        )
    })?;

    if let Some(parent) = path.parent() {
        ensure_directory(parent)?;
    }
    fs::write(path, body).map_err(|error| {
        ConfigError::new(
            "config.save_failed",
            format!("cannot write {}: {error}", path.display()),
        )
    })
}

fn ensure_directory(path: &Path) -> Result<(), ConfigError> {
    if path.as_os_str().is_empty() || path.exists() {
        return Ok(());
    }
    fs::create_dir_all(path).map_err(|error| {
        ConfigError::new(
            "config.storage",
            format!("cannot create {}: {error}", path.display()),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// A stored rig credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub rig_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredCredentials {
    #[serde(rename = "rigId")]
    rig_id: String,
    #[serde(rename = "apiOrigin", default)]
    api_origin: Option<String>,
}

#[derive(Serialize)]
struct WrittenCredentials<'a> {
    #[serde(rename = "rigId")]
    rig_id: &'a str,
}

/// Read the credential file. A missing or malformed file yields `None`; a file
/// whose Unix mode is wider than `0600` is an error rather than a silent accept.
pub fn read_credentials(path: &Path) -> Result<Option<Credentials>, ConfigError> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return Ok(None),
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0 {
            return Err(ConfigError::new(
                "rig.permissions",
                format!("{} must be mode 0600", path.display()),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = &metadata;

    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(_) => return Ok(None),
    };

    let stored: StoredCredentials = match serde_json::from_str(&raw) {
        Ok(stored) => stored,
        Err(_) => return Ok(None),
    };
    let _ = stored.api_origin;

    if stored.rig_id.is_empty() {
        return Ok(None);
    }
    Ok(Some(Credentials {
        rig_id: stored.rig_id,
    }))
}

/// Write the credential file with `0600` permissions (Unix) and atomic replace.
pub fn write_credentials(path: &Path, value: &Credentials) -> Result<(), ConfigError> {
    let rig_id = normalize_rig_id(&value.rig_id)?;

    if let Some(parent) = path.parent() {
        ensure_directory(parent).map_err(|error| {
            ConfigError::new(
                "rig.storage",
                format!("cannot create {}: {}", parent.display(), error.message),
            )
        })?;
    }

    let body = serde_json::to_string(&WrittenCredentials { rig_id: &rig_id }).map_err(|error| {
        ConfigError::new(
            "rig.storage",
            format!("cannot serialize the rig credential: {error}"),
        )
    })?;

    let temporary = temporary_path(path);
    let write_result = (|| -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(RIG_FILE_MODE);
        }
        {
            use std::io::Write;
            let mut file = options.open(&temporary)?;
            file.write_all(body.as_bytes())?;
            file.flush()?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temporary, fs::Permissions::from_mode(RIG_FILE_MODE))?;
        }
        if fs::rename(&temporary, path).is_err() {
            // Windows cannot rename over an existing file.
            let _ = fs::remove_file(path);
            fs::rename(&temporary, path)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(RIG_FILE_MODE))?;
        }
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(ConfigError::new(
            "rig.storage",
            format!(
                "cannot store the rig credential at {}: {error}",
                path.display()
            ),
        ));
    }

    Ok(())
}

fn temporary_path(path: &Path) -> PathBuf {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{}.{nanos}.tmp", std::process::id()));
    PathBuf::from(name)
}

/// Trim and validate a rig ID.
pub fn normalize_rig_id(raw: &str) -> Result<String, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::new("rig.missing", "a rig ID is required"));
    }
    if trimmed.len() > RIG_ID_MAX_LENGTH {
        return Err(ConfigError::new(
            "rig.invalid",
            format!("rig ID must be at most {RIG_ID_MAX_LENGTH} bytes"),
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(ConfigError::new(
            "rig.invalid",
            "rig ID must not contain whitespace",
        ));
    }
    Ok(trimmed.to_string())
}

/// Mask a rig ID for display without revealing the credential.
pub fn mask_rig_id(rig_id: Option<&str>) -> String {
    let Some(rig_id) = rig_id else {
        return "—".to_string();
    };
    let length = rig_id.chars().count();
    if length == 0 {
        return "—".to_string();
    }
    if length <= 8 {
        return "•".repeat(length);
    }
    let head: String = rig_id.chars().take(4).collect();
    let tail: String = rig_id.chars().skip(length.saturating_sub(4)).collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("glyph-config-test-{}-{serial}", std::process::id()));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn write_config_file(home: &Path, body: &str) -> PathBuf {
        let path = default_config_path(&HashMap::new(), home);
        fs::create_dir_all(path.parent().expect("parent")).expect("config dir");
        fs::write(&path, body).expect("write config");
        path
    }

    #[test]
    fn uses_built_in_defaults_without_file_or_environment() {
        let home = TempDir::new();
        let loaded = load(&[], &HashMap::new(), home.path().to_path_buf()).expect("load");
        let config = &loaded.config;

        assert_eq!(config.api_url, DEFAULT_API_URL);
        assert_eq!(config.ws_url, DEFAULT_WS_URL);
        assert_eq!(config.scorer_path, None);
        assert_eq!(config.device, "cpu");
        assert_eq!(config.rig_id, None);
        assert_eq!(config.accounting_mode, None);
        assert_eq!(config.channel, "stable");
        assert!(config.update_check);
        assert_eq!(
            config.config_path,
            home.path().join(".config/glyph-pool/config.toml")
        );
        assert!(!loaded.sources.file_loaded());
        for key in ConfigKey::ALL {
            assert_eq!(loaded.sources.get(key), Source::Default, "{key}");
        }
    }

    #[test]
    fn applies_cli_over_env_over_file_over_defaults() {
        let home = TempDir::new();
        let file = [
            "api_url = \"http://localhost:4000\"",
            "ws_url = \"ws://localhost:4000\"",
            "scorer_path = \"/file/scorer\"",
            "device = \"gpu\"",
            "accounting_mode = \"solo\"",
            "channel = \"beta\"",
            "auto_update = \"off\"",
        ]
        .join("\n");
        write_config_file(home.path(), &file);

        let argv = args(&[
            "--api-url",
            "http://localhost:4100",
            "--device",
            "cpu",
            "--accounting-mode",
            "pplns",
            "--channel",
            "nightly",
            "--auto-update",
            "notify",
        ]);
        let environment = env(&[
            ("GLYPH_POOL_API_URL", "http://127.0.0.1:4200"),
            ("GLYPH_SCORER_PATH", "/env/scorer"),
            ("GLYPH_RIG_ID", "rig-env"),
            ("GLYPH_ACCOUNTING_MODE", "pplns"),
            ("GLYPH_MINER_CHANNEL", "stable"),
            ("GLYPH_MINER_AUTO_UPDATE", "off"),
            ("GLYPH_SCORER_DEVICE", "auto"),
        ]);
        let loaded = load(&argv, &environment, home.path().to_path_buf()).expect("load");

        assert_eq!(loaded.config.api_url, "http://localhost:4100");
        assert_eq!(loaded.config.ws_url, "ws://localhost:4000");
        assert_eq!(
            loaded.config.scorer_path,
            Some(PathBuf::from("/env/scorer"))
        );
        assert_eq!(loaded.config.device, "cpu");
        assert_eq!(loaded.config.accounting_mode.as_deref(), Some("pplns"));
        assert_eq!(loaded.config.channel, "nightly");
        assert!(loaded.config.update_check);
        assert_eq!(loaded.config.rig_id.as_deref(), Some("rig-env"));

        assert_eq!(loaded.sources.get(ConfigKey::ApiUrl), Source::Cli);
        assert_eq!(loaded.sources.get(ConfigKey::WsUrl), Source::File);
        assert_eq!(loaded.sources.get(ConfigKey::ScorerPath), Source::Env);
        assert_eq!(loaded.sources.get(ConfigKey::Device), Source::Cli);
        assert_eq!(loaded.sources.get(ConfigKey::AccountingMode), Source::Cli);
        assert_eq!(loaded.sources.get(ConfigKey::Channel), Source::Cli);
        assert_eq!(loaded.sources.get(ConfigKey::UpdateCheck), Source::Cli);
        assert_eq!(loaded.sources.get(ConfigKey::RigId), Source::Env);
        assert!(loaded.sources.file_loaded());
    }

    #[test]
    fn reads_device_from_file_when_nothing_overrides_it() {
        let home = TempDir::new();
        write_config_file(home.path(), "device = \"gpu\"");
        let loaded = load(&[], &HashMap::new(), home.path().to_path_buf()).expect("load");
        assert_eq!(loaded.config.device, "gpu");
        assert_eq!(loaded.sources.get(ConfigKey::Device), Source::File);
    }

    #[test]
    fn rejects_malformed_toml_and_unknown_or_secret_keys() {
        let home = TempDir::new();
        write_config_file(home.path(), "api_url = ");
        let error = load(&[], &HashMap::new(), home.path().to_path_buf()).unwrap_err();
        assert_eq!(error.code, "config.toml_invalid");

        write_config_file(home.path(), "api_url = \"https://a\"\nunknown = true");
        let error = load(&[], &HashMap::new(), home.path().to_path_buf()).unwrap_err();
        assert_eq!(error.code, "config.invalid");

        write_config_file(home.path(), "token = \"secret-value\"");
        let error = load(&[], &HashMap::new(), home.path().to_path_buf()).unwrap_err();
        assert_eq!(error.code, "config.secret_forbidden");
        assert!(error.message.contains("secret field is not allowed"));

        write_config_file(home.path(), "rig_id = \"rig-secret\"");
        let error = load(&[], &HashMap::new(), home.path().to_path_buf()).unwrap_err();
        assert_eq!(error.code, "config.secret_forbidden");
    }

    #[test]
    fn rejects_malformed_values_from_every_source() {
        let home = TempDir::new();

        let error = parse_cli_args(&args(&["--channel", "canary"])).unwrap_err();
        assert_eq!(error.code, "config.invalid_channel");
        let error = parse_cli_args(&args(&["--auto-update", "auto"])).unwrap_err();
        assert_eq!(error.code, "config.invalid_auto_update");
        let error = parse_cli_args(&args(&["--device", "tpu"])).unwrap_err();
        assert_eq!(error.code, "config.invalid_device");
        let error = parse_cli_args(&args(&["--accounting-mode", "mixed"])).unwrap_err();
        assert_eq!(error.code, "config.invalid_accounting_mode");

        let error = load(
            &[],
            &env(&[("GLYPH_MINER_CHANNEL", "canary")]),
            home.path().to_path_buf(),
        )
        .unwrap_err();
        assert_eq!(error.code, "config.invalid_channel");
        assert!(error.message.contains("GLYPH_MINER_CHANNEL"));

        let error = load(
            &[],
            &env(&[("GLYPH_SCORER_DEVICE", "tpu")]),
            home.path().to_path_buf(),
        )
        .unwrap_err();
        assert_eq!(error.code, "config.invalid_device");

        let error = load(
            &[],
            &env(&[("GLYPH_ACCOUNTING_MODE", "mixed")]),
            home.path().to_path_buf(),
        )
        .unwrap_err();
        assert_eq!(error.code, "config.invalid_accounting_mode");

        write_config_file(home.path(), "channel = \"canary\"");
        let error = load(&[], &HashMap::new(), home.path().to_path_buf()).unwrap_err();
        assert_eq!(error.code, "config.invalid");

        write_config_file(home.path(), "scorer_path = \"\"");
        let error = load(&[], &HashMap::new(), home.path().to_path_buf()).unwrap_err();
        assert_eq!(error.code, "config.invalid");
    }

    #[test]
    fn rejects_non_origin_and_insecure_urls() {
        let home = TempDir::new();
        let api = |url: &str| {
            load(
                &args(&["--api-url", url]),
                &HashMap::new(),
                home.path().to_path_buf(),
            )
        };

        let error = api("http://localhost:4000/api").unwrap_err();
        assert_eq!(error.code, "config.url_not_origin_api");
        let error = api("http://pool.example.com").unwrap_err();
        assert_eq!(error.code, "config.url_insecure_api");
        let error = api("https://user:pass@pool.example.com").unwrap_err();
        assert_eq!(error.code, "config.url_not_origin_api");
        let error = api("not a url").unwrap_err();
        assert_eq!(error.code, "config.url_invalid_api");

        let error = load(
            &args(&["--ws-url", "ws://pool.example.com"]),
            &HashMap::new(),
            home.path().to_path_buf(),
        )
        .unwrap_err();
        assert_eq!(error.code, "config.url_insecure_ws");

        let loopback = api("http://127.0.0.1:4000").expect("loopback http is allowed");
        assert_eq!(loopback.config.api_url, "http://127.0.0.1:4000");

        let canonical = load(
            &args(&["--ws-url", "wss://api.pool.glyphq.org:443"]),
            &HashMap::new(),
            home.path().to_path_buf(),
        )
        .expect("canonical origin");
        assert_eq!(canonical.config.ws_url, "wss://api.pool.glyphq.org");
    }

    #[test]
    fn rejects_secret_flags_the_removed_username_flag_and_missing_values() {
        let error = parse_cli_args(&args(&["--token", "abc"])).unwrap_err();
        assert_eq!(error.code, "config.secret_on_cli");
        let error = parse_cli_args(&args(&["--password=abc"])).unwrap_err();
        assert_eq!(error.code, "config.secret_on_cli");
        let error = parse_cli_args(&args(&["--bearer", "abc"])).unwrap_err();
        assert_eq!(error.code, "config.secret_on_cli");
        let error = parse_cli_args(&args(&["--username", "miner"])).unwrap_err();
        assert!(error.message.contains("use --rig"));
        let error = parse_cli_args(&args(&["--channel"])).unwrap_err();
        assert_eq!(error.code, "config.missing_value");
        let error = parse_cli_args(&args(&["positional"])).unwrap_err();
        assert_eq!(error.code, "config.unknown_argument");
        let error = parse_cli_args(&args(&["--nope"])).unwrap_err();
        assert_eq!(error.code, "config.unknown_flag");
    }

    #[test]
    fn handles_help_version_and_config_selection() {
        let parsed = parse_cli_args(&args(&["--help", "--version"])).expect("parse");
        assert!(parsed.help);
        assert!(parsed.version);
        assert_eq!(parsed.values, ConfigValues::default());

        let home = TempDir::new();
        let error = load(
            &args(&["--config", "/definitely/missing/config.toml"]),
            &HashMap::new(),
            home.path().to_path_buf(),
        )
        .unwrap_err();
        assert_eq!(error.code, "config.config_missing");
        assert!(error.message.contains("config file not found"));
    }

    #[test]
    fn honours_xdg_config_home_only_when_absolute() {
        let home = Path::new("/home/tester");
        assert_eq!(
            default_config_path(&env(&[("XDG_CONFIG_HOME", "/tmp/xdg")]), home),
            PathBuf::from("/tmp/xdg/glyph-pool/config.toml")
        );
        assert_eq!(
            default_config_path(&env(&[("XDG_CONFIG_HOME", "relative")]), home),
            PathBuf::from("/home/tester/.config/glyph-pool/config.toml")
        );
    }

    #[test]
    fn validates_rig_ids_from_cli_and_environment() {
        let home = TempDir::new();
        let loaded = load(
            &args(&["--rig", "rig-cli"]),
            &HashMap::new(),
            home.path().to_path_buf(),
        )
        .expect("load");
        assert_eq!(loaded.config.rig_id.as_deref(), Some("rig-cli"));
        assert_eq!(loaded.sources.get(ConfigKey::RigId), Source::Cli);

        let error = load(
            &args(&["--rig", "has space"]),
            &HashMap::new(),
            home.path().to_path_buf(),
        )
        .unwrap_err();
        assert_eq!(error.code, "config.invalid_rig");
        assert!(error.message.contains("whitespace"));

        let long = "x".repeat(RIG_ID_MAX_LENGTH + 1);
        let error = load(
            &args(&["--rig", &long]),
            &HashMap::new(),
            home.path().to_path_buf(),
        )
        .unwrap_err();
        assert_eq!(error.code, "config.invalid_rig");
        assert!(error.message.contains("at most 4096 bytes"));

        let error = load(
            &[],
            &env(&[("GLYPH_RIG_ID", " ")]),
            home.path().to_path_buf(),
        )
        .unwrap_err();
        assert_eq!(error.code, "config.invalid_rig");
        assert!(error.message.contains("rig ID is required"));
    }

    #[test]
    fn normalized_rig_ids_round_trip_through_the_config() {
        let home = TempDir::new();
        let loaded = load(
            &args(&["--rig", "  rig-trimmed  "]),
            &HashMap::new(),
            home.path().to_path_buf(),
        )
        .expect("load");
        assert_eq!(loaded.config.rig_id.as_deref(), Some("rig-trimmed"));
    }

    #[test]
    fn saves_and_reloads_the_canonical_toml_shape() {
        let home = TempDir::new();
        let path = home.path().join("nested/config.toml");
        let config = Config {
            api_url: "http://localhost:4000/".to_string(),
            ws_url: "ws://127.0.0.1:4000".to_string(),
            rig_id: Some("rig-secret".to_string()),
            config_path: path.clone(),
            scorer_path: Some(PathBuf::from("/opt/scorer.so")),
            device: "auto".to_string(),
            threads: 4,
            lane: None,
            accounting_mode: Some("pplns".to_string()),
            channel: "beta".to_string(),
            update_check: false,
        };

        save(&path, &config).expect("save");
        let raw = fs::read_to_string(&path).expect("read saved config");
        assert!(raw.contains("auto_update = \"off\""));
        assert!(raw.contains("scorer_path = \"/opt/scorer.so\""));
        assert!(!raw.contains("rig_id"));
        assert!(!raw.contains("rig-secret"));

        let loaded = load(
            &args(&["--config", &path.to_string_lossy()]),
            &HashMap::new(),
            home.path().to_path_buf(),
        )
        .expect("load saved config");
        assert_eq!(loaded.config.api_url, "http://localhost:4000");
        assert_eq!(loaded.config.ws_url, "ws://127.0.0.1:4000");
        assert_eq!(loaded.config.device, "auto");
        assert_eq!(loaded.config.accounting_mode.as_deref(), Some("pplns"));
        assert_eq!(loaded.config.channel, "beta");
        assert!(!loaded.config.update_check);
        assert_eq!(loaded.config.rig_id, None);
    }

    #[test]
    fn save_rejects_invalid_values() {
        let home = TempDir::new();
        let path = home.path().join("config.toml");
        let mut config = Config {
            api_url: "http://pool.example.com".to_string(),
            ws_url: DEFAULT_WS_URL.to_string(),
            rig_id: None,
            config_path: path.clone(),
            scorer_path: None,
            device: "cpu".to_string(),
            threads: 1,
            lane: None,
            accounting_mode: None,
            channel: "stable".to_string(),
            update_check: true,
        };
        let error = save(&path, &config).unwrap_err();
        assert_eq!(error.code, "config.url_insecure_api");

        config.api_url = DEFAULT_API_URL.to_string();
        config.device = "tpu".to_string();
        let error = save(&path, &config).unwrap_err();
        assert_eq!(error.code, "config.invalid_device");
    }

    #[test]
    fn writes_credentials_with_mode_0600_and_reads_them_back() {
        let home = TempDir::new();
        let path = default_credentials_path(home.path());
        assert_eq!(path, home.path().join(".config/glyph-pool/credentials"));
        assert_eq!(read_credentials(&path).expect("missing"), None);

        write_credentials(
            &path,
            &Credentials {
                rig_id: "rig-secret-123".to_string(),
            },
        )
        .expect("write");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let dir_mode = fs::metadata(path.parent().expect("parent"))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        let stored = read_credentials(&path).expect("read").expect("present");
        assert_eq!(stored.rig_id, "rig-secret-123");

        let raw = fs::read_to_string(&path).expect("raw");
        assert_eq!(raw, "{\"rigId\":\"rig-secret-123\"}");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_credential_file_readable_by_others() {
        use std::os::unix::fs::PermissionsExt;

        let home = TempDir::new();
        let path = default_credentials_path(home.path());
        write_credentials(
            &path,
            &Credentials {
                rig_id: "rig-secret-123".to_string(),
            },
        )
        .expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");

        let error = read_credentials(&path).unwrap_err();
        assert_eq!(error.code, "rig.permissions");
        assert!(error.message.contains("must be mode 0600"));
    }

    #[test]
    fn ignores_malformed_credential_files() {
        let home = TempDir::new();
        let path = default_credentials_path(home.path());
        write_credentials(
            &path,
            &Credentials {
                rig_id: "rig-secret-123".to_string(),
            },
        )
        .expect("write");
        // Overwrites preserve the 0600 mode created above.
        fs::write(&path, "not-json").expect("write");
        assert_eq!(read_credentials(&path).expect("read"), None);

        fs::write(&path, "{\"rigId\":\"\"}").expect("write");
        assert_eq!(read_credentials(&path).expect("read"), None);

        // A legacy TypeScript record carries the API origin; it is accepted.
        fs::write(
            &path,
            "{\"apiOrigin\":\"https://api.pool.glyphq.org\",\"rigId\":\"rig-old\"}",
        )
        .expect("write");
        let stored = read_credentials(&path).expect("read").expect("present");
        assert_eq!(stored.rig_id, "rig-old");
    }

    #[test]
    fn normalizes_and_masks_rig_ids() {
        assert_eq!(normalize_rig_id("  rig-one  ").expect("valid"), "rig-one");
        assert_eq!(normalize_rig_id("").unwrap_err().code, "rig.missing");
        assert!(
            normalize_rig_id("rig one")
                .unwrap_err()
                .message
                .contains("whitespace")
        );

        assert_eq!(mask_rig_id(None), "—");
        assert_eq!(mask_rig_id(Some("abc")), "•••");
        let masked = mask_rig_id(Some("rig-0123456789"));
        assert_eq!(masked, "rig-…6789");
        assert!(!masked.contains("0123456789"));
        assert_eq!(mask_rig_id(Some("")), "—");
    }

    #[test]
    fn injected_reader_reports_a_loaded_file() {
        let home = TempDir::new();
        let loaded = load_with(&[], &HashMap::new(), home.path().to_path_buf(), |path| {
            assert!(path.ends_with("config.toml"));
            Some("channel = \"nightly\"".to_string())
        })
        .expect("load");
        assert_eq!(loaded.config.channel, "nightly");
        assert_eq!(loaded.sources.get(ConfigKey::Channel), Source::File);
        assert!(loaded.sources.file_loaded());
    }

    #[test]
    fn source_labels_are_stable() {
        assert_eq!(Source::Cli.as_str(), "cli");
        assert_eq!(Source::Env.to_string(), "env");
        assert_eq!(Source::File.as_str(), "file");
        assert_eq!(Source::Default.as_str(), "default");
        assert_eq!(ConfigKey::UpdateCheck.as_str(), "update_check");
    }
}
