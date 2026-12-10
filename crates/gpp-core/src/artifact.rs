//! Task artifact decoding.
//!
//! Task artifacts are content-addressed bundles published by the pool. The
//! canonical bundle is a JSON or MessagePack map with `targets` (`bin`, a trit
//! string, base64, or a trit array), `shiftLimit`, and optional identity and
//! context fields. Raw target bytes are accepted only when every byte is a trit
//! or ASCII `0..=2`; any length above the 8760-trit frame window is the shift
//! limit.

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::codec::{DEFAULT_LIMITS, MessagePackLimits, decode_message_pack};
use crate::error::Error;
use crate::message::{MAX_TARGET_LENGTH, TASK_WINDOW_WIDTH};

const MAX_SHIFT_LIMIT: u8 = 168;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactSource {
    Json,
    MsgPack,
    Raw,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskArtifact {
    pub targets: Vec<u8>,
    pub shift_limit: u8,
    /// Epoch mining seed (provider `spectrumDigest`) for the scorer context.
    pub mining_seed: Option<[u8; 32]>,
    pub public_key: Option<[u8; 32]>,
    pub epoch: Option<u64>,
    pub source: ArtifactSource,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new("artifact.invalid", message).with_category(crate::error::Category::Internal)
}

#[derive(Clone, Debug)]
#[allow(dead_code)] // full decoded artifact value space; only used slots are consumed
enum Field {
    Null,
    Bool(bool),
    UInt(u64),
    Int(i64),
    Float(f64),
    String(String),
    Bytes(Vec<u8>),
    Array(Vec<Field>),
    Record(BTreeMap<String, Field>),
}

impl Field {
    fn from_json(value: serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Field::Null,
            serde_json::Value::Bool(value) => Field::Bool(value),
            serde_json::Value::Number(number) => {
                if let Some(value) = number.as_u64() {
                    Field::UInt(value)
                } else if let Some(value) = number.as_i64() {
                    Field::Int(value)
                } else {
                    Field::Float(number.as_f64().unwrap_or(f64::NAN))
                }
            }
            serde_json::Value::String(value) => Field::String(value),
            serde_json::Value::Array(items) => {
                Field::Array(items.into_iter().map(Field::from_json).collect())
            }
            serde_json::Value::Object(entries) => Field::Record(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, Field::from_json(value)))
                    .collect(),
            ),
        }
    }

    fn from_msgpack(value: rmpv::Value) -> Self {
        match value {
            rmpv::Value::Nil => Field::Null,
            rmpv::Value::Boolean(value) => Field::Bool(value),
            rmpv::Value::Integer(integer) => match integer.as_u64() {
                Some(value) => Field::UInt(value),
                None => Field::Int(integer.as_i64().unwrap_or(0)),
            },
            rmpv::Value::F32(value) => Field::Float(f64::from(value)),
            rmpv::Value::F64(value) => Field::Float(value),
            rmpv::Value::String(value) => Field::String(value.into_str().unwrap_or_default()),
            rmpv::Value::Binary(bytes) => Field::Bytes(bytes),
            rmpv::Value::Array(items) => {
                Field::Array(items.into_iter().map(Field::from_msgpack).collect())
            }
            rmpv::Value::Map(entries) => {
                let mut record = BTreeMap::new();
                for (key, value) in entries {
                    let key = key.as_str().map(str::to_owned).unwrap_or_default();
                    record.insert(key, Field::from_msgpack(value));
                }
                Field::Record(record)
            }
            rmpv::Value::Ext(_, _) => Field::Null,
        }
    }
}

fn record_of(field: Field) -> Result<BTreeMap<String, Field>, Error> {
    match field {
        Field::Record(record) => Ok(record),
        _ => Err(invalid("task artifact must be a map or raw target bytes")),
    }
}

fn decode_base64(value: &str, field: &str) -> Result<Vec<u8>, Error> {
    let compact: String = value.chars().filter(|ch| !ch.is_whitespace()).collect();
    if compact.is_empty() {
        return Err(invalid(format!("{field} is not canonical base64")));
    }
    let bytes = BASE64
        .decode(compact.as_bytes())
        .map_err(|_| invalid(format!("{field} is not canonical base64")))?;
    if BASE64.encode(&bytes) != compact {
        return Err(invalid(format!("{field} is not canonical base64")));
    }
    Ok(bytes)
}

