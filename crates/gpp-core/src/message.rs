//! GPP/1 envelopes and typed payloads.
//!
//! Wire fields are camelCase MessagePack map keys; byte fields are `bin` on the
//! wire and become fixed-size Rust arrays. Field validators run during
//! deserialization so `decode_payload` rejects values the schema forbids.

use rmpv::Value;
use serde::de::{self, DeserializeOwned};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::codec::{DEFAULT_LIMITS, decode_message_pack, encode_message_pack};
use crate::error::{Error, protocol};
use crate::ids;
use crate::validate;

pub const PROTOCOL_VERSION: &str = "1.0.0";
pub const SUBPROTOCOL: &str = "gpp.v1";
pub const MAX_FRAME_BYTES: usize = 262_144;
pub const PARENT_ANN_BYTES: usize = 34_816;
pub const MAX_TARGET_LENGTH: usize = 65_536;
pub const TASK_WINDOW_WIDTH: usize = 8_760;
pub const CLIENT_NAME: &str = "glyph-tui";

/// bpp9000 walk law: `L` changes per step, at most 10.
pub const WALK_L_MIN: u8 = 1;
pub const WALK_L_MAX: u8 = 10;
pub const WALK_K_MAX: u8 = 255;
/// Links in the canonical ANN (`populationThreshold × 3`).
pub const WALK_LINKS: u32 = 3_072;
/// Reference engine steps per walk (`numberOfMutations`).
pub const WALK_STEPS: u32 = 1_000;
/// Upper bound on a job's arm list.
pub const WALK_ARMS_MAX: usize = 32;

pub const MESSAGE_TYPES: [&str; 15] = [
    "hello",
    "welcome",
    "epoch",
    "job",
    "job_cancel",
    "difficulty",
    "share",
    "verdict",
    "hashrate",
    "credit",
    "stats",
    "ping",
    "pong",
    "error",
    "close",
];

pub const ACCOUNTING_MODES: [&str; 2] = ["solo", "pplns"];
pub const EPOCH_PHASES: [&str; 4] = ["open", "mining", "closing", "closed"];

pub fn is_message_type(kind: &str) -> bool {
    MESSAGE_TYPES.contains(&kind)
}

/// One decoded GPP/1 envelope. The payload stays a raw MessagePack value until
/// the caller picks its typed shape.
#[derive(Clone, Debug, PartialEq)]
pub struct Envelope {
    pub version: u8,
    pub kind: String,
    pub id: String,
    pub timestamp: u64,
    pub payload: Value,
}

fn map_entries(value: &Value) -> Option<&[(Value, Value)]> {
    match value {
        Value::Map(entries) => Some(entries),
        _ => None,
    }
}

fn lookup<'a>(entries: &'a [(Value, Value)], key: &str) -> Option<&'a Value> {
    entries
        .iter()
        .find(|(candidate, _)| candidate.as_str() == Some(key))
        .map(|(_, value)| value)
}

fn value_string(value: &Value) -> Option<&str> {
    value.as_str()
}

fn value_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Integer(integer) => integer.as_u64(),
        _ => None,
    }
}

fn envelope_error(message: impl Into<String>, field: &str) -> Error {
    protocol("protocol.violation", message).with_detail("field", field)
}

/// Decodes exactly one canonical-profile envelope from `bytes`.
pub fn decode_envelope(bytes: &[u8]) -> Result<Envelope, Error> {
    let value = decode_message_pack(bytes, DEFAULT_LIMITS)?;
    let entries =
        map_entries(&value).ok_or_else(|| envelope_error("invalid GPP/1 envelope", "envelope"))?;

    let version = match lookup(entries, "v") {
        Some(value) => {
            let version = value_u64(value)
                .ok_or_else(|| envelope_error("invalid GPP/1 envelope at v", "v"))?;
            if version != 1 {
                return Err(
                    protocol("protocol.version", "unsupported GPP/1 envelope major")
                        .with_detail("version", version.to_string()),
                );
            }
            version as u8
        }
        None => return Err(envelope_error("invalid GPP/1 envelope at v", "v")),
    };

    let kind = lookup(entries, "type")
        .and_then(value_string)
        .ok_or_else(|| envelope_error("invalid GPP/1 envelope at type", "type"))?;
    if kind.is_empty() || kind.len() > 64 {
        return Err(envelope_error("invalid GPP/1 envelope at type", "type"));
    }
    if !is_message_type(kind) {
        return Err(protocol(
            "protocol.unknown_type",
            format!("unknown GPP/1 type {kind}"),
        ));
    }

    let id = lookup(entries, "id")
        .and_then(value_string)
        .ok_or_else(|| envelope_error("invalid GPP/1 envelope at id", "id"))?;
    if !ids::is_ulid(id) {
        return Err(envelope_error("invalid GPP/1 envelope at id", "id"));
    }

    let timestamp = lookup(entries, "ts")
        .and_then(value_u64)
        .ok_or_else(|| envelope_error("invalid GPP/1 envelope at ts", "ts"))?;

    let payload = lookup(entries, "payload")
        .ok_or_else(|| envelope_error("invalid GPP/1 envelope at payload", "payload"))?;
    if !matches!(payload, Value::Map(_)) {
        return Err(envelope_error(
            "invalid GPP/1 envelope at payload",
            "payload",
        ));
    }

    Ok(Envelope {
        version,
        kind: kind.to_owned(),
        id: id.to_owned(),
        timestamp,
        payload: payload.clone(),
    })
}

/// Canonically encodes one envelope.
pub fn encode_envelope(envelope: &Envelope) -> Result<Vec<u8>, Error> {
    if envelope.version != 1 {
        return Err(protocol(
            "protocol.encode",
            format!("unsupported GPP/1 envelope major {}", envelope.version),
        ));
    }
    if !is_message_type(&envelope.kind) {
        return Err(protocol(
            "protocol.encode",
            format!("unknown GPP/1 type {}", envelope.kind),
        ));
    }
    if !ids::is_ulid(&envelope.id) {
        return Err(protocol(
            "protocol.encode",
            "envelope id must be a canonical ULID",
        ));
    }
    if !matches!(envelope.payload, Value::Map(_)) {
        return Err(protocol(
            "protocol.encode",
            "envelope payload must be a MessagePack map",
        ));
    }
    let value = Value::Map(vec![
        (Value::from("v"), Value::from(u64::from(envelope.version))),
        (Value::from("type"), Value::from(envelope.kind.as_str())),
        (Value::from("id"), Value::from(envelope.id.as_str())),
        (Value::from("ts"), Value::from(envelope.timestamp)),
        (Value::from("payload"), envelope.payload.clone()),
    ]);
    encode_message_pack(&value)
}

