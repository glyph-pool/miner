use anyhow::Context;
use clap::{Parser, Subcommand};
use glyph_pool_miner::bench;
use glyph_pool_miner::gpu_cmd::{self, BenchOptions, DeviceMode, SearchOptions};
use glyph_pool_miner::runner::{self, Options};
use glyph_pool_miner::scoring::{self, EngineConfig, EngineKind, parse_hex32};
use glyph_pool_miner::selfcheck;
use glyph_pool_miner::vectors;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::str::FromStr;
use tracing_subscriber::EnvFilter;

/// Glyph Pool worker client (bpp9000 scorer).
#[derive(Debug, Parser)]
#[command(name = "glyph-pool-miner", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Gateway base URL. [env: GLYPH_POOL_GATEWAY]
    #[arg(long, env = "GLYPH_POOL_GATEWAY", value_name = "URL")]
    gateway: Option<String>,
    /// Worker name shown at registration. Defaults to $HOSTNAME.
    #[arg(long, value_name = "NAME")]
    name: Option<String>,
    /// Requested worker thread count. Defaults to physical cores minus one
    /// when CPU mining is enabled.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    threads: Option<u16>,
    /// Run exactly one lease pull cycle and exit.
    #[arg(long)]
    once: bool,
    /// Use the SHA-256 demo scorer instead of the bpp9000 kernel.
    #[arg(long)]
    demo: bool,
    /// Force the interactive terminal console.
    #[arg(long, conflicts_with = "no_tui")]
    tui: bool,
    /// Force headless JSON output (HiveOS, CI, or a non-interactive terminal).
    #[arg(long, hide = true)]
    no_tui: bool,
    /// Use the authenticated WebSocket transport (default). The miner tries
    /// the binary `/v1/stream`, then the legacy JSON WebSocket. Set
    /// `--websocket=false` for HTTP long-poll fallback.
    #[arg(long, env = "GLYPH_POOL_WEBSOCKET", default_value_t = true, action = clap::ArgAction::Set)]
    websocket: bool,
    /// Devices to mine on: auto (both when a usable GPU exists), cpu, gpu or
    /// both. An explicit `gpu` fails when no usable device is present.
    #[arg(long, default_value = "auto", value_parser = parse_device)]
    device: DeviceMode,
    /// CUDA device index to use. Repeat for several GPUs. Defaults to all.
    #[arg(long = "gpu", value_name = "INDEX")]
    gpu: Vec<usize>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Replay reference vectors through the native kernel.
    Selfcheck(SelfcheckArgs),
    /// Benchmark the scalar oracle against the AVX2 kernel.
    Bench(BenchArgs),
    /// Replay reference vectors through the CUDA kernel and compare with the
    /// scalar oracle and the golden expectations; optionally measure walks/s.
    GpuBench(GpuBenchArgs),
    /// Score pubkey/nonce candidates on the CUDA kernel and verify them against
    /// the scalar oracle before reporting.
    GpuSearch(GpuSearchArgs),
}

#[derive(Debug, clap::Args)]
struct SelfcheckArgs {
    /// Task file (defaults to the reference bpp9000.task).
    #[arg(long, value_name = "PATH")]
    task: Option<PathBuf>,
    /// Reference-vector CSV.
    #[arg(long, value_name = "CSV")]
    vectors: Option<PathBuf>,
    /// Directory holding bpp9000.task and the golden CSVs.
    #[arg(long, value_name = "DIR")]
    testdata: Option<PathBuf>,
    /// Tick kernel to exercise.
    #[arg(long, default_value = "auto", value_parser = parse_engine)]
    engine: EngineKind,
    /// Number of standalone rows or ant chains to replay.
    #[arg(long, default_value_t = 1)]
    rows: usize,
    /// Replay every row.
    #[arg(long)]
    all: bool,
    /// Replay one ant chain id.
    #[arg(long)]
    chain: Option<u32>,
    /// Frame error that still advances the shift.
    #[arg(long, default_value_t = scoring::ADVANCE_THRESHOLD)]
    advance_threshold: u32,
    /// Neuron count; must match the compiled kernel.
    #[arg(long, default_value_t = scoring::POPULATION as u32)]
    population: u32,
    /// Frame-0 acceptance floor.
    #[arg(long, default_value_t = scoring::SOLUTION_THRESHOLD)]
    solution_threshold: u32,
    /// Highest frame the walk may reach.
    #[arg(long, default_value_t = scoring::SHIFT_CAP)]
    shift_limit: u32,
}

