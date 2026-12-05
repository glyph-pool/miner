//! `bench`: measure the scalar oracle against the AVX2 kernel.

use crate::scoring::{Engine, EngineConfig, EngineKind, avx2_available, avx512_available};
use crate::vectors::{self, Dataset};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::path::PathBuf;
use std::time::Instant;

pub struct Options {
    pub task: PathBuf,
    pub vectors: PathBuf,
    pub engine: String,
    pub walks: usize,
    pub row: usize,
    pub engine_config: EngineConfig,
}

fn rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

pub fn run(options: &Options) -> Result<bool> {
    let dataset = vectors::load(&options.vectors)?;
    let Dataset::Standalone(rows) = dataset else {
        bail!("bench expects standalone vectors (pubkey, nonce, miningseed, score)");
    };
    let row = rows
        .get(options.row)
        .with_context(|| format!("row {} is out of range", options.row))?;
    let walks = options.walks.max(1);

    let kinds: Vec<EngineKind> = match options.engine.as_str() {
        "both" => vec![EngineKind::Scalar, EngineKind::Avx2],
        "all" => vec![EngineKind::Scalar, EngineKind::Avx2, EngineKind::Avx512],
        "auto" => vec![EngineKind::Auto],
        "scalar" => vec![EngineKind::Scalar],
        "avx2" => vec![EngineKind::Avx2],
        "avx512" => vec![EngineKind::Avx512],
        other => bail!("unknown engine '{other}' (auto|scalar|avx2|both)"),
    };

    for kind in kinds {
        if kind == EngineKind::Avx2 && !avx2_available() {
            println!(
                "{}",
                json!({"engine": "avx2", "skipped": "cpu does not support avx2"})
            );
            continue;
        }
        if kind == EngineKind::Avx512 && !avx512_available() {
            eprintln!("avx512 unavailable; skipping");
            continue;
        }
        let init_started = Instant::now();
        let mut engine = Engine::new(row.seed, &options.task, kind, options.engine_config)?;
        let init_ms = init_started.elapsed().as_millis();

        let mut wall = std::time::Duration::ZERO;
        let mut ticks_before = 0u64;
        let mut last = None;
        for _ in 0..walks {
            let started = Instant::now();
            let scored = engine.score(&row.pubkey, &row.nonce)?;
            wall += started.elapsed();
            ticks_before = scored.ticks;
            last = Some(scored);
        }
        let scored = last.expect("walks >= 1");
        let steps = ticks_before.max(1);
        let seconds = wall.as_secs_f64();
        let ns_per_step = wall.as_nanos() as f64 / steps as f64;
        println!(
            "{}",
            json!({
                "engine": engine.kind().name(),
                "requested": kind.name(),
                "walks": walks,
                "init_ms": init_ms,
                "score": scored.error,
                "shift": scored.shift,
                "valid": scored.valid,
                "ticks": ticks_before,
                "ticks_per_walk": scored.ticks as f64 / walks as f64,
                "ns_per_step": ns_per_step,
                "wall_ms": wall.as_millis(),
                "ms_per_walk": wall.as_millis() as f64 / walks as f64,
                "walks_per_sec": walks as f64 / seconds,
                "rss_kib": rss_kib(),
                "advance_threshold": options.engine_config.advance_threshold,
                "population": options.engine_config.population,
                "solution_threshold": options.engine_config.solution_threshold,
                "shift_limit": options.engine_config.shift_limit,
                "pool_mib": 512,
                "concurrent_engines": 1,
            })
        );
    }
    Ok(true)
}