/// Deserializes a typed payload from a decoded envelope.
pub fn decode_payload<T: DeserializeOwned>(payload: &Value) -> Result<T, Error> {
    if !matches!(payload, Value::Map(_)) {
        return Err(protocol(
            "protocol.invalid_payload",
            "payload must be a MessagePack map",
        ));
    }
    rmpv::ext::from_value(payload.clone()).map_err(|error| {
        protocol(
            "protocol.invalid_payload",
            format!("invalid payload: {error}"),
        )
    })
}

// ---------------------------------------------------------------------------
// hello
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    pub protocol_version: String,
    pub client_version: String,
    pub platform: String,
    pub arch: String,
    pub capabilities: Vec<String>,
    pub auth: Auth,
    pub accounting_mode: Option<String>,
    pub lane: Option<u32>,
    pub resume_token: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Auth {
    #[serde(deserialize_with = "validate::rig_token")]
    pub rig_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelloClientWire {
    #[serde(deserialize_with = "validate::client_name")]
    name: String,
    #[serde(deserialize_with = "validate::client_version")]
    version: String,
    #[serde(deserialize_with = "validate::platform")]
    platform: String,
    #[serde(default)]
    arch: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelloAuthWire {
    #[serde(default)]
    rig_token: Option<String>,
    #[serde(default)]
    bearer: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelloResumeWire {
    #[serde(deserialize_with = "validate::resume_token")]
    token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HelloWire {
    #[serde(deserialize_with = "validate::semver")]
    protocol_version: String,
    client: HelloClientWire,
    #[serde(deserialize_with = "validate::capabilities")]
    capabilities: Vec<String>,
    auth: HelloAuthWire,
    #[serde(default)]
    accounting_mode: Option<String>,
    #[serde(default)]
    lane: Option<u32>,
    #[serde(default)]
    resume: Option<HelloResumeWire>,
}

impl<'de> Deserialize<'de> for Hello {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = HelloWire::deserialize(deserializer)?;
        if wire.client.name.is_empty() {
            return Err(de::Error::custom("client.name must not be empty"));
        }
        let arch = wire.client.arch.unwrap_or_else(|| "other".to_owned());
        if !matches!(arch.as_str(), "x86_64" | "aarch64" | "other") {
            return Err(de::Error::custom(format!("arch is not canonical: {arch}")));
        }
        let accounting_mode = match wire.accounting_mode {
            Some(mode) if matches!(mode.as_str(), "solo" | "pplns") => Some(mode),
            Some(mode) => {
                return Err(de::Error::custom(format!(
                    "accounting mode is not canonical: {mode}"
                )));
            }
            None => None,
        };
        let rig_token = wire
            .auth
            .rig_token
            .or(wire.auth.bearer)
            .ok_or_else(|| de::Error::custom("auth must carry a rig token"))?;
        if rig_token.is_empty() || rig_token.len() > 4096 {
            return Err(de::Error::custom("rig token must be 1..=4096 bytes"));
        }
        if let Some(lane) = wire.lane
            && lane > 31
        {
            return Err(de::Error::custom("lane must be in 0..=31"));
        }
        Ok(Hello {
            protocol_version: wire.protocol_version,
            client_version: wire.client.version,
            platform: wire.client.platform,
            arch,
            capabilities: wire.capabilities,
            auth: Auth { rig_token },
            accounting_mode,
            lane: wire.lane,
            resume_token: wire.resume.map(|resume| resume.token),
        })
    }
}

impl Serialize for Hello {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Client<'a> {
            name: &'a str,
            version: &'a str,
            platform: &'a str,
            arch: &'a str,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Auth<'a> {
            rig_token: &'a str,
        }
        #[derive(Serialize)]
        struct Resume<'a> {
            token: &'a str,
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire<'a> {
            protocol_version: &'a str,
            client: Client<'a>,
            capabilities: &'a [String],
            auth: Auth<'a>,
            #[serde(skip_serializing_if = "Option::is_none")]
            accounting_mode: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            lane: Option<u32>,
            #[serde(skip_serializing_if = "Option::is_none")]
            resume: Option<Resume<'a>>,
        }
        Wire {
            protocol_version: &self.protocol_version,
            client: Client {
                name: CLIENT_NAME,
                version: &self.client_version,
                platform: &self.platform,
                arch: &self.arch,
            },
            capabilities: &self.capabilities,
            auth: Auth {
                rig_token: &self.auth.rig_token,
            },
            accounting_mode: self.accounting_mode.as_deref(),
            lane: self.lane,
            resume: self.resume_token.as_deref().map(|token| Resume { token }),
        }
        .serialize(serializer)
    }
}

// ---------------------------------------------------------------------------
// welcome
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Welcome {
    #[serde(deserialize_with = "validate::ulid")]
    pub session_id: String,
    #[serde(deserialize_with = "validate::semver")]
    pub protocol_version: String,
    #[serde(deserialize_with = "validate::capabilities")]
    pub capabilities: Vec<String>,
    pub server_time: u64,
    pub heartbeat: Heartbeat,
    #[serde(default, deserialize_with = "validate::option_string")]
    pub resume_token: Option<String>,
    pub resumed: bool,
    pub limits: Limits,
    #[serde(default)]
    pub rig_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Heartbeat {
    pub interval_ms: u64,
    pub timeout_ms: u64,
}

impl<'de> Deserialize<'de> for Heartbeat {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            interval_ms: u64,
            timeout_ms: u64,
        }
        let raw = Raw::deserialize(deserializer)?;
        if !(5_000..=60_000).contains(&raw.interval_ms) {
            return Err(de::Error::custom(
                "heartbeat intervalMs outside 5000..=60000",
            ));
        }
        if !(10_000..=180_000).contains(&raw.timeout_ms) {
            return Err(de::Error::custom(
                "heartbeat timeoutMs outside 10000..=180000",
            ));
        }
        if raw.timeout_ms < raw.interval_ms.saturating_mul(2) {
            return Err(de::Error::custom("timeoutMs must be >= 2x intervalMs"));
        }
        Ok(Heartbeat {
            interval_ms: raw.interval_ms,
            timeout_ms: raw.timeout_ms,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_frame_bytes: u64,
    pub max_inflight_shares: u64,
    pub share_deadline_grace_ms: u64,
}

impl<'de> Deserialize<'de> for Limits {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            max_frame_bytes: u64,
            max_inflight_shares: u64,
            share_deadline_grace_ms: u64,
        }
        let raw = Raw::deserialize(deserializer)?;
        if raw.max_frame_bytes != MAX_FRAME_BYTES as u64 {
            return Err(de::Error::custom("maxFrameBytes must equal 262144"));
        }
        if !(1..=64).contains(&raw.max_inflight_shares) {
            return Err(de::Error::custom("maxInflightShares outside 1..=64"));
        }
        if raw.share_deadline_grace_ms > 30_000 {
            return Err(de::Error::custom("shareDeadlineGraceMs outside 0..=30000"));
        }
        Ok(Limits {
            max_frame_bytes: raw.max_frame_bytes,
            max_inflight_shares: raw.max_inflight_shares,
            share_deadline_grace_ms: raw.share_deadline_grace_ms,
        })
    }
}

// ---------------------------------------------------------------------------
// epoch
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Epoch {
    pub epoch: u64,
    pub phase: String,
    pub starts_at: u64,
    pub ends_at: u64,
}

impl<'de> Deserialize<'de> for Epoch {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            epoch: u64,
            phase: String,
            starts_at: u64,
            ends_at: u64,
        }
        let raw = Raw::deserialize(deserializer)?;
        if raw.phase.is_empty() || raw.phase.len() > 32 {
            return Err(de::Error::custom("phase must be 1..=32 bytes"));
        }
        if raw.ends_at <= raw.starts_at {
            return Err(de::Error::custom("endsAt must be after startsAt"));
        }
        Ok(Epoch {
            epoch: raw.epoch,
            phase: raw.phase,
            starts_at: raw.starts_at,
            ends_at: raw.ends_at,
        })
    }
}

