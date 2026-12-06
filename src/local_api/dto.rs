//! JSON documents of the QLI local HTTP API.
//!
//! Names and casing are recovered from `LocalApiJsonContext`
//! (`PropertyNamingPolicy = CamelCase`, case-insensitive input) and the model
//! classes. Pool-derived messages keep their `messageVersion`/`messageType`
//! fields because the source-generated context serializes the `BaseMessage`
//! properties too.

use serde::{Deserialize, Serialize};

/// Protocol message numbers embedded in pool-derived local API replies.
pub mod message_type {
    pub const TREE_SUBMIT_RESPONSE: i32 = 48;
    pub const TREE_STATUS_RESPONSE: i32 = 50;
    pub const ADDRESS_INFO_RESPONSE: i32 = 52;
    pub const FRESH_ANCHOR_RESPONSE: i32 = 54;
    pub const TASK_DATA_RESPONSE: i32 = 68;
}

/// `BaseMessage` fields (`MessageVersion`, `MessageType` on the pool wire).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaseMessage {
    #[serde(default)]
    pub message_version: i32,
    #[serde(default)]
    pub message_type: i32,
}

impl BaseMessage {
    pub fn new(message_type: i32) -> Self {
        Self {
            message_version: 0,
            message_type,
        }
    }
}

/// `GET /api/v1/mining/context` (`LocalMiningContext`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalMiningContext {
    #[serde(default)]
    pub epoch: i32,
    pub mining_seed: Option<String>,
    pub public_key: Option<String>,
    pub anchor_tick_digest: Option<String>,
    #[serde(default)]
    pub anchor_tick: u32,
    #[serde(default)]
    pub k: u32,
    #[serde(default)]
    pub l: u32,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub server_time_utc: String,
    pub public_keys: Option<Vec<String>>,
}

/// `GET /api/v1/mining/seed` (`LocalMiningSeed`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalMiningSeed {
    #[serde(default)]
    pub epoch: i32,
    pub mining_seed: Option<String>,
    #[serde(default)]
    pub connected: bool,
}

/// One anchor (`LocalAnchor`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAnchor {
    #[serde(default)]
    pub tick: u32,
    #[serde(default)]
    pub digest: String,
    #[serde(default)]
    pub epoch: i32,
    #[serde(default)]
    pub received_utc: String,
    #[serde(default)]
    pub shift_limit: i32,
    #[serde(default)]
    pub base_hour: u32,
}

/// `GET /api/v1/mining/anchors` (`LocalAnchorList`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAnchorList {
    #[serde(default)]
    pub epoch: i32,
    #[serde(default)]
    pub anchors: Vec<LocalAnchor>,
}

/// Pool `FreshAnchorResponse` (message 54).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreshAnchorResponse {
    #[serde(flatten)]
    pub base: BaseMessage,
    #[serde(default)]
    pub epoch: i32,
    #[serde(default)]
    pub tick: u32,
    #[serde(default)]
    pub digest: String,
    #[serde(default)]
    pub age_seconds: i32,
    #[serde(default)]
    pub registered: bool,
    #[serde(default)]
    pub shift_limit: i32,
    #[serde(default)]
    pub base_hour: u32,
}

impl FreshAnchorResponse {
    pub fn new() -> Self {
        Self {
            base: BaseMessage::new(message_type::FRESH_ANCHOR_RESPONSE),
            ..Self::default()
        }
    }
}

/// Pool `TaskDataResponse` (message 68).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDataResponse {
    #[serde(flatten)]
    pub base: BaseMessage,
    #[serde(default)]
    pub epoch: i32,
    #[serde(default)]
    pub anchor_tick: u32,
    #[serde(default)]
    pub valid: bool,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub base_hour: u32,
    #[serde(default)]
    pub shift_limit: u32,
    #[serde(default)]
    pub targets: String,
    #[serde(default)]
    pub data_hash: String,
    pub fetched_at_utc: Option<String>,
}

impl TaskDataResponse {
    pub fn new() -> Self {
        Self {
            base: BaseMessage::new(message_type::TASK_DATA_RESPONSE),
            ..Self::default()
        }
    }
}

/// Pool `AddressInfoResponse` (message 52).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressInfoResponse {
    #[serde(flatten)]
    pub base: BaseMessage,
    #[serde(default)]
    pub pubkey: String,
    pub best_score: Option<i32>,
    pub best_shift: Option<i32>,
    pub on_chain_score: Option<i32>,
    pub on_chain_shift: Option<i32>,
    pub target_score: Option<i32>,
    #[serde(default)]
    pub target_reached: bool,
    #[serde(default)]
    pub eligible: bool,
}

