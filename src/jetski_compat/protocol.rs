//! Exact provider wire schemas.
//!
//! Field names are PascalCase on the wire except the ANT work-refresh payloads
//! and `AntSolutionReceipt`, which are camelCase. The recovered Go structs use
//! `encoding/json` with these tags; `omitempty` is reproduced with
//! `skip_serializing_if`. Pointer/int optional values are serialized as `null`
//! because the Go structs have no `omitempty` on them.
//!
//! Message numbers:
//!
//! | # | message |
//! |---|---|
//! | 1 | AuthenticateRequest |
//! | 2 | AuthenticateResponse |
//! | 5 | KeepAliveRequest (also the worker report) |
//! | 7 | TaskStream |
//! | 9 | TaskRequest (inferred from the 10 response) |
//! | 10 | TaskResponse |
//! | 11 | SolutionSubmitRequest |
//! | 12 | SolutionSubmitResponse |
//! | 13 | WorkerRequest |
//! | 14 | WorkerResponse |
//! | 15 | AntTunnelRequest |
//! | 16 | AntTunnelResponse |

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::jetski_compat::MESSAGE_VERSION;

/// Numeric `MessageType` values.
pub mod message_type {
    pub const AUTHENTICATE_REQUEST: i64 = 1;
    pub const AUTHENTICATE_RESPONSE: i64 = 2;
    pub const KEEP_ALIVE_REQUEST: i64 = 5;
    pub const TASK_STREAM: i64 = 7;
    pub const TASK_REQUEST: i64 = 9;
    pub const TASK_RESPONSE: i64 = 10;
    pub const SOLUTION_SUBMIT_REQUEST: i64 = 11;
    pub const SOLUTION_SUBMIT_RESPONSE: i64 = 12;
    pub const WORKER_REQUEST: i64 = 13;
    pub const WORKER_RESPONSE: i64 = 14;
    pub const ANT_TUNNEL_REQUEST: i64 = 15;
    pub const ANT_TUNNEL_RESPONSE: i64 = 16;
}

/// The two-field prefix every provider frame carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Envelope {
    pub message_type: i64,
    pub message_version: i64,
}

impl Default for Envelope {
    fn default() -> Self {
        Self {
            message_type: 0,
            message_version: MESSAGE_VERSION,
        }
    }
}

