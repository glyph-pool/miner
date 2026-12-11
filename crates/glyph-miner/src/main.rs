//! `glyph-miner` entrypoint: configuration, rig credential resolution, mining
//! supervisor wiring, and the OpenTUI shell.

mod headless;
mod update_cli;

use std::collections::HashMap;
use std::env;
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

    let mut loaded = config::load(args, &env, home.clone()).map_err(CliError::from_config)?;
    let no_tui = args.iter().any(|argument| argument == "--no-tui")
        || env
            .get("GLYPH_NO_TUI")
            .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes"));
    let rig = resolve_rig(&mut loaded.config, args, &env, &home, no_tui)?;
    pin_lane(&loaded.config);
    let handle = start_mining(&loaded.config, &env, &home, &rig.id);
    let _ = handle.commands.send(MiningCommand::Start);

    if no_tui {
        return headless::run(handle).map(|()| 0).map_err(CliError::plain);
    }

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
    config: &mut Config,
    args: &[String],
    env: &HashMap<String, String>,
    home: &Path,
    no_tui: bool,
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
        None if no_tui => Err(CliError::coded(
            "rig.missing",
            "no rig ID is configured; pass --rig or write the credentials file before using --no-tui",
        )),
        None => {
            let defaults = ui::setup::SetupDefaults {
                rig_id: String::new(),
                device: config.device.clone(),
                threads: config.threads,
                accounting_mode: config.accounting_mode.clone(),
                channel: config.channel.clone(),
            };
            let Some(setup) = ui::setup::run(defaults)
                .map_err(|error| CliError::plain(format!("setup: {error:#}")))?
            else {
                return Err(CliError::coded("setup.cancelled", "setup cancelled"));
            };
            config.device = setup.device;
            config.threads = setup.threads;
            config.accounting_mode = setup.accounting_mode;
            config.channel = setup.channel;
            if let Err(error) = config::save(&config.config_path, config) {
                eprintln!(
                    "glyph-miner: {} {}; setup will be applied for this run only",
                    error.code, error.message
                );
            }
            persist_rig(&storage, &setup.rig_id);
            Ok(rig_from(setup.rig_id, "setup", storage))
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

/// One lease per GPU: each lane process sees exactly its own GPU, so CUDA and
/// the miner never open a second lease for the same device.
fn pin_lane(config: &Config) {
    if config.device == "cpu" {
        return;
    }
    // A GPU process is exactly one lease, so it sees exactly one GPU. Multi-GPU
    // rigs launch one process per lane; omitting --lane means lane 0, never a
    // second lease over the same device.
    let lane = config.lane.unwrap_or(0);
    // The process is single-threaded here, before any CUDA call, and the
    // variable is consumed by the CUDA runtime during library load.
    unsafe {
        std::env::set_var("CUDA_VISIBLE_DEVICES", lane.to_string());
    }
}

fn start_mining(
    config: &Config,
    env: &HashMap<String, String>,
    home: &Path,
    rig_id: &str,
) -> MiningHandle {
    // One worker process owns all of its GPUs and mines exactly one job.
    // Per-GPU lane pinning is intentionally not used.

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
        lane: config.lane,
        ws_url: config.ws_url.clone(),
        scorer_paths,
        device: device(&config.device),
        threads: config.threads,
        accounting_mode: config.accounting_mode.clone(),
        client_version: VERSION.to_owned(),
        cache_dir: Some(artifact_cache_dir(env, home)),
        share_state_path: Some(mining::default_share_state_path_for_lane(
            config.lane.unwrap_or(0),
        )),
        log_path: Some(default_log_path(home)),
    })
}

fn default_log_path(home: &Path) -> PathBuf {
    home.join(".local")
        .join("state")
        .join("glyph-pool")
        .join("miner.log")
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
    ui.ws_url = config.ws_url.clone();
    ui.accounting_mode = config.accounting_mode.clone();
    ui.update_check = config.update_check;
    ui.threads = config.threads;
    ui.device = config.device.clone();
    ui.lane = config.lane;
    ui.scorer_path = config.scorer_path.clone();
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
