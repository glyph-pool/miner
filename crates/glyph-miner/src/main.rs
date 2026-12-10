//! `glyph-miner` entrypoint: configuration, rig credential resolution, mining
//! supervisor wiring, and the OpenTUI shell.

mod update_cli;

use std::collections::HashMap;
use std::env;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use config::{Config, ConfigError};
use glyph_scorer::ScorerLibrarySearch;
use mining::{MiningCommand, MiningConfig, MiningHandle};
use ui::UiConfig;

/// Miner version comes from the workspace crate version; the release workflow
/// refuses tags that disagree with it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A user-facing failure with the stable machine-readable code used by the
/// TypeScript CLI (`config.invalid_url`, `rig.missing`, `update.checksum_mismatch`).
#[derive(Debug)]
pub struct CliError {
    code: Option<String>,
    message: String,
}

impl CliError {
    pub fn coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: Some(code.into()),
            message: message.into(),
        }
    }

    pub fn plain(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
        }
    }

    fn from_config(error: ConfigError) -> Self {
        Self::coded(error.code, error.message)
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.code {
            Some(code) => write!(formatter, "{code} {}", self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

impl std::error::Error for CliError {}

fn main() -> ExitCode {
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();

    match run(&args) {
        Ok(code) => ExitCode::from(code as u8),
        Err(error) => {
            eprintln!("glyph-miner: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<i32, CliError> {
    if args.first().map(String::as_str) == Some("update") {
        return update_cli::run(&args[1..]);
    }

    let env = environment();
    let home = home_dir()?;
    let parsed = config::parse_cli_args(args).map_err(CliError::from_config)?;
    if parsed.help {
        println!("{}", config::config_help());
        return Ok(0);
    }
    if parsed.version {
        println!("glyph-miner {VERSION}");
        return Ok(0);
    }

    let loaded = config::load(args, &env, home.clone()).map_err(CliError::from_config)?;
    let rig = resolve_rig(&loaded.config, args, &env, &home)?;
    let handle = start_mining(&loaded.config, &env, &home, &rig.id);
    let _ = handle.commands.send(MiningCommand::Start);

    let mut ui_config = ui_config(&loaded.config, &loaded.sources, &rig);
    ui_config.update_available = update_available(&loaded.config, &env);
    let stop = handle.commands.clone();
    let result = ui::run(ui_config, handle);
    let _ = stop.send(MiningCommand::Stop);

    result.map_err(|error| CliError::plain(format!("{error:#}")))?;
    Ok(0)
}

/// The effective rig credential and where it came from. The value is never
/// logged; only `masked` is safe to render.
struct Rig {
    id: String,
    source: &'static str,
    masked: String,
    storage: PathBuf,
}

fn resolve_rig(
    config: &Config,
    args: &[String],
    env: &HashMap<String, String>,
    home: &Path,
) -> Result<Rig, CliError> {
    let storage = config::default_credentials_path(home);
    if let Some(rig_id) = config.rig_id.clone() {
        let source = if args
            .iter()
            .any(|argument| argument == "--rig" || argument.starts_with("--rig="))
        {
            "cli"
        } else if env.contains_key("GLYPH_RIG_ID") {
            "env"
        } else {
            "file"
        };
        if source != "file" {
            persist_rig(&storage, &rig_id);
        }
        return Ok(rig_from(rig_id, source, storage));
    }

    match config::read_credentials(&storage).map_err(CliError::from_config)? {
        Some(credentials) => Ok(rig_from(credentials.rig_id, "file", storage)),
        None => {
            let rig_id = prompt_rig_id()?;
            persist_rig(&storage, &rig_id);
            Ok(rig_from(rig_id, "memory", storage))
        }
    }
}

fn rig_from(id: String, source: &'static str, storage: PathBuf) -> Rig {
    Rig {
        masked: config::mask_rig_id(Some(&id)),
        id,
        source,
        storage,
    }
}

fn persist_rig(storage: &Path, rig_id: &str) {
    let credentials = config::Credentials {
        rig_id: rig_id.to_owned(),
    };
    if let Err(error) = config::write_credentials(storage, &credentials) {
        // The run continues with the credential in memory; a read-only config
        // directory is a warning, not a failed session.
        eprintln!(
            "glyph-miner: {} {}; keeping the rig ID in memory only",
            error.code, error.message
        );
    }
}

fn prompt_rig_id() -> Result<String, CliError> {
    if !std::io::stdin().is_terminal() {
        return Err(CliError::coded(
            "rig.missing",
            "a rig ID is required; set GLYPH_RIG_ID or run in a terminal to enter it",
        ));
    }
    let raw = rpassword::prompt_password("Rig ID: ").map_err(|error| {
        CliError::coded("rig.missing", format!("cannot read the rig ID: {error}"))
    })?;
    config::normalize_rig_id(&raw).map_err(CliError::from_config)
}

fn start_mining(
    config: &Config,
    env: &HashMap<String, String>,
    home: &Path,
    rig_id: &str,
) -> MiningHandle {
    let configured = config.scorer_path.clone().unwrap_or_default();
    let scorer_paths = glyph_scorer::scorer_library_candidates(
        env,
        &configured,
        &ScorerLibrarySearch {
            exec_path: env::current_exe().ok(),
            platform: Some(std::env::consts::OS.to_owned()),
            home: Some(home.to_path_buf()),
        },
    );

    mining::spawn(MiningConfig {
        rig_id: rig_id.to_owned(),
        ws_url: config.ws_url.clone(),
        scorer_paths,
        device: device(&config.device),
        accounting_mode: config.accounting_mode.clone(),
        client_version: VERSION.to_owned(),
        cache_dir: Some(artifact_cache_dir(env, home)),
        share_state_path: Some(mining::default_share_state_path()),
    })
}

fn artifact_cache_dir(env: &HashMap<String, String>, home: &Path) -> PathBuf {
    let base = env
        .get("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".cache"));
    base.join("glyph-pool").join("artifacts")
}

fn device(value: &str) -> glyph_scorer::Device {
    match value {
        "gpu" => glyph_scorer::Device::Gpu,
        "auto" => glyph_scorer::Device::Auto,
        _ => glyph_scorer::Device::Cpu,
    }
}

fn ui_config(config: &Config, sources: &config::Sources, rig: &Rig) -> UiConfig {
    let mut ui = UiConfig::new(
        config.api_url.clone(),
        config.config_path.clone(),
        VERSION.to_owned(),
        config.channel.clone(),
    );
    ui.rig_masked = Some(rig.masked.clone());
    ui.rig_source = rig.source.to_owned();
    ui.rig_storage = Some(rig.storage.clone());
    ui.accounting_mode = config.accounting_mode.clone();
    ui.update_check = config.update_check;
    ui.sources = sources
        .iter()
        .map(|(key, source)| (key.as_str().to_owned(), source.as_str().to_owned()))
        .collect();
    ui
}

fn update_available(config: &Config, env: &HashMap<String, String>) -> Option<String> {
    if !config.update_check {
        return None;
    }
    let channel = update::Channel::parse(&config.channel)?;
    let manifest_url = update::resolve_manifest_url(env, channel).ok()?;
    let options = update::CheckOptions::new(manifest_url, channel, VERSION);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let check = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), update::check_for_update(&options))
            .await
            .ok()?
            .ok()
    })?;
    check
        .update_available
        .then(|| format!("v{} available", check.release.version))
}

pub fn environment() -> HashMap<String, String> {
    env::vars().collect()
}

pub fn home_dir() -> Result<PathBuf, CliError> {
    directories::BaseDirs::new()
        .map(|base| base.home_dir().to_path_buf())
        .ok_or_else(|| CliError::coded("config.home_missing", "cannot resolve the home directory"))
}