impl AddressInfoResponse {
    pub fn new() -> Self {
        Self {
            base: BaseMessage::new(message_type::ADDRESS_INFO_RESPONSE),
            ..Self::default()
        }
    }
}

/// One anchor run inside a submitted chain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeChainAnchorRun {
    #[serde(default)]
    pub from_node: i64,
    #[serde(default)]
    pub digest: String,
    #[serde(default)]
    pub tick: i32,
}

/// Chain submitted through `POST /api/v1/tree` (`LocalTreeChain`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTreeChain {
    #[serde(default)]
    pub pubkey: String,
    pub nonces: Option<Vec<String>>,
    #[serde(default)]
    pub mining_seed: String,
    #[serde(default)]
    pub anchor_tick_digest: String,
    #[serde(default)]
    pub anchor_tick: i32,
    pub anchor_runs: Option<Vec<TreeChainAnchorRun>>,
    #[serde(default)]
    pub start_parent_id: u64,
    pub start_nonce: Option<String>,
    #[serde(default)]
    pub final_score: i32,
    #[serde(default)]
    pub max_depth: i32,
}

/// Submission body: `solutions` takes precedence over `chains`
/// (`LocalTreeSubmitBody.Effective`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTreeSubmitBody {
    #[serde(default)]
    pub solutions: Option<Vec<LocalTreeChain>>,
    #[serde(default)]
    pub chains: Option<Vec<LocalTreeChain>>,
}

impl LocalTreeSubmitBody {
    pub fn effective(self) -> Vec<LocalTreeChain> {
        self.solutions.or(self.chains).unwrap_or_default()
    }
}

/// One job in a local submission response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTreeSubmitResult {
    #[serde(default)]
    pub index: i32,
    #[serde(default)]
    pub pubkey: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub message: String,
    pub job_id: Option<String>,
    pub ticket: Option<String>,
    #[serde(default)]
    pub register_on_chain: bool,
    #[serde(default)]
    pub nodes: i32,
}

/// `POST /api/v1/tree` response (`LocalTreeSubmitResponse`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTreeSubmitResponse {
    #[serde(default)]
    pub accepted: i32,
    #[serde(default)]
    pub rejected: i32,
    #[serde(default)]
    pub jobs: Vec<LocalTreeSubmitResult>,
}

/// Pool `TreeSubmitResponse` (message 48).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeSubmitResponse {
    #[serde(flatten)]
    pub base: BaseMessage,
    #[serde(default)]
    pub results: Vec<TreeSubmitResult>,
}

impl TreeSubmitResponse {
    pub fn new() -> Self {
        Self {
            base: BaseMessage::new(message_type::TREE_SUBMIT_RESPONSE),
            ..Self::default()
        }
    }
}

/// One pool tree-submit verdict.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeSubmitResult {
    #[serde(default)]
    pub index: i32,
    #[serde(default)]
    pub accepted: bool,
    pub job_id: Option<String>,
    pub ticket: Option<String>,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub register_on_chain: bool,
    #[serde(default)]
    pub message: String,
}

/// `POST /api/v1/tree/template/<id>/complaint` receipt (`LocalComplaintReceipt`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalComplaintReceipt {
    #[serde(default)]
    pub template_id: String,
    #[serde(default)]
    pub pubkey: String,
    pub elapsed_seconds: Option<i32>,
    #[serde(default)]
    pub queued: bool,
}

/// `{"error": "..."}` (`LocalApiError`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalApiError {
    #[serde(default)]
    pub error: String,
}

/// Tree-chain template submission payload inside a template.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeChainSubmission {
    #[serde(default)]
    pub pubkey: String,
    #[serde(default)]
    pub nonces: Vec<String>,
    #[serde(default)]
    pub mining_seed: String,
    #[serde(default)]
    pub anchor_tick_digest: String,
    #[serde(default)]
    pub anchor_tick: i32,
    pub anchor_runs: Option<Vec<TreeChainAnchorRun>>,
    #[serde(default)]
    pub start_parent_id: u64,
    pub start_nonce: Option<String>,
    #[serde(default)]
    pub final_score: i32,
    #[serde(default)]
    pub max_depth: i32,
}

/// Cached/assigned tree template (`PoolTreeTemplatePayload`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolTreeTemplatePayload {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub epoch: i32,
    #[serde(default)]
    pub pubkey_hex: String,
    #[serde(default)]
    pub level: i32,
    #[serde(default)]
    pub final_error: i32,
    pub final_shift: Option<i32>,
    #[serde(default)]
    pub node_count: i32,
    #[serde(default)]
    pub created_utc: String,
    pub submitter_user_id: Option<String>,
    #[serde(default)]
    pub submission: TreeChainSubmission,
    #[serde(default)]
    pub tail_result_node_id: u64,
    pub tail_ann_hex: Option<String>,
    pub complaint_count: Option<i32>,
}