impl Envelope {
    pub fn new(message_type: i64) -> Self {
        Self {
            message_type,
            message_version: MESSAGE_VERSION,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AuthenticateRequest {
    pub token: String,
    pub device_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub payout_id: String,
    pub os: String,
    pub trainer_type: i64,
    pub pps: bool,
    pub version: String,
    pub alias: String,
    /// Go field is `AppId interface{}`; the recovered client leaves it `nil`,
    /// which `encoding/json` writes as `null`.
    pub app_id: Value,
    /// Go type is `*string` with no `omitempty`: absent is `null`.
    pub cpu_model: Option<String>,
    pub gpu_model: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    pub message_version: i64,
    pub message_type: i64,
}

impl AuthenticateRequest {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        token: impl Into<String>,
        device_id: impl Into<String>,
        os: impl Into<String>,
        trainer_type: i64,
        version: impl Into<String>,
        alias: impl Into<String>,
    ) -> Self {
        Self {
            token: token.into(),
            device_id: device_id.into(),
            payout_id: String::new(),
            os: os.into(),
            trainer_type,
            pps: false,
            version: version.into(),
            alias: alias.into(),
            app_id: Value::Null,
            cpu_model: None,
            gpu_model: None,
            capabilities: Vec::new(),
            message_version: MESSAGE_VERSION,
            message_type: message_type::AUTHENTICATE_REQUEST,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AuthenticateResponse {
    pub success: bool,
    pub message: String,
    pub is_live_connection: bool,
    pub minimum_client_version: String,
    pub instance_index: i64,
    pub message_version: i64,
    pub message_type: i64,
}

/// The worker report and keepalive are the same wire message.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct KeepAliveRequest {
    pub device_id: String,
    pub wallet: String,
    /// Go type is `*string` with no `omitempty`.
    pub current_identity: Option<String>,
    pub public_key: Option<String>,
    pub current_its: i64,
    pub epoch: i64,
    pub shares: i64,
    pub shares_submitted: i64,
    pub solutions: i64,
    pub solutions_submitted: i64,
    pub shares_invalid: i64,
    pub solutions_invalid: i64,
    pub trainer_version: Option<String>,
    pub trainer_versions: BTreeMap<String, String>,
    pub hashrates: BTreeMap<String, i64>,
    pub message_version: i64,
    pub message_type: i64,
}

impl KeepAliveRequest {
    pub fn new(device_id: impl Into<String>, wallet: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
            wallet: wallet.into(),
            trainer_versions: BTreeMap::new(),
            hashrates: BTreeMap::new(),
            message_version: MESSAGE_VERSION,
            message_type: message_type::KEEP_ALIVE_REQUEST,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TaskRequest {
    pub message_version: i64,
    pub message_type: i64,
}

impl TaskRequest {
    pub fn new() -> Self {
        Self {
            message_version: MESSAGE_VERSION,
            message_type: message_type::TASK_REQUEST,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TaskResponse {
    pub epoch: i64,
    pub public_key: String,
    pub identity: String,
    pub miner_hash: String,
    /// Go type is `*int` with no `omitempty`.
    pub amount_of_threads: Option<i64>,
    pub max_keep_duration: i64,
    pub random_mining_seed: String,
    pub message_version: i64,
    pub message_type: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TaskStream {
    pub is_empty: bool,
    pub seed: String,
    pub start_tick: i64,
    pub end_tick: i64,
    pub created: String,
    pub message_version: i64,
    pub message_type: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct WorkerRequest {
    /// Runner name -> trimmed package hash.
    pub trainer_types: BTreeMap<String, String>,
    pub message_version: i64,
    pub message_type: i64,
}

impl WorkerRequest {
    pub fn new(trainer_types: BTreeMap<String, String>) -> Self {
        Self {
            trainer_types,
            message_version: MESSAGE_VERSION,
            message_type: message_type::WORKER_REQUEST,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct WorkerResponse {
    pub trainer_type: i64,
    pub service_flag: bool,
    pub flags: Vec<String>,
    pub hash: String,
    /// Go type is `*string` with no `omitempty`: absent is `null`.
    pub call_scheme: Option<String>,
    pub is_compressed: bool,
    pub is_url: bool,
    pub data: String,
    pub epoch: i64,
    pub threshold: i64,
    pub random_seed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ant: Option<AntTrainerConfig>,
    pub message_version: i64,
    pub message_type: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AntTrainerConfig {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub transport: String,
    pub protocol_version: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SolutionSubmitRequest {
    pub local_created_date: String,
    pub device_id: String,
    pub epoch: i64,
    pub public_key: String,
    pub solution: String,
    pub random_mining_seed: String,
    /// Go type is `*int` with no `omitempty`.
    pub seconds_to_score_point: Option<i64>,
    /// The provider's field name really does contain the `Seonc` typo.
    #[serde(rename = "IterationsPerSeoncForScorePoint")]
    pub iterations_per_seonc_for_score_point: Option<i64>,
    pub score: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ant: Option<AntSolutionReceipt>,
    pub message_version: i64,
    pub message_type: i64,
}

impl SolutionSubmitRequest {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        local_created_date: impl Into<String>,
        device_id: impl Into<String>,
        epoch: i64,
        public_key: impl Into<String>,
        solution: impl Into<String>,
        random_mining_seed: impl Into<String>,
        score: i64,
        ant: Option<AntSolutionReceipt>,
    ) -> Self {
        Self {
            local_created_date: local_created_date.into(),
            device_id: device_id.into(),
            epoch,
            public_key: public_key.into(),
            solution: solution.into(),
            random_mining_seed: random_mining_seed.into(),
            seconds_to_score_point: None,
            iterations_per_seonc_for_score_point: None,
            score,
            ant,
            message_version: MESSAGE_VERSION,
            message_type: message_type::SOLUTION_SUBMIT_REQUEST,
        }
    }
}

/// ANT receipt attached to a solution submit. The provider tag is lowercase
/// `submissionId`, unlike every other solution field.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AntSolutionReceipt {
    pub submission_id: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SolutionSubmitResponse {
    pub submission_id: String,
    pub accepted: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
    pub message_version: i64,
    pub message_type: i64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AntTunnelRequest {
    pub stream_id: String,
    pub request_id: u64,
    #[serde(skip_serializing_if = "is_false")]
    pub close: bool,
    /// Go field is `json.RawMessage` with `omitempty`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    pub message_version: i64,
    pub message_type: i64,
}

impl AntTunnelRequest {
    pub fn new(stream_id: impl Into<String>, request_id: u64, payload: Option<Value>) -> Self {
        Self {
            stream_id: stream_id.into(),
            request_id,
            close: false,
            payload,
            message_version: MESSAGE_VERSION,
            message_type: message_type::ANT_TUNNEL_REQUEST,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AntTunnelResponse {
    pub stream_id: String,
    pub request_id: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub event: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub hello_request_id: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub payloads: Vec<Value>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(skip_serializing_if = "is_false")]
    pub close: bool,
    pub message_version: i64,
    pub message_type: i64,
}

/// A trainer hello. Only `capabilities` is used by the client; unknown fields
/// are ignored exactly as `encoding/json` does.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AntHello {
    pub capabilities: Vec<String>,
}

/// A trainer `hello_ack`. The provider's hello-ack version field is
/// `workRefreshProtocolVersion`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AntHelloAck {
    pub work_refresh_protocol_version: i64,
}

/// ANT work-refresh lease offer payload:
/// `{"type":"work","work":{"leaseId":"..."},"revision":n}`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AntWorkRefresh {
    #[serde(rename = "type")]
    pub kind: String,
    pub work: AntWorkLease,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AntWorkLease {
    pub lease_id: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// A decoded server frame. Unhandled numbers are kept instead of failing.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerMessage {
    Authenticate(AuthenticateResponse),
    TaskStream(TaskStream),
    TaskResponse(TaskResponse),
    Solution(SolutionSubmitResponse),
    Worker(WorkerResponse),
    AntTunnel(AntTunnelResponse),
    Ignored(i64),
}

/// Decode one text/binary frame using its `MessageType`.
pub fn decode_server_message(bytes: &[u8]) -> serde_json::Result<ServerMessage> {
    let envelope: Envelope = serde_json::from_slice(bytes)?;
    Ok(match envelope.message_type {
        message_type::AUTHENTICATE_RESPONSE => {
            ServerMessage::Authenticate(serde_json::from_slice(bytes)?)
        }
        message_type::TASK_STREAM => ServerMessage::TaskStream(serde_json::from_slice(bytes)?),
        message_type::TASK_RESPONSE => ServerMessage::TaskResponse(serde_json::from_slice(bytes)?),
        message_type::SOLUTION_SUBMIT_RESPONSE => {
            ServerMessage::Solution(serde_json::from_slice(bytes)?)
        }
        message_type::WORKER_RESPONSE => ServerMessage::Worker(serde_json::from_slice(bytes)?),
        message_type::ANT_TUNNEL_RESPONSE => {
            ServerMessage::AntTunnel(serde_json::from_slice(bytes)?)
        }
        other => ServerMessage::Ignored(other),
    })
}

/// True when a trainer hello payload offers `ant-work-refresh-v1`.
pub fn hello_offers_work_refresh(payload: &Value) -> bool {
    payload
        .get("capabilities")
        .and_then(Value::as_array)
        .is_some_and(|caps| {
            caps.iter()
                .any(|cap| cap.as_str() == Some(crate::jetski_compat::ANT_WORK_REFRESH_CAPABILITY))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    fn keys(value: &Value) -> Vec<&str> {
        let mut keys: Vec<_> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }

    #[test]
    fn authenticate_request_uses_exact_tags() {
        let mut request = AuthenticateRequest::new("tok", "dev", "linux", 3, "4.5", "rig");
        request.capabilities = vec!["cap".into()];
        let value = to_value(&request).unwrap();
        assert_eq!(
            keys(&value),
            vec![
                "Alias",
                "AppId",
                "Capabilities",
                "CpuModel",
                "DeviceId",
                "GpuModel",
                "MessageType",
                "MessageVersion",
                "Os",
                "Pps",
                "Token",
                "TrainerType",
                "Version",
            ]
        );
        assert_eq!(value["MessageType"], 1);
        assert_eq!(value["MessageVersion"], 0);
        assert_eq!(value["AppId"], Value::Null);
        assert_eq!(value["CpuModel"], Value::Null);
        assert_eq!(value["GpuModel"], Value::Null);
        assert!(value.get("PayoutId").is_none());
    }

    #[test]
    fn keepalive_and_task_tags_are_exact() {
        let keepalive = KeepAliveRequest::new("dev", "wallet");
        let value = to_value(&keepalive).unwrap();
        for key in [
            "DeviceId",
            "Wallet",
            "CurrentIdentity",
            "PublicKey",
            "CurrentIts",
            "Epoch",
            "Shares",
            "SharesSubmitted",
            "Solutions",
            "SolutionsSubmitted",
            "SharesInvalid",
            "SolutionsInvalid",
            "TrainerVersion",
            "TrainerVersions",
            "Hashrates",
            "MessageVersion",
            "MessageType",
        ] {
            assert!(value.get(key).is_some(), "missing keepalive key {key}");
        }
        assert_eq!(value["MessageType"], 5);
        assert_eq!(value["CurrentIdentity"], Value::Null);
        assert_eq!(value["Hashrates"], json!({}));

        let task = to_value(TaskResponse {
            epoch: 242,
            public_key: "pk".into(),
            identity: "ID".into(),
            miner_hash: "mh".into(),
            amount_of_threads: None,
            max_keep_duration: 9,
            random_mining_seed: "11".into(),
            message_version: 0,
            message_type: 10,
        })
        .unwrap();
        assert_eq!(task["AmountOfThreads"], Value::Null);
        assert_eq!(task["MaxKeepDuration"], 9);
        assert_eq!(task["RandomMiningSeed"], "11");
    }

    #[test]
    fn task_stream_and_request_keys_are_exact() {
        let stream = to_value(TaskStream {
            is_empty: false,
            seed: "11".into(),
            start_tick: 1,
            end_tick: 2,
            created: "now".into(),
            message_version: 0,
            message_type: 7,
        })
        .unwrap();
        assert_eq!(
            keys(&stream),
            vec![
                "Created",
                "EndTick",
                "IsEmpty",
                "MessageType",
                "MessageVersion",
                "Seed",
                "StartTick",
            ]
        );

        assert_eq!(
            keys(&to_value(TaskRequest::new()).unwrap()),
            vec!["MessageType", "MessageVersion"]
        );
        let mut trainers = BTreeMap::new();
        trainers.insert("cpu".to_string(), "h".to_string());
        assert_eq!(
            keys(&to_value(WorkerRequest::new(trainers)).unwrap()),
            vec!["MessageType", "MessageVersion", "TrainerTypes"]
        );

        let tunnel = to_value(AntTunnelResponse {
            stream_id: "s".into(),
            request_id: 1,
            event: "message".into(),
            hello_request_id: 1,
            payloads: vec![json!({"type": "hello_ack"})],
            error: String::new(),
            close: false,
            message_version: 0,
            message_type: 16,
        })
        .unwrap();
        assert_eq!(
            keys(&tunnel),
            vec![
                "Event",
                "HelloRequestId",
                "MessageType",
                "MessageVersion",
                "Payloads",
                "RequestId",
                "StreamId",
            ]
        );
        assert!(tunnel.get("Error").is_none());
        assert!(tunnel.get("Close").is_none());
    }

    #[test]
    fn worker_and_solution_tags_include_typo_and_lowercase_ant() {
        let worker = to_value(WorkerResponse {
            trainer_type: 3,
            service_flag: true,
            flags: vec!["LINUX".into()],
            hash: "abc".into(),
            call_scheme: None,
            is_compressed: false,
            is_url: true,
            data: "https://example.invalid/pkg".into(),
            epoch: 242,
            threshold: 7,
            random_seed: "00".into(),
            ant: Some(AntTrainerConfig {
                transport: "pool-tunnel-v1".into(),
                protocol_version: 1,
            }),
            message_version: 0,
            message_type: 14,
        })
        .unwrap();
        assert_eq!(worker["CallScheme"], Value::Null);
        assert_eq!(worker["IsUrl"], true);
        assert_eq!(worker["Ant"]["Transport"], "pool-tunnel-v1");
        assert_eq!(worker["Ant"]["ProtocolVersion"], 1);

        let submit = SolutionSubmitRequest::new(
            "2026-12-06T00:00:00.1234567Z",
            "dev",
            242,
            "cGs=",
            "c29sdXRpb24=",
            "c2VlZA==",
            123,
            Some(AntSolutionReceipt {
                submission_id: "sub-1".into(),
            }),
        );
        let value = to_value(&submit).unwrap();
        assert!(value.get("IterationsPerSeoncForScorePoint").is_some());
        assert!(value.get("IterationsPerSecondForScorePoint").is_none());
        assert_eq!(value["Ant"]["submissionId"], "sub-1");
        assert_eq!(value["SecondsToScorePoint"], Value::Null);
        assert_eq!(value["MessageType"], 11);
    }

    #[test]
    fn tunnel_omits_exactly_the_optional_fields() {
        let request = AntTunnelRequest::new("stream", 3, Some(json!({"type": "hello"})));
        let value = to_value(&request).unwrap();
        assert_eq!(
            keys(&value),
            vec![
                "MessageType",
                "MessageVersion",
                "Payload",
                "RequestId",
                "StreamId",
            ]
        );
        assert_eq!(value["MessageType"], 15);

        let response: AntTunnelResponse = serde_json::from_value(json!({
            "StreamId": "stream",
            "RequestId": 4,
            "Event": "message",
            "HelloRequestId": 3,
            "Payloads": [{"type": "hello_ack"}],
            "MessageVersion": 0,
            "MessageType": 16
        }))
        .unwrap();
        let value = to_value(&response).unwrap();
        assert_eq!(value["HelloRequestId"], 3);
        assert!(value.get("Error").is_none());
        assert!(value.get("Close").is_none());
    }

    #[test]
    fn decodes_known_server_messages_and_keeps_unknown_types() {
        let auth = br#"{"Success":true,"Message":"","IsLiveConnection":true,"MinimumClientVersion":"4.0","InstanceIndex":2,"MessageVersion":0,"MessageType":2}"#;
        assert!(matches!(
            decode_server_message(auth).unwrap(),
            ServerMessage::Authenticate(AuthenticateResponse {
                success: true,
                instance_index: 2,
                ..
            })
        ));
        let stream = br#"{"IsEmpty":false,"Seed":"11","StartTick":5,"EndTick":9,"Created":"now","MessageVersion":0,"MessageType":7}"#;
        assert!(matches!(
            decode_server_message(stream).unwrap(),
            ServerMessage::TaskStream(TaskStream { start_tick: 5, .. })
        ));
        assert_eq!(
            decode_server_message(br#"{"MessageVersion":0,"MessageType":8}"#).unwrap(),
            ServerMessage::Ignored(8)
        );
    }

    #[test]
    fn hello_requires_the_work_refresh_capability() {
        assert!(hello_offers_work_refresh(&json!({
            "capabilities": ["other", "ant-work-refresh-v1"]
        })));
        assert!(!hello_offers_work_refresh(
            &json!({"capabilities": ["other"]})
        ));
        assert!(!hello_offers_work_refresh(&json!({})));
    }
}
