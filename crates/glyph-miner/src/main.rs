//! `glyph-miner` entrypoint: configuration, rig credential resolution, mining
//! supervisor wiring, and the OpenTUI shell.

mod headless;
mod update_cli;

use std::collections::HashMap;
use std::env;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex};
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
    if env.contains_key("GLYPH_SUPERVISED") {
        // Child workers must not inherit the parent's explicit GPU/lane pin.
        loaded.config.lane = None;
    }
    if matches!(loaded.config.device.as_str(), "gpu" | "auto") {
        // nvidia-smi indexes GPUs in PCI order; CUDA defaults to FASTEST_FIRST,
        // which makes CUDA_VISIBLE_DEVICES point at a different physical card.
        #[cfg(unix)]
        unsafe {
            std::env::set_var("CUDA_DEVICE_ORDER", "PCI_BUS_ID");
            let cache = home.join(".cache").join("glyph-pool").join("scorer-pools");
            std::env::set_var("GLYPH_SCORER_POOL_CACHE", cache);
        }
        // One GPU worker owns one batch thread. On a 2-core host, seven
        // workers each spawning the CPU default of threads would oversubscribe
        // the machine and starve the CUDA submission path.
        loaded.config.threads = 1;
        if env.contains_key("GLYPH_SUPERVISED") {
            // The parent owns the TUI and the command path. Keep headless GPU
            // workers below it so a full batch never makes the rig unresponsive.
            #[cfg(unix)]
            unsafe {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            }
        }
    }
    let no_tui = args.iter().any(|argument| argument == "--no-tui")
        || env
            .get("GLYPH_NO_TUI")
            .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes"));
    let rig = resolve_rig(&mut loaded.config, args, &env, &home, no_tui)?;
    let _gpu_lock = claim_gpu(&mut loaded.config, &env, &home)?;
    let _gpu_workers = spawn_gpu_workers(args, &loaded.config, &env, &home, no_tui)?;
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

/// Child workers started automatically for the rest of the rig's GPUs. They are
/// headless, supervised, and die with the parent; the parent keeps the TUI for
/// its own GPU.
struct WorkerPool {
    children: Vec<Child>,
    exe: std::path::PathBuf,
    args: Vec<String>,
    count: usize,
    stopping: bool,
    next_spawn_at: std::time::Instant,
}

struct GpuWorkers(Arc<Mutex<WorkerPool>>);

