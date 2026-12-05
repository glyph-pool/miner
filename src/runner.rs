use crate::api::{
    Api, CandidateRequest, DEFAULT_GATEWAY, Lease, LeaseTask, PullResult, SubmitOutcome,
};
use crate::config::{self, StoredConfig};
use crate::score::{demo_payload_hash, demo_score};
use crate::scoring::{self, Engine, EngineConfig, EngineKind, Scored, parse_hex32};
use crate::wal::PendingCandidates;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::{debug, info, warn};

/// Upper bound on candidates submitted per lease. The demo scorer is cheap, but
/// a gateway-supplied `nonce_count` is untrusted input.
const MAX_NONCES_PER_LEASE: u64 = 1024;
const INITIAL_POLL_BACKOFF: Duration = Duration::from_secs(2);
const MAX_POLL_BACKOFF: Duration = Duration::from_secs(30);

/// Report one structured progress event per this many completed nonces.
const PROGRESS_INTERVAL: u64 = 64;

/// The native engine keeps a 512 MiB `random2` pool. Budget ~0.6 GiB of RSS
/// per worker: the pool plus one working network and AVX scratch.
const ENGINE_POOL_MIB: u64 = 512;
const ENGINE_RSS_MIB: u64 = 640;
/// Keep this much headroom free so building the next engine cannot OOM the rig.
const MIN_FREE_MIB: u64 = 512;

const MIB: u64 = 1024 * 1024;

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
    /// Admissible candidates produced by this cycle before submission.
    candidates: u64,
    submitted: u64,
    accepted: u64,
    rejected: u64,
    latency_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EngineKey {
    seed: [u8; 32],
    config: EngineConfig,
    targets: Vec<u8>,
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
    engines: Vec<Engine>,
    engine_key: Option<EngineKey>,
    wal: PendingCandidates,
    /// A startup replay left at least one candidate undelivered.
    startup_retry_failed: bool,
}