// ---------------------------------------------------------------------------
// job
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub job_id: String,
    pub epoch: u64,
    pub issued_at: u64,
    pub deadline: u64,
    pub anchor: Anchor,
    pub seed: [u8; 32],
    pub parent: Parent,
    pub task: Task,
    pub thresholds: Thresholds,
    pub nonce: NonceRange,
    pub algorithm: Algorithm,
    /// Optional walk recipe. Absent on legacy jobs, where the miner samples
    /// canonical nonces as before.
    pub walk: Option<Walk>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Anchor {
    pub tick: u64,
    #[serde(
        serialize_with = "validate::bytes32::serialize",
        deserialize_with = "validate::bytes32::deserialize"
    )]
    pub digest: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Parent {
    pub tick: u64,
    pub index: u32,
    #[serde(deserialize_with = "validate::decimal")]
    pub score: String,
    #[serde(default, deserialize_with = "validate::option_shift")]
    pub shift: Option<u8>,
    #[serde(
        serialize_with = "validate::ann_bytes::serialize",
        deserialize_with = "validate::ann_bytes::deserialize"
    )]
    pub ann: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    #[serde(
        serialize_with = "validate::bytes32::serialize",
        deserialize_with = "validate::bytes32::deserialize"
    )]
    pub topology_hash: [u8; 32],
    #[serde(
        serialize_with = "validate::bytes32::serialize",
        deserialize_with = "validate::bytes32::deserialize"
    )]
    pub data_hash: [u8; 32],
    #[serde(deserialize_with = "validate::https_url")]
    pub artifact_url: String,
    #[serde(
        serialize_with = "validate::bytes32::serialize",
        deserialize_with = "validate::bytes32::deserialize"
    )]
    pub artifact_sha256: [u8; 32],
    #[serde(deserialize_with = "validate::positive_u64")]
    pub size_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thresholds {
    #[serde(deserialize_with = "validate::positive_decimal")]
    pub pool: String,
    #[serde(deserialize_with = "validate::positive_decimal")]
    pub network: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NonceRange {
    pub min: String,
    pub max: String,
}

impl<'de> Deserialize<'de> for NonceRange {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(deserialize_with = "validate::decimal")]
            min: String,
            #[serde(deserialize_with = "validate::decimal")]
            max: String,
        }
        let raw = Raw::deserialize(deserializer)?;
        if !decimal_leq(&raw.min, &raw.max) {
            return Err(de::Error::custom("nonce min exceeds max"));
        }
        Ok(NonceRange {
            min: raw.min,
            max: raw.max,
        })
    }
}

fn decimal_leq(left: &str, right: &str) -> bool {
    left.len() < right.len() || (left.len() == right.len() && left <= right)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Algorithm {
    #[serde(deserialize_with = "validate::algorithm_id")]
    pub id: String,
    #[serde(deserialize_with = "validate::algorithm_version")]
    pub version: String,
}

/// One walk shape: `[L, K, weight]` on the wire. The weight is a positive
/// integer relative weight, because GPP/1 forbids floats on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalkArm {
    pub l: u8,
    pub k: u8,
    pub weight: u32,
}

impl Serialize for WalkArm {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (self.l, self.k, self.weight).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WalkArm {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (l, k, weight) = <(u64, u64, u64)>::deserialize(deserializer)?;
        let l = u8::try_from(l)
            .ok()
            .filter(|l| (WALK_L_MIN..=WALK_L_MAX).contains(l))
            .ok_or_else(|| de::Error::custom("walk arm L must be 1..=10"))?;
        let k = u8::try_from(k).map_err(|_| de::Error::custom("walk arm K must be 0..=255"))?;
        let weight = u32::try_from(weight)
            .ok()
            .filter(|weight| *weight > 0)
            .ok_or_else(|| de::Error::custom("walk arm weight must be a positive u32"))?;
        Ok(WalkArm { l, k, weight })
    }
}

/// Optional per-job walk recipe. `arms` is weighted; `salt` is fixed for the
/// job and fills nonce bytes 16..24; `cut`/`cutSteps` ask for a root cut walk
/// whose first steps rewire exactly those ANN slots. Salt travels as a decimal
/// string, like every other uint64 in GPP/1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Walk {
    pub arms: Vec<WalkArm>,
    pub salt: u64,
    pub cut: Option<Vec<u32>>,
    pub cut_steps: Option<u32>,
}

impl Serialize for Walk {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let fields = 2 + usize::from(self.cut.is_some()) + usize::from(self.cut_steps.is_some());
        let mut state = serializer.serialize_struct("Walk", fields)?;
        state.serialize_field("arms", &self.arms)?;
        state.serialize_field("salt", &self.salt.to_string())?;
        if let Some(cut) = &self.cut {
            state.serialize_field("cut", cut)?;
        }
        if let Some(cut_steps) = self.cut_steps {
            state.serialize_field("cutSteps", &cut_steps)?;
        }
        state.end()
    }
}

