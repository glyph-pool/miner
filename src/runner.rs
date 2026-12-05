use crate::api::{Api, CandidateRequest, DEFAULT_GATEWAY, Lease, PullResult, SubmitOutcome};
use crate::config::{self, StoredConfig};
use crate::score::{demo_payload_hash, demo_score};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::{debug, info, warn};

/// Upper bound on candidates submitted per lease. The demo scorer is cheap, but
/// a gateway-supplied `nonce_count` is untrusted input.
const MAX_NONCES_PER_LEASE: u64 = 1024;
const INITIAL_POLL_BACKOFF: Duration = Duration::from_secs(2);
const MAX_POLL_BACKOFF: Duration = Duration::from_secs(30);

pub struct Options {
    pub gateway: Option<String>,
    pub name: String,
    pub threads: usize,
    pub once: bool,
}

#[derive(Debug, Serialize)]
struct CycleMetrics {
    epoch: u64,
    tick: u64,
    leases: usize,
    submitted: u64,
    accepted: u64,
    rejected: u64,
    latency_ms: u64,
}

struct Miner {
    api: Api,
    config_path: PathBuf,
    name: String,
    threads: usize,
    worker_id: String,
    token: String,
}

pub async fn run(options: Options) -> Result<()> {
    let config_path = config::default_config_path()?;
    let stored = config::load(&config_path)?;

    let gateway = options
        .gateway
        .or_else(|| stored.as_ref().map(|cfg| cfg.gateway.clone()))
        .unwrap_or_else(|| DEFAULT_GATEWAY.to_string());
    let api = Api::new(gateway)?;

    let env_token = std::env::var("GLYPH_POOL_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    let env_worker = std::env::var("GLYPH_POOL_WORKER_ID")
        .ok()
        .filter(|id| !id.is_empty());

    let token = env_token
        .or_else(|| stored.as_ref().map(|cfg| cfg.token.clone()))
        .unwrap_or_default();
    let worker_id = env_worker
        .or_else(|| stored.as_ref().map(|cfg| cfg.worker_id.clone()))
        .unwrap_or_default();

    let mut miner = Miner {
        api,
        config_path,
        name: options.name,
        threads: options.threads,
        worker_id,
        token,
    };

    if miner.token.is_empty() {
        miner.register().await?;
    } else {
        info!(gateway = %miner.api.gateway(), worker_id = %miner.worker_id, "reusing stored token");
    }
    info!(
        gateway = %miner.api.gateway(),
        worker_id = %miner.worker_id,
        threads = miner.threads,
        "worker started"
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = shutdown_tx.send(true);
        }
    });

    miner.run_loop(options.once, shutdown_rx).await
}

impl Miner {
    async fn register(&mut self) -> Result<()> {
        let response = self.api.register(&self.name).await?;
        self.token = response.token;
        if !response.worker_id.is_empty() {
            self.worker_id = response.worker_id;
        }
        let stored = StoredConfig {
            worker_id: self.worker_id.clone(),
            token: self.token.clone(),
            gateway: self.api.gateway().to_string(),
        };
        config::save(&self.config_path, &stored).context("failed to persist worker credentials")?;
        info!(
            gateway = %self.api.gateway(),
            worker_id = %self.worker_id,
            path = %self.config_path.display(),
            "registered worker"
        );
        Ok(())
    }