fn trit_string(value: &str) -> Option<Vec<u8>> {
    let bytes = value.as_bytes();
    if bytes.len() < TASK_WINDOW_WIDTH {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    for byte in bytes {
        if !(0x30..=0x32).contains(byte) {
            return None;
        }
        out.push(byte - 0x30);
    }
    Some(out)
}

fn targets_from(value: &Field, field: &str) -> Result<Vec<u8>, Error> {
    match value {
        Field::Bytes(bytes) => Ok(bytes.clone()),
        Field::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                match item {
                    Field::UInt(trit @ 0..=2) => out.push(*trit as u8),
                    Field::Float(trit) if *trit == 0.0 || *trit == 1.0 || *trit == 2.0 => {
                        out.push(*trit as u8);
                    }
                    _ => return Err(invalid(format!("{field}[{index}] is not a trit"))),
                }
            }
            Ok(out)
        }
        Field::String(text) => {
            if let Some(trits) = trit_string(text) {
                return Ok(trits);
            }
            decode_base64(text, field)
        }
        _ => Err(invalid(format!(
            "{field} must be bin, a trit string, base64, or an array of trits"
        ))),
    }
}

fn number_or_null(value: Option<&Field>, field: &str) -> Result<Option<u64>, Error> {
    match value {
        None | Some(Field::Null) => Ok(None),
        Some(Field::UInt(value)) => Ok(Some(*value)),
        Some(Field::Float(value))
            if value.is_finite()
                && *value >= 0.0
                && value.fract() == 0.0
                && *value <= u64::MAX as f64 =>
        {
            Ok(Some(*value as u64))
        }
        Some(_) => Err(invalid(format!("{field} must be an unsigned integer"))),
    }
}

fn bytes32_from(value: Option<&Field>, field: &str) -> Result<Option<[u8; 32]>, Error> {
    let Some(value) = value else {
        return Ok(None);
    };
    let bytes = match value {
        Field::Null => return Ok(None),
        Field::Bytes(bytes) => bytes.clone(),
        Field::String(text) => {
            if text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                decode_hex(text)
            } else {
                decode_base64(text, field)?
            }
        }
        _ => {
            return Err(invalid(format!(
                "{field} must be bin(32), 64-hex, or base64"
            )));
        }
    };
    if bytes.len() != 32 {
        return Err(invalid(format!("{field} must be exactly 32 bytes")));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(Some(out))
}

fn decode_hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let high = hex_value(pair[0]);
            let low = hex_value(pair[1]);
            (high << 4) | low
        })
        .collect()
}

fn hex_value(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    }
}

fn finish(
    targets: Vec<u8>,
    shift_limit: Option<u64>,
    public_key: Option<[u8; 32]>,
    mining_seed: Option<[u8; 32]>,
    epoch: Option<u64>,
    source: ArtifactSource,
) -> Result<TaskArtifact, Error> {
    if targets.len() < TASK_WINDOW_WIDTH {
        return Err(invalid(format!(
            "targets length {} is below the {TASK_WINDOW_WIDTH}-trit window",
            targets.len()
        )));
    }
    if targets.len() > MAX_TARGET_LENGTH {
        return Err(invalid("targets exceed the length cap"));
    }
    for (index, trit) in targets.iter().enumerate() {
        if *trit > 2 {
            return Err(invalid(format!("targets[{index}] is not a trit")));
        }
    }
    let derived = (targets.len() - TASK_WINDOW_WIDTH) as u64;
    let shift_limit = shift_limit.unwrap_or(derived);
    if shift_limit > u64::from(MAX_SHIFT_LIMIT) {
        return Err(invalid(format!(
            "shiftLimit {shift_limit} exceeds the scoring cap {MAX_SHIFT_LIMIT}"
        )));
    }
    Ok(TaskArtifact {
        targets,
        shift_limit: shift_limit as u8,
        mining_seed,
        public_key,
        epoch,
        source,
    })
}

fn nested_record<'a>(
    record: &'a BTreeMap<String, Field>,
    key: &str,
) -> Option<&'a BTreeMap<String, Field>> {
    match record.get(key) {
        Some(Field::Record(nested)) => Some(nested),
        _ => None,
    }
}

fn first_field<'a>(record: &'a BTreeMap<String, Field>, keys: &[&str]) -> Option<&'a Field> {
    keys.iter().find_map(|key| record.get(*key))
}

