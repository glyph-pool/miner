use clap::{Parser, Subcommand};
use glyph_pool_miner::bench;
use glyph_pool_miner::runner::{self, Options};
use glyph_pool_miner::scoring::{self, EngineConfig, EngineKind};
use glyph_pool_miner::selfcheck;
use glyph_pool_miner::vectors;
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
    /// Requested worker thread count.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    threads: u16,
    /// Run exactly one lease pull cycle and exit.
    #[arg(long)]
    once: bool,
    /// Use the SHA-256 demo scorer instead of the bpp9000 kernel.
    #[arg(long)]
    demo: bool,
    /// Accepted for HiveOS compatibility; the current client is headless.
    #[arg(long, hide = true)]
    no_tui: bool,
    /// Use the authenticated WebSocket transport (default). Set
    /// `--websocket=false` for HTTP long-poll fallback.
    #[arg(long, env = "GLYPH_POOL_WEBSOCKET", default_value_t = true, action = clap::ArgAction::Set)]
    websocket: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Replay reference vectors through the native kernel.
    Selfcheck(SelfcheckArgs),
    /// Benchmark the scalar oracle against the AVX2 kernel.
    Bench(BenchArgs),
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

fn parse_engine(value: &str) -> Result<EngineKind, String> {
    EngineKind::from_str(value)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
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
        None => {
            let name = cli.name.unwrap_or_else(default_name);
            runner::run(Options {
                gateway: cli.gateway,
                name,
                threads: usize::from(cli.threads),
                once: cli.once,
                demo: cli.demo,
                websocket: cli.websocket,
            })
            .await
        }
    }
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