    async fn run_loop(&mut self, once: bool, mut shutdown: watch::Receiver<bool>) -> Result<()> {
        let mut backoff = INITIAL_POLL_BACKOFF;
        let mut epoch = 0u64;
        let mut tick = 0u64;

        loop {
            if *shutdown.borrow() {
                break;
            }

            let started = Instant::now();
            let mut metrics = CycleMetrics {
                epoch,
                tick,
                leases: 0,
                submitted: 0,
                accepted: 0,
                rejected: 0,
                latency_ms: 0,
            };
            let mut reauth_used = false;
            let mut worked = false;

            match self.pull().await {
                Ok(PullResult::NoLease) => {
                    debug!("no leases available");
                }
                Ok(PullResult::Lease(lease)) => {
                    worked = true;
                    if !*shutdown.borrow() {
                        epoch = lease.epoch;
                        tick = lease.anchor_tick;
                        metrics.epoch = epoch;
                        metrics.tick = tick;
                        metrics.leases += 1;
                        if let Err(err) = self
                            .process_lease(&lease, &mut metrics, &mut reauth_used)
                            .await
                        {
                            warn!(lease_id = %lease.lease_id, error = %err, "lease processing failed");
                        }
                    }
                }
                Ok(PullResult::Unauthorized) => {
                    warn!("gateway rejected credentials");
                }
                Err(err) => {
                    warn!(error = %err, "lease pull failed");
                }
            }

            metrics.latency_ms = started.elapsed().as_millis() as u64;
            println!("{}", serde_json::to_string(&metrics)?);

            if once || *shutdown.borrow() {
                break;
            }

            if worked {
                backoff = INITIAL_POLL_BACKOFF;
                if sleep_or_shutdown(&mut shutdown, Duration::from_millis(100)).await {
                    break;
                }
            } else {
                if sleep_or_shutdown(&mut shutdown, backoff).await {
                    break;
                }
                backoff = (backoff * 2).min(MAX_POLL_BACKOFF);
            }
        }

        info!("worker stopped");
        Ok(())
    }

    async fn pull(&mut self) -> Result<PullResult> {
        if self.worker_id.is_empty() {
            bail!(
                "no worker id available; register once or set GLYPH_POOL_WORKER_ID alongside GLYPH_POOL_TOKEN"
            );
        }
        let worker_id = self.worker_id.clone();
        let token = self.token.clone();
        let mut result = self.api.pull(&token, &worker_id, 1).await?;
        if result == PullResult::Unauthorized {
            self.register().await?;
            result = self.api.pull(&self.token, &worker_id, 1).await?;
            if result == PullResult::Unauthorized {
                bail!("gateway rejected credentials after re-registration");
            }
        }
        Ok(result)
    }

    async fn process_lease(
        &mut self,
        lease: &Lease,
        metrics: &mut CycleMetrics,
        reauth_used: &mut bool,
    ) -> Result<()> {
        let count = lease.nonce_count.clamp(1, MAX_NONCES_PER_LEASE);
        if !lease.task_hash.is_empty() && hex::decode(&lease.task_hash).is_err() {
            warn!(
                lease_id = %lease.lease_id,
                "lease task_hash is not valid hex; demo scoring hashes it as text"
            );
        }
        if lease.nonce_count > MAX_NONCES_PER_LEASE {
            warn!(
                lease_id = %lease.lease_id,
                nonce_count = lease.nonce_count,
                cap = MAX_NONCES_PER_LEASE,
                "capping nonce range for demo client"
            );
        }

        for offset in 0..count {
            let nonce = lease.nonce_start.saturating_add(offset);
            let score = demo_score(&lease.lease_id, nonce, &lease.task_hash);
            let payload_hash = demo_payload_hash(&lease.lease_id, nonce);
            let candidate = CandidateRequest {
                lease_id: lease.lease_id.clone(),
                worker_id: self.worker_id.clone(),
                nonce,
                score,
                payload_hash,
            };
            metrics.submitted += 1;
            match self.submit(candidate, reauth_used).await? {
                SubmitOutcome::Accepted => metrics.accepted += 1,
                SubmitOutcome::Rejected(reason) => {
                    metrics.rejected += 1;
                    debug!(lease_id = %lease.lease_id, nonce, reason = %reason, "candidate rejected");
                }
                SubmitOutcome::Unauthorized => {
                    bail!("gateway rejected credentials while submitting")
                }
            }
        }
        Ok(())
    }

    async fn submit(
        &mut self,
        candidate: CandidateRequest,
        reauth_used: &mut bool,
    ) -> Result<SubmitOutcome> {
        let result = self.api.submit_candidate(&self.token, &candidate).await?;
        if result == SubmitOutcome::Unauthorized {
            if *reauth_used {
                return Ok(SubmitOutcome::Unauthorized);
            }
            *reauth_used = true;
            warn!("gateway rejected credentials; re-registering once");
            self.register().await?;
            return self.api.submit_candidate(&self.token, &candidate).await;
        }
        Ok(result)
    }
}

/// Sleep unless a shutdown signal arrives first. Returns `true` when shutting down.
async fn sleep_or_shutdown(shutdown: &mut watch::Receiver<bool>, duration: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(duration) => false,
        _ = shutdown.changed() => *shutdown.borrow(),
    }
}