#[derive(Debug, clap::Args)]
struct BenchArgs {
    /// Task file (defaults to the reference bpp9000.task).
    #[arg(long, value_name = "PATH")]
    task: Option<PathBuf>,
    /// Standalone reference-vector CSV.
    #[arg(long, value_name = "CSV")]
    vectors: Option<PathBuf>,
    /// Directory holding bpp9000.task and the golden CSVs.
    #[arg(long, value_name = "DIR")]
    testdata: Option<PathBuf>,
    /// Engine to measure: auto, scalar, avx2 or both.
    #[arg(long, default_value = "both")]
    engine: String,
    /// Number of walks per engine.
    #[arg(long, default_value_t = 1)]
    walks: usize,
    /// Vector row to score.
    #[arg(long, default_value_t = 0)]
    row: usize,
    /// Frame error that still advances the shift.
    #[arg(long, default_value_t = scoring::ADVANCE_THRESHOLD)]
    advance_threshold: u32,
    /// Neuron count; must match the compiled kernel.
    #[arg(long, default_value_t = scoring::POPULATION as u32)]
    population: u32,
    /// Frame-0 acceptance floor.
    #[arg(long, default_value_t = scoring::SOLUTION_THRESHOLD)]
    solution_threshold: u32,
    /// Highest frame the walk may reach.
    #[arg(long, default_value_t = scoring::SHIFT_CAP)]
    shift_limit: u32,
}

#[derive(Debug, clap::Args)]
struct GpuBenchArgs {
    /// Task file (defaults to the reference bpp9000.task).
    #[arg(long, value_name = "PATH")]
    task: Option<PathBuf>,
    /// Reference-vector CSV (standalone or ant).
    #[arg(long, value_name = "CSV")]
    vectors: Option<PathBuf>,
    /// Directory holding bpp9000.task and the golden CSVs.
    #[arg(long, value_name = "DIR")]
    testdata: Option<PathBuf>,
    /// Rows or chains to replay unless --all is set.
    #[arg(long, default_value_t = 1)]
    rows: usize,
    /// Replay every row/chain.
    #[arg(long)]
    all: bool,
    /// Restrict an ant replay to one chain id.
    #[arg(long)]
    chain: Option<u32>,
    /// Rows/chains that also get a full scalar-oracle comparison.
    #[arg(long = "oracle", default_value_t = 1)]
    oracle_samples: usize,
    /// GPU indices: "all" or a comma-separated list.
    #[arg(long, default_value = "all", value_name = "SPEC")]
    gpus: String,
    /// Synthetic canonical walks to measure (0 disables the throughput run).
    #[arg(long, default_value_t = 0)]
    walks: usize,
    /// Measurement rounds for the throughput run.
    #[arg(long, default_value_t = 1)]
    rounds: usize,
    /// Walks per kernel launch while replaying vectors.
    #[arg(long, default_value_t = 64)]
    batch: usize,
    /// Mining seed for the synthetic walks (defaults to the first vector row).
    #[arg(long, value_name = "HEX")]
    bench_seed: Option<String>,
    /// Public key for the synthetic walks (defaults to the first vector row).
    #[arg(long, value_name = "HEX")]
    bench_pubkey: Option<String>,
    #[arg(long, default_value_t = scoring::ADVANCE_THRESHOLD)]
    advance_threshold: u32,
    #[arg(long, default_value_t = scoring::POPULATION as u32)]
    population: u32,
    #[arg(long, default_value_t = scoring::SOLUTION_THRESHOLD)]
    solution_threshold: u32,
    #[arg(long, default_value_t = scoring::SHIFT_CAP)]
    shift_limit: u32,
}

