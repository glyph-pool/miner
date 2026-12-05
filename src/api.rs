use anyhow::{Context, Result, anyhow, bail};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tracing::warn;

pub const DEFAULT_GATEWAY: &str = "https://pool.glyphq.org/api";
const RETRY_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, Serialize)]
pub struct RegisterRequest<'a> {
    pub name: &'a str,
    pub version: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<&'a str>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_id: Option<&'a str>,
    threads: usize,
    want: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Lease {
    pub lease_id: String,
    #[serde(default)]
    pub task_hash: String,
    #[serde(default = "default_nonce_count")]
    pub nonce_count: u64,
    #[serde(default)]
    pub epoch: u64,
    #[serde(default)]
    pub tick: u64,
}

fn default_nonce_count() -> u64 {
    1
}

#[derive(Debug, Clone, Serialize)]
pub struct CandidateRequest {
    pub lease_id: String,
    pub nonce: u64,
    pub score: f64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub task_hash: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CandidateResponse {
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
                "accepted" | "ok" | "committed" | "scored"
            ),
            None => true,
        }
    }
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
    Leases(Vec<Lease>),
    Unauthorized,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitOutcome {
    Accepted,
    Rejected(String),
    Unauthorized,
}

/// Minimal HTTP client for the demo worker protocol.
pub struct Api {
    client: Client,
    gateway: String,
}

impl Api {
    pub fn new(gateway: impl Into<String>) -> Result<Self> {
        let gateway = gateway.into();
        let gateway = gateway.trim_end_matches('/').to_string();
        if gateway.is_empty() {
            bail!("gateway URL is empty");
        }
        let client = Client::builder()
            .user_agent(concat!("abysspool-miner/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .build()
            .context("failed to build HTTP client")?;
        Ok(Self { client, gateway })
    }

    pub fn gateway(&self) -> &str {
        &self.gateway
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.gateway)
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

    pub async fn register(&self, name: &str, worker_id: Option<&str>) -> Result<RegisterResponse> {
        let url = self.url("/v1/workers/register");
        let body = RegisterRequest {
            name,
            version: env!("CARGO_PKG_VERSION"),
            worker_id,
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
        worker_id: Option<&str>,
        threads: usize,
    ) -> Result<PullResult> {
        let url = self.url("/v1/leases:pull");
        let body = LeasePullRequest {
            worker_id,
            threads,
            want: threads,
        };
        let response = self
            .send_with_retry(|| self.client.post(&url).bearer_auth(token).json(&body))
            .await?;
        match response.status() {
            StatusCode::NO_CONTENT => Ok(PullResult::NoLease),
            StatusCode::UNAUTHORIZED => Ok(PullResult::Unauthorized),
            status if status.is_success() => {
                let body = response.text().await.context("failed to read leases")?;
                if body.trim().is_empty() {
                    return Ok(PullResult::NoLease);
                }
                Ok(PullResult::Leases(parse_leases(&body)?))
            }
            status => Err(anyhow!("lease pull failed: HTTP {status}")),
        }
    }

    pub async fn submit_candidate(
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
        if parsed.is_accepted() {
            Ok(SubmitOutcome::Accepted)
        } else {
            Ok(SubmitOutcome::Rejected(
                parsed.reason.unwrap_or_else(|| "rejected".to_string()),
            ))
        }
    }
}

/// Parse the accepted lease response shapes:
/// `{"leases": [...]}`, `{"lease": {...}}`, or a bare lease object.
pub fn parse_leases(body: &str) -> Result<Vec<Lease>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Body {
        Envelope { leases: Vec<Lease> },
        Wrapped { lease: Lease },
        Single(Lease),
    }

    let parsed: Body = serde_json::from_str(body).context("invalid lease response body")?;
    Ok(match parsed {
        Body::Envelope { leases } => leases,
        Body::Wrapped { lease } => vec![lease],
        Body::Single(lease) => vec![lease],
    })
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
    use super::{CandidateResponse, PullResult, StatusField, parse_leases};

    #[test]
    fn parses_lease_envelope_with_defaults() {
        let body = r#"{"leases":[{"lease_id":"l_1","task_hash":"ab","nonce_count":4,"epoch":9,"tick":12}]}"#;
        let leases = parse_leases(body).unwrap();
        assert_eq!(leases.len(), 1);
        assert_eq!(leases[0].lease_id, "l_1");
        assert_eq!(leases[0].task_hash, "ab");
        assert_eq!(leases[0].nonce_count, 4);
        assert_eq!(leases[0].epoch, 9);
        assert_eq!(leases[0].tick, 12);
    }

    #[test]
    fn parses_single_lease_and_defaults_nonce_count() {
        let leases = parse_leases(r#"{"lease_id":"l_2","task_hash":"cd"}"#).unwrap();
        assert_eq!(leases.len(), 1);
        assert_eq!(leases[0].nonce_count, 1);
    }

    #[test]
    fn parses_wrapped_lease() {
        let leases = parse_leases(r#"{"lease":{"lease_id":"l_3","nonce_count":2}}"#).unwrap();
        assert_eq!(leases.len(), 1);
        assert_eq!(leases[0].lease_id, "l_3");
        assert!(leases[0].task_hash.is_empty());
    }

    #[test]
    fn parses_empty_lease_list() {
        assert!(parse_leases(r#"{"leases":[]}"#).unwrap().is_empty());
    }

    #[test]
    fn candidate_acceptance_shapes() {
        let accepted: CandidateResponse = serde_json::from_str(r#"{"accepted":true}"#).unwrap();
        assert!(accepted.is_accepted());

        let rejected: CandidateResponse =
            serde_json::from_str(r#"{"accepted":false,"reason":"bar_not_met"}"#).unwrap();
        assert!(!rejected.is_accepted());
        assert_eq!(rejected.reason.as_deref(), Some("bar_not_met"));

        let word: CandidateResponse = serde_json::from_str(r#"{"status":"accepted"}"#).unwrap();
        assert!(word.is_accepted());
        assert!(matches!(word.status, Some(StatusField::Word(_))));

        let flag: CandidateResponse = serde_json::from_str(r#"{"status":false}"#).unwrap();
        assert!(!flag.is_accepted());

        let empty: CandidateResponse = serde_json::from_str("{}").unwrap();
        assert!(empty.is_accepted());
    }

    #[test]
    fn pull_result_equality_is_usable() {
        assert_eq!(PullResult::NoLease, PullResult::NoLease);
        assert_ne!(PullResult::NoLease, PullResult::Unauthorized);
    }
}
