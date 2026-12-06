use anyhow::{Context, Result, anyhow, bail};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tracing::{debug, warn};

use crate::ws::{BinaryWsClient, WsClient};

pub const DEFAULT_GATEWAY: &str = "https://pool.glyphq.org/api";
const RETRY_ATTEMPTS: u32 = 3;

/// Capability reported with registration so the scheduler can size a lease for
/// this worker instead of handing every client the GPU range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegisterCapabilities {
    /// Effective mode: `cpu`, `gpu` or `both`.
    pub device_mode: &'static str,
    /// CPU mining threads; zero for a GPU-only worker.
    pub cpu_threads: u32,
    pub gpu_count: u32,
    pub engine: &'static str,
    pub variant: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegisterRequest<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub device_mode: &'a str,
    pub cpu_threads: u32,
    pub gpu_count: u32,
    pub engine: &'a str,
    pub variant: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RegisterResponse {
    pub worker_id: String,
    pub token: String,
    #[serde(default)]
    pub gateway: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct LeasePullRequest<'a> {
    worker_id: &'a str,
    max_leases: usize,
}

/// Optional task payload a lease may carry. Without it the miner cannot run
/// bpp9000 for real and must report `not_configured` rather than invent a score.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LeaseTask {
    /// 32-byte epoch mining seed, hex.
    pub mining_seed: String,
    /// 32-byte identity public key, hex.
    pub public_key: String,
    /// 32-byte canonical nonce for this candidate, hex.
    pub nonce: String,
    /// 32-byte ant anchor digest, hex (optional for standalone).
    #[serde(default)]
    pub anchor: String,
    /// Target sequence, one byte per target, hex.
    pub targets: String,
    /// Epoch gate: frame error that still advances the shift.
    #[serde(default)]
    pub advance_threshold: Option<u32>,
    /// Epoch neuron count.
    #[serde(default)]
    pub population_threshold: Option<u32>,
    /// Epoch frame-0 floor.
    #[serde(default)]
    pub solution_threshold: Option<u32>,
    /// Highest frame whose targets are loaded.
    #[serde(default)]
    pub shift_limit: Option<u32>,
    /// Optional parent ANN hex. Absent means derive the identity root (root child).
    #[serde(default)]
    pub parent_ann: Option<String>,
    /// Parent shift for the parent ANN; default 0.
    #[serde(default)]
    pub parent_shift: Option<u32>,
    #[serde(default)]
    pub parent_score: Option<u32>,
    /// Pool-broadcast search direction. Workers execute this plan; they do not
    /// choose a root, parent, anchor or L/K arm themselves.
    #[serde(default)]
    pub search_plan: Option<SearchPlan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SearchPlan {
    pub phase: String,
    #[serde(default)]
    pub arm_l: u32,
    #[serde(default)]
    pub arm_k: u32,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub reroot: bool,
    #[serde(default)]
    pub reason: String,
}

