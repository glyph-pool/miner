//! `selfcheck`: replay reference vectors through the native engine.
//!
//! Besides `(score, shift)`, every ant row gates on `childAnnHash`, i.e. the
//! full best ANN bytes. A walk that reaches the right rating but keeps a
//! different network fails the check.

use crate::scoring::{Engine, EngineConfig, EngineKind, Scored, ann_digest};
use crate::vectors::{self, AntChain, Dataset, StandaloneRow};
use anyhow::{Context, Result, bail};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub struct Options {
    pub task: PathBuf,
    pub vectors: PathBuf,
    pub engine: EngineKind,
    pub engine_config: EngineConfig,
    /// Standalone rows or ant chains to replay.
    pub rows: usize,
    /// Replay every row instead of `rows`.
    pub all: bool,
    /// Restrict ant replay to one chain id.
    pub chain: Option<u32>,
}

/// The node hashes the whole network: `childAnnHash` is the first four K12(ANN)
/// bytes read as a little-endian `u32` (the CSV stores that value's hex).
pub fn child_hash_matches(ann: &[u8], expected: u32) -> bool {
    let digest = ann_digest(ann);
    u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]) == expected
}

fn score_matches(scored: &Scored, expected_score: u32, expected_shift: Option<u32>) -> bool {
    let shift_ok = expected_shift.is_none_or(|shift| scored.shift == shift);
    scored.valid && scored.error == expected_score && shift_ok
}

fn vectors_hash(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => hex::encode(Sha256::digest(&bytes)),
        Err(_) => String::new(),
    }
}

pub fn run(options: &Options) -> Result<bool> {
    let dataset = vectors::load(&options.vectors)?;
    let vector_hash = vectors_hash(&options.vectors);
    let started = Instant::now();
    let mut checked = 0usize;
    let expected: usize;
    let mut mismatches = 0usize;
    match &dataset {
        Dataset::Standalone(rows) => {
            let selected: Vec<&StandaloneRow> = if options.all {
                rows.iter().collect()
            } else {
                rows.iter().take(options.rows.max(1)).collect()
            };
            if selected.is_empty() {
                bail!("no standalone rows selected");
            }
            expected = selected.len();
            // One pool at a time: the vectors are batched by seed, and a cache
            // of every seed would hold 512 MiB per distinct seed.
            let mut engine_cache: Option<([u8; 32], Engine)> = None;
            for row in selected {
                let engine = match &mut engine_cache {
                    Some((seed, engine)) if *seed == row.seed => engine,
                    slot => {
                        *slot = Some((
                            row.seed,
                            new_engine(
                                row.seed,
                                &options.task,
                                options.engine,
                                options.engine_config,
                            )?,
                        ));
                        &mut slot.as_mut().expect("engine was just stored").1
                    }
                };
                let row_started = Instant::now();
                let scored = engine.score(&row.pubkey, &row.nonce)?;
                let matches = score_matches(&scored, row.score, row.shift);
                checked += 1;
                if !matches {
                    mismatches += 1;
                }
                println!(
                    "{}",
                    json!({
                        "kind": "standalone",
                        "engine": engine.kind().name(),
                        "expected_score": row.score,
                        "score": scored.error,
                        "valid": scored.valid,
                        "expected_shift": row.shift,
                        "shift": scored.shift,
                        "match": matches,
                        "ms": row_started.elapsed().as_millis(),
                    })
                );
            }
        }
        Dataset::Ant(chains) => {
            let selected: Vec<&AntChain> = match options.chain {
                Some(id) => chains.iter().filter(|chain| chain.id == id).collect(),
                None if options.all => chains.iter().collect(),
                None => chains.iter().take(options.rows.max(1)).collect(),
            };
            if selected.is_empty() {
                bail!("no ant chain matched the selection");
            }
            expected = selected.iter().map(|chain| chain.nodes.len()).sum();
            let mut engine: Option<([u8; 32], Engine)> = None;
            for chain in selected {
                let seed = chain
                    .nodes
                    .first()
                    .map(|node| node.seed)
                    .context("ant chain has no nodes")?;
                let engine = match &mut engine {
                    Some((current, engine)) if *current == seed => engine,
                    slot => {
                        *slot = Some((
                            seed,
                            new_engine(seed, &options.task, options.engine, options.engine_config)?,
                        ));
                        &mut slot.as_mut().expect("just assigned").1
                    }
                };
                let pubkey = chain.nodes[0].pubkey;
                let mut parent_ann = engine.root_ann(&pubkey);
                let mut parent_shift = 0u32;
                for node in &chain.nodes {
                    let node_started = Instant::now();
                    let scored = engine.score_from_parent(
                        &parent_ann,
                        parent_shift,
                        &node.pubkey,
                        &node.nonce,
                        &node.anchor,
                        options.engine_config.shift_limit,
                    )?;
                    // A missing hash cannot vouch for the ANN. Ant vectors are
                    // fail-closed: no expected hash means the row fails.
                    let child_ok = node
                        .child_hash
                        .map(|expected| child_hash_matches(&scored.ann, expected))
                        .unwrap_or(false);
                    let matches = score_matches(&scored, node.score, node.shift) && child_ok;
                    checked += 1;
                    if !matches {
                        mismatches += 1;
                    }
                    println!(
                        "{}",
                        json!({
                            "kind": "ant",
                            "engine": engine.kind().name(),
                            "chain": chain.id,
                            "depth": node.depth,
                            "parent_shift": parent_shift,
                            "expected_score": node.score,
                            "score": scored.error,
                            "valid": scored.valid,
                            "expected_shift": node.shift,
                            "shift": scored.shift,
                            "child_hash": node.child_hash.map(|hash| format!("{hash:08x}")),
                            "child_hash_match": child_ok,
                            "match": matches,
                            "ms": node_started.elapsed().as_millis(),
                        })
                    );
                    parent_ann = scored.ann;
                    parent_shift = scored.shift;
                }
            }
        }
    }

    let ok = mismatches == 0;
    println!(
        "{}",
        json!({
            "check": "selfcheck",
            "dataset": dataset.label(),
            "engine": options.engine.name(),
            "engine_config": {
                "advance_threshold": options.engine_config.advance_threshold,
                "population": options.engine_config.population,
                "solution_threshold": options.engine_config.solution_threshold,
                "shift_limit": options.engine_config.shift_limit,
            },
            "vectors_sha256": vector_hash,
            "rows": expected,
            "checked": checked,
            "mismatches": mismatches,
            "ok": ok,
            "wall_ms": started.elapsed().as_millis(),
        })
    );
    Ok(ok)
}

fn new_engine(
    seed: [u8; 32],
    task: &Path,
    kind: EngineKind,
    config: EngineConfig,
) -> Result<Engine> {
    Engine::new(seed, task, kind, config)
}

#[cfg(test)]
mod tests {
    use super::child_hash_matches;
    use crate::scoring::{ANN_BYTES, ann_digest};

    #[test]
    fn a_single_ann_byte_change_fails_the_hash_gate() {
        // A zero network with one byte flipped stands in for a tie-break that
        // produced the right rating but a different network.
        let mut ann = vec![0u8; ANN_BYTES];
        let digest = ann_digest(&ann);
        let expected = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
        assert!(child_hash_matches(&ann, expected));

        ann[0] = 1;
        assert!(
            !child_hash_matches(&ann, expected),
            "one changed ANN byte must invalidate childAnnHash"
        );
    }
}