pub async fn run(options: Options) -> Result<()> {
    let threads = options.threads.max(1);
    check_worker_memory(threads)?;

    let state_dir = config::state_dir()?;
    let config_path = state_dir.join("miner.json");
    let stored = config::load(&config_path)?;
    let wal = PendingCandidates::open(&state_dir)?;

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
        threads,
        worker_id,
        token,
        demo: options.demo,
        not_configured: false,
        engines: Vec::new(),
        engine_key: None,
        wal,
        startup_retry_failed: false,
    };

    if miner.token.is_empty() {
        miner.register().await?;
    } else {
        info!(gateway = %miner.api.gateway(), worker_id = %miner.worker_id, "reusing stored token");
    }

    // Replay durable candidates from a previous process before asking for new
    // work. A failure leaves the WAL intact for the next attempt.
    miner.startup_retry_failed = !miner.retry_pending().await;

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

    /// Submit every candidate left in the WAL by an earlier process exactly
    /// once. Returns `true` when nothing is left pending.
    async fn retry_pending(&mut self) -> bool {
        let pending = match self.wal.pending() {
            Ok(pending) => pending,
            Err(error) => {
                warn!(error = %error, "failed to read pending candidates");
                return false;
            }
        };
        if pending.is_empty() {
            return true;
        }

        let total = pending.len();
        let mut accepted = 0usize;
        let mut duplicates = 0usize;
        let mut rejected = 0usize;
        let mut retained = 0usize;

        for (path, entry) in pending {
            let mut reauth_used = false;
            match self.submit(entry.candidate, &mut reauth_used).await {
                Ok(SubmitOutcome::Accepted) => {
                    accepted += 1;
                    let _ = self.wal.clear_path(&path);
                }
                Ok(SubmitOutcome::Duplicate) => {
                    duplicates += 1;
                    let _ = self.wal.clear_path(&path);
                }
                Ok(SubmitOutcome::Rejected(reason)) => {
                    rejected += 1;
                    debug!(path = %path.display(), reason = %reason, "pending candidate terminally rejected");
                    let _ = self.wal.clear_path(&path);
                }
                Ok(SubmitOutcome::Unauthorized) => {
                    retained += 1;
                    warn!(
                        path = %path.display(),
                        "pending candidate retained: gateway rejected credentials"
                    );
                }
                Err(error) => {
                    retained += 1;
                    warn!(
                        path = %path.display(),
                        error = %error,
                        "pending candidate retained after a transient failure"
                    );
                }
            }
        }

        println!(
            "{}",
            serde_json::json!({
                "event": "pending_retry",
                "pending": total,
                "accepted": accepted,
                "duplicate": duplicates,
                "rejected": rejected,
                "retained": retained,
            })
        );
        retained == 0
    }

    async fn run_loop(&mut self, once: bool, mut shutdown: watch::Receiver<bool>) -> Result<()> {
        let mut backoff = INITIAL_POLL_BACKOFF;
        let mut epoch = 0u64;
        let mut tick = 0u64;
        let mut work_failure: Option<String> = None;

        loop {
            if *shutdown.borrow() {
                break;
            }

            let started = Instant::now();
            let mut metrics = CycleMetrics {
                epoch,
                tick,
                leases: 0,
                candidates: 0,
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
                            work_failure
                                .get_or_insert_with(|| format!("lease {}: {err}", lease.lease_id));
                        }
                    }
                }
                Ok(PullResult::Unauthorized) => {
                    warn!("gateway rejected credentials");
                    work_failure.get_or_insert_with(|| "gateway rejected credentials".to_string());
                }
                Err(err) => {
                    warn!(error = %err, "lease pull failed");
                    work_failure.get_or_insert_with(|| format!("lease pull failed: {err}"));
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
        if let Some(message) = once_failure_message(
            once,
            self.not_configured,
            work_failure.as_deref(),
            self.startup_retry_failed,
        ) {
            bail!("{message}");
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
                    self.report_not_configured(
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
            metrics.candidates += 1;
            metrics.submitted += 1;
            match self.submit(candidate, reauth_used).await? {
                SubmitOutcome::Accepted => metrics.accepted += 1,
                SubmitOutcome::Duplicate => {
                    metrics.accepted += 1;
                    debug!(lease_id = %lease.lease_id, nonce, "gateway already holds this candidate");
                }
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
                self.report_not_configured(&lease.lease_id, &format!("invalid mining_seed: {err}"));
                return Ok(());
            }
        };
        let pubkey = match parse_hex32(&task.public_key) {
            Ok(pubkey) => pubkey,
            Err(err) => {
                self.report_not_configured(&lease.lease_id, &format!("invalid public_key: {err}"));
                return Ok(());
            }
        };
        let nonce = match parse_hex32(&task.nonce) {
            Ok(nonce) => nonce,
            Err(err) => {
                self.report_not_configured(&lease.lease_id, &format!("invalid nonce: {err}"));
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
            self.report_not_configured(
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
                self.report_not_configured(&lease.lease_id, &format!("invalid targets: {err}"));
                return Ok(());
            }
        };
        // The provider task is WINDOW_WIDTH + shiftLimit bytes, not the full
        // 8928-byte standalone sequence. A full task file is also accepted.
        let required = scoring::WINDOW_WIDTH + shift_limit as usize;
        if targets.len() < required {
            self.report_not_configured(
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
                    self.report_not_configured(&lease.lease_id, &format!("invalid anchor: {err}"));
                    return Ok(());
                }
            }
        };
        if !scoring::is_canonical_nonce(&nonce, anchor.is_some()) {
            self.report_not_configured(&lease.lease_id, "nonce is not canonical");
            return Ok(());
        }

        let key = EngineKey {
            seed,
            config: engine_config,
            targets: targets.to_vec(),
        };
        if self.engine_key.as_ref() != Some(&key) || self.engines.len() != self.threads {
            info!(
                workers = self.threads,
                pool_mib = ENGINE_POOL_MIB,
                "building bpp9000 engine pool for lease task"
            );
            self.engine_key = None;
            self.engines.clear();
            for index in 0..self.threads {
                let engine =
                    Engine::from_targets(seed, targets, EngineKind::Auto, engine_config)
                        .with_context(|| format!("failed to initialise bpp9000 worker {index}"))?;
                self.engines.push(engine);
            }
            self.engine_key = Some(key);
        }

        // The lease authorises offsets [0, nonce_count). The base nonce's
        // final eight bytes are zero; each candidate sets them to its offset.
        let count = lease.nonce_count.clamp(1, MAX_NONCES_PER_LEASE);
        let parent = match anchor {
            Some(_) => match task.parent_ann.as_deref() {
                Some(encoded) => {
                    let bytes = match hex::decode(encoded.trim()) {
                        Ok(bytes) if bytes.len() == scoring::ANN_BYTES => bytes,
                        _ => {
                            self.report_not_configured(
                                &lease.lease_id,
                                "parent_ann must be 34816 bytes of hex",
                            );
                            return Ok(());
                        }
                    };
                    Some((Arc::new(bytes), task.parent_shift.unwrap_or(0)))
                }
                None => {
                    let engine = self
                        .engines
                        .first_mut()
                        .expect("the engine pool is non-empty");
                    Some((Arc::new(engine.root_ann(&pubkey)), 0))
                }
            },
            None => None,
        };

        let engines = std::mem::take(&mut self.engines);
        let scan = run_scan(
            &ScanRequest {
                lease_id: &lease.lease_id,
                pubkey,
                base_nonce: nonce,
                anchor,
                parent,
                count,
                shift_limit,
                workers: engines.len(),
            },
            engines,
        );
        self.engines = scan.engines;
        if let Some(error) = scan.error {
            bail!("{error}");
        }

        let Some((scored, offset, nonce)) = scan.best else {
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
        metrics.candidates += 1;
        metrics.submitted += 1;
        match self.submit(candidate, reauth_used).await? {
            SubmitOutcome::Accepted => metrics.accepted += 1,
            SubmitOutcome::Duplicate => {
                metrics.accepted += 1;
                debug!(lease_id = %lease.lease_id, "gateway already holds this candidate");
            }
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

    /// Persist the candidate before the POST and clear it only once the
    /// gateway reaches a terminal verdict.
    async fn submit(
        &mut self,
        candidate: CandidateRequest,
        reauth_used: &mut bool,
    ) -> Result<SubmitOutcome> {
        self.wal
            .record(&candidate)
            .context("failed to record the pending candidate before submission")?;
        let outcome = self.post_candidate(&candidate, reauth_used).await;
        match &outcome {
            Ok(SubmitOutcome::Accepted)
            | Ok(SubmitOutcome::Duplicate)
            | Ok(SubmitOutcome::Rejected(_)) => {
                if let Err(error) = self.wal.clear(&candidate) {
                    warn!(
                        lease_id = %candidate.lease_id,
                        nonce = candidate.nonce,
                        error = %error,
                        "failed to clear delivered candidate from the WAL"
                    );
                }
            }
            Ok(SubmitOutcome::Unauthorized) | Err(_) => {
                // Keep the durable record for the next startup replay.
            }
        }
        outcome
    }

    async fn post_candidate(
        &mut self,
        candidate: &CandidateRequest,
        reauth_used: &mut bool,
    ) -> Result<SubmitOutcome> {
        let result = self.api.submit_candidate(&self.token, candidate).await?;
        if result == SubmitOutcome::Unauthorized {
            if *reauth_used {
                return Ok(SubmitOutcome::Unauthorized);
            }
            *reauth_used = true;
            warn!("gateway rejected credentials; re-registering once");
            self.register().await?;
            return self.api.submit_candidate(&self.token, candidate).await;
        }
        Ok(result)
    }

    fn report_not_configured(&mut self, lease_id: &str, reason: &str) {
        self.not_configured = true;
        report_status(lease_id, "not_configured", reason);
    }
}

/// A nonce scan over one lease, shared by the worker threads.
struct ScanRequest<'a> {
    lease_id: &'a str,
    pubkey: [u8; 32],
    base_nonce: [u8; 32],
    anchor: Option<[u8; 32]>,
    parent: Option<(Arc<Vec<u8>>, u32)>,
    count: u64,
    shift_limit: u32,
    workers: usize,
}

struct ScanWorkerResult {
    engine: Engine,
    best: Option<(Scored, u64, [u8; 32])>,
    error: Option<String>,
}

struct ScanResult {
    engines: Vec<Engine>,
    best: Option<(Scored, u64, [u8; 32])>,
    error: Option<String>,
}

fn better_candidate(
    candidate: &(Scored, u64, [u8; 32]),
    current: Option<&(Scored, u64, [u8; 32])>,
) -> bool {
    match current {
        None => true,
        Some((scored, offset, _)) => {
            let (candidate_scored, candidate_offset, _) = candidate;
            candidate_scored.shift > scored.shift
                || (candidate_scored.shift == scored.shift
                    && (candidate_scored.error < scored.error
                        || (candidate_scored.error == scored.error && *candidate_offset < *offset)))
        }
    }
}

/// Walk `[0, count)` with one engine per worker. Work is claimed from a shared
/// counter, and each worker returns its engine so the pool can be reused.
fn run_scan(request: &ScanRequest<'_>, engines: Vec<Engine>) -> ScanResult {
    if engines.is_empty() {
        return ScanResult {
            engines,
            best: None,
            error: Some("no bpp9000 engine was configured".to_string()),
        };
    }

    let next = AtomicU64::new(0);
    let completed = AtomicU64::new(0);
    let telemetry: Mutex<Option<(u32, u32, u64)>> = Mutex::new(None);
    let started = Instant::now();

    let results: Vec<ScanWorkerResult> =
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(engines.len());
            for engine in engines {
                let next = &next;
                let completed = &completed;
                let telemetry = &telemetry;
                handles.push(scope.spawn(move || {
                    scan_worker(engine, request, next, completed, telemetry, started)
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("nonce scan worker panicked"))
                .collect()
        });

    let mut best: Option<(Scored, u64, [u8; 32])> = None;
    let mut error = None;
    let mut engines = Vec::with_capacity(results.len());
    for result in results {
        if error.is_none() {
            error = result.error;
        }
        if let Some(candidate) = result.best {
            if better_candidate(&candidate, best.as_ref()) {
                best = Some(candidate);
            }
        }
        engines.push(result.engine);
    }
    ScanResult {
        engines,
        best,
        error,
    }
}

fn scan_worker(
    mut engine: Engine,
    request: &ScanRequest<'_>,
    next: &AtomicU64,
    completed: &AtomicU64,
    telemetry: &Mutex<Option<(u32, u32, u64)>>,
    started: Instant,
) -> ScanWorkerResult {
    let mut best: Option<(Scored, u64, [u8; 32])> = None;
    let mut error = None;

    loop {
        let offset = next.fetch_add(1, Ordering::Relaxed);
        if offset >= request.count {
            break;
        }

        let mut nonce = request.base_nonce;
        nonce[24..].copy_from_slice(&offset.to_be_bytes());
        if scoring::is_canonical_nonce(&nonce, request.anchor.is_some()) {
            let scored = match (&request.anchor, &request.parent) {
                (Some(anchor), Some((parent, parent_shift))) => engine.score_from_parent(
                    parent.as_slice(),
                    *parent_shift,
                    &request.pubkey,
                    &nonce,
                    anchor,
                    request.shift_limit,
                ),
                (None, _) => engine.score(&request.pubkey, &nonce),
                _ => unreachable!("a parent is prepared for every anchored lease"),
            };
            match scored {
                Ok(scored) if scored.valid => {
                    let candidate = (scored, offset, nonce);
                    if better_candidate(&candidate, best.as_ref()) {
                        offer_best(telemetry, &candidate);
                        best = Some(candidate);
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    error = Some(format!("bpp9000 walk failed at offset {offset}: {err}"));
                    break;
                }
            }
        }

        let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
        if done % PROGRESS_INTERVAL == 0 {
            report_progress(request, offset, done, telemetry, started);
        }
    }

    ScanWorkerResult {
        engine,
        best,
        error,
    }
}

fn offer_best(telemetry: &Mutex<Option<(u32, u32, u64)>>, candidate: &(Scored, u64, [u8; 32])) {
    let (scored, offset, _) = candidate;
    let mut guard = telemetry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let better = guard.as_ref().is_none_or(|(shift, error, current)| {
        scored.shift > *shift
            || (scored.shift == *shift
                && (scored.error < *error || (scored.error == *error && *offset < *current)))
    });
    if better {
        *guard = Some((scored.shift, scored.error, *offset));
    }
}

fn report_progress(
    request: &ScanRequest<'_>,
    offset: u64,
    walks: u64,
    telemetry: &Mutex<Option<(u32, u32, u64)>>,
    started: Instant,
) {
    let best = *telemetry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let event = progress_event(
        request.lease_id,
        offset,
        request.workers,
        walks,
        best,
        started.elapsed(),
    );
    println!("{event}");
}

/// Structured scan progress: one line per `PROGRESS_INTERVAL` nonces.
fn progress_event(
    lease_id: &str,
    offset: u64,
    workers: usize,
    walks: u64,
    best: Option<(u32, u32, u64)>,
    elapsed: Duration,
) -> serde_json::Value {
    let seconds = elapsed.as_secs_f64();
    let walks_per_sec = if seconds > 0.0 {
        ((walks as f64 / seconds) * 100.0).round() / 100.0
    } else {
        0.0
    };
    serde_json::json!({
        "event": "scan_progress",
        "lease_id": lease_id,
        "offset": offset,
        "workers": workers,
        "walks": walks,
        "best_shift": best.map(|(shift, _, _)| shift),
        "best_error": best.map(|(_, error, _)| error),
        "elapsed_ms": elapsed.as_millis() as u64,
        "walks_per_sec": walks_per_sec,
    })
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

/// `--once` may only fail for configuration or work failures. A scan that
/// produced no admissible candidate is a normal, successful cycle.
fn once_failure_message(
    once: bool,
    not_configured: bool,
    work_failure: Option<&str>,
    pending_retained: bool,
) -> Option<String> {
    if !once {
        return None;
    }
    if not_configured {
        return Some(
            "not_configured: the lease has no usable task data; refusing to fabricate a score"
                .to_string(),
        );
    }
    if pending_retained {
        return Some(
            "a candidate from a previous run is still pending and could not be delivered"
                .to_string(),
        );
    }
    work_failure.map(|reason| format!("work failure: {reason}"))
}

/// Reject an impossible worker count before a single pool is allocated.
fn check_worker_memory(threads: usize) -> Result<()> {
    check_threads_memory(threads, available_memory_bytes())
}

fn check_threads_memory(threads: usize, available: Option<u64>) -> Result<()> {
    if threads <= 1 {
        return Ok(());
    }
    let required = required_memory_bytes(threads);
    let Some(available) = available else {
        bail!(
            "--threads {threads} needs roughly {} MiB but available memory could not be determined; use --threads 1",
            required / MIB
        );
    };
    if available < required {
        bail!(
            "--threads {threads} is not safe on this host: each worker owns a {ENGINE_POOL_MIB} MiB engine pool (~{ENGINE_RSS_MIB} MiB RSS), so {threads} workers need about {} MiB plus {} MiB headroom; only {} MiB is available. Use --threads 1 (or a lower count) and run more processes on larger hosts",
            threads as u64 * ENGINE_RSS_MIB,
            MIN_FREE_MIB,
            available / MIB
        );
    }
    Ok(())
}

fn required_memory_bytes(threads: usize) -> u64 {
    threads as u64 * ENGINE_RSS_MIB * MIB + MIN_FREE_MIB * MIB
}

/// Best-effort memory available to this process: `/proc/meminfo` and, when
/// present, the cgroup limit. `None` on platforms where neither is readable.
fn available_memory_bytes() -> Option<u64> {
    let mut limits = Vec::new();

    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemAvailable:") {
                if let Some(value) = rest.split_whitespace().next() {
                    if let Ok(kib) = value.parse::<u64>() {
                        limits.push(kib * 1024);
                    }
                }
            }
        }
    }

    // cgroup v2.
    if let Some(max) = read_limit("/sys/fs/cgroup/memory.max") {
        if let Some(current) = read_limit("/sys/fs/cgroup/memory.current") {
            limits.push(max.saturating_sub(current));
        }
    }
    // cgroup v1.
    if let Some(max) = read_limit("/sys/fs/cgroup/memory/memory.limit_in_bytes") {
        if let Some(current) = read_limit("/sys/fs/cgroup/memory/memory.usage_in_bytes") {
            limits.push(max.saturating_sub(current));
        }
    }

    limits.into_iter().min()
}

fn read_limit(path: &str) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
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
    use super::{
        ENGINE_RSS_MIB, MIB, MIN_FREE_MIB, check_threads_memory, decode_targets,
        once_failure_message, progress_event, required_memory_bytes,
    };
    use crate::scoring;
    use std::time::Duration;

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

    #[test]
    fn progress_event_carries_the_scan_telemetry() {
        let event = progress_event(
            "lease-1",
            191,
            4,
            256,
            Some((7, 1234, 191)),
            Duration::from_secs(8),
        );
        assert_eq!(event["event"], "scan_progress");
        assert_eq!(event["lease_id"], "lease-1");
        assert_eq!(event["offset"], 191);
        assert_eq!(event["workers"], 4);
        assert_eq!(event["walks"], 256);
        assert_eq!(event["best_shift"], 7);
        assert_eq!(event["best_error"], 1234);
        assert_eq!(event["elapsed_ms"], 8000);
        assert_eq!(event["walks_per_sec"], 32.0);

        let empty = progress_event("lease-1", 63, 1, 64, None, Duration::from_secs(1));
        assert!(empty["best_shift"].is_null());
        assert!(empty["best_error"].is_null());
        assert_eq!(empty["walks_per_sec"], 64.0);
    }

    #[test]
    fn once_exits_zero_only_for_normal_outcomes() {
        // No lease, or a lease with no admissible candidate: success.
        assert!(once_failure_message(true, false, None, false).is_none());
        assert!(once_failure_message(false, true, Some("boom"), true).is_none());

        assert!(
            once_failure_message(true, true, None, false)
                .unwrap()
                .starts_with("not_configured")
        );
        assert!(
            once_failure_message(true, false, Some("lease pull failed"), false)
                .unwrap()
                .starts_with("work failure")
        );
        assert!(
            once_failure_message(true, false, None, true)
                .unwrap()
                .contains("pending")
        );
        // not_configured wins over a coincident work failure.
        assert!(
            once_failure_message(true, true, Some("boom"), true)
                .unwrap()
                .starts_with("not_configured")
        );
    }

    #[test]
    fn worker_memory_is_one_pool_plus_headroom_per_thread() {
        assert_eq!(
            required_memory_bytes(2),
            2 * ENGINE_RSS_MIB * MIB + MIN_FREE_MIB * MIB
        );
        // A single worker never needs a preflight read.
        assert!(check_threads_memory(1, None).is_ok());
        // Multiple workers require a determinable, sufficient budget.
        assert!(check_threads_memory(2, None).is_err());
        let enough = required_memory_bytes(2);
        assert!(check_threads_memory(2, Some(enough)).is_ok());
        assert!(check_threads_memory(2, Some(enough - 1)).is_err());
        assert!(check_threads_memory(3, Some(required_memory_bytes(2))).is_err());
    }
}