#[derive(Debug, clap::Args)]
struct GpuSearchArgs {
    /// Task file (defaults to the reference bpp9000.task).
    #[arg(long, value_name = "PATH")]
    task: Option<PathBuf>,
    /// Directory holding bpp9000.task.
    #[arg(long, value_name = "DIR")]
    testdata: Option<PathBuf>,
    /// Epoch mining seed (hex, 32 bytes). Required without --lease.
    #[arg(long, value_name = "HEX")]
    seed: Option<String>,
    /// Identity public key (hex, 32 bytes). Required without --lease.
    #[arg(long, value_name = "HEX")]
    pubkey: Option<String>,
    /// Candidate nonce (hex, 32 bytes). Repeatable.
    #[arg(long = "nonce", value_name = "HEX")]
    nonces: Vec<String>,
    /// File with one nonce per line.
    #[arg(long, value_name = "PATH")]
    nonces_file: Option<PathBuf>,
    /// Parent network for an ant walk (hex, 34816 bytes).
    #[arg(long, value_name = "HEX")]
    parent: Option<String>,
    /// File holding the parent network as hex or raw bytes.
    #[arg(long, value_name = "PATH")]
    parent_file: Option<PathBuf>,
    /// Parent shift for an ant walk.
    #[arg(long, default_value_t = 0)]
    parent_shift: u32,
    /// Lease export (scan_input.json): scans every authorised nonce on the GPU.
    /// Repeatable; each file is scanned in order.
    #[arg(long, value_name = "PATH")]
    lease: Vec<PathBuf>,
    /// Leading nonces compared with the scalar oracle (admissible candidates
    /// are always compared as well).
    #[arg(long, default_value_t = 2)]
    verify_samples: usize,
    /// Directory where the best network is written (default: none).
    #[arg(long, value_name = "DIR")]
    ann_out: Option<PathBuf>,
    /// Anchor tick digest for an ant walk (hex, 32 bytes).
    #[arg(long, value_name = "HEX")]
    anchor: Option<String>,
    /// Frame shift limit.
    #[arg(long, default_value_t = scoring::SHIFT_CAP)]
    limit: u32,
    /// CUDA device index (repeatable; the first is used).
    #[arg(long, value_name = "INDEX")]
    gpu: Vec<usize>,
    /// Skip the scalar-oracle comparison (never do this before submitting).
    #[arg(long)]
    no_verify: bool,
    #[arg(long, default_value_t = scoring::ADVANCE_THRESHOLD)]
    advance_threshold: u32,
    #[arg(long, default_value_t = scoring::POPULATION as u32)]
    population: u32,
    #[arg(long, default_value_t = scoring::SOLUTION_THRESHOLD)]
    solution_threshold: u32,
    #[arg(long, default_value_t = scoring::SHIFT_CAP)]
    shift_limit: u32,
}

fn parse_engine(value: &str) -> Result<EngineKind, String> {
    EngineKind::from_str(value)
}

fn parse_device(value: &str) -> Result<DeviceMode, String> {
    DeviceMode::from_str(value)
}

