use clap::Parser;
use glyph_pool_miner::runner::{self, Options};
use tracing_subscriber::EnvFilter;

/// Glyph Pool worker client (demo scaffold; not the bpp9000 scorer).
#[derive(Debug, Parser)]
#[command(name = "glyph-pool-miner", version, about)]
struct Cli {
    /// Gateway base URL. [env: GLYPH_POOL_GATEWAY]
    #[arg(long, env = "GLYPH_POOL_GATEWAY", value_name = "URL")]
    gateway: Option<String>,
    /// Worker name shown at registration. Defaults to $HOSTNAME.
    #[arg(long, value_name = "NAME")]
    name: Option<String>,
    /// Requested worker thread count (the demo submits sequentially).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..))]
    threads: u16,
    /// Run exactly one lease pull cycle and exit.
    #[arg(long)]
    once: bool,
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
    let name = cli.name.unwrap_or_else(default_name);

    runner::run(Options {
        gateway: cli.gateway,
        name,
        threads: usize::from(cli.threads),
        once: cli.once,
    })
    .await
}

fn default_name() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "glyph-pool-miner".to_string())
}