impl Drop for GpuWorkers {
    fn drop(&mut self) {
        let mut pool = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pool.stopping = true;
        for child in &mut pool.children {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn gpu_child_command(
    exe: &std::path::Path,
    args: &[String],
    stderr: std::process::Stdio,
    slot: usize,
) -> Command {
    let mut command = Command::new(exe);
    command
        .args(args)
        .env("GLYPH_SUPERVISED", "1")
        // Namespace child state files away from the parent's GPU-index file.
        .env("GLYPH_WORKER_SLOT", (10_000 + slot).to_string())
        // The parent has already pinned its own GPU. Children must start
        // unpinned so each claims a different free GPU instead of all
        // inheriting the parent's CUDA_VISIBLE_DEVICES.
        .env_remove("CUDA_VISIBLE_DEVICES")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    if !args.iter().any(|arg| arg == "--no-tui") {
        command.arg("--no-tui");
    }
    command
}

fn worker_stderr(home: &Path, slot: usize) -> Stdio {
    let directory = home.join(".local").join("state").join("glyph-pool");
    let _ = std::fs::create_dir_all(&directory);
    let path = directory.join(format!("gpu-worker-{slot}.log"));
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(file) => Stdio::from(file),
        Err(_) => Stdio::null(),
    }
}

fn spawn_gpu_workers(
    args: &[String],
    config: &Config,
    env: &HashMap<String, String>,
    home: &Path,
    _no_tui: bool,
) -> Result<Option<GpuWorkers>, CliError> {
    if config.device == "cpu"
        || env.contains_key("GLYPH_SUPERVISED")
        || env.get("GLYPH_LANE").is_some_and(|value| !value.is_empty())
        || env
            .get("CUDA_VISIBLE_DEVICES")
            .is_some_and(|value| !value.trim().is_empty())
        || args
            .iter()
            .any(|arg| arg == "--lane" || arg.starts_with("--lane="))
    {
        return Ok(None);
    }
    let gpus = discover_gpus();
    if gpus.len() <= 1 {
        return Ok(None);
    }
    let exe = std::env::current_exe()
        .map_err(|error| CliError::plain(format!("cannot locate glyph-miner: {error}")))?;
    let count = gpus.len() - 1;
    let pool = Arc::new(Mutex::new(WorkerPool {
        children: Vec::with_capacity(count),
        exe,
        args: args.to_vec(),
        count,
        stopping: false,
        next_spawn_at: std::time::Instant::now(),
    }));
    {
        let mut state = pool.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for _ in 0..count {
            let stderr = worker_stderr(home, state.children.len());
            let mut command =
                gpu_child_command(&state.exe, &state.args, stderr, state.children.len());
            let child = command
                .spawn()
                .map_err(|error| CliError::plain(format!("cannot start GPU worker: {error}")))?;
            state.children.push(child);
            drop(state);
            std::thread::sleep(std::time::Duration::from_millis(1_500));
            state = pool.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
    let supervisor = Arc::clone(&pool);
    let supervisor_home = home.to_path_buf();
    std::thread::Builder::new()
        .name("gpu-worker-supervisor".into())
        .spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                let mut state = supervisor
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.stopping {
                    return;
                }
                let mut alive = Vec::with_capacity(state.children.len());
                for mut child in state.children.drain(..) {
                    if child.try_wait().ok().flatten().is_none() {
                        alive.push(child);
                    }
                }
                state.children = alive;
                if state.children.len() < state.count
                    && std::time::Instant::now() >= state.next_spawn_at
                {
                    let stderr = worker_stderr(&supervisor_home, state.children.len());
                    let mut command =
                        gpu_child_command(&state.exe, &state.args, stderr, state.children.len());
                    if let Ok(child) = command.spawn() {
                        state.children.push(child);
                    }
                    // Backoff prevents a crashing GPU or scorer from turning
                    // into a fork storm that takes the whole rig down.
                    state.next_spawn_at =
                        std::time::Instant::now() + std::time::Duration::from_secs(30);
                }
            }
        })
        .expect("cannot spawn the GPU worker supervisor");
    Ok(Some(GpuWorkers(pool)))
}

/// Claims one local GPU automatically. The lease lane itself is assigned by the
/// pool, not by this process. Holding the file lock until exit guarantees one
/// miner process per GPU even when a rig is started several times.
fn claim_gpu(
    config: &mut Config,
    env: &HashMap<String, String>,
    home: &Path,
) -> Result<Option<File>, CliError> {
    if config.device == "cpu" {
        return Ok(None);
    }
    if env
        .get("CUDA_VISIBLE_DEVICES")
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Ok(None);
    }
    let indices = if let Some(lane) = config.lane {
        vec![lane]
    } else {
        discover_gpus()
    };
    if indices.is_empty() {
        return Err(CliError::coded(
            "gpu.unavailable",
            "no GPU was found; install the NVIDIA driver or use --device cpu",
        ));
    }
    let directory = home
        .join(".local")
        .join("state")
        .join("glyph-pool")
        .join("gpu-locks");
    std::fs::create_dir_all(&directory)
        .map_err(|error| CliError::plain(format!("cannot create GPU lock directory: {error}")))?;
    for index in indices {
        let path = directory.join(format!("gpu-{index}.lock"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|error| CliError::plain(format!("cannot open GPU lock: {error}")))?;
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => {
                // The CUDA runtime consumes this during library load, before
                // any scoring worker starts.
                unsafe {
                    std::env::set_var("CUDA_VISIBLE_DEVICES", index.to_string());
                }
                // Local share state is per GPU, so a restart returns to the same
                // totals even if the pool assigns a different lease lane.
                config.lane = Some(index);
                return Ok(Some(file));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(error) => {
                return Err(CliError::plain(format!("cannot lock GPU {index}: {error}")));
            }
        }
    }
    Err(CliError::coded(
        "gpu.busy",
        "every visible GPU is already claimed by another glyph-miner process",
    ))
}

fn discover_gpus() -> Vec<u32> {
    let output = Command::new("nvidia-smi")
        .args(["--query-gpu=index", "--format=csv,noheader"])
        .output();
    let Ok(output) = output else { return vec![0] };
    if !output.status.success() {
        return vec![0];
    }
    let mut indices: Vec<u32> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .collect();
    indices.sort_unstable();
    indices.dedup();
    if indices.is_empty() { vec![0] } else { indices }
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
            env.get("GLYPH_WORKER_SLOT")
                .and_then(|value| value.parse::<u32>().ok())
                .or(config.lane)
                .unwrap_or(0),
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