impl<'de> Deserialize<'de> for Walk {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            arms: Vec<WalkArm>,
            #[serde(deserialize_with = "validate::decimal")]
            salt: String,
            #[serde(default)]
            cut: Option<Vec<u32>>,
            #[serde(default)]
            cut_steps: Option<u32>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let salt = raw
            .salt
            .parse::<u64>()
            .map_err(|_| de::Error::custom("walk salt exceeds uint64"))?;
        if raw.arms.is_empty() || raw.arms.len() > WALK_ARMS_MAX {
            return Err(de::Error::custom(
                "walk arms must be a non-empty bounded list",
            ));
        }
        match (&raw.cut, raw.cut_steps) {
            (None, None) => {}
            (Some(slots), Some(cut_steps)) => {
                if slots.is_empty() || slots.len() > WALK_LINKS as usize {
                    return Err(de::Error::custom("walk cut must be a non-empty slot list"));
                }
                if !(1..=WALK_STEPS).contains(&cut_steps) {
                    return Err(de::Error::custom("walk cutSteps must be 1..=1000"));
                }
                let mut seen = std::collections::BTreeSet::new();
                for slot in slots {
                    if *slot >= WALK_LINKS {
                        return Err(de::Error::custom("walk cut slot must be below 3072"));
                    }
                    if !seen.insert(*slot) {
                        return Err(de::Error::custom("walk cut slots must be unique"));
                    }
                }
            }
            _ => {
                return Err(de::Error::custom(
                    "walk cut and cutSteps must both be present or both absent",
                ));
            }
        }
        Ok(Walk {
            arms: raw.arms,
            salt,
            cut: raw.cut,
            cut_steps: raw.cut_steps,
        })
    }
}

impl<'de> Deserialize<'de> for Job {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            #[serde(deserialize_with = "validate::ulid")]
            job_id: String,
            epoch: u64,
            issued_at: u64,
            deadline: u64,
            anchor: Anchor,
            #[serde(deserialize_with = "validate::bytes32::deserialize")]
            seed: [u8; 32],
            parent: Parent,
            task: Task,
            thresholds: Thresholds,
            nonce: NonceRange,
            algorithm: Algorithm,
            #[serde(default)]
            walk: Option<Walk>,
        }
        let raw = Raw::deserialize(deserializer)?;
        if raw.deadline <= raw.issued_at {
            return Err(de::Error::custom("deadline must be after issuedAt"));
        }
        Ok(Job {
            job_id: raw.job_id,
            epoch: raw.epoch,
            issued_at: raw.issued_at,
            deadline: raw.deadline,
            anchor: raw.anchor,
            seed: raw.seed,
            parent: raw.parent,
            task: raw.task,
            thresholds: raw.thresholds,
            nonce: raw.nonce,
            algorithm: raw.algorithm,
            walk: raw.walk,
        })
    }
}

// ---------------------------------------------------------------------------
// job_cancel
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobCancel {
    #[serde(deserialize_with = "validate::ulid")]
    pub job_id: String,
    #[serde(deserialize_with = "validate::cancel_reason")]
    pub reason: String,
    #[serde(default, deserialize_with = "validate::option_ulid")]
    pub replacement_job_id: Option<String>,
}

// ---------------------------------------------------------------------------
// difficulty
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Difficulty {
    #[serde(deserialize_with = "validate::positive_decimal")]
    pub pool: String,
    #[serde(deserialize_with = "validate::positive_decimal")]
    pub network: String,
    pub effective_from: u64,
}

// ---------------------------------------------------------------------------
// share
// ---------------------------------------------------------------------------

/// Wire `share` payload: the idempotency key plus the candidate nonce.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharePayload {
    #[serde(deserialize_with = "validate::uuid_v7")]
    pub share_id: String,
    #[serde(deserialize_with = "validate::ulid")]
    pub job_id: String,
    #[serde(deserialize_with = "validate::decimal")]
    pub nonce: String,
    #[serde(
        serialize_with = "validate::bytes32::serialize",
        deserialize_with = "validate::bytes32::deserialize"
    )]
    pub solution: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hashrate: Option<ShareHashrate>,
    /// The job parent re-rated by the miner on the child's task data. Advisory
    /// only: the pool may use the pair to reject a share before scoring, but it
    /// always re-scores an admitted share. Absent for legacy miners.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "validate::option_decimal"
    )]
    pub parent_error: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "validate::option_shift"
    )]
    pub parent_shift: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareHashrate {
    #[serde(deserialize_with = "validate::decimal_fraction")]
    pub hashes_per_second: String,
}

/// Locally scored candidate handed to the GPP client for submission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Share {
    #[serde(deserialize_with = "validate::ulid")]
    pub job_id: String,
    #[serde(
        serialize_with = "validate::bytes32::serialize",
        deserialize_with = "validate::bytes32::deserialize"
    )]
    pub solution: [u8; 32],
    #[serde(deserialize_with = "validate::decimal")]
    pub nonce: String,
    #[serde(deserialize_with = "validate::decimal")]
    pub score: String,
    #[serde(deserialize_with = "validate::shift")]
    pub shift: u8,
    pub ranking: String,
    #[serde(deserialize_with = "validate::decimal")]
    pub parent_error: String,
    #[serde(deserialize_with = "validate::shift")]
    pub parent_shift: u8,
}

// ---------------------------------------------------------------------------
// verdict
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Verdict {
    pub share_id: String,
    pub status: String,
    pub stage: String,
    #[serde(rename = "final")]
    pub final_: bool,
    pub score: Option<String>,
    pub shift: Option<u8>,
    pub reason_code: Option<String>,
    pub duplicate: bool,
    pub credit: Option<String>,
}

impl<'de> Deserialize<'de> for Verdict {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            #[serde(deserialize_with = "validate::uuid_v7")]
            share_id: String,
            status: String,
            stage: String,
            #[serde(rename = "final")]
            final_: bool,
            #[serde(default, deserialize_with = "validate::option_decimal")]
            score: Option<String>,
            #[serde(default, deserialize_with = "validate::option_shift")]
            shift: Option<u8>,
            #[serde(default, deserialize_with = "validate::option_reason_code")]
            reason_code: Option<String>,
            duplicate: bool,
            #[serde(default, deserialize_with = "validate::option_decimal")]
            credit: Option<String>,
        }
        let raw = Raw::deserialize(deserializer)?;
        if !matches!(raw.status.as_str(), "accepted" | "rejected" | "stale") {
            return Err(de::Error::custom(
                "verdict status is not accepted/rejected/stale",
            ));
        }
        if !matches!(raw.stage.as_str(), "pool" | "provider") {
            return Err(de::Error::custom("verdict stage is not pool/provider"));
        }
        if raw.status != "accepted" && raw.reason_code.is_none() {
            return Err(de::Error::custom(
                "reasonCode is required for a non-accepted verdict",
            ));
        }
        Ok(Verdict {
            share_id: raw.share_id,
            status: raw.status,
            stage: raw.stage,
            final_: raw.final_,
            score: raw.score,
            shift: raw.shift,
            reason_code: raw.reason_code,
            duplicate: raw.duplicate,
            credit: raw.credit,
        })
    }
}

// ---------------------------------------------------------------------------
// credit
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credit {
    pub epoch: u64,
    pub accepted_shares: u64,
    #[serde(deserialize_with = "validate::decimal")]
    pub credited_score: String,
    #[serde(deserialize_with = "validate::decimal")]
    pub pending_score: String,
    #[serde(deserialize_with = "validate::credit_unit")]
    pub unit: String,
}

