use crate::api::{
    Api, CandidateRequest, DEFAULT_GATEWAY, Lease, LeaseTask, PullResult, SearchPlan, SubmitOutcome,
};
use crate::config::{self, StoredConfig};
use crate::gpu_cmd::{self, DeviceMode, GpuDescriptor};
use crate::gpu_scan::{self, Batch, BatchEntry, JobSpec};
use crate::score::{demo_payload_hash, demo_score};
use crate::scoring::{self, Engine, EngineConfig, EngineKind, Scored, parse_hex32};
use crate::wal::PendingCandidates;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::{debug, info, warn};

/// Upper bound on candidates submitted per lease. The demo scorer is cheap, but
/// a gateway-supplied `nonce_count` is untrusted input.
const MAX_NONCES_PER_LEASE: u64 = 8192;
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

/// Fraction of a parent lease's authorised range that may be walked before the
/// client aborts when no candidate is close to the parent. `0` disables the
/// smart exit; a root lease always scans its full range.
const DEFAULT_EARLY_EXIT_FRACTION: f64 = 0.5;
/// Nonces walked in a `reroot` probe before the lease is released when the
/// probe fails to produce a candidate close to the parent.
const DEFAULT_REROOT_PROBE: u64 = 1;
/// Lease ids remembered so release stays idempotent without growing forever.
const RELEASE_MEMORY: usize = 64;

const ENV_EARLY_EXIT_FRACTION: &str = "GLYPH_POOL_EARLY_EXIT_FRACTION";
const ENV_REROOT_PROBE: &str = "GLYPH_POOL_REROOT_PROBE";
/// Diagnostics only: locally scalar-replay GPU candidates before submitting.
/// The gateway verifier is the default (and single) scalar trust boundary.
const ENV_LOCAL_ORACLE: &str = "GLYPH_POOL_LOCAL_ORACLE";

pub struct Options {
    pub gateway: Option<String>,
    pub name: String,
    pub threads: usize,
    pub once: bool,
    /// Use the SHA-256 demo scorer. Without it a lease must carry task data.
    pub demo: bool,
    pub websocket: bool,
    /// auto|cpu|gpu|both. `gpu`/`both` fail when CUDA is not usable.
    pub device: DeviceMode,
    /// Requested CUDA device indices (empty = all).
    pub gpus: Vec<usize>,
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
    worker_id: String,
    token: String,
    demo: bool,
    not_configured: bool,
    engines: Vec<Engine>,
    engine_key: Option<EngineKey>,
    wal: PendingCandidates,
    /// A startup replay left at least one candidate undelivered.
    startup_retry_failed: bool,
    device_mode: DeviceMode,
    devices: gpu_cmd::ResolvedDevices,
    cpu_scan: bool,
    /// Engines to keep: one per CPU worker, or one for derivation/verification
    /// when the scan runs on GPUs only.
    pool_size: usize,
    /// Walk this fraction of a parent lease's range before aborting when no
    /// candidate is close to the parent (`0` disables the smart exit).
    early_exit_fraction: f64,
    /// Nonces walked in a `reroot` probe before releasing a failed lease.
    reroot_probe: u64,
    /// Scalar-replay GPU candidates locally. Off by default: the gateway
    /// verifier is the single scalar trust boundary and replaying here would
    /// double the cycle time. Enable for diagnostics only.
    local_oracle: bool,
    /// Leases already released by this process; release is idempotent.
    releases: ReleaseTracker,
}

/// Remembers recently released leases so a terminal path can call release more
/// than once without sending a second request. Bounded to `RELEASE_MEMORY`
/// entries; older ids are forgotten (the gateway also treats release as
/// idempotent, this only avoids redundant traffic).
#[derive(Debug)]
struct ReleaseTracker {
    limit: usize,
    order: VecDeque<String>,
    seen: HashSet<String>,
}

impl ReleaseTracker {
    fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            order: VecDeque::new(),
            seen: HashSet::new(),
        }
    }

    /// Returns `true` the first time `lease_id` is marked, `false` afterwards.
    fn mark(&mut self, lease_id: &str) -> bool {
        if self.seen.contains(lease_id) {
            return false;
        }
        if self.order.len() >= self.limit {
            if let Some(oldest) = self.order.pop_front() {
                self.seen.remove(&oldest);
            }
        }
        self.order.push_back(lease_id.to_string());
        self.seen.insert(lease_id.to_string());
        true
    }
}