/// One node in a tree status reply.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeStatusNode {
    #[serde(default)]
    pub index: i32,
    pub nonce: Option<String>,
    pub state: Option<String>,
    pub result_node_id: Option<i64>,
}

/// Pool `TreeStatusResponse` (message 50).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeStatusResponse {
    #[serde(flatten)]
    pub base: BaseMessage,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub current_index: i32,
    #[serde(default)]
    pub node_count: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub register_on_chain: Option<bool>,
    pub message: Option<String>,
    pub nodes: Option<Vec<TreeStatusNode>>,
}

impl TreeStatusResponse {
    pub fn new() -> Self {
        Self {
            base: BaseMessage::new(message_type::TREE_STATUS_RESPONSE),
            ..Self::default()
        }
    }
}

/// RFC 3339 UTC timestamp with `DateTime.UtcNow:O`'s seven fractional digits.
pub fn utc_now_rfc3339() -> String {
    rfc3339_from_unix(std::time::SystemTime::now())
}

fn rfc3339_from_unix(now: std::time::SystemTime) -> String {
    let duration = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = duration.as_secs() as i64;
    let days = seconds.div_euclid(86_400);
    let second_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = second_of_day / 3600;
    let minute = second_of_day % 3600 / 60;
    let second = second_of_day % 60;
    let fraction = duration.subsec_nanos() / 100;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:07}Z")
}

/// Howard Hinnant's days-to-civil conversion, valid for the Unix epoch onward.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn context_is_camel_case_with_explicit_nulls() {
        let context = LocalMiningContext {
            epoch: 242,
            mining_seed: None,
            public_key: Some("AA".into()),
            anchor_tick_digest: Some("DD".into()),
            anchor_tick: 7,
            k: 10,
            l: 1,
            connected: true,
            server_time_utc: "2026-01-01T00:00:00.0000000Z".into(),
            public_keys: Some(vec!["AA".into()]),
        };
        let value: Value = serde_json::to_value(&context).unwrap();
        assert_eq!(value["epoch"], json!(242));
        assert_eq!(value["miningSeed"], Value::Null);
        assert_eq!(value["publicKey"], json!("AA"));
        assert_eq!(
            value["serverTimeUtc"],
            json!("2026-01-01T00:00:00.0000000Z")
        );
        assert_eq!(value["publicKeys"], json!(["AA"]));
        assert!(value.get("mining_seed").is_none());
    }

    #[test]
    fn pool_messages_keep_base_fields() {
        let fresh = FreshAnchorResponse::new();
        let value: Value = serde_json::to_value(&fresh).unwrap();
        assert_eq!(value["messageVersion"], json!(0));
        assert_eq!(value["messageType"], json!(54));
        assert_eq!(value["ageSeconds"], json!(0));

        let status = TreeStatusResponse::new();
        let value: Value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["messageType"], json!(50));
        assert!(value.get("registerOnChain").is_none());
        assert_eq!(value["message"], Value::Null);
        assert_eq!(value["nodes"], Value::Null);
    }

    #[test]
    fn submission_prefers_solutions_over_chains() {
        let body: LocalTreeSubmitBody = serde_json::from_value(json!({
            "solutions": [{"pubkey": "AA"}],
            "chains": [{"pubkey": "BB"}, {"pubkey": "CC"}]
        }))
        .unwrap();
        let chains = body.effective();
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0].pubkey, "AA");

        let body: LocalTreeSubmitBody =
            serde_json::from_str(r#"{"chains":[{"pubkey":"BB"}]}"#).unwrap();
        assert_eq!(body.effective()[0].pubkey, "BB");
        assert!(LocalTreeSubmitBody::default().effective().is_empty());
    }

    #[test]
    fn timestamp_is_rfc3339_with_seven_digits() {
        let epoch = std::time::UNIX_EPOCH;
        assert_eq!(rfc3339_from_unix(epoch), "1970-01-01T00:00:00.0000000Z");
        let later = epoch + std::time::Duration::from_millis(1_700_000_000_123);
        assert_eq!(rfc3339_from_unix(later), "2023-11-14T22:13:20.1230000Z");
        let now = utc_now_rfc3339();
        assert!(now.ends_with('Z'));
        assert_eq!(now.len(), "2026-12-06T12:00:00.0000000Z".len());
    }
}