// ---------------------------------------------------------------------------
// hashrate
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hashrate {
    pub sampled_at: u64,
    #[serde(deserialize_with = "validate::hashrate_window")]
    pub window_ms: u64,
    #[serde(deserialize_with = "validate::decimal_fraction")]
    pub hashes_per_second: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<HashrateDevice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shares: Option<HashrateShares>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Optional advisory miner diagnostics. Every field is optional; a miner
    /// omits what it cannot observe instead of sending a zero placeholder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<MinerDetails>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HashrateShares {
    pub submitted: u64,
    pub accepted: u64,
    pub rejected: u64,
}

/// Diagnostic counters attached to a hashrate report. Advisory only: the pool
/// never uses them for share validity or credit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MinerDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_score: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shares: Option<MinerDetailsShares>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_deadline: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_threshold: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_threshold: Option<String>,
    /// Round-trip latency as a decimal-fraction string; GPP/1 forbids floats.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<String>,
}

/// Per-stage share counters carried inside [`MinerDetails`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MinerDetailsShares {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inflight: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicates: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_pending: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MinerDetailsWire {
    #[serde(default)]
    algorithm: Option<String>,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    uptime_seconds: Option<u64>,
    #[serde(default)]
    attempts: Option<u64>,
    #[serde(default)]
    candidates: Option<u64>,
    #[serde(default)]
    best_score: Option<String>,
    #[serde(default)]
    shares: Option<MinerDetailsShares>,
    #[serde(default)]
    job_deadline: Option<u64>,
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    pool_threshold: Option<String>,
    #[serde(default)]
    network_threshold: Option<String>,
    #[serde(default)]
    rtt_ms: Option<String>,
}

fn bounded_detail(value: &Option<String>, max: usize) -> Result<(), &'static str> {
    match value {
        Some(text) if text.is_empty() || text.len() > max => Err("detail field is out of range"),
        _ => Ok(()),
    }
}

impl<'de> Deserialize<'de> for MinerDetails {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = MinerDetailsWire::deserialize(deserializer)?;
        bounded_detail(&raw.algorithm, 128).map_err(de::Error::custom)?;
        bounded_detail(&raw.endpoint, 256).map_err(de::Error::custom)?;
        bounded_detail(&raw.pool_threshold, 78).map_err(de::Error::custom)?;
        bounded_detail(&raw.network_threshold, 78).map_err(de::Error::custom)?;
        if let Some(best_score) = &raw.best_score
            && !ids::is_decimal(best_score)
        {
            return Err(de::Error::custom("bestScore must be a decimal string"));
        }
        if let Some(pool) = &raw.pool_threshold
            && !ids::is_decimal(pool)
        {
            return Err(de::Error::custom("poolThreshold must be a decimal string"));
        }
        if let Some(network) = &raw.network_threshold
            && !ids::is_decimal(network)
        {
            return Err(de::Error::custom(
                "networkThreshold must be a decimal string",
            ));
        }
        if let Some(phase) = &raw.phase
            && !EPOCH_PHASES.contains(&phase.as_str())
        {
            return Err(de::Error::custom(
                "phase must be open, mining, closing or closed",
            ));
        }
        if let Some(rtt_ms) = &raw.rtt_ms
            && !ids::is_decimal_fraction(rtt_ms)
        {
            return Err(de::Error::custom("rttMs must be a decimal-fraction string"));
        }
        Ok(Self {
            algorithm: raw.algorithm,
            endpoint: raw.endpoint,
            uptime_seconds: raw.uptime_seconds,
            attempts: raw.attempts,
            candidates: raw.candidates,
            best_score: raw.best_score,
            shares: raw.shares,
            job_deadline: raw.job_deadline,
            phase: raw.phase,
            pool_threshold: raw.pool_threshold,
            network_threshold: raw.network_threshold,
            rtt_ms: raw.rtt_ms,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HashrateDevice {
    pub id: String,
    #[serde(deserialize_with = "validate::decimal_fraction")]
    pub hashes_per_second: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "metric::percent"
    )]
    pub utilization_percent: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "metric::temperature"
    )]
    pub temperature_c: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "metric::watts"
    )]
    pub power_w: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "metric::percent"
    )]
    pub fan_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fan_rpm: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_clock_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_clock_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_used_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_total_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads: Option<u32>,
}

/// GPP/1 forbids floats on the wire, so fractional hardware metrics travel as
/// decimal-fraction strings. The typed fields stay `f64`; this module serializes
/// them and reparses them on decode.
mod metric {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) mod percent {
        use super::*;

        pub fn serialize<S: Serializer>(
            value: &Option<f64>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            super::serialize(value, serializer)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<f64>, D::Error> {
            super::deserialize(deserializer, Some(100.0))
        }
    }

    pub(super) mod temperature {
        use super::*;

        pub fn serialize<S: Serializer>(
            value: &Option<f64>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            super::serialize(value, serializer)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<f64>, D::Error> {
            super::deserialize(deserializer, Some(200.0))
        }
    }

    pub(super) mod watts {
        use super::*;

        pub fn serialize<S: Serializer>(
            value: &Option<f64>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            super::serialize(value, serializer)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<f64>, D::Error> {
            super::deserialize(deserializer, None)
        }
    }

    fn serialize<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.serialize_str(&crate::message::metric_string(*value)),
            None => serializer.serialize_none(),
        }
    }

    fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
        maximum: Option<f64>,
    ) -> Result<Option<f64>, D::Error> {
        let Some(text) = Option::<String>::deserialize(deserializer)? else {
            return Ok(None);
        };
        if !crate::ids::is_decimal_fraction(&text) {
            return Err(D::Error::custom(
                "hardware metric must be a decimal fraction string",
            ));
        }
        let value: f64 = text
            .parse()
            .map_err(|_| D::Error::custom("hardware metric is not a number"))?;
        if !value.is_finite() || value < 0.0 {
            return Err(D::Error::custom(
                "hardware metric must be a finite non-negative value",
            ));
        }
        if maximum.is_some_and(|maximum| value > maximum) {
            return Err(D::Error::custom("hardware metric is out of range"));
        }
        Ok(Some(value))
    }
}

/// Canonical decimal-fraction text for a fractional hardware metric.
pub fn metric_string(value: f64) -> String {
    let value = if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    };
    let mut text = format!("{value:.6}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text.is_empty() {
        "0".to_owned()
    } else {
        text
    }
}