fn decode_record(
    record: &BTreeMap<String, Field>,
    source: ArtifactSource,
) -> Result<TaskArtifact, Error> {
    let targets_value = first_field(record, &["targets", "target"])
        .ok_or_else(|| invalid("targets is missing from the task artifact"))?;
    let targets = targets_from(targets_value, "targets")?;

    let shift_limit = number_or_null(
        first_field(record, &["shiftLimit", "shift_limit"]),
        "shiftLimit",
    )?;
    if shift_limit.is_some_and(|value| value > u64::from(MAX_SHIFT_LIMIT)) {
        return Err(invalid(format!(
            "shiftLimit {} exceeds the scoring cap {MAX_SHIFT_LIMIT}",
            shift_limit.unwrap_or_default()
        )));
    }

    let identity = nested_record(record, "identity");
    let context = nested_record(record, "context");
    let public_key = bytes32_from(
        first_field(record, &["publicKey", "public_key"])
            .or_else(|| identity.and_then(|identity| identity.get("publicKey"))),
        "publicKey",
    )?;
    let mining_seed = bytes32_from(
        first_field(
            record,
            &[
                "spectrumDigest",
                "spectrum_digest",
                "miningSeed",
                "mining_seed",
            ],
        )
        .or_else(|| {
            context.and_then(|context| first_field(context, &["spectrumDigest", "miningSeed"]))
        }),
        "spectrumDigest",
    )?;
    let epoch = number_or_null(record.get("epoch"), "epoch")?;

    finish(targets, shift_limit, public_key, mining_seed, epoch, source)
}

fn looks_like_json(bytes: &[u8]) -> bool {
    for byte in bytes {
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' => continue,
            _ => return *byte == b'{',
        }
    }
    false
}

fn looks_like_message_pack_map(bytes: &[u8]) -> bool {
    matches!(bytes.first(), Some(0x80..=0x8f) | Some(0xde) | Some(0xdf))
}

