//! GPP/1 fixture conformance: every published message decodes into its typed
//! payload, matches the JSON projection structurally, and re-encodes to the
//! published canonical bytes byte-for-byte.

use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use gpp_core::{
    Close, Credit, Difficulty, Envelope, Epoch, Hashrate, Hello, Job, JobCancel, MAX_FRAME_BYTES,
    PARENT_ANN_BYTES, Ping, Pong, SharePayload, Stats, Verdict, Welcome, decode_envelope,
    decode_payload, encode_envelope,
};
use rmpv::Value;

fn fixtures_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("PROTOCOL_FIXTURES") {
        return PathBuf::from(path);
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    for relative in ["../../../protocol/fixtures", "../../protocol/fixtures"] {
        let candidate = manifest.join(relative);
        if candidate.is_dir() {
            return candidate;
        }
    }
    manifest.join("../../../protocol/fixtures")
}

fn fixture_files() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(fixtures_dir())
        .expect("fixtures directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && path.file_name().is_some_and(|name| name != "index.json")
        })
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no fixtures found");
    files
}

fn from_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "odd hex length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("valid hex"))
        .collect()
}

fn value_to_json(value: &Value) -> Result<serde_json::Value, String> {
    Ok(match value {
        Value::Nil => serde_json::Value::Null,
        Value::Boolean(value) => serde_json::Value::Bool(*value),
        Value::Integer(integer) => {
            let value = integer
                .as_u64()
                .ok_or_else(|| "negative integer in fixture".to_owned())?;
            serde_json::Value::Number(value.into())
        }
        Value::F32(value) => serde_json::Number::from_f64(f64::from(*value))
            .map(serde_json::Value::Number)
            .ok_or_else(|| "non-finite float".to_owned())?,
        Value::F64(value) => serde_json::Number::from_f64(*value)
            .map(serde_json::Value::Number)
            .ok_or_else(|| "non-finite float".to_owned())?,
        Value::String(string) => serde_json::Value::String(
            string
                .as_str()
                .ok_or_else(|| "invalid UTF-8 string".to_owned())?
                .to_owned(),
        ),
        Value::Binary(bytes) => serde_json::Value::String(BASE64.encode(bytes)),
        Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(value_to_json).collect::<Result<_, _>>()?)
        }
        Value::Map(entries) => {
            let mut map = serde_json::Map::new();
            for (key, item) in entries {
                let key = key
                    .as_str()
                    .ok_or_else(|| "non-string map key".to_owned())?;
                map.insert(key.to_owned(), value_to_json(item)?);
            }
            serde_json::Value::Object(map)
        }
        Value::Ext(_, _) => return Err("ext type in fixture".to_owned()),
    })
}

fn decode_typed(kind: &str, payload: &Value) {
    match kind {
        "hello" => {
            let hello: Hello = decode_payload(payload).expect("hello payload");
            assert!(!hello.auth.rig_token.is_empty());
            assert!(hello.capabilities.iter().any(|cap| cap == "gpp/resume-1"));
        }
        "welcome" => {
            let welcome: Welcome = decode_payload(payload).expect("welcome payload");
            assert_eq!(welcome.limits.max_frame_bytes as usize, MAX_FRAME_BYTES);
            assert!(welcome.heartbeat.timeout_ms >= welcome.heartbeat.interval_ms * 2);
        }
        "epoch" => {
            let epoch: Epoch = decode_payload(payload).expect("epoch payload");
            assert!(epoch.ends_at > epoch.starts_at);
            assert!(!epoch.phase.is_empty());
        }
        "job" => {
            let job: Job = decode_payload(payload).expect("job payload");
            assert_eq!(job.parent.ann.len(), PARENT_ANN_BYTES);
            assert!(job.deadline > job.issued_at);
            assert_eq!(job.algorithm.id, "bpp9000");
            assert_eq!(job.nonce.max, "18446744073709551615");
        }
        "job_cancel" => {
            decode_payload::<JobCancel>(payload).expect("job_cancel payload");
        }
        "difficulty" => {
            decode_payload::<Difficulty>(payload).expect("difficulty payload");
        }
        "share" => {
            let share: SharePayload = decode_payload(payload).expect("share payload");
            assert_eq!(share.solution.len(), 32);
        }
        "verdict" => {
            let verdict: Verdict = decode_payload(payload).expect("verdict payload");
            assert!(verdict.status == "accepted" || verdict.reason_code.is_some());
            if verdict.status == "accepted" && verdict.stage == "provider" {
                assert!(verdict.shift.is_some());
            }
        }
        "hashrate" => {
            let hashrate: Hashrate = decode_payload(payload).expect("hashrate payload");
            assert!(hashrate.window_ms > 0);
            assert!(hashrate.devices.len() <= 16);
        }
        "credit" => {
            decode_payload::<Credit>(payload).expect("credit payload");
        }
        "stats" => {
            let stats: Stats = decode_payload(payload).expect("stats payload");
            assert!(stats.raw.as_map().is_some());
        }
        "ping" => {
            decode_payload::<Ping>(payload).expect("ping payload");
        }
        "pong" => {
            let _pong: Pong = decode_payload(payload).expect("pong payload");
        }
        "close" => {
            let close: Close = decode_payload(payload).expect("close payload");
            assert!(!close.reason.is_empty());
        }
        "error" => {
            assert!(payload.as_map().is_some());
        }
        other => panic!("fixture has unknown message type {other}"),
    }
}

