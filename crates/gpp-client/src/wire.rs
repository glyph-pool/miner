//! GPP/1 wire encoding and raw-payload decoding helpers.
//!
//! Inbound typed payloads are decoded by `gpp-core`; outbound payloads are built
//! here as MessagePack values because the client owns the envelope ids and
//! timestamps used for resend-exact outbox frames.

use gpp_core::{Category, Envelope, Error, Hashrate, PROTOCOL_VERSION, encode_envelope, new_ulid};
use rmpv::Value;

/// Protocol version offered in `hello`.
pub const OFFERED_VERSION: &str = PROTOCOL_VERSION;
/// WebSocket subprotocol selected for GPP/1.
pub const SUBPROTOCOL_NAME: &str = gpp_core::SUBPROTOCOL;

pub(crate) fn object(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(key, value)| (Value::from(key), value))
            .collect(),
    )
}

pub(crate) fn string(value: impl Into<String>) -> Value {
    Value::from(value.into())
}

pub(crate) fn binary(value: impl Into<Vec<u8>>) -> Value {
    Value::Binary(value.into())
}

pub(crate) fn array(values: Vec<Value>) -> Value {
    Value::Array(values)
}

/// Looks up a string-keyed map field.
pub(crate) fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let Value::Map(entries) = value else {
        return None;
    };
    entries
        .iter()
        .find(|(candidate, _)| candidate.as_str() == Some(key))
        .map(|(_, value)| value)
}

pub(crate) fn as_str(value: &Value) -> Option<&str> {
    value.as_str()
}

pub(crate) fn as_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Integer(integer) => integer.as_u64(),
        Value::String(text) => text.as_str().and_then(|text| text.parse().ok()),
        _ => None,
    }
}

pub(crate) fn as_bool(value: &Value) -> Option<bool> {
    value.as_bool()
}

pub(crate) fn envelope(kind: &str, id: &str, ts: u64, payload: Value) -> Result<Vec<u8>, Error> {
    encode_envelope(&Envelope {
        version: 1,
        kind: kind.to_string(),
        id: id.to_string(),
        timestamp: ts,
        payload,
    })
}

pub(crate) struct Hello<'a> {
    pub rig_id: &'a str,
    pub client_version: &'a str,
    pub platform: &'a str,
    pub arch: &'a str,
    pub capabilities: &'a [String],
    pub accounting_mode: Option<&'a str>,
    pub lane: Option<u32>,
    pub resume_token: Option<&'a str>,
}

pub(crate) fn hello_frame(hello: &Hello<'_>, now_ms: u64) -> Result<Vec<u8>, Error> {
    let client = object(vec![
        ("name", string("glyph-tui")),
        ("version", string(hello.client_version)),
        ("platform", string(hello.platform)),
        ("arch", string(hello.arch)),
    ]);
    let auth = object(vec![("rigToken", string(hello.rig_id))]);
    let capabilities = array(
        hello
            .capabilities
            .iter()
            .map(|capability| string(capability.clone()))
            .collect(),
    );
    let mut payload = vec![
        ("protocolVersion", string(OFFERED_VERSION)),
        ("client", client),
        ("capabilities", capabilities),
        ("auth", auth),
    ];
    if let Some(mode) = hello.accounting_mode {
        payload.push(("accountingMode", string(mode)));
    }
    if let Some(lane) = hello.lane {
        payload.push(("lane", Value::from(lane)));
    }
    if let Some(token) = hello.resume_token {
        payload.push(("resume", object(vec![("token", string(token))])));
    }
    envelope("hello", &new_ulid(), now_ms, object(payload))
}

pub(crate) fn ping_frame(nonce: u64, now_ms: u64) -> Result<Vec<u8>, Error> {
    envelope(
        "ping",
        &new_ulid(),
        now_ms,
        object(vec![("nonce", Value::from(nonce))]),
    )
}

pub(crate) fn pong_frame(
    nonce: u64,
    server_time: Option<u64>,
    now_ms: u64,
) -> Result<Vec<u8>, Error> {
    let mut payload = vec![("nonce", Value::from(nonce))];
    if let Some(server_time) = server_time {
        payload.push(("serverTime", Value::from(server_time)));
    }
    envelope("pong", &new_ulid(), now_ms, object(payload))
}

pub(crate) fn share_frame(
    share_id: &str,
    message_id: &str,
    job_id: &str,
    nonce: &str,
    solution: &[u8; 32],
    ts: u64,
) -> Result<Vec<u8>, Error> {
    let payload = object(vec![
        ("shareId", string(share_id)),
        ("jobId", string(job_id)),
        ("nonce", string(nonce)),
        ("solution", binary(solution.to_vec())),
    ]);
    envelope("share", message_id, ts, payload)
}

pub(crate) fn hashrate_frame(hashrate: &Hashrate, now_ms: u64) -> Result<Vec<u8>, Error> {
    let mut payload = vec![
        ("sampledAt", Value::from(hashrate.sampled_at)),
        ("windowMs", Value::from(hashrate.window_ms)),
        (
            "hashesPerSecond",
            string(hashrate.hashes_per_second.clone()),
        ),
    ];
    if !hashrate.devices.is_empty() {
        let devices = hashrate
            .devices
            .iter()
            .map(|device| {
                object(vec![
                    ("id", string(device.id.clone())),
                    ("hashesPerSecond", string(device.hashes_per_second.clone())),
                ])
            })
            .collect();
        payload.push(("devices", array(devices)));
    }
    if let Some(backend) = &hashrate.backend {
        payload.push(("backend", string(backend.clone())));
    }
    if let Some(threads) = hashrate.threads {
        payload.push(("threads", Value::from(threads)));
    }
    if let Some(job_id) = &hashrate.job_id {
        payload.push(("jobId", string(job_id.clone())));
    }
    if let Some(shares) = &hashrate.shares {
        payload.push((
            "shares",
            object(vec![
                ("submitted", Value::from(shares.submitted)),
                ("accepted", Value::from(shares.accepted)),
                ("rejected", Value::from(shares.rejected)),
            ]),
        ));
    }
    if let Some(state) = &hashrate.state {
        payload.push(("state", string(state.clone())));
    }
    if let Some(code) = &hashrate.error_code {
        payload.push(("errorCode", string(code.clone())));
    }
    if let Some(message) = &hashrate.error_message {
        payload.push(("errorMessage", string(message.clone())));
    }
    envelope("hashrate", &new_ulid(), now_ms, object(payload))
}

pub(crate) fn close_frame(
    code: u16,
    reason: &str,
    retryable: bool,
    now_ms: u64,
) -> Result<Vec<u8>, Error> {
    let payload = object(vec![
        ("code", Value::from(code)),
        ("reason", string(reason)),
        ("retryable", Value::from(retryable)),
    ]);
    envelope("close", &new_ulid(), now_ms, payload)
}

pub(crate) fn error(
    code: &str,
    message: impl Into<String>,
    category: Category,
    retryable: bool,
) -> Error {
    Error {
        code: code.to_string(),
        message: message.into(),
        category,
        retryable,
        detail: None,
    }
}