fn ascii_trits(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < TASK_WINDOW_WIDTH {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    for byte in bytes {
        if !(0x30..=0x32).contains(byte) {
            return None;
        }
        out.push(byte - 0x30);
    }
    Some(out)
}

/// Decodes a task artifact bundle: JSON map, MessagePack map, or raw trit bytes.
pub fn decode_task_artifact(bytes: &[u8]) -> Result<TaskArtifact, Error> {
    if bytes.is_empty() {
        return Err(invalid("task artifact is empty"));
    }
    if looks_like_json(bytes) {
        let parsed: serde_json::Value = serde_json::from_slice(bytes)
            .map_err(|error| invalid(format!("task artifact JSON is malformed: {error}")))?;
        let record = record_of(Field::from_json(parsed))?;
        return decode_record(&record, ArtifactSource::Json);
    }
    if looks_like_message_pack_map(bytes) {
        let limits = MessagePackLimits {
            max_bytes: bytes.len(),
            max_array_entries: 8192,
            ..DEFAULT_LIMITS
        };
        let parsed = decode_message_pack(bytes, limits)
            .map_err(|error| invalid(format!("task artifact MessagePack is malformed: {error}")))?;
        let record = record_of(Field::from_msgpack(parsed))?;
        return decode_record(&record, ArtifactSource::MsgPack);
    }
    if let Some(trits) = ascii_trits(bytes) {
        return finish(trits, None, None, None, None, ArtifactSource::Raw);
    }
    finish(bytes.to_vec(), None, None, None, None, ArtifactSource::Raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_trits(length: usize) -> Vec<u8> {
        (0..length).map(|index| (index % 3) as u8).collect()
    }

    #[test]
    fn raw_trit_bytes_derive_the_shift_limit() {
        let targets = raw_trits(TASK_WINDOW_WIDTH + 6);
        let artifact = decode_task_artifact(&targets).unwrap();
        assert_eq!(artifact.shift_limit, 6);
        assert_eq!(artifact.source, ArtifactSource::Raw);
        assert_eq!(artifact.targets, targets);
    }

    #[test]
    fn ascii_raw_trits_are_accepted() {
        let targets: Vec<u8> = (0..TASK_WINDOW_WIDTH)
            .map(|index| b'0' + (index % 3) as u8)
            .collect();
        let artifact = decode_task_artifact(&targets).unwrap();
        assert_eq!(artifact.shift_limit, 0);
        assert_eq!(artifact.source, ArtifactSource::Raw);
        assert_eq!(artifact.targets.len(), TASK_WINDOW_WIDTH);
    }

    #[test]
    fn too_short_targets_are_rejected() {
        let error = decode_task_artifact(&raw_trits(TASK_WINDOW_WIDTH - 1)).unwrap_err();
        assert_eq!(error.code, "artifact.invalid");
    }

    #[test]
    fn json_bundle_with_base64_targets_and_context() {
        let targets = raw_trits(TASK_WINDOW_WIDTH + 4);
        let seed = [7u8; 32];
        let public_key = [9u8; 32];
        let bundle = serde_json::json!({
            "targets": BASE64.encode(&targets),
            "shiftLimit": 4,
            "epoch": 42,
            "identity": { "publicKey": BASE64.encode(public_key) },
            "context": { "spectrumDigest": BASE64.encode(seed) },
        });
        let artifact = decode_task_artifact(bundle.to_string().as_bytes()).unwrap();
        assert_eq!(artifact.targets, targets);
        assert_eq!(artifact.shift_limit, 4);
        assert_eq!(artifact.epoch, Some(42));
        assert_eq!(artifact.public_key, Some(public_key));
        assert_eq!(artifact.mining_seed, Some(seed));
        assert_eq!(artifact.source, ArtifactSource::Json);
    }

    #[test]
    fn json_trit_string_targets() {
        let text: String = (0..TASK_WINDOW_WIDTH)
            .map(|index| char::from(b'0' + (index % 3) as u8))
            .collect();
        let bundle = serde_json::json!({ "targets": text });
        let artifact = decode_task_artifact(bundle.to_string().as_bytes()).unwrap();
        assert_eq!(artifact.shift_limit, 0);
        assert_eq!(artifact.targets.len(), TASK_WINDOW_WIDTH);
    }

    #[test]
    fn msgpack_bundle_round_trips() {
        let targets = raw_trits(TASK_WINDOW_WIDTH + 2);
        let value = rmpv::Value::Map(vec![
            (
                rmpv::Value::from("targets"),
                rmpv::Value::Binary(targets.clone()),
            ),
            (rmpv::Value::from("shiftLimit"), rmpv::Value::from(2u64)),
        ]);
        let bytes = crate::codec::encode_message_pack(&value).unwrap();
        let artifact = decode_task_artifact(&bytes).unwrap();
        assert_eq!(artifact.targets, targets);
        assert_eq!(artifact.shift_limit, 2);
        assert_eq!(artifact.source, ArtifactSource::MsgPack);
    }

    #[test]
    fn explicit_shift_limit_above_the_cap_is_rejected() {
        let targets = raw_trits(TASK_WINDOW_WIDTH);
        let bundle = serde_json::json!({
            "targets": BASE64.encode(&targets),
            "shiftLimit": 169,
        });
        assert!(decode_task_artifact(bundle.to_string().as_bytes()).is_err());
    }

    #[test]
    fn json_trit_string_with_hex_seed_matches_the_typescript_vector() {
        let text: String = (0..TASK_WINDOW_WIDTH + 6)
            .map(|index| char::from(b'0' + (index % 3) as u8))
            .collect();
        let bundle = serde_json::json!({
            "targets": text,
            "shiftLimit": 6,
            "spectrumDigest": "ab".repeat(32),
            "publicKey": BASE64.encode([9u8; 32]),
        });
        let artifact = decode_task_artifact(bundle.to_string().as_bytes()).unwrap();
        assert_eq!(artifact.targets.len(), TASK_WINDOW_WIDTH + 6);
        assert_eq!(artifact.shift_limit, 6);
        assert_eq!(artifact.mining_seed, Some([0xab; 32]));
        assert_eq!(artifact.public_key, Some([9u8; 32]));
        assert_eq!(artifact.targets[0], 0);
        assert_eq!(artifact.targets[1], 1);
    }

    #[test]
    fn msgpack_non_trit_targets_are_rejected() {
        let mut targets = raw_trits(TASK_WINDOW_WIDTH);
        targets[13] = 3;
        let value = rmpv::Value::Map(vec![
            (rmpv::Value::from("targets"), rmpv::Value::Binary(targets)),
            (rmpv::Value::from("shiftLimit"), rmpv::Value::from(0u64)),
        ]);
        let bytes = crate::codec::encode_message_pack(&value).unwrap();
        let error = decode_task_artifact(&bytes).unwrap_err();
        assert!(error.message.contains("not a trit"));
    }

    #[test]
    fn msgpack_shift_limit_above_the_cap_is_rejected() {
        let value = rmpv::Value::Map(vec![
            (
                rmpv::Value::from("targets"),
                rmpv::Value::Binary(raw_trits(TASK_WINDOW_WIDTH)),
            ),
            (rmpv::Value::from("shiftLimit"), rmpv::Value::from(200u64)),
        ]);
        let bytes = crate::codec::encode_message_pack(&value).unwrap();
        assert!(decode_task_artifact(&bytes).is_err());
    }
}
