use crate::api::{
    Api, CandidateRequest, DEFAULT_GATEWAY, Lease, LeaseTask, PullResult, SubmitOutcome,
};
use crate::config::{self, StoredConfig};
use crate::score::{demo_payload_hash, demo_score};
use crate::scoring::{self, Engine, EngineConfig, EngineKind, Scored, parse_hex32};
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
    /// Use the SHA-256 demo scorer. Without it a lease must carry task data.
    pub demo: bool,
    pub websocket: bool,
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
    demo: bool,
    not_configured: bool,
    engine: Option<([u8; 32], EngineConfig, Vec<u8>, Engine)>,
}

pub async fn run(options: Options) -> Result<()> {
    let config_path = config::default_config_path()?;
    let stored = config::load(&config_path)?;

    let gateway = options
        .gateway
        .or_else(|| stored.as_ref().map(|cfg| cfg.gateway.clone()))
        .unwrap_or_else(|| DEFAULT_GATEWAY.to_string());
    let api = Api::new_with_transport(gateway, options.websocket)?;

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
        demo: options.demo,
        not_configured: false,
        engine: None,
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
        if once && self.not_configured {
            bail!("not_configured: live lease has no task data; refusing to fabricate a score");
        }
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
        if !self.demo {
            return match lease.task.as_ref() {
                Some(task) => {
                    self.process_live_task(lease, task, metrics, reauth_used)
                        .await
                }
                None => {
                    self.not_configured = true;
                    report_not_configured(
                        &lease.lease_id,
                        "lease carries no task data (mining_seed, public_key, nonce, targets)",
                    );
                    Ok(())
                }
            };
        }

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
                nonce_hex: None,
                child_ann_hash: None,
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

    /// Score a lease that carries task data. No score is ever invented: an
    /// incomplete or non-canonical payload reports `not_configured`.
    async fn process_live_task(
        &mut self,
        lease: &Lease,
        task: &LeaseTask,
        metrics: &mut CycleMetrics,
        reauth_used: &mut bool,
    ) -> Result<()> {
        let seed = match parse_hex32(&task.mining_seed) {
            Ok(seed) => seed,
            Err(err) => {
                report_not_configured(&lease.lease_id, &format!("invalid mining_seed: {err}"));
                return Ok(());
            }
        };
        let pubkey = match parse_hex32(&task.public_key) {
            Ok(pubkey) => pubkey,
            Err(err) => {
                report_not_configured(&lease.lease_id, &format!("invalid public_key: {err}"));
                return Ok(());
            }
        };
        let nonce = match parse_hex32(&task.nonce) {
            Ok(nonce) => nonce,
            Err(err) => {
                report_not_configured(&lease.lease_id, &format!("invalid nonce: {err}"));
                return Ok(());
            }
        };
        let (
            Some(advance_threshold),
            Some(population),
            Some(solution_threshold),
            Some(shift_limit),
        ) = (
            task.advance_threshold,
            task.population_threshold,
            task.solution_threshold,
            task.shift_limit,
        )
        else {
            report_not_configured(
                &lease.lease_id,
                "lease does not declare advance_threshold, population_threshold, solution_threshold and shift_limit",
            );
            return Ok(());
        };
        let engine_config = EngineConfig {
            advance_threshold,
            population,
            solution_threshold,
            shift_limit,
        };
        let targets = match decode_targets(task.targets.trim()) {
            Ok(targets) => targets,
            Err(err) => {
                report_not_configured(&lease.lease_id, &format!("invalid targets: {err}"));
                return Ok(());
            }
        };
        // The provider task is WINDOW_WIDTH + shiftLimit bytes, not the full
        // 8928-byte standalone sequence. A full task file is also accepted.
        let required = scoring::WINDOW_WIDTH + shift_limit as usize;
        if targets.len() < required {
            report_not_configured(
                &lease.lease_id,
                &format!(
                    "targets length {} is shorter than WINDOW_WIDTH+shift_limit ({required})",
                    targets.len()
                ),
            );
            return Ok(());
        }
        let targets = &targets[..required];
        let anchor = if task.anchor.is_empty() {
            None
        } else {
            match parse_hex32(&task.anchor) {
                Ok(anchor) => Some(anchor),
                Err(err) => {
                    report_not_configured(&lease.lease_id, &format!("invalid anchor: {err}"));
                    return Ok(());
                }
            }
        };
        if !scoring::is_canonical_nonce(&nonce, anchor.is_some()) {
            report_not_configured(&lease.lease_id, "nonce is not canonical");
            return Ok(());
        }

        let engine = match &mut self.engine {
            Some((current_seed, current_config, current_targets, engine))
                if *current_seed == seed
                    && *current_config == engine_config
                    && current_targets.as_slice() == targets =>
            {
                engine
            }
            slot => {
                info!("building bpp9000 pool for lease task");
                let engine = Engine::from_targets(seed, targets, EngineKind::Auto, engine_config)
                    .context("failed to initialise the bpp9000 scorer")?;
                *slot = Some((seed, engine_config, targets.to_vec(), engine));
                let stored = slot.as_mut().expect("engine was just stored");
                &mut stored.3
            }
        };

        // The lease authorises offsets [0, nonce_count). The base nonce's
        // final eight bytes are zero; each candidate sets them to its offset.
        let count = lease.nonce_count.clamp(1, MAX_NONCES_PER_LEASE);
        let parent = match anchor {
            Some(_) => match task.parent_ann.as_deref() {
                Some(encoded) => {
                    let bytes = match hex::decode(encoded.trim()) {
                        Ok(bytes) if bytes.len() == scoring::ANN_BYTES => bytes,
                        _ => {
                            report_not_configured(
                                &lease.lease_id,
                                "parent_ann must be 34816 bytes of hex",
                            );
                            return Ok(());
                        }
                    };
                    Some((bytes, task.parent_shift.unwrap_or(0)))
                }
                None => Some((engine.root_ann(&pubkey), 0)),
            },
            None => None,
        };

        let mut best: Option<(Scored, u64, [u8; 32])> = None;
        for offset in 0..count {
            let mut nonce = nonce;
            nonce[24..].copy_from_slice(&offset.to_be_bytes());
            if !scoring::is_canonical_nonce(&nonce, anchor.is_some()) {
                continue;
            }
            let scored = match (&anchor, &parent) {
                (Some(anchor), Some((parent, parent_shift))) => engine
                    .score_from_parent(parent, *parent_shift, &pubkey, &nonce, anchor, shift_limit)
                    .context("bpp9000 ant walk failed")?,
                (None, _) => engine
                    .score(&pubkey, &nonce)
                    .context("bpp9000 standalone walk failed")?,
                _ => unreachable!("a parent is prepared for every anchored lease"),
            };
            if !scored.valid {
                continue;
            }
            let better = best.as_ref().is_none_or(|(current, _, _)| {
                scored.shift > current.shift
                    || (scored.shift == current.shift && scored.error < current.error)
            });
            if better {
                best = Some((scored, offset, nonce));
            }
        }

        let Some((scored, offset, nonce)) = best else {
            report_status(
                &lease.lease_id,
                "no_admissible",
                "all authorised nonces were refused or timed out",
            );
            return Ok(());
        };
        if scored.shift == 0 && scored.error > solution_threshold {
            report_status(
                &lease.lease_id,
                "no_admissible",
                &format!(
                    "best of {} nonces is below the frame-0 floor: error {} > {}",
                    count, scored.error, solution_threshold
                ),
            );
            return Ok(());
        }

        let digest = scoring::ann_digest(&scored.ann);
        let payload_hash = hex::encode(digest);
        // The reference childAnnHash is K12(ANN)[0..4] read little-endian; the
        // CSV stores that u32 as hex. Keep this encoding canonical across
        // miner and verifier.
        let child_ann_hash = format!(
            "{:08x}",
            u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
        );
        let candidate = CandidateRequest {
            lease_id: lease.lease_id.clone(),
            worker_id: self.worker_id.clone(),
            nonce: offset,
            score: u64::from(scored.error),
            payload_hash,
            nonce_hex: Some(hex::encode(nonce)),
            child_ann_hash: Some(child_ann_hash),
        };
        metrics.submitted += 1;
        match self.submit(candidate, reauth_used).await? {
            SubmitOutcome::Accepted => metrics.accepted += 1,
            SubmitOutcome::Rejected(reason) => {
                metrics.rejected += 1;
                debug!(lease_id = %lease.lease_id, reason = %reason, "candidate rejected");
            }
            SubmitOutcome::Unauthorized => {
                bail!("gateway rejected credentials while submitting")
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

fn decode_targets(raw: &str) -> Result<Vec<u8>> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("empty targets");
    }
    // Provider task-data is a 0/1 bitstring (one character per target).
    // Scheduler leases carry hex bytes, and a target sequence made only of
    // 0/1 bytes has a hex representation that is also only 0/1 characters.
    // Length disambiguates: a full bpp9000 sequence is ~8.8k characters as
    // bits but ~17.7k as hex bytes.
    if raw.len() <= 2 * scoring::WINDOW_WIDTH
        && raw.len() >= scoring::WINDOW_WIDTH
        && raw.bytes().all(|b| b == b'0' || b == b'1')
    {
        return Ok(raw.bytes().map(|b| b - b'0').collect());
    }
    hex::decode(raw).context("targets are neither a bitstring nor hex")
}

fn report_not_configured(lease_id: &str, reason: &str) {
    report_status(lease_id, "not_configured", reason);
}

fn report_status(lease_id: &str, status: &str, reason: &str) {
    println!(
        "{}",
        serde_json::json!({
            "status": status,
            "lease_id": lease_id,
            "reason": reason,
        })
    );
}

/// Sleep unless a shutdown signal arrives first. Returns `true` when shutting down.
async fn sleep_or_shutdown(shutdown: &mut watch::Receiver<bool>, duration: Duration) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(duration) => false,
        _ = shutdown.changed() => *shutdown.borrow(),
    }
}