impl SearchPlan {
    /// The only phases the worker executes.
    pub const PHASES: [&'static str; 4] = ["root", "descend", "tune", "reroot"];

    /// True when the broadcast phase is one this worker implements.
    pub fn phase_supported(&self) -> bool {
        Self::PHASES.contains(&self.phase.as_str())
    }

    /// `reroot` is requested either explicitly or by the phase name.
    pub fn is_reroot(&self) -> bool {
        self.reroot || self.phase == "reroot"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Lease {
    pub lease_id: String,
    #[serde(default)]
    pub identity: String,
    #[serde(default)]
    pub epoch: u64,
    #[serde(default)]
    pub anchor_tick: u64,
    #[serde(default)]
    pub nonce_start: u64,
    #[serde(default = "default_nonce_count")]
    pub nonce_count: u64,
    #[serde(default)]
    pub task_hash: String,
    #[serde(default)]
    pub expires_at_tick: u64,
    #[serde(default)]
    pub task: Option<Box<LeaseTask>>,
}

fn default_nonce_count() -> u64 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateRequest {
    pub lease_id: String,
    pub worker_id: String,
    pub nonce: u64,
    pub score: u64,
    pub payload_hash: String,
    /// Full lease nonce, so the verifier can bind evidence without guessing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce_hex: Option<String>,
    /// First 32 bits of K12(ANN), reference `childAnnHash`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_ann_hash: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CandidateResponse {
    #[serde(default)]
    pub candidate_id: Option<String>,
    #[serde(default)]
    pub accepted: Option<bool>,
    #[serde(default)]
    pub status: Option<StatusField>,
    #[serde(default)]
    pub reason: Option<String>,
}

impl CandidateResponse {
    pub fn is_accepted(&self) -> bool {
        if let Some(accepted) = self.accepted {
            return accepted;
        }
        match &self.status {
            Some(StatusField::Flag(flag)) => *flag,
            Some(StatusField::Word(word)) => matches!(
                word.to_ascii_lowercase().as_str(),
                "accepted" | "ok" | "committed" | "scored" | "queued" | "pending"
            ),
            None => true,
        }
    }

    /// The gateway rejects a replayed `(lease_id, nonce)` with
    /// `duplicate_candidate`; that is a terminal, successful delivery.
    pub fn is_duplicate(&self) -> bool {
        if let Some(reason) = &self.reason {
            return is_duplicate_reason(reason);
        }
        match &self.status {
            Some(StatusField::Word(word)) => is_duplicate_reason(word),
            _ => false,
        }
    }

    fn into_outcome(self) -> SubmitOutcome {
        if self.is_accepted() {
            SubmitOutcome::Accepted
        } else if self.is_duplicate() {
            SubmitOutcome::Duplicate
        } else {
            SubmitOutcome::Rejected(self.reason.unwrap_or_else(|| "rejected".to_string()))
        }
    }
}

fn is_duplicate_reason(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    reason.contains("duplicate")
        || reason.contains("already_accepted")
        || reason.contains("already_exists")
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StatusField {
    Word(String),
    Flag(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullResult {
    NoLease,
    Lease(Lease),
    Unauthorized,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitOutcome {
    Accepted,
    /// The gateway already holds this `(lease_id, nonce)`; replaying is safe.
    Duplicate,
    Rejected(String),
    Unauthorized,
}

/// Minimal HTTP client for the demo worker protocol.
///
/// Clones share the WebSocket handles and transport state, so one process
/// still uses at most one upstream socket even when submissions run in
/// parallel.
#[derive(Clone)]
pub struct Api {
    client: Client,
    gateway: String,
    /// Cleared permanently (for this process) after the first WebSocket
    /// handshake or request failure, so the worker falls back to HTTP.
    websocket: Arc<AtomicBool>,
    /// Cleared after the binary stream fails; the legacy JSON WebSocket is
    /// then tried before HTTP.
    binary_websocket: Arc<AtomicBool>,
    /// Idle WebSocket clients. A pool instead of one shared socket lets
    /// concurrent candidate submissions overlap their verifier replays; the
    /// protocol is request/response per socket.
    ws_binary: Arc<Mutex<Vec<BinaryWsClient>>>,
    ws: Arc<Mutex<Vec<WsClient>>>,
}

/// Upper bound on idle sockets, matching the submission concurrency cap.
const MAX_WS_CONNECTIONS: usize = 16;

impl Api {
    pub fn new(gateway: impl Into<String>) -> Result<Self> {
        Self::new_with_transport(gateway, false)
    }

    pub fn new_with_transport(gateway: impl Into<String>, websocket: bool) -> Result<Self> {
        let gateway = gateway.into();
        let gateway = gateway.trim_end_matches('/').to_string();
        if gateway.is_empty() {
            bail!("gateway URL is empty");
        }
        let client = Client::builder()
            .user_agent(concat!("glyph-pool-miner/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(90))
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self {
            client,
            gateway,
            websocket: Arc::new(AtomicBool::new(websocket)),
            binary_websocket: Arc::new(AtomicBool::new(websocket)),
            ws_binary: Arc::new(Mutex::new(Vec::new())),
            ws: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub fn gateway(&self) -> &str {
        &self.gateway
    }

    /// Whether this process is still using the WebSocket transport.
    pub fn websocket_enabled(&self) -> bool {
        self.websocket.load(Ordering::Relaxed)
    }

    /// Disable WebSocket for the rest of the process and log exactly once.
    fn disable_websocket(&self, error: &anyhow::Error) {
        if self.websocket.swap(false, Ordering::Relaxed) {
            warn!(
                gateway = %self.gateway,
                error = %error,
                "websocket transport failed; falling back to HTTP for this process"
            );
        }
    }

    /// Whether this process is still trying the binary WebSocket transport.
    pub fn binary_websocket_enabled(&self) -> bool {
        self.websocket.load(Ordering::Relaxed) && self.binary_websocket.load(Ordering::Relaxed)
    }

    /// Disable the binary stream for the rest of the process and let the
    /// legacy JSON WebSocket (and then HTTP) take over.
    fn disable_binary_websocket(&self, error: &anyhow::Error) {
        if self.binary_websocket.swap(false, Ordering::Relaxed) {
            debug!(
                gateway = %self.gateway,
                error = %error,
                "binary websocket unavailable; using legacy websocket, then HTTP"
            );
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.gateway)
    }

    async fn take_binary_ws(&self, token: &str) -> Result<BinaryWsClient> {
        if let Some(client) = self.ws_binary.lock().await.pop() {
            return Ok(client);
        }
        BinaryWsClient::connect(&self.gateway, token).await
    }

    async fn put_binary_ws(&self, client: BinaryWsClient) {
        let mut pool = self.ws_binary.lock().await;
        if pool.len() < MAX_WS_CONNECTIONS {
            pool.push(client);
        }
    }

    async fn take_ws(&self, token: &str) -> Result<WsClient> {
        if let Some(client) = self.ws.lock().await.pop() {
            return Ok(client);
        }
        WsClient::connect(&self.gateway, token).await
    }

    async fn put_ws(&self, client: WsClient) {
        let mut pool = self.ws.lock().await;
        if pool.len() < MAX_WS_CONNECTIONS {
            pool.push(client);
        }
    }

    async fn binary_ws_pull(&self, token: &str, max_leases: usize) -> Result<PullResult> {
        let mut client = self.take_binary_ws(token).await?;
        let Some(value) = client.pull(max_leases).await? else {
            self.put_binary_ws(client).await;
            return Ok(PullResult::NoLease);
        };
        let lease = serde_json::from_value(value).context("invalid binary lease frame")?;
        self.put_binary_ws(client).await;
        Ok(PullResult::Lease(lease))
    }

    async fn binary_ws_submit(
        &self,
        token: &str,
        candidate: &CandidateRequest,
    ) -> Result<SubmitOutcome> {
        let mut client = self.take_binary_ws(token).await?;
        let value = client.submit(&serde_json::to_value(candidate)?).await?;
        let response: CandidateResponse =
            serde_json::from_value(value).context("invalid binary verdict frame")?;
        self.put_binary_ws(client).await;
        Ok(response.into_outcome())
    }

    async fn ws_submit(&self, token: &str, candidate: &CandidateRequest) -> Result<SubmitOutcome> {
        let mut client = self.take_ws(token).await?;
        let value = client.submit(serde_json::to_value(candidate)?).await?;
        let response: CandidateResponse =
            serde_json::from_value(value).context("invalid verdict frame")?;
        self.put_ws(client).await;
        Ok(response.into_outcome())
    }

    /// Send a request, retrying 5xx/429 responses and transport errors with
    /// exponential backoff. Returns the last response once retries run out.
    async fn send_with_retry(&self, build: impl Fn() -> RequestBuilder) -> Result<Response> {
        let mut delay = Duration::from_millis(500);
        for attempt in 0..RETRY_ATTEMPTS {
            let result = build().send().await;
            match result {
                Ok(response)
                    if response.status().is_server_error()
                        || response.status() == StatusCode::TOO_MANY_REQUESTS =>
                {
                    if attempt + 1 == RETRY_ATTEMPTS {
                        return Ok(response);
                    }
                    warn!(status = %response.status(), "gateway error, retrying");
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
                Ok(response) => return Ok(response),
                Err(err) if attempt + 1 < RETRY_ATTEMPTS => {
                    warn!(error = %err, "request failed, retrying");
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
                Err(err) => {
                    return Err(err).with_context(|| format!("request to {} failed", self.gateway));
                }
            }
        }
        unreachable!("retry loop returns on every path")
    }

    pub async fn register(
        &self,
        name: &str,
        capabilities: RegisterCapabilities,
    ) -> Result<RegisterResponse> {
        let url = self.url("/v1/workers/register");
        let body = RegisterRequest {
            name,
            version: env!("CARGO_PKG_VERSION"),
            device_mode: capabilities.device_mode,
            cpu_threads: capabilities.cpu_threads,
            gpu_count: capabilities.gpu_count,
            engine: capabilities.engine,
            variant: capabilities.variant,
        };
        let response = self
            .send_with_retry(|| self.client.post(&url).json(&body))
            .await?;
        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            bail!(
                "worker registration failed: HTTP {status}: {}",
                truncate(&detail)
            );
        }
        let body = response
            .text()
            .await
            .context("failed to read register response")?;
        serde_json::from_str(&body).context("invalid register response body")
    }

    pub async fn pull(
        &self,
        token: &str,
        worker_id: &str,
        max_leases: usize,
    ) -> Result<PullResult> {
        if self.binary_websocket_enabled() {
            match self.binary_ws_pull(token, max_leases).await {
                Ok(result) => return Ok(result),
                Err(error) => self.disable_binary_websocket(&error),
            }
        }
        if self.websocket_enabled() {
            match self.ws_pull(token, max_leases).await {
                Ok(result) => return Ok(result),
                Err(error) => self.disable_websocket(&error),
            }
        }
        self.http_pull(token, worker_id, max_leases).await
    }

    async fn http_pull(
        &self,
        token: &str,
        worker_id: &str,
        max_leases: usize,
    ) -> Result<PullResult> {
        let url = self.url("/v1/leases:pull");
        let body = LeasePullRequest {
            worker_id,
            max_leases,
        };
        let response = self
            .send_with_retry(|| self.client.post(&url).bearer_auth(token).json(&body))
            .await?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(PullResult::NoLease),
            StatusCode::UNAUTHORIZED => Ok(PullResult::Unauthorized),
            status if status.is_success() => {
                let body = response.text().await.context("failed to read lease")?;
                if body.trim().is_empty() {
                    return Ok(PullResult::NoLease);
                }
                Ok(PullResult::Lease(parse_lease(&body)?))
            }
            status => Err(anyhow!("lease pull failed: HTTP {status}")),
        }
    }

    async fn ws_pull(&self, token: &str, max_leases: usize) -> Result<PullResult> {
        let mut client = self.take_ws(token).await?;
        let value = client.pull(max_leases).await?;
        let result = match value.get("type").and_then(serde_json::Value::as_str) {
            Some("lease") => {
                let lease: Lease = serde_json::from_value(
                    value
                        .get("lease")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                )
                .context("invalid lease frame")?;
                Ok(PullResult::Lease(lease))
            }
            Some("no_lease") => Ok(PullResult::NoLease),
            Some("error") => Ok(PullResult::Unauthorized),
            _ => bail!("unexpected websocket lease frame"),
        };
        if result.is_ok() {
            self.put_ws(client).await;
        }
        result
    }

    /// Release a fully scanned lease so the scheduler can issue fresh work for
    /// the same identity. Idempotent: an accepted lease stays accepted.
    pub async fn release_lease(&self, token: &str, lease_id: &str) -> Result<()> {
        let url = self.url(&format!("/v1/leases/{lease_id}/release"));
        let response = self
            .send_with_retry(|| self.client.post(&url).bearer_auth(token))
            .await?;
        if response.status().is_success()
            || response.status() == StatusCode::NOT_FOUND
            || response.status() == StatusCode::CONFLICT
            || response.status() == StatusCode::GONE
        {
            return Ok(());
        }
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        anyhow::bail!("lease release failed: HTTP {status}: {detail}")
    }

    pub async fn submit_candidate(
        &self,
        token: &str,
        candidate: &CandidateRequest,
    ) -> Result<SubmitOutcome> {
        if self.binary_websocket_enabled() {
            match self.binary_ws_submit(token, candidate).await {
                Ok(outcome) => return Ok(outcome),
                Err(error) => self.disable_binary_websocket(&error),
            }
        }
        if self.websocket_enabled() {
            match self.ws_submit(token, candidate).await {
                Ok(outcome) => return Ok(outcome),
                Err(error) => self.disable_websocket(&error),
            }
        }
        self.http_submit(token, candidate).await
    }

    async fn http_submit(
        &self,
        token: &str,
        candidate: &CandidateRequest,
    ) -> Result<SubmitOutcome> {
        let url = self.url("/v1/candidates");
        let response = self
            .send_with_retry(|| self.client.post(&url).bearer_auth(token).json(candidate))
            .await?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            return Ok(SubmitOutcome::Unauthorized);
        }
        if status == StatusCode::CONFLICT {
            // A proxy or a future gateway may answer a replay with 409.
            let detail = response.text().await.unwrap_or_default();
            if detail.trim().is_empty() || is_duplicate_reason(&detail) {
                return Ok(SubmitOutcome::Duplicate);
            }
            return Ok(SubmitOutcome::Rejected(format!(
                "HTTP {status}: {}",
                truncate(&detail)
            )));
        }
        // Other client errors are terminal for this payload (bad shape, lease
        // gone, worker mismatch); 408/429 stay retryable and surface as errors.
        if status.is_client_error()
            && status != StatusCode::REQUEST_TIMEOUT
            && status != StatusCode::TOO_MANY_REQUESTS
        {
            let detail = response.text().await.unwrap_or_default();
            return Ok(SubmitOutcome::Rejected(format!(
                "HTTP {status}: {}",
                truncate(&detail)
            )));
        }
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            bail!(
                "candidate submission failed: HTTP {status}: {}",
                truncate(&detail)
            );
        }
        let body = response
            .text()
            .await
            .context("failed to read candidate response")?;
        if body.trim().is_empty() {
            return Ok(SubmitOutcome::Accepted);
        }
        let parsed: CandidateResponse =
            serde_json::from_str(&body).context("invalid candidate response body")?;
        Ok(parsed.into_outcome())
    }
}

/// Parse the canonical lease response: `{"lease": {...}}`.
pub fn parse_lease(body: &str) -> Result<Lease> {
    #[derive(Deserialize)]
    struct Envelope {
        lease: Lease,
    }

    let envelope: Envelope = serde_json::from_str(body).context("invalid lease response body")?;
    Ok(envelope.lease)
}

fn truncate(value: &str) -> String {
    const LIMIT: usize = 200;
    if value.len() <= LIMIT {
        return value.to_string();
    }
    let mut end = LIMIT;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &value[..end])
}

#[cfg(test)]
mod tests {
    use super::{Api, CandidateResponse, PullResult, StatusField, parse_lease};

    #[test]
    fn parses_canonical_lease_with_defaults() {
        let body = r#"{"lease":{"lease_id":"l_1","identity":"ID","epoch":9,"anchor_tick":12,"nonce_start":7,"nonce_count":4,"task_hash":"ab","expires_at_tick":20}}"#;
        let lease = parse_lease(body).unwrap();
        assert_eq!(lease.lease_id, "l_1");
        assert_eq!(lease.identity, "ID");
        assert_eq!(lease.epoch, 9);
        assert_eq!(lease.anchor_tick, 12);
        assert_eq!(lease.nonce_start, 7);
        assert_eq!(lease.nonce_count, 4);
        assert_eq!(lease.task_hash, "ab");
        assert_eq!(lease.expires_at_tick, 20);
    }

    #[test]
    fn defaults_optional_lease_fields() {
        let lease = parse_lease(r#"{"lease":{"lease_id":"l_2"}}"#).unwrap();
        assert_eq!(lease.nonce_start, 0);
        assert_eq!(lease.nonce_count, 1);
        assert!(lease.task_hash.is_empty());
        assert_eq!(lease.anchor_tick, 0);
    }

    #[test]
    fn rejects_non_canonical_lease_shapes() {
        assert!(parse_lease(r#"{"leases":[{"lease_id":"l_1"}]}"#).is_err());
        assert!(parse_lease(r#"{"lease_id":"l_1"}"#).is_err());
    }

    #[test]
    fn parses_the_broadcast_search_plan() {
        let body = r#"{"lease":{"lease_id":"l_plan","task":{
            "mining_seed":"00","public_key":"00","nonce":"00","targets":"00",
            "search_plan":{"phase":"tune","arm_l":5,"arm_k":128,"attempts":3,
                           "reroot":false,"reason":"plateau"}
        }}}"#;
        let lease = parse_lease(body).unwrap();
        let task = lease.task.expect("task");
        let plan = task.search_plan.expect("plan");
        assert_eq!(plan.phase, "tune");
        assert_eq!(plan.arm_l, 5);
        assert_eq!(plan.arm_k, 128);
        assert_eq!(plan.attempts, 3);
        assert!(!plan.reroot);
        assert_eq!(plan.reason, "plateau");
        assert!(plan.phase_supported());
        assert!(!plan.is_reroot());

        // A plan without optional fields keeps zero defaults.
        let minimal = parse_lease(
            r#"{"lease":{"lease_id":"l_min","task":{
            "mining_seed":"00","public_key":"00","nonce":"00","targets":"00",
            "search_plan":{"phase":"root"}}}}"#,
        )
        .unwrap();
        let plan = minimal.task.expect("task").search_plan.expect("plan");
        assert_eq!(plan.arm_l, 0);
        assert_eq!(plan.arm_k, 0);
        assert_eq!(plan.attempts, 0);
        assert!(plan.phase_supported());

        let reroot = super::SearchPlan {
            phase: "reroot".to_string(),
            arm_l: 1,
            arm_k: 0,
            attempts: 6,
            reroot: true,
            reason: "parent_plateau".to_string(),
        };
        assert!(reroot.is_reroot());

        let unknown = super::SearchPlan {
            phase: "bogus".to_string(),
            ..reroot.clone()
        };
        assert!(!unknown.phase_supported());

        // A lease without a plan must still parse (legacy gateway).
        let legacy = parse_lease(r#"{"lease":{"lease_id":"l_legacy"}}"#).unwrap();
        assert!(legacy.task.is_none());
    }

    #[test]
    fn candidate_acceptance_shapes() {
        let accepted: CandidateResponse =
            serde_json::from_str(r#"{"candidate_id":"c_1","status":"accepted"}"#).unwrap();
        assert!(accepted.is_accepted());
        assert_eq!(accepted.candidate_id.as_deref(), Some("c_1"));
        assert!(matches!(accepted.status, Some(StatusField::Word(_))));

        let pending: CandidateResponse =
            serde_json::from_str(r#"{"candidate_id":"c_2","status":"pending"}"#).unwrap();
        assert!(pending.is_accepted());

        let rejected: CandidateResponse = serde_json::from_str(
            r#"{"candidate_id":"c_3","status":"rejected","reason":"bar_not_met"}"#,
        )
        .unwrap();
        assert!(!rejected.is_accepted());
        assert_eq!(rejected.reason.as_deref(), Some("bar_not_met"));

        let flag: CandidateResponse = serde_json::from_str(r#"{"status":false}"#).unwrap();
        assert!(!flag.is_accepted());

        let legacy: CandidateResponse = serde_json::from_str(r#"{"accepted":true}"#).unwrap();
        assert!(legacy.is_accepted());
    }

    #[test]
    fn duplicate_candidate_is_a_terminal_success() {
        let duplicate: CandidateResponse = serde_json::from_str(
            r#"{"candidate_id":"c_9","status":"rejected","reason":"duplicate_candidate"}"#,
        )
        .unwrap();
        assert!(!duplicate.is_accepted());
        assert!(duplicate.is_duplicate());
        assert_eq!(duplicate.into_outcome(), super::SubmitOutcome::Duplicate);

        let accepted: CandidateResponse = serde_json::from_str(r#"{"status":"accepted"}"#).unwrap();
        assert!(!accepted.is_duplicate());
        assert_eq!(accepted.into_outcome(), super::SubmitOutcome::Accepted);

        let rejected: CandidateResponse =
            serde_json::from_str(r#"{"status":"rejected","reason":"bar_not_met"}"#).unwrap();
        assert!(!rejected.is_duplicate());
        assert_eq!(
            rejected.into_outcome(),
            super::SubmitOutcome::Rejected("bar_not_met".to_string())
        );
    }

    #[test]
    fn candidate_serializes_score_as_u64() {
        let candidate = super::CandidateRequest {
            lease_id: "l_1".to_string(),
            worker_id: "w_1".to_string(),
            nonce: 5,
            score: 217_500,
            payload_hash: "00".repeat(32),
            nonce_hex: None,
            child_ann_hash: None,
        };
        let value: serde_json::Value = serde_json::to_value(&candidate).unwrap();
        assert!(
            value["score"].is_u64(),
            "score must serialize as u64: {value}"
        );
        assert_eq!(value["score"].as_u64(), Some(217_500));
        assert!(value["nonce"].is_u64());
        assert_eq!(value["nonce"].as_u64(), Some(5));
    }

    #[test]
    fn pull_result_equality_is_usable() {
        assert_eq!(PullResult::NoLease, PullResult::NoLease);
        assert_ne!(PullResult::NoLease, PullResult::Unauthorized);
    }

    #[tokio::test]
    async fn binary_websocket_is_preferred() {
        use futures_util::{SinkExt, StreamExt};
        use glyph_pool_protocol::proto::{self, envelope::Body as ProtoBody};
        use serde_json::json;
        use tokio::net::TcpListener;
        use tokio_tungstenite::{
            accept_hdr_async,
            tungstenite::{
                Message,
                handshake::server::{Request, Response},
            },
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_hdr_async(stream, |_: &Request, mut response: Response| {
                response.headers_mut().insert(
                    "sec-websocket-protocol",
                    proto::SUBPROTOCOL.parse().unwrap(),
                );
                Ok(response)
            })
            .await
            .unwrap();
            let welcome = proto::Envelope::new(
                0,
                ProtoBody::Welcome(proto::Welcome {
                    proto: proto::PROTO_VERSION,
                    min_supported: proto::MIN_SUPPORTED_PROTO,
                }),
            );
            socket
                .send(Message::Binary(welcome.encode_frame().unwrap().into()))
                .await
                .unwrap();
            let request = match socket.next().await.unwrap().unwrap() {
                Message::Binary(bytes) => proto::Envelope::decode_frame(&bytes).unwrap(),
                other => panic!("expected lease request, got {other:?}"),
            };
            assert!(matches!(request.body, Some(ProtoBody::LeaseRequest(_))));
            let lease = json!({
                "lease_id": "l_api_1",
                "identity": "ID",
                "epoch": 242,
                "anchor_tick": 7,
                "nonce_start": 10,
                "nonce_count": 5,
                "task_hash": "ab".repeat(32),
                "expires_at_tick": 120
            });
            let grant = proto::Envelope::new(
                1,
                ProtoBody::LeaseGrant(proto::LeaseGrant {
                    lease_json: serde_json::to_vec(&lease).unwrap(),
                }),
            );
            socket
                .send(Message::Binary(grant.encode_frame().unwrap().into()))
                .await
                .unwrap();
        });

        let gateway = format!("http://{addr}");
        let api = Api::new_with_transport(gateway, true).unwrap();
        assert!(api.binary_websocket_enabled());
        let result = api.pull("wk_test", "w_1", 1).await.unwrap();
        match result {
            PullResult::Lease(lease) => assert_eq!(lease.lease_id, "l_api_1"),
            other => panic!("expected binary lease, got {other:?}"),
        }
        assert!(api.binary_websocket_enabled());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn binary_websocket_failure_falls_back_through_legacy_to_http() {
        use std::{sync::Arc, time::Duration};
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
            sync::Mutex,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let paths = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&paths);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    let mut buffer = [0u8; 2048];
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]);
                    let first = request.lines().next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("").to_owned();
                    recorded.lock().await.push(path);
                    let response = if first.starts_with("POST /v1/leases:pull") {
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    };
                    stream.write_all(response.as_bytes()).await.unwrap();
                });
            }
        });

        let api = Api::new_with_transport(format!("http://{addr}"), true).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), api.pull("wk_test", "w_1", 1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result, PullResult::NoLease);
        assert!(!api.binary_websocket_enabled());
        assert!(!api.websocket_enabled());

        let paths = paths.lock().await.clone();
        assert_eq!(paths.first().map(String::as_str), Some("/v1/stream"));
        assert!(
            paths.iter().any(|path| path == "/ws/miner"),
            "legacy websocket must be tried before HTTP: {paths:?}"
        );
        assert_eq!(paths.last().map(String::as_str), Some("/v1/leases:pull"));
    }
}