pub async fn run(options: Options) -> Result<()> {
    let threads = options.threads.max(1);
    // Resolve the device plan before allocating a single 512 MiB pool. An
    // explicit `gpu`/`both` request without usable CUDA is a hard error; only
    // `auto` falls back to CPU, and it reports why.
    let devices = gpu_cmd::resolve_devices(options.device, &options.gpus)?;
    let cpu_scan = options.device != DeviceMode::Gpu;
    // Report the plan before any network or pool work so the selection (and
    // any fallback reason) is visible even when registration fails.
    println!(
        "{}",
        serde_json::json!({
            "event": "devices",
            "mode": options.device.name(),
            "cpu_scan": cpu_scan,
            "cpu_threads": if cpu_scan { options.threads.max(1) } else { 0 },
            "gpus": devices.gpus.iter().map(|gpu| serde_json::json!({
                "index": gpu.index,
                "name": gpu.name,
            })).collect::<Vec<_>>(),
            "fallback_reason": devices.fallback_reason,
        })
    );
    let pool_size = if cpu_scan { threads } else { 1 };
    check_worker_memory(pool_size)?;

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
        worker_id,
        token,
        demo: options.demo,
        not_configured: false,
        engines: Vec::new(),
        engine_key: None,
        wal,
        startup_retry_failed: false,
        device_mode: options.device,
        devices,
        cpu_scan,
        pool_size,
        early_exit_fraction: parse_early_exit_fraction(
            std::env::var(ENV_EARLY_EXIT_FRACTION).ok().as_deref(),
        ),
        reroot_probe: parse_reroot_probe(std::env::var(ENV_REROOT_PROBE).ok().as_deref()),
        local_oracle: parse_flag(std::env::var(ENV_LOCAL_ORACLE).ok().as_deref()),
        releases: ReleaseTracker::new(RELEASE_MEMORY),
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
        threads = miner.pool_size,
        cpu_scan = miner.cpu_scan,
        gpus = miner.devices.gpus.len(),
        fallback_reason = miner.devices.fallback_reason.as_deref().unwrap_or(""),
        early_exit_fraction = miner.early_exit_fraction,
        reroot_probe = miner.reroot_probe,
        local_oracle = miner.local_oracle,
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
                    epoch = lease.epoch;
                    tick = lease.anchor_tick;
                    metrics.epoch = epoch;
                    metrics.tick = tick;
                    metrics.leases += 1;
                    let outcome = if *shutdown.borrow() {
                        // Return the lease instead of holding it until the TTL.
                        Ok(())
                    } else {
                        self.process_lease(&lease, &mut metrics, &mut reauth_used)
                            .await
                    };
                    // Every terminal path releases: no candidate, rejected,
                    // accepted, error, not_configured or an early abort. The
                    // tracker keeps repeated calls from sending a second
                    // request for the same lease.
                    self.release_once(&lease.lease_id).await;
                    if let Err(err) = outcome {
                        warn!(lease_id = %lease.lease_id, error = %err, "lease processing failed");
                        work_failure
                            .get_or_insert_with(|| format!("lease {}: {err}", lease.lease_id));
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

    /// Release a lease once. Every terminal path calls this; the tracker makes
    /// it idempotent so no second request is sent for the same lease.
    async fn release_once(&mut self, lease_id: &str) {
        if !self.releases.mark(lease_id) {
            return;
        }
        match self.api.release_lease(&self.token, lease_id).await {
            Ok(()) => debug!(lease_id = %lease_id, "released lease"),
            Err(error) => warn!(
                lease_id = %lease_id,
                %error,
                "lease release failed; it will expire on its own"
            ),
        }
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
        // The pool plan is authoritative: it names the phase, the L/K arm the
        // nonce must carry, the plateau attempt count and the reroot flag.
        // Refuse a lease that contradicts it instead of mining the wrong arm.
        let has_parent = task.parent_ann.is_some();
        let plan = match resolve_plan(task.search_plan.as_ref(), &nonce, has_parent) {
            Ok(plan) => plan,
            Err(reason) => {
                self.report_not_configured(&lease.lease_id, &reason);
                return Ok(());
            }
        };
        info!(
            lease_id = %lease.lease_id,
            phase = %plan.phase,
            arm_l = plan.arm_l,
            arm_k = plan.arm_k,
            attempts = plan.attempts,
            reroot = plan.reroot,
            reason = %plan.reason,
            "pool search plan"
        );
        // A parented lease is scored from its parent network, which needs the
        // anchor; without it the walk would silently become a root walk.
        if has_parent && anchor.is_none() {
            self.report_not_configured(&lease.lease_id, "parent lease requires an anchor");
            return Ok(());
        }

        let key = EngineKey {
            seed,
            config: engine_config,
            targets: targets.to_vec(),
        };
        if self.engine_key.as_ref() != Some(&key) || self.engines.len() != self.pool_size {
            info!(
                workers = self.pool_size,
                pool_mib = ENGINE_POOL_MIB,
                "building bpp9000 engine pool for lease task"
            );
            self.engine_key = None;
            self.engines.clear();
            for index in 0..self.pool_size {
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
        let parent_score = task.parent_score;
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
        let parent_shift = parent.as_ref().map(|(_, shift)| *shift);
        // A root lease scans its full range. A parent lease may abort once the
        // configured fraction (or the reroot probe) is walked without a
        // candidate that advances past the parent or clears the floor.
        let early = if plan.phase == "root" || parent.is_none() {
            None
        } else {
            early_exit_checkpoint(
                count,
                plan.reroot,
                self.early_exit_fraction,
                self.reroot_probe,
            )
            .map(|checkpoint| EarlyExit {
                checkpoint,
                parent_shift: parent.as_ref().map_or(0, |(_, shift)| *shift),
                solution_threshold,
            })
        };

        let gpu_devices = self.devices.gpus.clone();
        let cpu_workers = if self.cpu_scan { self.engines.len() } else { 0 };
        let mut pool = std::mem::take(&mut self.engines);
        let (targets, control, output) = {
            let engine = pool.first_mut().expect("the engine pool is non-empty");
            let targets = engine.targets();
            let (control, output) = engine.control_output();
            (targets, control, output)
        };

        let scan = run_scan(
            &ScanRequest {
                lease_id: &lease.lease_id,
                pubkey,
                base_nonce: nonce,
                anchor,
                parent: parent.clone(),
                count,
                shift_limit,
                cpu_workers,
                gpu_devices: &gpu_devices,
                targets: &targets,
                control,
                output,
                advance_threshold: engine_config.advance_threshold,
                allow_gpu_fallback: self.device_mode == DeviceMode::Auto,
                early,
            },
            pool,
        );
        self.engines = scan.engines;
        let remaining = count.saturating_sub(scan.processed);
        // The stop flag can flip on the final offset of a range; only a stop
        // that left work unclaimed is an early abort.
        let aborted = scan.stopped_early && remaining > 0;
        let exit = if scan.error.is_some() {
            "error"
        } else if aborted {
            if plan.reroot {
                "reroot_probe"
            } else {
                "early_exit"
            }
        } else {
            "complete"
        };
        report_attempt(
            &lease.lease_id,
            &plan,
            scan.processed,
            scan.best,
            remaining,
            exit,
            scan.elapsed,
        );
        if let Some(error) = scan.error {
            bail!("{error}");
        }

        // Admissible: any advanced shift, or a frame-0 error within the floor.
        let mut admissible: Vec<Candidate> = scan
            .candidates
            .iter()
            .filter(|candidate| {
                if !candidate.scored.valid {
                    return false;
                }
                match (parent_shift, parent_score) {
                    // A parented lease must strictly improve the recorded
                    // parent: higher shift, or equal shift and lower error.
                    (Some(shift), Some(score)) => {
                        candidate.scored.shift > shift
                            || (candidate.scored.shift == shift && candidate.scored.error < score)
                    }
                    // Legacy parent without a score still needs an admissible
                    // frame; root leases use the frame-0 floor.
                    _ => candidate.scored.shift > 0 || candidate.scored.error <= solution_threshold,
                }
            })
            .cloned()
            .collect();
        admissible.sort_by(|a, b| {
            b.scored
                .shift
                .cmp(&a.scored.shift)
                .then(a.scored.error.cmp(&b.scored.error))
                .then(a.offset.cmp(&b.offset))
        });
        // Scalar replay is expensive. Search has already produced every
        // candidate; only the strongest few can improve the tree, and a lease
        // must finish while its anchor is fresh.
        admissible.truncate(1);

        if admissible.is_empty() {
            let best = scan.candidates.iter().max_by(|a, b| {
                a.scored
                    .shift
                    .cmp(&b.scored.shift)
                    .then(b.scored.error.cmp(&a.scored.error))
                    .then(b.offset.cmp(&a.offset))
            });
            let scanned = if aborted {
                format!(
                    "scan stopped early after {} of {} nonces: ",
                    scan.processed, count
                )
            } else {
                String::new()
            };
            let reason = match best {
                Some(candidate) if candidate.scored.valid => format!(
                    "{scanned}best of {} nonces is below the frame-0 floor: error {} > {}",
                    scan.processed, candidate.scored.error, solution_threshold
                ),
                _ => format!("{scanned}all authorised nonces were refused or timed out"),
            };
            report_status(&lease.lease_id, "no_admissible", &reason);
            return Ok(());
        }

        // The pool verifier is the canonical scalar trust boundary. A local
        // scalar replay only duplicates that work and dominates the cycle
        // time; keep it behind an explicit diagnostics env.
        if self.local_oracle {
            if let Some(engine) = self.engines.first_mut() {
                for candidate in admissible.iter_mut() {
                    if matches!(candidate.source, CandidateSource::Cpu) {
                        continue;
                    }
                    let scored = score_nonce(
                        engine,
                        pubkey,
                        &candidate.nonce,
                        anchor,
                        parent.as_ref(),
                        shift_limit,
                    )?;
                    if scored.error != candidate.scored.error
                        || scored.shift != candidate.scored.shift
                        || scored.ann != candidate.scored.ann
                    {
                        bail!(
                            "GPU result for offset {} ({:?}) disagrees with the scalar oracle; refusing to submit",
                            candidate.offset,
                            candidate.source
                        );
                    }
                    candidate.scored = scored;
                }
            }
        } else if admissible
            .iter()
            .any(|candidate| matches!(candidate.source, CandidateSource::Gpu(_)))
        {
            debug!("local scalar oracle disabled; gateway verifier will replay the candidate");
        }

        for candidate in &admissible {
            let digest = scoring::ann_digest(&candidate.scored.ann);
            let payload_hash = hex::encode(digest);
            // The reference childAnnHash is K12(ANN)[0..4] read little-endian;
            // the CSV stores that u32 as hex. Keep this encoding canonical
            // across miner and verifier.
            let child_ann_hash = format!(
                "{:08x}",
                u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
            );
            let request = CandidateRequest {
                lease_id: lease.lease_id.clone(),
                worker_id: self.worker_id.clone(),
                nonce: candidate.offset,
                score: u64::from(candidate.scored.error),
                payload_hash,
                nonce_hex: Some(hex::encode(candidate.nonce)),
                child_ann_hash: Some(child_ann_hash),
            };
            metrics.candidates += 1;
            metrics.submitted += 1;
            match self.submit(request, reauth_used).await? {
                SubmitOutcome::Accepted => {
                    metrics.accepted += 1;
                    break;
                }
                SubmitOutcome::Duplicate => {
                    metrics.accepted += 1;
                    debug!(lease_id = %lease.lease_id, "gateway already holds this candidate");
                    break;
                }
                SubmitOutcome::Rejected(reason) => {
                    metrics.rejected += 1;
                    debug!(lease_id = %lease.lease_id, reason = %reason, "candidate rejected");
                }
                SubmitOutcome::Unauthorized => {
                    bail!("gateway rejected credentials while submitting")
                }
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

/// Where a candidate came from; GPU results need oracle verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateSource {
    Cpu,
    Gpu(usize),
}

#[derive(Clone, Debug)]
struct Candidate {
    scored: Scored,
    offset: u64,
    nonce: [u8; 32],
    source: CandidateSource,
}

/// A nonce scan over one lease. Offsets are split across CPU workers and the
/// selected GPUs; each GPU walks its share in one kernel launch.
struct ScanRequest<'a> {
    lease_id: &'a str,
    pubkey: [u8; 32],
    base_nonce: [u8; 32],
    anchor: Option<[u8; 32]>,
    parent: Option<(Arc<Vec<u8>>, u32)>,
    count: u64,
    shift_limit: u32,
    cpu_workers: usize,
    gpu_devices: &'a [GpuDescriptor],
    targets: &'a [u8],
    control: u32,
    output: u32,
    advance_threshold: u32,
    /// `auto` may re-run a failed GPU share on CPU (with a reported reason);
    /// explicit `gpu`/`both` fail instead of silently downgrading.
    allow_gpu_fallback: bool,
    /// Abort a parent lease once `checkpoint` offsets are walked without a
    /// candidate that advances past the parent or clears the floor.
    early: Option<EarlyExit>,
}

struct ScanResult {
    engines: Vec<Engine>,
    candidates: Vec<Candidate>,
    error: Option<String>,
    /// Authorized offsets actually evaluated (including skipped non-canonical).
    processed: u64,
    /// Best `(shift, error, offset)` seen by any producer.
    best: Option<(u32, u32, u64)>,
    /// The smart exit stopped the scan before the authorized range ended.
    stopped_early: bool,
    elapsed: Duration,
}

impl ScanResult {
    fn failed(engines: Vec<Engine>, error: String) -> Self {
        Self {
            engines,
            candidates: Vec::new(),
            error: Some(error),
            processed: 0,
            best: None,
            stopped_early: false,
            elapsed: Duration::ZERO,
        }
    }
}

/// Smart-exit thresholds for a parent lease. A root lease never carries one.
#[derive(Clone, Debug)]
struct EarlyExit {
    /// Offsets that must be evaluated before the first (and only) decision.
    checkpoint: u64,
    /// The child must advance beyond this shift to be worth the rest.
    parent_shift: u32,
    /// A candidate at or below the frame-0 floor also clears the parent gate.
    solution_threshold: u32,
}

impl EarlyExit {
    /// A promising candidate advances past the parent or clears the floor;
    /// aborting such a scan could throw away the lease's winner.
    fn is_promising(&self, best: Option<(u32, u32, u64)>) -> bool {
        best.is_some_and(|(shift, error, _)| {
            shift > self.parent_shift || error <= self.solution_threshold
        })
    }
}

/// Shared scan progress. CPU workers update it per offset and stop when the
/// smart exit fires; GPU rounds poll `should_stop` between launches.
struct ScanControl {
    processed: AtomicU64,
    stop: AtomicBool,
    best: Mutex<Option<(u32, u32, u64)>>,
    early: Option<EarlyExit>,
}

impl ScanControl {
    fn new(early: Option<EarlyExit>) -> Self {
        Self {
            processed: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            best: Mutex::new(None),
            early,
        }
    }

    fn should_stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn processed(&self) -> u64 {
        self.processed.load(Ordering::Relaxed)
    }

    fn best(&self) -> Option<(u32, u32, u64)> {
        *self
            .best
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Record one evaluated offset (`result` is `None` when the nonce is not
    /// canonical or the walk was refused) and apply the smart exit.
    fn observe(&self, result: Option<(u32, u32, u64)>) {
        let mut best = self
            .best
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((shift, error, offset)) = result {
            let better = best.is_none_or(|(current_shift, current_error, current_offset)| {
                shift > current_shift
                    || (shift == current_shift
                        && (error < current_error
                            || (error == current_error && offset < current_offset)))
            });
            if better {
                *best = Some((shift, error, offset));
            }
        }
        let processed = self.processed.fetch_add(1, Ordering::Relaxed) + 1;
        let Some(early) = self.early.as_ref() else {
            return;
        };
        if self.should_stop() || processed < early.checkpoint {
            return;
        }
        if !early.is_promising(*best) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }
}

fn nonce_at(base: &[u8; 32], offset: u64) -> [u8; 32] {
    let mut nonce = *base;
    nonce[24..].copy_from_slice(&offset.to_be_bytes());
    nonce
}

fn score_nonce(
    engine: &mut Engine,
    pubkey: [u8; 32],
    nonce: &[u8; 32],
    anchor: Option<[u8; 32]>,
    parent: Option<&(Arc<Vec<u8>>, u32)>,
    limit: u32,
) -> Result<Scored> {
    match (anchor, parent) {
        (Some(anchor), Some((parent, parent_shift))) => engine.score_from_parent(
            parent.as_slice(),
            *parent_shift,
            &pubkey,
            nonce,
            &anchor,
            limit,
        ),
        (None, _) => engine.score(&pubkey, nonce),
        _ => unreachable!("a parent is prepared for every anchored lease"),
    }
}

fn build_job(
    engine: &mut Engine,
    request: &ScanRequest<'_>,
    nonce: &[u8; 32],
    root: Option<&[u8]>,
) -> std::result::Result<JobSpec, String> {
    let l = u32::from(nonce[1] & 0x0F);
    let mode = u32::from((nonce[1] >> 4) & 0x03);
    match (&request.parent, request.anchor) {
        (Some((parent, parent_shift)), Some(anchor)) => {
            let seeds = engine.mutation_seeds(&request.pubkey, nonce, Some(&anchor));
            JobSpec::new(
                parent.as_slice(),
                &seeds,
                request.shift_limit,
                *parent_shift,
                l,
                u32::from(nonce[2]),
                mode,
            )
        }
        (None, _) => {
            let ann = root.ok_or_else(|| "missing root network".to_string())?;
            let seeds = engine.mutation_seeds(&request.pubkey, nonce, None);
            JobSpec::new(
                ann,
                &seeds,
                request.shift_limit,
                0,
                l,
                u32::from(nonce[2]),
                mode,
            )
        }
        _ => Err("an anchored job needs a parent network".to_string()),
    }
}

fn run_scan(request: &ScanRequest<'_>, mut engines: Vec<Engine>) -> ScanResult {
    let cpu_workers = request.cpu_workers.min(engines.len());
    let producers = cpu_workers + request.gpu_devices.len();
    if producers == 0 {
        return ScanResult::failed(engines, "no scan worker was configured".to_string());
    }
    let started = Instant::now();
    let control = Arc::new(ScanControl::new(request.early.clone()));

    // Split the range by probable throughput, not evenly: one 3090 is roughly
    // 100 scalar cores here, so an even split would leave the GPUs idle while
    // the CPU grinds through its share. Each producer gets a contiguous slice.
    let gpu_count = request.gpu_devices.len();
    let cpu_share = if cpu_workers == 0 {
        0
    } else if gpu_count == 0 {
        // CPU-only deployment: the whole authorised range is the CPU's.
        request.count as usize
    } else {
        let weighted = request.count as usize * cpu_workers / (cpu_workers + 100 * gpu_count);
        weighted.clamp(1, request.count as usize)
    };
    let gpu_total = request.count as usize - cpu_share;
    let gpu_range = |slot: usize| -> (u64, u64) {
        let start = gpu_total * slot / gpu_count.max(1);
        let end = gpu_total * (slot + 1) / gpu_count.max(1);
        (start as u64, end as u64)
    };
    let cpu_range = |worker: usize| -> (u64, u64) {
        let start = gpu_total as u64 + cpu_share as u64 * worker as u64 / cpu_workers.max(1) as u64;
        let end =
            gpu_total as u64 + cpu_share as u64 * (worker + 1) as u64 / cpu_workers.max(1) as u64;
        (start, end.max(start))
    };

    // Build every GPU batch on this thread; seed derivation needs the CPU pool.
    let mut batches: Vec<Batch> = Vec::new();
    let mut build_error = None;
    if !request.gpu_devices.is_empty() {
        let engine = engines.first_mut().expect("the engine pool is non-empty");
        let root = if request.parent.is_none() {
            Some(engine.root_ann(&request.pubkey))
        } else {
            None
        };
        for (slot, descriptor) in request.gpu_devices.iter().enumerate() {
            let (start, end) = gpu_range(slot);
            let mut entries = Vec::new();
            for offset in start..end {
                let nonce = nonce_at(&request.base_nonce, offset);
                if scoring::is_canonical_nonce(&nonce, request.anchor.is_some()) {
                    match build_job(engine, request, &nonce, root.as_deref()) {
                        Ok(job) => entries.push(BatchEntry { offset, nonce, job }),
                        Err(error) => {
                            build_error = Some(error);
                            break;
                        }
                    }
                }
            }
            batches.push(Batch {
                device: descriptor.index,
                targets: request.targets.to_vec(),
                control: request.control,
                output: request.output,
                advance_threshold: request.advance_threshold,
                entries,
            });
        }
    }
    if let Some(error) = build_error {
        return ScanResult::failed(engines, error);
    }
    let gpu_offsets: Vec<(usize, u64, [u8; 32])> = batches
        .iter()
        .flat_map(|batch| {
            batch
                .entries
                .iter()
                .map(|entry| (batch.device, entry.offset, entry.nonce))
        })
        .collect();

    // The first `cpu_workers` engines scan their share; the rest are kept for
    // the next lease (a GPU-only deployment keeps one for derivation).
    let mut cpu_pool = engines;
    let remaining = cpu_pool.split_off(cpu_workers);
    let cpu_results: Vec<(Engine, Vec<Candidate>, Option<String>)> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (worker, engine) in cpu_pool.into_iter().enumerate() {
            let (start, end) = cpu_range(worker);
            let worker_control = Arc::clone(&control);
            handles.push(scope.spawn(move || {
                cpu_scan_worker(
                    engine,
                    request,
                    worker,
                    start,
                    end,
                    started,
                    &worker_control,
                )
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().expect("nonce scan worker panicked"))
            .collect()
    });
    let mut engines = remaining;
    let mut candidates = Vec::new();
    let mut error = None;
    for (engine, mut found, worker_error) in cpu_results {
        engines.push(engine);
        candidates.append(&mut found);
        if error.is_none() {
            error = worker_error;
        }
    }

    if !batches.is_empty() {
        let lease_id = request.lease_id.to_string();
        let progress = Some(Arc::new(move |event: gpu_scan::DeviceProgress| {
            println!(
                "{}",
                serde_json::json!({
                    "event": "gpu_progress",
                    "lease_id": lease_id,
                    "device": event.device,
                    "walks": event.walks,
                    "done": event.done,
                    "elapsed_ms": event.elapsed_ms as u64,
                })
            );
        })
            as Arc<dyn Fn(gpu_scan::DeviceProgress) + Send + Sync>);
        // Each round launches at most `per_device` entries per GPU so the
        // smart exit can stop the remaining launches. A full scan keeps one
        // launch per device, exactly as before.
        let per_device = match &request.early {
            Some(early) => (early.checkpoint as usize)
                .div_ceil(gpu_count.max(1))
                .max(1),
            None => usize::MAX,
        };
        let mut batches = batches;
        loop {
            if control.should_stop() {
                break;
            }
            let mut round = Vec::with_capacity(batches.len());
            let mut took = 0usize;
            for batch in batches.iter_mut() {
                let take = batch.entries.len().min(per_device);
                if take == 0 {
                    continue;
                }
                let entries: Vec<BatchEntry> = batch.entries.drain(..take).collect();
                took += entries.len();
                round.push(Batch {
                    device: batch.device,
                    targets: batch.targets.clone(),
                    control: batch.control,
                    output: batch.output,
                    advance_threshold: batch.advance_threshold,
                    entries,
                });
            }
            if took == 0 {
                break;
            }
            match gpu_scan::execute(round, progress.clone()) {
                Ok(outcomes) => {
                    for outcome in outcomes {
                        control.observe(if outcome.valid {
                            Some((outcome.shift, outcome.error, outcome.offset))
                        } else {
                            None
                        });
                        if !outcome.valid {
                            continue;
                        }
                        candidates.push(Candidate {
                            scored: Scored {
                                error: outcome.error,
                                shift: outcome.shift,
                                ticks: outcome.ticks,
                                ann: outcome.ann,
                                valid: true,
                            },
                            offset: outcome.offset,
                            nonce: outcome.nonce,
                            source: CandidateSource::Gpu(outcome.device),
                        });
                    }
                }
                Err(gpu_error) => {
                    if !request.allow_gpu_fallback {
                        return ScanResult {
                            engines,
                            candidates,
                            error: Some(format!("GPU scan failed: {gpu_error}")),
                            processed: control.processed(),
                            best: control.best(),
                            stopped_early: control.should_stop(),
                            elapsed: started.elapsed(),
                        };
                    }
                    report_status(
                        request.lease_id,
                        "gpu_fallback",
                        &format!("GPU scan failed; re-running its nonces on CPU: {gpu_error}"),
                    );
                    if let Some(engine) = engines.first_mut() {
                        for &(_, offset, nonce) in &gpu_offsets {
                            if control.should_stop() {
                                break;
                            }
                            if !scoring::is_canonical_nonce(&nonce, request.anchor.is_some()) {
                                control.observe(None);
                                continue;
                            }
                            match score_nonce(
                                engine,
                                request.pubkey,
                                &nonce,
                                request.anchor,
                                request.parent.as_ref(),
                                request.shift_limit,
                            ) {
                                Ok(scored) => {
                                    control.observe(if scored.valid {
                                        Some((scored.shift, scored.error, offset))
                                    } else {
                                        None
                                    });
                                    if scored.valid {
                                        candidates.push(Candidate {
                                            scored,
                                            offset,
                                            nonce,
                                            source: CandidateSource::Cpu,
                                        });
                                    }
                                }
                                Err(fallback_error) => {
                                    error = Some(format!(
                                        "bpp9000 walk failed at offset {offset}: {fallback_error}"
                                    ));
                                    break;
                                }
                            }
                        }
                    }
                    break;
                }
            }
        }
    }

    ScanResult {
        engines,
        candidates,
        error,
        processed: control.processed(),
        best: control.best(),
        stopped_early: control.should_stop(),
        elapsed: started.elapsed(),
    }
}

fn cpu_scan_worker(
    mut engine: Engine,
    request: &ScanRequest<'_>,
    worker: usize,
    start: u64,
    end: u64,
    started: Instant,
    control: &ScanControl,
) -> (Engine, Vec<Candidate>, Option<String>) {
    let mut found = Vec::new();
    let mut walks = 0u64;
    for offset in start..end {
        if control.should_stop() {
            break;
        }
        let nonce = nonce_at(&request.base_nonce, offset);
        if scoring::is_canonical_nonce(&nonce, request.anchor.is_some()) {
            match score_nonce(
                &mut engine,
                request.pubkey,
                &nonce,
                request.anchor,
                request.parent.as_ref(),
                request.shift_limit,
            ) {
                Ok(scored) => {
                    control.observe(if scored.valid {
                        Some((scored.shift, scored.error, offset))
                    } else {
                        None
                    });
                    if scored.valid {
                        found.push(Candidate {
                            scored,
                            offset,
                            nonce,
                            source: CandidateSource::Cpu,
                        });
                    }
                }
                Err(error) => {
                    return (
                        engine,
                        found,
                        Some(format!("bpp9000 walk failed at offset {offset}: {error}")),
                    );
                }
            }
        } else {
            control.observe(None);
        }
        walks += 1;
        if walks % PROGRESS_INTERVAL == 0 {
            report_progress(
                request.lease_id,
                "cpu",
                Some(worker),
                offset,
                walks,
                control.best(),
                started,
            );
        }
    }
    (engine, found, None)
}

fn report_progress(
    lease_id: &str,
    device: &str,
    worker: Option<usize>,
    offset: u64,
    walks: u64,
    best: Option<(u32, u32, u64)>,
    started: Instant,
) {
    println!(
        "{}",
        progress_payload(
            lease_id,
            device,
            worker,
            offset,
            walks,
            best,
            started.elapsed()
        )
    );
}

fn progress_payload(
    lease_id: &str,
    device: &str,
    worker: Option<usize>,
    offset: u64,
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
        "device": device,
        "worker": worker,
        "offset": offset,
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

/// The pool-broadcast search direction, resolved against the lease nonce.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedPlan {
    phase: String,
    arm_l: u32,
    arm_k: u32,
    attempts: u32,
    reroot: bool,
    reason: String,
}

/// Enforce the broadcast `search_plan`: only the four phases are accepted, the
/// nonce must carry the plan's L/K arm, and the phase must agree with whether
/// the lease carries a parent network. Without a plan the worker derives the
/// phase from the lease shape (root when standalone, descend when parented).
fn resolve_plan(
    plan: Option<&SearchPlan>,
    nonce: &[u8; 32],
    has_parent: bool,
) -> std::result::Result<ResolvedPlan, String> {
    let nonce_l = u32::from(scoring::nonce_l(nonce));
    let nonce_k = u32::from(nonce[2]);
    let Some(plan) = plan else {
        return Ok(ResolvedPlan {
            phase: if has_parent { "descend" } else { "root" }.to_string(),
            arm_l: nonce_l,
            arm_k: nonce_k,
            attempts: 0,
            reroot: false,
            reason: "no search plan broadcast".to_string(),
        });
    };
    if !plan.phase_supported() {
        return Err(format!(
            "unsupported search plan phase '{}' (expected root, descend, tune or reroot)",
            plan.phase
        ));
    }
    if plan.arm_l != nonce_l || plan.arm_k != nonce_k {
        return Err(format!(
            "nonce arm L={nonce_l} K={nonce_k} does not match the search plan L={} K={}",
            plan.arm_l, plan.arm_k
        ));
    }
    if (plan.phase == "root") == has_parent {
        return Err(format!(
            "search plan phase '{}' contradicts the lease {} parent network",
            plan.phase,
            if has_parent {
                "carrying a"
            } else {
                "carrying no"
            }
        ));
    }
    Ok(ResolvedPlan {
        phase: plan.phase.clone(),
        arm_l: plan.arm_l,
        arm_k: plan.arm_k,
        attempts: plan.attempts,
        reroot: plan.is_reroot(),
        reason: plan.reason.clone(),
    })
}

/// Offsets walked before a parent lease may abort when no candidate is close to
/// the parent. A reroot probe is tiny; a descend/tune scan checks once at the
/// configured fraction. `None` disables the smart exit (fraction `0`).
fn early_exit_checkpoint(count: u64, reroot: bool, fraction: f64, probe: u64) -> Option<u64> {
    if reroot {
        return Some(count.min(probe.max(1)));
    }
    if fraction <= 0.0 {
        return None;
    }
    let checkpoint = (count as f64 * fraction.clamp(0.0, 1.0)).ceil() as u64;
    Some(checkpoint.clamp(1, count.max(1)))
}

fn parse_early_exit_fraction(raw: Option<&str>) -> f64 {
    raw.and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(DEFAULT_EARLY_EXIT_FRACTION)
}

fn parse_reroot_probe(raw: Option<&str>) -> u64 {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_REROOT_PROBE)
}

fn parse_flag(raw: Option<&str>) -> bool {
    raw.is_some_and(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"))
}

/// One `lease_attempt` event per scanned lease: phase, arm, walks, best error
/// and how much of the authorised range was left.
fn attempt_payload(
    lease_id: &str,
    plan: &ResolvedPlan,
    walks: u64,
    best: Option<(u32, u32, u64)>,
    remaining: u64,
    exit: &str,
    elapsed: Duration,
) -> serde_json::Value {
    serde_json::json!({
        "event": "lease_attempt",
        "lease_id": lease_id,
        "phase": plan.phase,
        "arm_l": plan.arm_l,
        "arm_k": plan.arm_k,
        "attempts": plan.attempts,
        "reroot": plan.reroot,
        "walks": walks,
        "best_shift": best.map(|(shift, _, _)| shift),
        "best_error": best.map(|(_, error, _)| error),
        "remaining": remaining,
        "exit": exit,
        "elapsed_ms": elapsed.as_millis() as u64,
    })
}

#[allow(clippy::too_many_arguments)]
fn report_attempt(
    lease_id: &str,
    plan: &ResolvedPlan,
    walks: u64,
    best: Option<(u32, u32, u64)>,
    remaining: u64,
    exit: &str,
    elapsed: Duration,
) {
    println!(
        "{}",
        attempt_payload(lease_id, plan, walks, best, remaining, exit, elapsed)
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
        DEFAULT_EARLY_EXIT_FRACTION, DEFAULT_REROOT_PROBE, ENGINE_RSS_MIB, EarlyExit, MIB,
        MIN_FREE_MIB, ReleaseTracker, ResolvedPlan, ScanControl, check_threads_memory,
        decode_targets, early_exit_checkpoint, once_failure_message, parse_early_exit_fraction,
        parse_flag, parse_reroot_probe, progress_payload, required_memory_bytes, resolve_plan,
    };
    use crate::api::SearchPlan;
    use crate::scoring;
    use std::time::Duration;

    fn plan(phase: &str, arm_l: u32, arm_k: u32, reroot: bool) -> SearchPlan {
        SearchPlan {
            phase: phase.to_string(),
            arm_l,
            arm_k,
            attempts: 3,
            reroot,
            reason: "plateau".to_string(),
        }
    }

    /// Canonical nonce: algo 1, L 2, mode 2, K 0.
    fn nonce() -> [u8; 32] {
        let mut nonce = [0u8; 32];
        nonce[0] = 1;
        nonce[1] = 0x22;
        nonce
    }

    #[test]
    fn plan_is_enforced_against_the_lease_nonce_and_parent() {
        let nonce = nonce();
        let tuned =
            resolve_plan(Some(&plan("tune", 2, 0, false)), &nonce, true).expect("matching plan");
        assert_eq!(
            tuned,
            ResolvedPlan {
                phase: "tune".to_string(),
                arm_l: 2,
                arm_k: 0,
                attempts: 3,
                reroot: false,
                reason: "plateau".to_string(),
            }
        );

        // Unsupported phase.
        assert!(
            resolve_plan(Some(&plan("surge", 2, 0, false)), &nonce, true)
                .unwrap_err()
                .contains("unsupported")
        );
        // Arm mismatch (the nonce carries L=2, K=0).
        assert!(
            resolve_plan(Some(&plan("tune", 5, 0, false)), &nonce, true)
                .unwrap_err()
                .contains("does not match")
        );
        assert!(
            resolve_plan(Some(&plan("tune", 2, 128, false)), &nonce, true)
                .unwrap_err()
                .contains("does not match")
        );
        // Phase/parent contradiction in both directions.
        assert!(resolve_plan(Some(&plan("root", 2, 0, false)), &nonce, true).is_err());
        assert!(resolve_plan(Some(&plan("descend", 2, 0, false)), &nonce, false).is_err());
        // Reroot flag is honoured even when only the phase names it.
        let reroot = resolve_plan(Some(&plan("reroot", 2, 0, false)), &nonce, true).unwrap();
        assert!(reroot.reroot);
        // Legacy lease without a plan derives the phase from its shape.
        let derived_root = resolve_plan(None, &nonce, false).unwrap();
        assert_eq!(derived_root.phase, "root");
        assert_eq!(derived_root.arm_l, 2);
        let derived_child = resolve_plan(None, &nonce, true).unwrap();
        assert_eq!(derived_child.phase, "descend");
    }

    #[test]
    fn early_exit_checkpoints_follow_the_plan_phase() {
        // Root scans fully: the caller never builds a checkpoint, but a 50%
        // fraction of 4 is 2.
        assert_eq!(early_exit_checkpoint(4, false, 0.5, 1), Some(2));
        // A reroot probe ignores the fraction and uses the probe size.
        assert_eq!(early_exit_checkpoint(4, true, 0.9, 1), Some(1));
        assert_eq!(early_exit_checkpoint(2, true, 0.9, 8), Some(2));
        // Probe zero still walks one nonce.
        assert_eq!(early_exit_checkpoint(4, true, 0.9, 0), Some(1));
        // Fraction 0 disables the smart exit.
        assert_eq!(early_exit_checkpoint(4, false, 0.0, 1), None);
        // A fraction above 1 clamps to the full range; a tiny one to one nonce.
        assert_eq!(early_exit_checkpoint(4, false, 2.0, 1), Some(4));
        assert_eq!(early_exit_checkpoint(4, false, 0.01, 1), Some(1));
    }

    #[test]
    fn smart_exit_never_aborts_a_promising_candidate() {
        let early = EarlyExit {
            checkpoint: 2,
            parent_shift: 68,
            solution_threshold: 8000,
        };
        let control = ScanControl::new(Some(early.clone()));
        // Below the checkpoint the decision is not taken yet.
        control.observe(Some((68, 8600, 0)));
        assert!(!control.should_stop());
        // At the checkpoint a child that does not advance and misses the floor
        // stops the scan.
        control.observe(Some((68, 8600, 1)));
        assert!(control.should_stop());

        // A child that advances past the parent keeps the scan alive.
        let control = ScanControl::new(Some(early.clone()));
        control.observe(Some((69, 8600, 0)));
        control.observe(Some((69, 8600, 1)));
        assert!(!control.should_stop());

        // A frame-0 floor clearer also keeps it alive.
        let control = ScanControl::new(Some(early));
        control.observe(Some((68, 7000, 0)));
        control.observe(None);
        assert!(!control.should_stop());

        // Without an early exit nothing ever stops.
        let control = ScanControl::new(None);
        for offset in 0..4 {
            control.observe(Some((68, 8600, offset)));
        }
        assert!(!control.should_stop());
    }

    #[test]
    fn release_is_idempotent_and_remembers_recent_leases() {
        let mut tracker = ReleaseTracker::new(2);
        assert!(tracker.mark("lease-a"));
        assert!(!tracker.mark("lease-a"));
        assert!(tracker.mark("lease-b"));
        assert!(!tracker.mark("lease-b"));
        // Forgetting the oldest only allows a redundant request, never a
        // missing one.
        assert!(tracker.mark("lease-c"));
        assert!(tracker.mark("lease-a"));
    }

    #[test]
    fn attempt_metrics_carry_phase_arm_walks_and_remaining() {
        let plan = ResolvedPlan {
            phase: "descend".to_string(),
            arm_l: 5,
            arm_k: 128,
            attempts: 1,
            reroot: false,
            reason: "child".to_string(),
        };
        let event = super::attempt_payload(
            "lease-9",
            &plan,
            3,
            Some((42, 1234, 2)),
            7,
            "early_exit",
            Duration::from_millis(1500),
        );
        assert_eq!(event["event"], "lease_attempt");
        assert_eq!(event["lease_id"], "lease-9");
        assert_eq!(event["phase"], "descend");
        assert_eq!(event["arm_l"], 5);
        assert_eq!(event["arm_k"], 128);
        assert_eq!(event["attempts"], 1);
        assert_eq!(event["walks"], 3);
        assert_eq!(event["best_shift"], 42);
        assert_eq!(event["best_error"], 1234);
        assert_eq!(event["remaining"], 7);
        assert_eq!(event["exit"], "early_exit");
        assert_eq!(event["elapsed_ms"], 1500);
    }

    #[test]
    fn smart_exit_thresholds_parse_env_overrides() {
        assert_eq!(parse_early_exit_fraction(None), DEFAULT_EARLY_EXIT_FRACTION);
        assert_eq!(parse_early_exit_fraction(Some("0.25")), 0.25);
        assert_eq!(parse_early_exit_fraction(Some("0")), 0.0);
        assert_eq!(
            parse_early_exit_fraction(Some("nope")),
            DEFAULT_EARLY_EXIT_FRACTION
        );
        assert_eq!(
            parse_early_exit_fraction(Some("NaN")),
            DEFAULT_EARLY_EXIT_FRACTION
        );
        assert_eq!(parse_reroot_probe(None), DEFAULT_REROOT_PROBE);
        assert_eq!(parse_reroot_probe(Some("8")), 8);
        assert_eq!(parse_reroot_probe(Some("0")), DEFAULT_REROOT_PROBE);
        assert_eq!(parse_reroot_probe(Some("x")), DEFAULT_REROOT_PROBE);
        assert!(parse_flag(Some("1")));
        assert!(parse_flag(Some("true")));
        assert!(!parse_flag(Some("0")));
        assert!(!parse_flag(None));
    }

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
        let event = progress_payload(
            "lease-1",
            "gpu",
            Some(0),
            191,
            256,
            Some((7, 1234, 191)),
            Duration::from_secs(8),
        );
        assert_eq!(event["event"], "scan_progress");
        assert_eq!(event["lease_id"], "lease-1");
        assert_eq!(event["device"], "gpu");
        assert_eq!(event["worker"], 0);
        assert_eq!(event["offset"], 191);
        assert_eq!(event["walks"], 256);
        assert_eq!(event["best_shift"], 7);
        assert_eq!(event["best_error"], 1234);
        assert_eq!(event["elapsed_ms"], 8000);
        assert_eq!(event["walks_per_sec"], 32.0);

        let empty = progress_payload(
            "lease-1",
            "cpu",
            Some(1),
            63,
            64,
            None,
            Duration::from_secs(1),
        );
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