fn engine_config(
    advance_threshold: u32,
    population: u32,
    solution_threshold: u32,
    shift_limit: u32,
) -> EngineConfig {
    EngineConfig {
        advance_threshold,
        population,
        solution_threshold,
        shift_limit,
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let has_command = cli.command.is_some();
    let interactive = !has_command
        && !cli.no_tui
        && (cli.tui || (std::io::stdin().is_terminal() && std::io::stdout().is_terminal()));
    if cli.tui && has_command {
        anyhow::bail!("--tui is only available in worker mode");
    }
    init_tracing(interactive)?;

    match cli.command {
        Some(Command::Selfcheck(args)) => {
            let (task, vectors) = resolve_paths(args.task, args.vectors, args.testdata)?;
            let options = selfcheck::Options {
                task,
                vectors,
                engine: args.engine,
                engine_config: EngineConfig {
                    advance_threshold: args.advance_threshold,
                    population: args.population,
                    solution_threshold: args.solution_threshold,
                    shift_limit: args.shift_limit,
                },
                rows: args.rows,
                all: args.all,
                chain: args.chain,
            };
            if !selfcheck::run(&options)? {
                std::process::exit(1);
            }
            Ok(())
        }
        Some(Command::Bench(args)) => {
            let (task, vectors) = resolve_paths(args.task, args.vectors, args.testdata)?;
            bench::run(&bench::Options {
                task,
                vectors,
                engine: args.engine,
                walks: args.walks,
                row: args.row,
                engine_config: EngineConfig {
                    advance_threshold: args.advance_threshold,
                    population: args.population,
                    solution_threshold: args.solution_threshold,
                    shift_limit: args.shift_limit,
                },
            })?;
            Ok(())
        }
        Some(Command::GpuBench(args)) => {
            let (task, vectors) = resolve_paths(args.task, args.vectors, args.testdata)?;
            let engine_config = engine_config(
                args.advance_threshold,
                args.population,
                args.solution_threshold,
                args.shift_limit,
            );
            let gpus = gpu_cmd::parse_gpus(&args.gpus)?;
            let ok = gpu_cmd::bench(&BenchOptions {
                task,
                vectors,
                engine_config,
                rows: args.rows,
                all: args.all,
                chain: args.chain,
                oracle: args.oracle_samples,
                gpus,
                walks: args.walks,
                rounds: args.rounds,
                bench_seed: args.bench_seed.as_deref().map(parse_hex32).transpose()?,
                bench_pubkey: args.bench_pubkey.as_deref().map(parse_hex32).transpose()?,
                batch: args.batch,
            })?;
            if !ok {
                std::process::exit(1);
            }
            Ok(())
        }
        Some(Command::GpuSearch(args)) => {
            // A lease export already carries its task data; the standalone
            // `--task` path is only needed when scoring raw nonces.
            let task = if args.lease.is_empty() {
                match (args.task, &args.testdata) {
                    (Some(task), _) => task,
                    (None, Some(dir)) => dir.join("bpp9000.task"),
                    (None, None) => match vectors::testdata_dir() {
                        Some(dir) => dir.join("bpp9000.task"),
                        None => anyhow::bail!("no task file: pass --task or --testdata"),
                    },
                }
            } else {
                std::path::PathBuf::from("bpp9000.task")
            };
            if args.lease.is_empty() && (args.seed.is_none() || args.pubkey.is_none()) {
                anyhow::bail!("--seed and --pubkey are required unless --lease is given");
            }
            let seed = args
                .seed
                .as_deref()
                .map(parse_hex32)
                .transpose()?
                .unwrap_or([0u8; 32]);
            let pubkey = args
                .pubkey
                .as_deref()
                .map(parse_hex32)
                .transpose()?
                .unwrap_or([0u8; 32]);
            let mut nonce_hex = args.nonces;
            if let Some(path) = &args.nonces_file {
                let text = std::fs::read_to_string(path)
                    .with_context(|| format!("cannot read {}", path.display()))?;
                nonce_hex.extend(
                    text.lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_string),
                );
            }
            let nonces = nonce_hex
                .iter()
                .map(|line| parse_hex32(line))
                .collect::<anyhow::Result<Vec<_>>>()?;
            let parent_hex = match (args.parent, &args.parent_file) {
                (Some(parent), _) => Some(parent),
                (None, Some(path)) => Some(
                    std::fs::read_to_string(path)
                        .with_context(|| format!("cannot read {}", path.display()))?
                        .trim()
                        .to_string(),
                ),
                (None, None) => None,
            };
            let parent = match parent_hex {
                Some(raw) => {
                    let bytes = hex::decode(raw.trim()).context("parent network must be hex")?;
                    if bytes.len() != scoring::ANN_BYTES {
                        anyhow::bail!(
                            "parent network must be {} bytes, got {}",
                            scoring::ANN_BYTES,
                            bytes.len()
                        );
                    }
                    Some((bytes, args.parent_shift))
                }
                None => None,
            };
            let anchor = args.anchor.as_deref().map(parse_hex32).transpose()?;
            let engine_config = engine_config(
                args.advance_threshold,
                args.population,
                args.solution_threshold,
                args.shift_limit,
            );
            let ok = gpu_cmd::search(&SearchOptions {
                task,
                seed,
                pubkey,
                nonces,
                parent,
                anchor,
                limit: args.limit,
                engine_config,
                gpus: if args.gpu.is_empty() {
                    vec![0]
                } else {
                    args.gpu
                },
                verify: !args.no_verify,
                leases: args.lease,
                verify_samples: args.verify_samples,
                ann_out: args.ann_out,
            })?;
            if !ok {
                std::process::exit(1);
            }
            Ok(())
        }
        None => {
            let name = cli.name.unwrap_or_else(default_name);
            let options = Options {
                gateway: cli.gateway,
                name,
                threads: cli
                    .threads
                    .map(usize::from)
                    .unwrap_or_else(runner::default_cpu_threads),
                once: cli.once,
                demo: cli.demo,
                websocket: cli.websocket,
                device: cli.device,
                gpus: cli.gpu,
            };
            if interactive {
                glyph_pool_miner::tui::run(options).await
            } else {
                runner::run(options).await
            }
        }
    }
}

fn init_tracing(interactive: bool) -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if interactive {
        let path = std::env::var("GLYPH_POOL_LOG_FILE")
            .unwrap_or_else(|_| "/tmp/glyph-pool-miner.log".to_string());
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("open TUI log file {path}"))?;
        let writer = move || file.try_clone().expect("clone TUI log file");
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(writer)
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init();
    }
    Ok(())
}

fn resolve_paths(
    task: Option<PathBuf>,
    vectors: Option<PathBuf>,
    testdata: Option<PathBuf>,
) -> anyhow::Result<(PathBuf, PathBuf)> {
    let dir = testdata.or_else(vectors::testdata_dir);
    let task = match (task, &dir) {
        (Some(task), _) => task,
        (None, Some(dir)) => dir.join("bpp9000.task"),
        (None, None) => anyhow::bail!("no task file: pass --task or --testdata"),
    };
    let vectors = match (vectors, &dir) {
        (Some(vectors), _) => vectors,
        (None, Some(dir)) => dir.join("gt_production.csv"),
        (None, None) => anyhow::bail!("no vectors: pass --vectors or --testdata"),
    };
    Ok((task, vectors))
}

fn default_name() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "glyph-pool-miner".to_string())
}
