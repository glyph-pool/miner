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
    share: &gpp_core::Share,
    ts: u64,
) -> Result<Vec<u8>, Error> {
    let payload = object(vec![
        ("shareId", string(share_id)),
        ("jobId", string(share.job_id.clone())),
        ("nonce", string(share.nonce.clone())),
        ("solution", binary(share.solution.to_vec())),
        ("parentError", string(share.parent_error.clone())),
        ("parentShift", Value::from(u64::from(share.parent_shift))),
    ]);
    envelope("share", message_id, ts, payload)
}

fn hashrate_device(device: &gpp_core::HashrateDevice) -> Value {
    let mut entries = vec![
        ("id", string(device.id.clone())),
        ("hashesPerSecond", string(device.hashes_per_second.clone())),
    ];
    if let Some(kind) = &device.kind {
        entries.push(("kind", string(kind.clone())));
    }
    if let Some(model) = &device.model {
        entries.push(("model", string(model.clone())));
    }
    if let Some(value) = device.utilization_percent {
        entries.push((
            "utilizationPercent",
            string(gpp_core::message::metric_string(value)),
        ));
    }
    if let Some(value) = device.temperature_c {
        entries.push((
            "temperatureC",
            string(gpp_core::message::metric_string(value)),
        ));
    }
    if let Some(value) = device.power_w {
        entries.push(("powerW", string(gpp_core::message::metric_string(value))));
    }
    if let Some(value) = device.fan_percent {
        entries.push((
            "fanPercent",
            string(gpp_core::message::metric_string(value)),
        ));
    }
    if let Some(value) = device.fan_rpm {
        entries.push(("fanRpm", Value::from(value)));
    }
    if let Some(value) = device.core_clock_mhz {
        entries.push(("coreClockMhz", Value::from(value)));
    }
    if let Some(value) = device.memory_clock_mhz {
        entries.push(("memoryClockMhz", Value::from(value)));
    }
    if let Some(value) = device.memory_used_mb {
        entries.push(("memoryUsedMb", Value::from(value)));
    }
    if let Some(value) = device.memory_total_mb {
        entries.push(("memoryTotalMb", Value::from(value)));
    }
    if let Some(value) = device.threads {
        entries.push(("threads", Value::from(value)));
    }
    object(entries)
}

fn miner_details(details: &gpp_core::MinerDetails) -> Value {
    let mut entries = Vec::new();
    if let Some(algorithm) = &details.algorithm {
        entries.push(("algorithm", string(algorithm.clone())));
    }
    if let Some(endpoint) = &details.endpoint {
        entries.push(("endpoint", string(endpoint.clone())));
    }
    if let Some(value) = details.uptime_seconds {
        entries.push(("uptimeSeconds", Value::from(value)));
    }
    if let Some(value) = details.attempts {
        entries.push(("attempts", Value::from(value)));
    }
    if let Some(value) = details.candidates {
        entries.push(("candidates", Value::from(value)));
    }
    if let Some(value) = &details.best_score {
        entries.push(("bestScore", string(value.clone())));
    }
    if let Some(shares) = &details.shares {
        let mut counters = Vec::new();
        if let Some(value) = shares.inflight {
            counters.push(("inflight", Value::from(value)));
        }
        if let Some(value) = shares.queued {
            counters.push(("queued", Value::from(value)));
        }
        if let Some(value) = shares.stale {
            counters.push(("stale", Value::from(value)));
        }
        if let Some(value) = shares.duplicates {
            counters.push(("duplicates", Value::from(value)));
        }
        if let Some(value) = shares.provider_pending {
            counters.push(("providerPending", Value::from(value)));
        }
        if !counters.is_empty() {
            entries.push(("shares", object(counters)));
        }
    }
    if let Some(value) = details.job_deadline {
        entries.push(("jobDeadline", Value::from(value)));
    }
    if let Some(value) = &details.phase {
        entries.push(("phase", string(value.clone())));
    }
    if let Some(value) = &details.pool_threshold {
        entries.push(("poolThreshold", string(value.clone())));
    }
    if let Some(value) = &details.network_threshold {
        entries.push(("networkThreshold", string(value.clone())));
    }
    if let Some(value) = &details.rtt_ms {
        entries.push(("rttMs", string(value.clone())));
    }
    object(entries)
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
        let devices = hashrate.devices.iter().map(hashrate_device).collect();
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
    if let Some(details) = &hashrate.details {
        payload.push(("details", miner_details(details)));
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpp_core::{decode_envelope, decode_payload};

    #[test]
    fn hashrate_frame_carries_optional_device_telemetry() {
        let hashrate = Hashrate {
            sampled_at: 1_765_278_005_000,
            window_ms: 5_000,
            hashes_per_second: "123.4".to_owned(),
            devices: vec![
                gpp_core::HashrateDevice {
                    id: "cpu".to_owned(),
                    hashes_per_second: "100.0".to_owned(),
                    kind: Some("cpu".to_owned()),
                    model: Some("AMD Ryzen 9 7950X".to_owned()),
                    utilization_percent: Some(42.5),
                    temperature_c: Some(61.0),
                    power_w: Some(125.3),
                    fan_percent: None,
                    fan_rpm: None,
                    core_clock_mhz: Some(5200),
                    memory_clock_mhz: None,
                    memory_used_mb: None,
                    memory_total_mb: None,
                    threads: Some(32),
                },
                gpp_core::HashrateDevice {
                    id: "gpu0".to_owned(),
                    hashes_per_second: "0.0".to_owned(),
                    kind: Some("gpu".to_owned()),
                    model: Some("NVIDIA GeForce RTX 4090".to_owned()),
                    utilization_percent: Some(98.0),
                    temperature_c: Some(72.0),
                    power_w: Some(410.5),
                    fan_percent: Some(55.0),
                    fan_rpm: Some(1450),
                    core_clock_mhz: Some(2520),
                    memory_clock_mhz: Some(10501),
                    memory_used_mb: Some(2048),
                    memory_total_mb: Some(24576),
                    threads: None,
                },
            ],
            backend: Some("cpu".to_owned()),
            threads: Some(32),
            job_id: None,
            shares: None,
            state: Some("running".to_owned()),
            error_code: None,
            error_message: None,
            details: Some(gpp_core::MinerDetails {
                algorithm: Some("bpp9000/1.0.0".to_owned()),
                endpoint: Some("wss://api.pool.glyphq.org/gpp/v1".to_owned()),
                uptime_seconds: Some(3_600),
                attempts: Some(123_456),
                candidates: Some(12),
                best_score: Some("4100".to_owned()),
                shares: Some(gpp_core::MinerDetailsShares {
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
            }),
        };

        let bytes = hashrate_frame(&hashrate, 1_765_278_005_001).unwrap();
        let envelope = decode_envelope(&bytes).unwrap();
        let decoded: Hashrate = decode_payload(&envelope.payload).unwrap();
        assert_eq!(decoded, hashrate);
        let details = field(&envelope.payload, "details").expect("details field");
        assert_eq!(
            as_str(field(details, "algorithm").unwrap()),
            Some("bpp9000/1.0.0")
        );
        assert_eq!(
            as_u64(field(details, "jobDeadline").unwrap()),
            Some(1_765_389_600_000)
        );
        assert_eq!(as_str(field(details, "rttMs").unwrap()), Some("42.5"));
        let shares = field(details, "shares").unwrap();
        assert_eq!(as_u64(field(shares, "providerPending").unwrap()), Some(1));
    }
}