impl<'de> Deserialize<'de> for Hashrate {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            sampled_at: u64,
            #[serde(deserialize_with = "validate::hashrate_window")]
            window_ms: u64,
            #[serde(deserialize_with = "validate::decimal_fraction")]
            hashes_per_second: String,
            #[serde(default)]
            devices: Vec<HashrateDevice>,
            #[serde(default)]
            backend: Option<String>,
            #[serde(default)]
            threads: Option<u16>,
            #[serde(default)]
            job_id: Option<String>,
            #[serde(default)]
            shares: Option<HashrateShares>,
            #[serde(default)]
            state: Option<String>,
            #[serde(default)]
            error_code: Option<String>,
            #[serde(default)]
            error_message: Option<String>,
            #[serde(default)]
            details: Option<MinerDetails>,
        }
        let raw = Raw::deserialize(deserializer)?;
        if raw.devices.len() > 16 {
            return Err(de::Error::custom("devices exceed the 16-entry cap"));
        }
        for (index, device) in raw.devices.iter().enumerate() {
            if device.id.is_empty() || device.id.len() > 64 {
                return Err(de::Error::custom("device id must be 1..=64 bytes"));
            }
            if raw.devices[..index].iter().any(|seen| seen.id == device.id) {
                return Err(de::Error::custom("device ids must be unique"));
            }
            if let Some(kind) = &device.kind
                && !matches!(kind.as_str(), "cpu" | "gpu")
            {
                return Err(de::Error::custom("device kind must be cpu or gpu"));
            }
            if let Some(model) = &device.model
                && (model.is_empty() || model.len() > 128)
            {
                return Err(de::Error::custom(
                    "device model must be 1..=128 bytes when present",
                ));
            }
        }
        if let Some(backend) = &raw.backend
            && !matches!(backend.as_str(), "cpu" | "gpu" | "auto")
        {
            return Err(de::Error::custom("backend must be cpu, gpu or auto"));
        }
        if let Some(threads) = raw.threads
            && !(1..=256).contains(&threads)
        {
            return Err(de::Error::custom("threads must be 1..=256"));
        }
        if let Some(job_id) = &raw.job_id
            && (job_id.is_empty() || job_id.len() > 128)
        {
            return Err(de::Error::custom("jobId must be 1..=128 bytes"));
        }
        if let Some(state) = &raw.state
            && !matches!(state.as_str(), "running" | "idle" | "error")
        {
            return Err(de::Error::custom("state must be running, idle or error"));
        }
        if let Some(code) = &raw.error_code
            && (code.is_empty() || code.len() > 64)
        {
            return Err(de::Error::custom("errorCode must be 1..=64 bytes"));
        }
        if let Some(message) = &raw.error_message
            && (message.is_empty() || message.len() > 256)
        {
            return Err(de::Error::custom("errorMessage must be 1..=256 bytes"));
        }
        Ok(Hashrate {
            sampled_at: raw.sampled_at,
            window_ms: raw.window_ms,
            hashes_per_second: raw.hashes_per_second,
            devices: raw.devices,
            backend: raw.backend,
            threads: raw.threads,
            job_id: raw.job_id,
            shares: raw.shares,
            state: raw.state,
            error_code: raw.error_code,
            error_message: raw.error_message,
            details: raw.details,
        })
    }
}

// ---------------------------------------------------------------------------
// stats
// ---------------------------------------------------------------------------

/// Display-oriented aggregate: selected wire fields plus the untouched payload.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub pool_hashrate: Option<String>,
    pub miners: Option<u64>,
    pub epoch_progress: Option<f64>,
    pub raw: Value,
}

impl<'de> Deserialize<'de> for Stats {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Value::deserialize(deserializer)?;
        let entries =
            map_entries(&raw).ok_or_else(|| de::Error::custom("stats payload must be a map"))?;
        let pool_hashrate = match lookup(entries, "poolHashrate") {
            Some(value) => {
                let text = value
                    .as_str()
                    .ok_or_else(|| de::Error::custom("poolHashrate must be a string"))?;
                if !ids::is_decimal_fraction(text) {
                    return Err(de::Error::custom("poolHashrate is not a decimal fraction"));
                }
                Some(text.to_owned())
            }
            None => None,
        };
        let miners = match lookup(entries, "minersOnline") {
            Some(value) => Some(
                value_u64(value).ok_or_else(|| de::Error::custom("minersOnline must be uint64"))?,
            ),
            None => None,
        };
        let epoch_progress = match lookup(entries, "epochProgress") {
            Some(Value::F32(value)) => Some(f64::from(*value)),
            Some(Value::F64(value)) => Some(*value),
            Some(Value::Integer(integer)) => integer.as_f64(),
            Some(_) => return Err(de::Error::custom("epochProgress must be numeric")),
            None => None,
        };
        if let Some(progress) = epoch_progress
            && !(0.0..=1.0).contains(&progress)
        {
            return Err(de::Error::custom("epochProgress must be within 0..=1"));
        }
        Ok(Stats {
            pool_hashrate,
            miners,
            epoch_progress,
            raw,
        })
    }
}

