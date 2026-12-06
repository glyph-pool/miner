use glyph_pool_miner::scoring::{ANN_BYTES, Engine, EngineConfig, EngineKind, ann_digest};
use std::path::Path;

fn hex32(path: &str) -> [u8; 32] {
    let raw = std::fs::read_to_string(path).unwrap();
    let bytes = hex::decode(raw.trim()).unwrap();
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    out
}

fn main() {
    let seed = hex32("/tmp/seed.hex");
    let pubkey = hex32("/tmp/pubkey.hex");
    let nonce = hex32("/tmp/nonce.hex");
    let anchor = hex32("/tmp/anchor.hex");
    let parent = hex::decode(
        std::fs::read_to_string("/tmp/parent4067.hex")
            .unwrap()
            .trim(),
    )
    .unwrap();
    assert_eq!(parent.len(), ANN_BYTES);
    let recovered = hex::decode(
        std::fs::read_to_string("/tmp/ann4067_recovered.hex")
            .unwrap()
            .trim(),
    )
    .unwrap();

    let task: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string("/tmp/task92935643.json").unwrap()).unwrap();
    let shift_limit = task["shiftLimit"].as_u64().unwrap() as u32;
    let bits = task["targets"].as_str().unwrap();
    let targets: Vec<u8> = bits.bytes().map(|b| b - b'0').collect();
    let required = glyph_pool_miner::scoring::WINDOW_WIDTH + shift_limit as usize;
    let targets = &targets[..required];

    let base = EngineConfig {
        advance_threshold: 3504,
        population: 1024,
        solution_threshold: 4350,
        shift_limit,
    };
    for parent_shift in [0u32, 7] {
        for limit in [87u32, 168] {
            let mut engine = Engine::from_targets(seed, targets, EngineKind::Scalar, base).unwrap();
            let scored = engine
                .score_from_parent(&parent, parent_shift, &pubkey, &nonce, &anchor, limit)
                .unwrap();
            let digest = ann_digest(&scored.ann);
            let child = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
            println!(
                "scalar parent_shift={parent_shift} limit={limit}: error={} shift={} valid={} ticks={} child={:08x} ann_eq_recovered={}",
                scored.error,
                scored.shift,
                scored.valid,
                scored.ticks,
                child,
                scored.ann == recovered
            );
        }
    }

    // Root walk for reference.
    let mut engine = Engine::from_targets(seed, targets, EngineKind::Scalar, base).unwrap();
    let scored = engine.score(&pubkey, &nonce).unwrap();
    let digest = ann_digest(&scored.ann);
    println!(
        "scalar root: error={} shift={} valid={} child={:08x}",
        scored.error,
        scored.shift,
        scored.valid,
        u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
    );
    // L/K sensitivity: the recovered nonce carries L=1 (nonce[1]&0xf) and
    // K=1 (nonce[2]). Flip each byte and require a different network so a
    // reader that ignores either field cannot reproduce 4067.
    for (label, tweaked) in [
        ("L=2,K=1", {
            let mut n = nonce;
            n[1] = (n[1] & 0xf0) | 2;
            n
        }),
        ("L=1,K=0", {
            let mut n = nonce;
            n[2] = 0;
            n
        }),
    ] {
        let mut engine = Engine::from_targets(seed, targets, EngineKind::Scalar, base).unwrap();
        let scored = engine
            .score_from_parent(&parent, 0, &pubkey, &tweaked, &anchor, shift_limit)
            .unwrap();
        println!(
            "scalar {label}: error={} shift={} ann_eq_recovered={}",
            scored.error,
            scored.shift,
            scored.ann == recovered
        );
    }

    // Re-rate the recorded parent on this task: the verifier's second gate.
    {
        let mut engine = Engine::from_targets(seed, targets, EngineKind::Scalar, base).unwrap();
        let (error, shift) = engine.parent_rating(&parent, 0, shift_limit).unwrap();
        println!("parent re-rated on task: error={error} shift={shift} (recorded 4101/0)");
    }

    // The same question on the live lease the miner is executing now.
    if let Ok(raw) = std::fs::read_to_string("/tmp/live_task.json") {
        let live: serde_json::Value = serde_json::from_str(raw.trim()).unwrap();
        let sl = live["shift_limit"].as_u64().unwrap() as u32;
        let raw_targets = live["targets"].as_str().unwrap().trim();
        let live_targets: Vec<u8> = if raw_targets.len() >= glyph_pool_miner::scoring::WINDOW_WIDTH
            && raw_targets.len() <= 2 * glyph_pool_miner::scoring::WINDOW_WIDTH
            && raw_targets.bytes().all(|b| b == b'0' || b == b'1')
        {
            raw_targets.bytes().map(|b| b - b'0').collect()
        } else {
            hex::decode(raw_targets).unwrap()
        };
        let required = glyph_pool_miner::scoring::WINDOW_WIDTH + sl as usize;
        let live_ann = hex::decode(live["parent_ann"].as_str().unwrap()).unwrap();
        let live_cfg = EngineConfig {
            shift_limit: sl,
            ..base
        };
        let mut engine = Engine::from_targets(
            seed,
            &live_targets[..required],
            EngineKind::Scalar,
            live_cfg,
        )
        .unwrap();
        let (error, shift) = engine.parent_rating(&live_ann, 0, sl).unwrap();
        println!(
            "live parent re-rated on child task: error={error} shift={shift} (recorded {}/0)",
            live["parent_score"].as_u64().unwrap()
        );
    }

    // Kernel selection must not change the recovered walk.
    for kind in [
        EngineKind::Scalar,
        EngineKind::Avx2,
        EngineKind::Avx512,
        EngineKind::Auto,
    ] {
        let mut engine = Engine::from_targets(seed, targets, kind, base).unwrap();
        let scored = engine
            .score_from_parent(&parent, 0, &pubkey, &nonce, &anchor, shift_limit)
            .unwrap();
        let digest = ann_digest(&scored.ann);
        println!(
            "scalar-kind {:?} ({}) parent_shift=0 limit={shift_limit}: error={} shift={} ann_eq_recovered={} child={:08x}",
            kind,
            engine.kind().name(),
            scored.error,
            scored.shift,
            scored.ann == recovered,
            u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
        );
    }

    #[cfg(feature = "cuda")]
    if std::env::var("REPRO_GPU").is_ok() {
        use glyph_pool_miner::gpu::Gpu;
        use glyph_pool_miner::gpu_cmd::job_for_parent;
        let mut engine = Engine::from_targets(seed, targets, EngineKind::Scalar, base).unwrap();
        let engine_targets = engine.targets();
        let (control, output) = engine.control_output();
        let job = job_for_parent(
            &mut engine,
            &parent,
            0,
            shift_limit,
            &pubkey,
            &nonce,
            &anchor,
        )
        .unwrap();
        let mut gpu = Gpu::open(0).unwrap();
        let out = &gpu
            .run(
                &engine_targets,
                control,
                output,
                base.advance_threshold,
                std::slice::from_ref(&job),
            )
            .unwrap()[0];
        let scored = engine
            .score_from_parent(&parent, 0, &pubkey, &nonce, &anchor, shift_limit)
            .unwrap();
        let digest = ann_digest(&out.ann);
        println!(
            "gpu: error={} shift={} valid={} ticks={} child={:08x} ann_eq_scalar={} ann_eq_recovered={}",
            out.error,
            out.shift,
            out.valid,
            out.ticks,
            u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]),
            out.ann == scored.ann,
            out.ann == recovered
        );
        assert_eq!(out.error, scored.error, "error parity");
        assert_eq!(out.shift, scored.shift, "shift parity");
        assert_eq!(out.valid, scored.valid, "validity parity");
        assert_eq!(out.ann, scored.ann, "ANN parity");
    }
    let _ = Path::new("");
}
