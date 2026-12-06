use glyph_pool_miner::scoring::{Engine, EngineConfig, EngineKind, WINDOW_WIDTH};

fn hex32(path: &str) -> [u8; 32] {
    let bytes = hex::decode(std::fs::read_to_string(path).unwrap().trim()).unwrap();
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    out
}

fn targets_of(value: &serde_json::Value, field: &str, limit: u32) -> Vec<u8> {
    let raw = value[field].as_str().unwrap().trim();
    let decoded: Vec<u8> = if raw.len() >= WINDOW_WIDTH
        && raw.len() <= 2 * WINDOW_WIDTH
        && raw.bytes().all(|b| b == b'0' || b == b'1')
    {
        raw.bytes().map(|b| b - b'0').collect()
    } else {
        hex::decode(raw).unwrap()
    };
    decoded[..WINDOW_WIDTH + limit as usize].to_vec()
}

fn main() {
    let seed = hex32("/tmp/seed.hex");
    let cfg = EngineConfig {
        shift_limit: 87,
        ..EngineConfig::default()
    };
    let task: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string("/tmp/task92935643.json").unwrap()).unwrap();
    let targets = targets_of(&task, "targets", 87);
    let parent = hex::decode(
        std::fs::read_to_string("/tmp/parent4067.hex")
            .unwrap()
            .trim(),
    )
    .unwrap();
    let mut engine = Engine::from_targets(seed, &targets, EngineKind::Scalar, cfg).unwrap();
    println!(
        "recovered task: parent rating = {:?}",
        engine.parent_rating(&parent, 0, 87)
    );

    let live: serde_json::Value = serde_json::from_str(
        std::fs::read_to_string("/tmp/live_task.json")
            .unwrap()
            .trim(),
    )
    .unwrap();
    let sl = live["shift_limit"].as_u64().unwrap() as u32;
    let live_cfg = EngineConfig {
        shift_limit: sl,
        ..EngineConfig::default()
    };
    let live_targets = targets_of(&live, "targets", sl);
    let live_parent = hex::decode(live["parent_ann"].as_str().unwrap()).unwrap();
    let mut engine =
        Engine::from_targets(seed, &live_targets, EngineKind::Scalar, live_cfg).unwrap();
    println!(
        "live task (shift_limit={sl}): parent rating = {:?}, recorded score = {:?}",
        engine.parent_rating(&live_parent, 0, sl),
        live["parent_score"]
    );
}