// ---------------------------------------------------------------------------
// ping / pong / close
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    pub nonce: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pong {
    pub nonce: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Close {
    pub code: u16,
    #[serde(deserialize_with = "validate::close_reason")]
    pub reason: String,
    pub retryable: bool,
}

/// Type string for a decoded envelope, or `None` when it is not a GPP/1 type.
pub fn message_type(envelope: &Envelope) -> Option<&'static str> {
    MESSAGE_TYPES
        .into_iter()
        .find(|kind| *kind == envelope.kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(
            entries
                .into_iter()
                .map(|(key, value)| (Value::from(key), value))
                .collect(),
        )
    }

    fn text(value: &str) -> Value {
        Value::from(value)
    }

    fn number(value: u64) -> Value {
        Value::from(value)
    }

    fn hello(auth: Value) -> Value {
        object(vec![
            ("protocolVersion", text("1.0.0")),
            (
                "client",
                object(vec![
                    ("name", text("glyph-tui")),
                    ("version", text("0.1.0")),
                    ("platform", text("linux")),
                    ("arch", text("x86_64")),
                ]),
            ),
            ("capabilities", Value::Array(vec![text("gpp/resume-1")])),
            ("auth", auth),
        ])
    }

    #[test]
    fn hello_requires_a_rig_token() {
        assert!(decode_payload::<Hello>(&hello(object(vec![]))).is_err());
        assert!(decode_payload::<Hello>(&hello(object(vec![("rigToken", text(""))]))).is_err());
        let parsed =
            decode_payload::<Hello>(&hello(object(vec![("rigToken", text("gpr_token"))]))).unwrap();
        assert_eq!(parsed.auth.rig_token, "gpr_token");
        assert_eq!(parsed.arch, "x86_64");
        assert_eq!(parsed.accounting_mode, None);
    }

    #[test]
    fn hello_rejects_unknown_capabilities_and_platforms() {
        let mut payload = hello(object(vec![("rigToken", text("token"))]));
        if let Value::Map(entries) = &mut payload {
            for (key, value) in entries.iter_mut() {
                if key.as_str() == Some("capabilities") {
                    *value = Value::Array(vec![text("gpp/Resume-1")]);
                }
                if key.as_str() == Some("client")
                    && let Value::Map(client) = value
                {
                    for (key, value) in client.iter_mut() {
                        if key.as_str() == Some("platform") {
                            *value = text("plan9");
                        }
                    }
                }
            }
        }
        assert!(decode_payload::<Hello>(&payload).is_err());
    }

    #[test]
    fn welcome_limits_and_heartbeat_are_bounded() {
        let welcome = |frame: u64, interval: u64, timeout: u64| {
            object(vec![
                ("sessionId", text("01KC1C98W00000000000000003")),
                ("protocolVersion", text("1.0.0")),
                ("capabilities", Value::Array(vec![])),
                ("serverTime", number(1_765_278_000_123)),
                (
                    "heartbeat",
                    object(vec![
                        ("intervalMs", number(interval)),
                        ("timeoutMs", number(timeout)),
                    ]),
                ),
                ("resumed", Value::Boolean(false)),
                (
                    "limits",
                    object(vec![
                        ("maxFrameBytes", number(frame)),
                        ("maxInflightShares", number(8)),
                        ("shareDeadlineGraceMs", number(2_000)),
                    ]),
                ),
            ])
        };
        assert!(decode_payload::<Welcome>(&welcome(262_144, 15_000, 45_000)).is_ok());
        assert!(decode_payload::<Welcome>(&welcome(262_143, 15_000, 45_000)).is_err());
        assert!(decode_payload::<Welcome>(&welcome(262_144, 5_000, 9_999)).is_err());
        assert!(decode_payload::<Welcome>(&welcome(262_144, 15_000, 29_999)).is_err());
    }

    #[test]
    fn epoch_requires_ordered_bounds() {
        let epoch = |starts_at: u64, ends_at: u64| {
            object(vec![
                ("epoch", number(42)),
                ("phase", text("mining")),
                ("startsAt", number(starts_at)),
                ("endsAt", number(ends_at)),
            ])
        };
        assert!(decode_payload::<Epoch>(&epoch(10, 11)).is_ok());
        assert!(decode_payload::<Epoch>(&epoch(10, 10)).is_err());
    }

    #[test]
    fn nonce_range_rejects_inverted_bounds() {
        assert!(
            decode_payload::<NonceRange>(&object(vec![
                ("min", text("1")),
                ("max", text("18446744073709551615")),
            ]))
            .is_ok()
        );
        assert!(
            decode_payload::<NonceRange>(&object(vec![("min", text("2")), ("max", text("1")),]))
                .is_err()
        );
    }

    fn walk(arms: Value, extra: Vec<(&str, Value)>) -> Value {
        let mut entries = vec![("arms", arms), ("salt", text("9000000000000000"))];
        entries.extend(extra);
        object(entries)
    }

    #[test]
    fn walk_arms_and_cut_are_validated() {
        let arms =
            |l: u64, k: u64, weight: u64| Value::Array(vec![number(l), number(k), number(weight)]);
        let valid = walk(
            Value::Array(vec![arms(10, 36, 50), arms(1, 0, 7)]),
            vec![
                ("cut", Value::Array(vec![number(1), number(3071)])),
                ("cutSteps", number(4)),
            ],
        );
        let parsed = decode_payload::<Walk>(&valid).unwrap();
        assert_eq!(parsed.arms.len(), 2);
        assert_eq!(
            parsed.arms[0],
            WalkArm {
                l: 10,
                k: 36,
                weight: 50
            }
        );
        assert_eq!(parsed.cut.as_deref(), Some(&[1, 3071][..]));
        assert_eq!(parsed.cut_steps, Some(4));
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            serde_json::json!({
                "arms": [[10, 36, 50], [1, 0, 7]],
                "salt": "9000000000000000",
                "cut": [1, 3071],
                "cutSteps": 4,
            })
        );

        assert!(decode_payload::<Walk>(&walk(Value::Array(vec![]), vec![])).is_err());
        assert!(decode_payload::<Walk>(&walk(Value::Array(vec![arms(0, 0, 1)]), vec![])).is_err());
        assert!(decode_payload::<Walk>(&walk(Value::Array(vec![arms(11, 0, 1)]), vec![])).is_err());
        assert!(
            decode_payload::<Walk>(&walk(Value::Array(vec![arms(1, 256, 1)]), vec![])).is_err()
        );
        assert!(decode_payload::<Walk>(&walk(Value::Array(vec![arms(1, 0, 0)]), vec![])).is_err());
        assert!(
            decode_payload::<Walk>(&walk(
                Value::Array(vec![arms(1, 0, 1)]),
                vec![("cut", Value::Array(vec![number(1)]))],
            ))
            .is_err()
        );
        assert!(
            decode_payload::<Walk>(&walk(
                Value::Array(vec![arms(1, 0, 1)]),
                vec![("cutSteps", number(1))],
            ))
            .is_err()
        );
        assert!(
            decode_payload::<Walk>(&walk(
                Value::Array(vec![arms(1, 0, 1)]),
                vec![
                    ("cut", Value::Array(vec![number(1), number(1)])),
                    ("cutSteps", number(1)),
                ],
            ))
            .is_err()
        );
        assert!(
            decode_payload::<Walk>(&walk(
                Value::Array(vec![arms(1, 0, 1)]),
                vec![
                    ("cut", Value::Array(vec![number(3_072)])),
                    ("cutSteps", number(1)),
                ],
            ))
            .is_err()
        );
        assert!(
            decode_payload::<Walk>(&walk(
                Value::Array(vec![arms(1, 0, 1)]),
                vec![
                    ("cut", Value::Array(vec![number(1)])),
                    ("cutSteps", number(0)),
                ],
            ))
            .is_err()
        );
    }

    #[test]
    fn verdict_requires_a_reason_unless_accepted() {
        let verdict = |status: &str, reason: Option<&str>| {
            let mut entries = vec![
                ("shareId", text("0192f3a4-5b6c-7d8e-9f01-23456789abcd")),
                ("status", text(status)),
                ("stage", text("pool")),
                ("final", Value::Boolean(true)),
                ("duplicate", Value::Boolean(false)),
            ];
            if let Some(reason) = reason {
                entries.push(("reasonCode", text(reason)));
            }
            object(entries)
        };
        assert!(decode_payload::<Verdict>(&verdict("accepted", None)).is_ok());
        assert!(decode_payload::<Verdict>(&verdict("rejected", None)).is_err());
        assert!(decode_payload::<Verdict>(&verdict("rejected", Some("JOB_STALE"))).is_ok());
        assert!(decode_payload::<Verdict>(&verdict("unknown", Some("JOB_STALE"))).is_err());
    }

    #[test]
    fn integral_fields_reject_floats() {
        let ping = object(vec![("nonce", Value::F64(1.0))]);
        assert!(decode_payload::<Ping>(&ping).is_err());
    }

    fn hashrate_device(id: &str) -> HashrateDevice {
        HashrateDevice {
            id: id.to_owned(),
            hashes_per_second: "123.4".to_owned(),
            kind: Some("gpu".to_owned()),
            model: Some("NVIDIA GeForce RTX 4090".to_owned()),
            utilization_percent: Some(42.5),
            temperature_c: Some(61.0),
            power_w: Some(125.3),
            fan_percent: Some(55.0),
            fan_rpm: Some(1450),
            core_clock_mhz: Some(2520),
            memory_clock_mhz: Some(10501),
            memory_used_mb: Some(2048),
            memory_total_mb: Some(24576),
            threads: None,
        }
    }

    #[test]
    fn hashrate_device_optional_fields_round_trip_as_canonical_strings() {
        let hashrate = Hashrate {
            sampled_at: 1_765_278_005_000,
            window_ms: 5_000,
            hashes_per_second: "123.4".to_owned(),
            devices: vec![hashrate_device("gpu0")],
            backend: Some("gpu".to_owned()),
            threads: Some(1),
            job_id: None,
            shares: None,
            state: Some("running".to_owned()),
            error_code: None,
            error_message: None,
            details: None,
        };

        let value = serde_json::to_value(&hashrate).unwrap();
        let device = &value["devices"][0];
        assert_eq!(device["utilizationPercent"], "42.5");
        assert_eq!(device["temperatureC"], "61");
        assert_eq!(device["powerW"], "125.3");
        assert_eq!(device["fanPercent"], "55");
        assert_eq!(device["coreClockMhz"], 2520);
        assert!(device.get("threads").is_none());

        let decoded: Hashrate = serde_json::from_value(value).expect("decode round trip");
        assert_eq!(decoded, hashrate);
    }

    #[test]
    fn hashrate_device_rejects_invalid_metrics() {
        let mut value = serde_json::json!({
            "id": "gpu0",
            "hashesPerSecond": "123.4",
            "utilizationPercent": "142.5",
        });
        assert!(serde_json::from_value::<HashrateDevice>(value.clone()).is_err());

        value["utilizationPercent"] = serde_json::json!(42.5);
        assert!(serde_json::from_value::<HashrateDevice>(value).is_err());
    }

    fn miner_details() -> MinerDetails {
        MinerDetails {
            algorithm: Some("bpp9000/1.0.0".to_owned()),
            endpoint: Some("wss://api.pool.glyphq.org/gpp/v1".to_owned()),
            uptime_seconds: Some(3_600),
            attempts: Some(123_456),
            candidates: Some(12),
            best_score: Some("4100".to_owned()),
            shares: Some(MinerDetailsShares {
                inflight: Some(1),
                queued: Some(2),
                stale: Some(0),
                duplicates: Some(0),
                provider_pending: Some(1),
            }),
            job_deadline: Some(1_765_389_600_000),
            phase: Some("mining".to_owned()),
            pool_threshold: Some("4350".to_owned()),
            network_threshold: Some("3504".to_owned()),
            rtt_ms: Some("42.5".to_owned()),
        }
    }

    #[test]
    fn hashrate_details_round_trip() {
        let hashrate = Hashrate {
            sampled_at: 1_765_278_005_000,
            window_ms: 1_000,
            hashes_per_second: "123.4".to_owned(),
            devices: Vec::new(),
            backend: Some("cpu".to_owned()),
            threads: Some(8),
            job_id: Some("01J0JOB".to_owned()),
            shares: None,
            state: Some("running".to_owned()),
            error_code: None,
            error_message: None,
            details: Some(miner_details()),
        };

        let value = serde_json::to_value(&hashrate).unwrap();
        let details = &value["details"];
        assert_eq!(details["algorithm"], "bpp9000/1.0.0");
        assert_eq!(details["bestScore"], "4100");
        assert_eq!(details["shares"]["providerPending"], 1);
        assert_eq!(details["rttMs"], "42.5");

        let decoded: Hashrate = serde_json::from_value(value).expect("details round trip");
        assert_eq!(decoded, hashrate);
    }

    #[test]
    fn hashrate_details_omit_unknown_fields() {
        let details = MinerDetails {
            algorithm: None,
            endpoint: None,
            uptime_seconds: None,
            attempts: None,
            candidates: None,
            best_score: None,
            shares: None,
            job_deadline: None,
            phase: None,
            pool_threshold: None,
            network_threshold: None,
            rtt_ms: None,
        };
        let value = serde_json::to_value(&details).unwrap();
        assert_eq!(value, serde_json::json!({}));
    }

    #[test]
    fn hashrate_details_reject_invalid_values() {
        let mut details = serde_json::to_value(miner_details()).unwrap();
        details["phase"] = serde_json::json!("paused");
        assert!(serde_json::from_value::<MinerDetails>(details).is_err());

        let mut details = serde_json::to_value(miner_details()).unwrap();
        details["bestScore"] = serde_json::json!(4100);
        assert!(serde_json::from_value::<MinerDetails>(details).is_err());

        let mut details = serde_json::to_value(miner_details()).unwrap();
        details["rttMs"] = serde_json::json!(42.5);
        assert!(serde_json::from_value::<MinerDetails>(details).is_err());
    }

    fn share_payload(extra: Vec<(&str, Value)>) -> Value {
        let mut entries = vec![
            ("shareId", text("0192f3a4-5b6c-7d8e-9f01-23456789abcd")),
            ("jobId", text("01KC1C98W00000000000000006")),
            ("nonce", text("123456789")),
            ("solution", Value::Binary(vec![0x55; 32])),
        ];
        entries.extend(extra);
        object(entries)
    }

    #[test]
    fn share_parent_proof_is_optional_and_bounded() {
        let legacy = decode_payload::<SharePayload>(&share_payload(Vec::new())).unwrap();
        assert_eq!(legacy.parent_error, None);
        assert_eq!(legacy.parent_shift, None);

        let proof = decode_payload::<SharePayload>(&share_payload(vec![
            ("parentError", text("1000000000001")),
            ("parentShift", number(4)),
        ]))
        .unwrap();
        assert_eq!(proof.parent_error.as_deref(), Some("1000000000001"));
        assert_eq!(proof.parent_shift, Some(4));

        assert!(
            decode_payload::<SharePayload>(&share_payload(vec![("parentShift", number(169),)]))
                .is_err()
        );
        assert!(
            decode_payload::<SharePayload>(&share_payload(vec![("parentError", text("01"),)]))
                .is_err()
        );
    }
}
