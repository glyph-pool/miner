//! CUDA parity gate: every GPU walk is compared byte-for-byte with the scalar
//! oracle (score, shift, full ANN). Skipped when the reference vectors or a
//! CUDA device are absent, so a CPU-only CI stays green.
#![cfg(feature = "cuda")]

use glyph_pool_miner::gpu::Gpu;
use glyph_pool_miner::gpu_cmd::{job_for_parent, job_for_root};
use glyph_pool_miner::scoring::{Engine, EngineConfig, EngineKind, ann_digest};
use glyph_pool_miner::vectors::{self, Dataset};
use std::path::PathBuf;

fn testdata() -> Option<PathBuf> {
    let dir = vectors::testdata_dir();
    if dir.is_none() {
        eprintln!("skip: reference vectors not present");
    }
    dir
}

fn device() -> Option<usize> {
    match glyph_pool_miner::gpu::probe() {
        Ok(devices) if !devices.is_empty() => Some(devices[0].index),
        Ok(_) => {
            eprintln!("skip: no CUDA device present");
            None
        }
        Err(reason) => {
            eprintln!("skip: CUDA unavailable: {reason}");
            None
        }
    }
}

fn child_hash(ann: &[u8]) -> u32 {
    let digest = ann_digest(ann);
    u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
}

#[test]
fn root_child_walk_matches_the_scalar_oracle() {
    let (Some(dir), Some(device)) = (testdata(), device()) else {
        return;
    };
    let dataset = vectors::load(&dir.join("gt_production.csv")).expect("standalone vectors");
    let Dataset::Standalone(rows) = dataset else {
        panic!("expected standalone vectors");
    };
    let row = rows.first().expect("at least one row");
    let config = EngineConfig::default();
    let mut engine = Engine::new(
        row.seed,
        &dir.join("bpp9000.task"),
        EngineKind::Scalar,
        config,
    )
    .expect("scalar engine");
    let targets = engine.targets();
    let (control, output) = engine.control_output();
    let job = job_for_root(&mut engine, &config, &row.pubkey, &row.nonce).expect("job");
    let mut gpu = Gpu::open(device).expect("cuda device");
    let out = &gpu
        .run(
            &targets,
            control,
            output,
            config.advance_threshold,
            std::slice::from_ref(&job),
        )
        .expect("gpu walk")[0];
    let scored = engine.score(&row.pubkey, &row.nonce).expect("oracle walk");

    assert_eq!(out.error, scored.error, "score mismatch");
    assert_eq!(out.shift, scored.shift, "shift mismatch");
    assert_eq!(out.ann, scored.ann, "best network mismatch");
    assert_eq!(out.error, row.score, "golden score mismatch");
}

#[test]
fn parent_child_walk_matches_the_scalar_oracle() {
    let (Some(dir), Some(device)) = (testdata(), device()) else {
        return;
    };
    let dataset = vectors::load(&dir.join("gt_ant_production.csv")).expect("ant vectors");
    let Dataset::Ant(chains) = dataset else {
        panic!("expected ant vectors");
    };
    let chain = chains
        .iter()
        .find(|chain| chain.nodes.first().is_some_and(|node| node.depth == 0))
        .expect("a chain with a depth-0 node");
    let node = &chain.nodes[0];
    let config = EngineConfig::default();
    let mut engine = Engine::new(
        node.seed,
        &dir.join("bpp9000.task"),
        EngineKind::Scalar,
        config,
    )
    .expect("scalar engine");
    let targets = engine.targets();
    let (control, output) = engine.control_output();
    let parent = engine.root_ann(&node.pubkey);
    let job = job_for_parent(
        &mut engine,
        &parent,
        0,
        config.shift_limit,
        &node.pubkey,
        &node.nonce,
        &node.anchor,
    )
    .expect("job");
    let mut gpu = Gpu::open(device).expect("cuda device");
    let out = &gpu
        .run(
            &targets,
            control,
            output,
            config.advance_threshold,
            std::slice::from_ref(&job),
        )
        .expect("gpu walk")[0];
    let scored = engine
        .score_from_parent(
            &parent,
            0,
            &node.pubkey,
            &node.nonce,
            &node.anchor,
            config.shift_limit,
        )
        .expect("oracle walk");

    assert_eq!(out.error, scored.error, "score mismatch");
    assert_eq!(out.shift, scored.shift, "shift mismatch");
    assert_eq!(out.ann, scored.ann, "best network mismatch");
    assert_eq!(
        child_hash(&out.ann),
        node.child_hash.expect("golden child hash"),
        "childAnnHash mismatch"
    );
}