#[test]
fn fixtures_decode_and_reencode_canonically() {
    let mut checked = 0usize;
    for path in fixture_files() {
        let text = fs::read_to_string(&path).expect("fixture file");
        let fixture: serde_json::Value = serde_json::from_str(&text).expect("fixture json");
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let messages = fixture["messages"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: messages array"));
        for message in messages {
            let expected = &message["message"];
            let hex = message["msgpack"]["hex"]
                .as_str()
                .unwrap_or_else(|| panic!("{name}: msgpack.hex"));
            let bytes = from_hex(hex);
            let declared = message["msgpack"]["bytes"].as_u64().unwrap_or(0) as usize;
            assert_eq!(bytes.len(), declared, "{name}: msgpack.bytes");

            let envelope: Envelope =
                decode_envelope(&bytes).unwrap_or_else(|error| panic!("{name}: {error}"));

            assert_eq!(envelope.version, 1, "{name}: envelope version");
            assert_eq!(
                envelope.kind,
                expected["type"].as_str().unwrap(),
                "{name}: envelope type"
            );
            assert_eq!(
                envelope.id,
                expected["id"].as_str().unwrap(),
                "{name}: envelope id"
            );
            assert_eq!(
                serde_json::Value::Number(envelope.timestamp.into()),
                expected["ts"],
                "{name}: envelope ts"
            );

            let projection = value_to_json(&envelope.payload).expect("json projection");
            assert_eq!(
                projection, expected["payload"],
                "{name}: payload JSON projection mismatch"
            );

            decode_typed(&envelope.kind, &envelope.payload);

            let encoded = encode_envelope(&envelope)
                .unwrap_or_else(|error| panic!("{name}: encode failed: {error}"));
            assert_eq!(
                encoded, bytes,
                "{name}: canonical re-encode differs for {}",
                envelope.kind
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 20,
        "expected the full fixture set, checked {checked}"
    );
}

#[test]
fn job_ann_is_the_production_length() {
    let path = fixtures_dir().join("job.json");
    let fixture: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let hex = fixture["messages"][0]["msgpack"]["hex"].as_str().unwrap();
    let bytes = from_hex(hex);
    let envelope = decode_envelope(&bytes).unwrap();
    let job: Job = decode_payload(&envelope.payload).unwrap();
    assert_eq!(job.parent.ann.len(), 34_816);
    assert_eq!(job.parent.shift, Some(4));
    assert_eq!(job.seed.len(), 32);
    assert_eq!(job.anchor.digest.len(), 32);
    assert_eq!(job.task.size_bytes, 1_048_576);
    assert_eq!(job.walk, None, "the legacy fixture carries no walk recipe");
}

#[test]
fn walk_fixture_decodes_the_recipe_and_keeps_the_legacy_job_valid() {
    let path = fixtures_dir().join("job-walk.json");
    let fixture: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let hex = fixture["messages"][0]["msgpack"]["hex"].as_str().unwrap();
    let envelope = decode_envelope(&from_hex(hex)).unwrap();
    let job: Job = decode_payload(&envelope.payload).unwrap();
    let walk = job.walk.expect("walk recipe");
    assert_eq!(walk.salt, 9_000_000_000_000_000);
    assert_eq!(walk.arms.len(), 4);
    assert_eq!(walk.arms[0].l, 10);
    assert_eq!(walk.arms[0].k, 36);
    assert_eq!(walk.arms[0].weight, 50);
    assert_eq!(walk.cut.as_deref(), Some(&[1, 9][..]));
    assert_eq!(walk.cut_steps, Some(4));
    assert_eq!(job.parent.ann.len(), 34_816);
}

#[test]
fn envelope_profile_violations_are_rejected() {
    // unknown type
    let unknown = Value::Map(vec![
        (Value::from("v"), Value::from(1u64)),
        (Value::from("type"), Value::from("nope")),
        (Value::from("id"), Value::from("01KC1C98W00000000000000001")),
        (Value::from("ts"), Value::from(0u64)),
        (Value::from("payload"), Value::Map(vec![])),
    ]);
    let bytes = gpp_core::encode_message_pack(&unknown).unwrap();
    assert_eq!(
        decode_envelope(&bytes).unwrap_err().code,
        "protocol.unknown_type"
    );

    // wrong major
    let wrong = Value::Map(vec![
        (Value::from("v"), Value::from(2u64)),
        (Value::from("type"), Value::from("ping")),
        (Value::from("id"), Value::from("01KC1C98W00000000000000001")),
        (Value::from("ts"), Value::from(0u64)),
        (Value::from("payload"), Value::Map(vec![])),
    ]);
    let bytes = gpp_core::encode_message_pack(&wrong).unwrap();
    assert_eq!(
        decode_envelope(&bytes).unwrap_err().code,
        "protocol.version"
    );
}

#[test]
fn negative_transport_vectors_are_rejected() {
    // float in a payload
    let float = [
        0x85, 0xa1, b'v', 0x01, 0xa4, b't', b'y', b'p', b'e', 0xa4, b'p', b'i', b'n', b'g', 0xa2,
        b'i', b'd', 0xb2, b'0', b'1', b'K', b'C', b'1', b'C', b'9', b'8', b'W', b'0', b'0', b'0',
        b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'1', 0xa2,
        b't', b's', 0x00, 0xa7, b'p', b'a', b'y', b'l', b'o', b'a', b'd', 0x81, 0xa5, b'n', b'o',
        b'n', b'c', b'e', 0xcb, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let error = decode_envelope(&float).unwrap_err();
    assert_eq!(error.code, "protocol.decode");

    // duplicate map keys
    let duplicate = [0x82, 0xa1, b'a', 0x01, 0xa1, b'a', 0x02];
    assert_eq!(
        decode_envelope(&duplicate).unwrap_err().code,
        "protocol.decode"
    );

    // negative integer
    assert_eq!(
        decode_envelope(&[0xff]).unwrap_err().code,
        "protocol.decode"
    );

    // ext type
    assert_eq!(
        decode_envelope(&[0xd4, 0x01, 0x00]).unwrap_err().code,
        "protocol.decode"
    );

    // trailing bytes after one envelope
    let ping = [
        0x85, 0xa1, b'v', 0x01, 0xa4, b't', b'y', b'p', b'e', 0xa4, b'p', b'i', b'n', b'g', 0xa2,
        b'i', b'd', 0xb2, b'0', b'1', b'K', b'C', b'1', b'C', b'9', b'8', b'W', b'0', b'0', b'0',
        b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'0', b'1', 0xa2,
        b't', b's', 0x00, 0xa7, b'p', b'a', b'y', b'l', b'o', b'a', b'd', 0x81, 0xa5, b'n', b'o',
        b'n', b'c', b'e', 0x01, 0x00,
    ];
    assert_eq!(decode_envelope(&ping).unwrap_err().code, "protocol.decode");

    // oversized frame
    let oversized = vec![0x00; MAX_FRAME_BYTES + 1];
    assert_eq!(
        decode_envelope(&oversized).unwrap_err().code,
        "transport.frame_too_large"
    );

    // empty frame
    assert_eq!(decode_envelope(&[]).unwrap_err().code, "protocol.decode");
}