#[cfg(test)]
mod tests {
    use super::decode_targets;
    use crate::scoring;

    #[test]
    fn child_ann_hash_is_reference_little_endian() {
        let digest = [0x40u8, 0xaa, 0x5f, 0x27];
        let value = format!(
            "{:08x}",
            u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
        );
        assert_eq!(value, "275faa40");
    }

    #[test]
    fn targets_accept_provider_bitstring_and_scheduler_hex() {
        let bits: String = (0..(scoring::WINDOW_WIDTH + 64))
            .map(|i| if i % 2 == 0 { '0' } else { '1' })
            .collect();
        let decoded = decode_targets(&bits).unwrap();
        assert_eq!(decoded.len(), scoring::WINDOW_WIDTH + 64);
        assert_eq!(decoded[0], 0);
        assert_eq!(decoded[1], 1);

        let hex = "00ff10";
        let decoded = decode_targets(hex).unwrap();
        assert_eq!(decoded, vec![0x00, 0xff, 0x10]);

        // Scheduler hex of a long 0/1 target sequence must not be mistaken
        // for a bitstring, even though every character is 0 or 1.
        let bits: String = (0..(scoring::WINDOW_WIDTH + 69))
            .map(|i| if i % 3 == 0 { '1' } else { '0' })
            .collect();
        let target_bytes: Vec<u8> = bits.bytes().map(|b| b - b'0').collect();
        let scheduler_hex = hex::encode(&target_bytes);
        let decoded = decode_targets(&scheduler_hex).unwrap();
        assert_eq!(decoded, target_bytes);
    }
}
