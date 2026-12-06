use crate::api::{
    Api, CandidateRequest, DEFAULT_GATEWAY, Lease, LeaseTask, PullResult, RegisterCapabilities,
    SearchPlan, SubmitOutcome,
};
use crate::config::{self, StoredConfig};
use crate::gpu_cmd::{self, DeviceMode, GpuDescriptor};
use crate::gpu_scan::{self, Batch, BatchEntry, JobSpec};
use crate::score::{demo_payload_hash, demo_score};
use crate::scoring::{self, Engine, EngineConfig, EngineKind, Scored, parse_hex32};
use crate::ui;
use crate::wal::PendingCandidates;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tracing::{debug, info, warn};

/// Upper bound on candidates submitted per lease. The demo scorer is cheap, but
/// a gateway-supplied `nonce_count` is untrusted input.
const MAX_NONCES_PER_LEASE: u64 = 8192;
/// Candidates submitted per lease by default. A lease authorises a range, and
/// each admissible nonce can fill a different tree child; submitting only the
/// single best left the rest of the range unrepresented.
const DEFAULT_CANDIDATES_PER_LEASE: usize = 4;
/// Hard cap on candidate submissions per lease. The gateway's verifier replays
/// every candidate, so an unbounded set would turn a lease into a backlog.
const MAX_CANDIDATES_PER_LEASE: usize = 16;
const INITIAL_POLL_BACKOFF: Duration = Duration::from_secs(2);
const MAX_POLL_BACKOFF: Duration = Duration::from_secs(30);

/// Report one structured progress event per this many completed nonces. A cold
/// scalar walk can take minutes, so a fresh install also gets an immediate
/// start event and one after its first nonce.
const PROGRESS_INTERVAL: u64 = 8;

/// The native engine keeps one immutable 512 MiB `random2` pool per mining
/// seed, shared read-only by every engine scoring that seed. Each additional
/// worker only owns its networks, targets and AVX scratch, so the pool is
/// counted once per process rather than once per thread.
const ENGINE_POOL_MIB: u64 = 512;
const ENGINE_WORKER_MIB: u64 = 64;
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
const ENV_CANDIDATES_PER_LEASE: &str = "GLYPH_POOL_CANDIDATES_PER_LEASE";
/// Diagnostics only: locally scalar-replay GPU candidates before submitting.
/// The gateway verifier is the default (and single) scalar trust boundary.
const ENV_LOCAL_ORACLE: &str = "GLYPH_POOL_LOCAL_ORACLE";
/// Candidates POSTed at once. The gateway verifier replays each candidate, so
/// overlapping those replays is where the submit path stops idling.
const ENV_SUBMIT_CONCURRENCY: &str = "GLYPH_POOL_SUBMIT_CONCURRENCY";
/// Wall-clock milliseconds per provider tick, used only to turn a lease's tick
/// expiry into a local deadline. One second is the chain target; an observed
/// cadence below it only makes the derived deadline more conservative once the
/// snapshot age is accounted for.
const ENV_TICK_MILLIS: &str = "GLYPH_POOL_TICK_MILLIS";

const DEFAULT_SUBMIT_CONCURRENCY: usize = 4;
const MAX_SUBMIT_CONCURRENCY: usize = 16;
/// Bound on queued-but-not-yet-posted candidates. Producers block on a full
/// queue instead of growing memory without limit.
const SUBMIT_QUEUE_CAPACITY: usize = 64;
const DEFAULT_TICK_MILLIS: u64 = 1_000;
/// Stop submitting a quarter of the lease lifetime early: the miner has no
/// tick source, and observed ticks can run faster than the one-second target.
const DEADLINE_SAFETY_NUM: u64 = 3;
const DEADLINE_SAFETY_DEN: u64 = 4;
/// A lease shorter than this cannot be bounded reliably from its tick count
/// alone (a fixture ten-tick lease is not a ten-second promise). The gateway
/// still rejects late candidates; only longer leases get a local bound.
const MIN_LOCAL_DEADLINE_TICKS: u64 = 60;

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

/// Identity of the 512 MiB pool an engine owns. Lease targets are deliberately
/// absent: they are loaded into an existing engine, because rebuilding the pool
/// for every lease stalls the worker before it can scan.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EngineKey {
    seed: [u8; 32],
    config: EngineConfig,
}

/// What the cached engine pool must do before scanning this lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EngineAction {
    /// Build a fresh pool: first use, or the seed/epoch config changed.
    Build,
    /// Keep the pool and load this lease's target sequence into each engine.
    Retarget,
    /// The pool already carries this lease's targets.
    Reuse,
}

/// The pool depends on the mining seed and epoch config, not on the lease's
/// target sequence. Only a seed or config change may rebuild it.
fn engine_action(
    cached_key: Option<&EngineKey>,
    cached_targets: Option<&[u8]>,
    key: &EngineKey,
    targets: &[u8],
    engine_count: usize,
    pool_size: usize,
) -> EngineAction {
    if cached_key != Some(key) || engine_count != pool_size {
        EngineAction::Build
    } else if cached_targets != Some(targets) {
        EngineAction::Retarget
    } else {
        EngineAction::Reuse
    }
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
    /// The target sequence currently loaded into every engine.
    engine_targets: Option<Vec<u8>>,
    wal: Arc<PendingCandidates>,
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
    /// Admissible candidates to submit per lease. Several children from one
    /// lease keep the tree broad instead of spending a whole lease on one.
    max_candidates_per_lease: usize,
    /// Candidates POSTed concurrently across distinct leases/identities.
    submit_concurrency: usize,
    /// Wall-clock milliseconds per provider tick, for the expiry deadline.
    tick_millis: u64,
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
    ui::emit(serde_json::json!({
        "event": "devices",
        "mode": options.device.name(),
        "cpu_scan": cpu_scan,
        "cpu_threads": if cpu_scan { options.threads.max(1) } else { 0 },
        "gpus": devices.gpus.iter().map(|gpu| serde_json::json!({
            "index": gpu.index,
            "name": gpu.name,
        })).collect::<Vec<_>>(),
        "fallback_reason": devices.fallback_reason,
    }));
    let pool_size = if cpu_scan { threads } else { 1 };
    check_worker_memory(pool_size)?;

    let state_dir = config::state_dir()?;
    let config_path = state_dir.join("miner.json");
    let stored = config::load(&config_path)?;
    let wal = Arc::new(PendingCandidates::open(&state_dir)?);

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
        engine_targets: None,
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
        max_candidates_per_lease: parse_candidates_per_lease(
            std::env::var(ENV_CANDIDATES_PER_LEASE).ok().as_deref(),
        ),
        submit_concurrency: parse_submit_concurrency(
            std::env::var(ENV_SUBMIT_CONCURRENCY).ok().as_deref(),
        ),
        tick_millis: parse_tick_millis(std::env::var(ENV_TICK_MILLIS).ok().as_deref()),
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
        max_candidates = miner.max_candidates_per_lease,
        submit_concurrency = miner.submit_concurrency,
        tick_millis = miner.tick_millis,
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
    /// Capability the scheduler uses to size leases. Derived from the resolved
    /// device plan, not the raw `--device` flag, so `auto` reports what this
    /// process actually runs.
    fn registration_capabilities(&self) -> RegisterCapabilities {
        let has_gpu = !self.devices.gpus.is_empty();
        RegisterCapabilities {
            device_mode: gpu_cmd::effective_device_mode(has_gpu, self.cpu_scan),
            cpu_threads: if self.cpu_scan {
                self.pool_size.min(u32::MAX as usize) as u32
            } else {
                0
            },
            gpu_count: self.devices.gpus.len().min(u32::MAX as usize) as u32,
            engine: "bpp9000",
            variant: if has_gpu {
                "cuda"
            } else {
                scoring::fastest_cpu_engine().name()
            },
        }
    }

    async fn register(&mut self) -> Result<()> {
        let response = self
            .api
            .register(&self.name, self.registration_capabilities())
            .await?;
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
        let (tx, mut submitter) = self.submitter();
        for (_, entry) in pending {
            // No lease clock survives a restart: let the gateway (or its
            // duplicate answer) be the judge. WAL entries are replayed at most
            // once per process.
            let job = SubmitJob::replay(entry.candidate);
            submitter.enqueue(&tx, job).await;
        }
        drop(tx);

        let mut reauth_used = false;
        let totals = match self
            .drain_submissions(&mut submitter, &mut reauth_used)
            .await
        {
            Ok(totals) => totals,
            Err(error) => {
                warn!(%error, "pending candidate replay failed");
                submitter.totals.clone()
            }
        };
        let accepted = totals.accepted;
        let duplicates = totals.duplicate;
        let rejected = totals.rejected;
        let retained =
            totals.expired + totals.failed + totals.wal_errors + submitter.remaining() as u64;
        for failure in &totals.failures {
            debug!(%failure, "pending candidate retained");
        }

        ui::emit(serde_json::json!({
            "event": "pending_retry",
            "pending": total,
            "accepted": accepted,
            "duplicate": duplicates,
            "rejected": rejected,
            "retained": retained,
        }));
        retained == 0 && !submitter.auth_failed()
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
            ui::emit_serialized(&metrics)?;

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
        // The demo gateway's tick never advances, so its advertised expiry is
        // not a wall-clock promise. Live leases get the local bound.
        let deadline = if self.demo {
            None
        } else {
            lease_submit_deadline(lease, Instant::now(), self.tick_millis)
        };
        if !self.demo {
            return match lease.task.as_ref() {
                Some(task) => {
                    self.process_live_task(lease, task, deadline, metrics, reauth_used)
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

        // Demo scoring is cheap, so every authorised nonce is offered; the
        // pipeline still bounds how many leave the process at once.
        let (tx, mut submitter) = self.submitter();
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
            let job = SubmitJob::new(
                candidate,
                submission_key(&lease.identity, &lease.lease_id, lease.anchor_tick),
                deadline,
            );
            submitter.enqueue(&tx, job).await;
        }
        drop(tx);
        let totals = self.finish_submissions(&mut submitter, reauth_used).await?;
        apply_totals(metrics, &totals);
        Ok(())
    }

    /// Score a lease that carries task data. No score is ever invented: an
    /// incomplete or non-canonical payload reports `not_configured`.
    async fn process_live_task(
        &mut self,
        lease: &Lease,
        task: &LeaseTask,
        deadline: Option<Instant>,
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
        ui::emit_if_ui(serde_json::json!({
            "event": "lease",
            "identity": lease.identity,
            "lease_id": lease.lease_id,
            "epoch": lease.epoch,
            "phase": plan.phase,
            "arm_l": plan.arm_l,
            "arm_k": plan.arm_k,
            "attempts": plan.attempts,
            "reroot": plan.reroot,
            "reason": plan.reason,
            "anchor_tick": lease.anchor_tick,
            "nonce_start": lease.nonce_start,
            "nonce_count": lease.nonce_count,
            "parent": has_parent,
            "parent_score": task.parent_score,
            "parent_shift": task.parent_shift,
        }));
        if has_parent && anchor.is_none() {
            self.report_not_configured(&lease.lease_id, "parent lease requires an anchor");
            return Ok(());
        }

        let key = EngineKey {
            seed,
            config: engine_config,
        };
        let action = engine_action(
            self.engine_key.as_ref(),
            self.engine_targets.as_deref(),
            &key,
            targets,
            self.engines.len(),
            self.pool_size,
        );
        match action {
            EngineAction::Build => {
                info!(
                    workers = self.pool_size,
                    pool_mib = ENGINE_POOL_MIB,
                    "building bpp9000 engine pool for lease task"
                );
                self.engine_key = None;
                self.engine_targets = None;
                self.engines.clear();
                // CPU-only mining uses the widest exact vector kernel; GPU
                // and mixed workers keep the previous `Auto` (scalar) pool.
                let engine_kind = if self.cpu_scan && self.devices.gpus.is_empty() {
                    scoring::fastest_cpu_engine()
                } else {
                    EngineKind::Auto
                };
                for index in 0..self.pool_size {
                    let engine = Engine::from_targets(seed, targets, engine_kind, engine_config)
                        .with_context(|| format!("failed to initialise bpp9000 worker {index}"))?;
                    self.engines.push(engine);
                }
                info!(engine = engine_kind.name(), "bpp9000 kernel selected");
                self.engine_key = Some(key);
                self.engine_targets = Some(targets.to_vec());
            }
            EngineAction::Retarget => {
                // The pool is seed/config state; a new lease only repoints the
                // target sequence. Rebuilding here stalled every lease.
                info!(
                    workers = self.engines.len(),
                    pool_mib = ENGINE_POOL_MIB,
                    "loading lease targets into the existing bpp9000 engine pool"
                );
                for (index, engine) in self.engines.iter_mut().enumerate() {
                    engine.load_targets(targets).with_context(|| {
                        format!("failed to load lease targets into bpp9000 worker {index}")
                    })?;
                }
                self.engine_targets = Some(targets.to_vec());
            }
            EngineAction::Reuse => {}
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
        // The verifier re-rates the lease parent on this task data, and a child
        // must strictly beat both that rating and the recorded node. A legacy
        // lease without `parent_score` still gets the re-rated gate, so a
        // same-shift improvement is provable instead of guessed at.
        let re_rated_parent = match (task.parent_ann.is_some(), parent.as_ref()) {
            (true, Some((ann, shift))) => {
                let engine = self
                    .engines
                    .first_mut()
                    .expect("the engine pool is non-empty");
                match engine.parent_rating(ann.as_slice(), *shift, shift_limit) {
                    Ok((error, shift)) => Some((shift, error)),
                    Err(error) => {
                        self.report_not_configured(
                            &lease.lease_id,
                            &format!("parent network cannot be rated: {error}"),
                        );
                        return Ok(());
                    }
                }
            }
            _ => None,
        };
        let mut parent_gates: Vec<(u32, u32)> = Vec::new();
        if let (Some(shift), Some(score)) = (parent_shift, parent_score) {
            parent_gates.push((shift, score));
        }
        if let Some(rating) = re_rated_parent {
            parent_gates.push(rating);
        }
        // A root lease scans its full range. A parent lease may abort once the
        // configured fraction (or the reroot probe) is walked without a
        // candidate that could still beat every parent gate.
        let early = if plan.phase == "root" || parent.is_none() || parent_gates.is_empty() {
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
                gates: parent_gates.clone(),
            })
        };

        let gpu_devices = self.devices.gpus.clone();
        let cpu_workers = if self.cpu_scan { self.engines.len() } else { 0 };
        let mut pool = std::mem::take(&mut self.engines);
        let (engines_targets, control, output) = {
            let engine = pool.first_mut().expect("the engine pool is non-empty");
            let targets = engine.targets().to_vec();
            let (control, output) = engine.control_output();
            (targets, control, output)
        };

        // Gated hits leave the scan as they are produced; the submitter runs
        // while the walk continues instead of after the whole range.
        let (tx, mut submitter) = self.submitter();
        let request = ScanRequest {
            lease_id: lease.lease_id.clone(),
            pubkey,
            base_nonce: nonce,
            anchor,
            parent: parent.clone(),
            count,
            shift_limit,
            cpu_workers,
            gpu_devices,
            targets: engines_targets,
            control,
            output,
            advance_threshold: engine_config.advance_threshold,
            gates: parent_gates.clone(),
            solution_threshold,
            candidate_limit: self.max_candidates_per_lease,
            allow_gpu_fallback: self.device_mode == DeviceMode::Auto,
            early,
            deadline,
            sink: SubmitSink {
                tx: tx.clone(),
                worker_id: self.worker_id.clone(),
                identity: lease.identity.clone(),
                anchor_tick: lease.anchor_tick,
                deadline,
                local_oracle: self.local_oracle,
            },
        };
        drop(tx);
        let scan_task = tokio::task::spawn_blocking(move || run_scan(request, pool));
        let mut scan = submitter.drive_scan(scan_task).await;
        self.engines = std::mem::take(&mut scan.engines);
        let remaining = count.saturating_sub(scan.processed);
        // The stop flag can flip on the final offset of a range; only a stop
        // that left work unclaimed is an early abort.
        let aborted = scan.stopped_early && remaining > 0;
        let exit = if scan.error.is_some() {
            "error"
        } else if scan.budget_stopped && remaining > 0 {
            "candidate_budget"
        } else if scan.deadline_stopped && remaining > 0 {
            "lease_deadline"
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

        // Drain what the scan offered before the lease can be released or
        // expire; every in-flight verdict belongs to this lease.
        let totals = self.finish_submissions(&mut submitter, reauth_used).await?;
        apply_totals(metrics, &totals);
        if let Some(error) = scan.error.take() {
            bail!("{error}");
        }

        // Admissible: strictly better than every parent gate, or a root child
        // that clears the frame-0 floor. The scan applied the same rule before
        // it offered a candidate, so an empty set means nothing was sent.
        let admissible_found = scan.candidates.iter().any(|candidate| {
            candidate.scored.valid
                && is_admissible(
                    candidate.scored.shift,
                    candidate.scored.error,
                    &parent_gates,
                    solution_threshold,
                )
        });

        if !admissible_found {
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
                Some(candidate) if candidate.scored.valid && parent_gates.is_empty() => format!(
                    "{scanned}best of {} nonces is below the frame-0 floor: error {} > {}",
                    scan.processed, candidate.scored.error, solution_threshold
                ),
                Some(candidate) if candidate.scored.valid => format!(
                    "{scanned}best of {} nonces does not beat the parent gate: shift {} error {}",
                    scan.processed, candidate.scored.shift, candidate.scored.error
                ),
                _ => format!("{scanned}all authorised nonces were refused or timed out"),
            };
            report_status(&lease.lease_id, "no_admissible", &reason);
        }
        Ok(())
    }

    /// Build a submitter whose channel feeds a bounded set of concurrent POSTs.
    /// The returned sender is for the producers; dropping it lets `flush`
    /// observe the end of input.
    fn submitter(&self) -> (mpsc::Sender<SubmitJob>, Submitter) {
        let (tx, rx) = mpsc::channel(SUBMIT_QUEUE_CAPACITY);
        let submitter = Submitter::new(
            self.api.clone(),
            self.token.clone(),
            Arc::clone(&self.wal),
            self.submit_concurrency,
            rx,
        );
        (tx, submitter)
    }

    /// Drain the submitter, re-registering once when the gateway rejects the
    /// token. Returns cumulative totals; the caller decides whether a retained
    /// candidate is a work failure for this process.
    async fn drain_submissions(
        &mut self,
        submitter: &mut Submitter,
        reauth_used: &mut bool,
    ) -> Result<SubmitTotals> {
        let mut totals = submitter.flush().await;
        if submitter.auth_failed() && !*reauth_used {
            *reauth_used = true;
            warn!("gateway rejected credentials; re-registering once");
            self.register().await?;
            submitter.retoken(self.token.clone());
            // `flush` reports cumulative totals, so replace rather than add.
            totals = submitter.flush().await;
        }
        Ok(totals)
    }

    /// Drain, then fail the cycle when a candidate could not be durably
    /// recorded, was not accepted by the transport, or lost credentials.
    async fn finish_submissions(
        &mut self,
        submitter: &mut Submitter,
        reauth_used: &mut bool,
    ) -> Result<SubmitTotals> {
        let totals = self.drain_submissions(submitter, reauth_used).await?;
        if submitter.auth_failed() {
            bail!("gateway rejected credentials while submitting");
        }
        if totals.wal_errors > 0 {
            bail!(
                "{} candidate(s) could not be recorded in the WAL; refusing to submit without a durable record",
                totals.wal_errors
            );
        }
        if totals.failed > 0 {
            bail!(
                "{} candidate submission(s) failed; the WAL retains them for replay",
                totals.failed
            );
        }
        Ok(totals)
    }

    fn report_not_configured(&mut self, lease_id: &str, reason: &str) {
        self.not_configured = true;
        report_status(lease_id, "not_configured", reason);
    }
}

/// Identifies the unit the upstream submitter must serialise: one submission
/// in flight per identity and provider tick. Two candidates for the same key
/// are never POSTed at the same time and leave in discovery order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SubmitKey {
    identity: String,
    tick: u64,
}

/// One candidate queued for the submit pipeline. The payload is built once,
/// exactly as the verifier expects, and never rewritten here.
#[derive(Clone, Debug)]
struct SubmitJob {
    candidate: CandidateRequest,
    key: SubmitKey,
    /// Local wall-clock bound derived from the lease expiry.
    deadline: Option<Instant>,
}

impl SubmitJob {
    fn new(candidate: CandidateRequest, key: SubmitKey, deadline: Option<Instant>) -> Self {
        Self {
            candidate,
            key,
            deadline,
        }
    }

    /// A candidate recovered from the WAL: its lease clock is gone, so the
    /// gateway is the authority on whether it may still be accepted.
    fn replay(candidate: CandidateRequest) -> Self {
        let key = SubmitKey {
            identity: candidate.lease_id.clone(),
            tick: 0,
        };
        Self {
            candidate,
            key,
            deadline: None,
        }
    }
}

fn submission_key(identity: &str, lease_id: &str, tick: u64) -> SubmitKey {
    SubmitKey {
        identity: if identity.is_empty() {
            lease_id.to_string()
        } else {
            identity.to_string()
        },
        tick,
    }
}

/// Producer side handed to scan workers; `offer` blocks when the queue is full
/// so a fast walk cannot outrun the verifier and grow memory without bound.
struct SubmitSink {
    tx: mpsc::Sender<SubmitJob>,
    worker_id: String,
    identity: String,
    anchor_tick: u64,
    deadline: Option<Instant>,
    local_oracle: bool,
}

impl SubmitSink {
    /// Offer one admissible candidate. Returns `false` only when the submitter
    /// has gone away, which aborts the scan rather than dropping a hit.
    fn offer(&self, lease_id: &str, offset: u64, nonce: [u8; 32], scored: &Scored) -> bool {
        if deadline_passed(self.deadline) {
            return true;
        }
        let digest = scoring::ann_digest(&scored.ann);
        let payload_hash = hex::encode(digest);
        // The reference childAnnHash is K12(ANN)[0..4] read little-endian;
        // the CSV stores that u32 as hex. Keep this encoding canonical across
        // miner and verifier.
        let child_ann_hash = format!(
            "{:08x}",
            u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
        );
        if ui::active() {
            ui::emit_if_ui(serde_json::json!({
                "event": "candidate",
                "identity": self.identity,
                "lease_id": lease_id,
                "worker_id": self.worker_id,
                "anchor_tick": self.anchor_tick,
                "offset": offset,
                "nonce": hex::encode(nonce),
                "score": scored.error,
                "shift": scored.shift,
                "ann_hex": hex::encode(&scored.ann),
            }));
        }
        let candidate = CandidateRequest {
            lease_id: lease_id.to_string(),
            worker_id: self.worker_id.clone(),
            nonce: offset,
            score: u64::from(scored.error),
            payload_hash,
            nonce_hex: Some(hex::encode(nonce)),
            child_ann_hash: Some(child_ann_hash),
        };
        let job = SubmitJob {
            key: submission_key(&self.identity, lease_id, self.anchor_tick),
            candidate,
            deadline: self.deadline,
        };
        self.tx.blocking_send(job).is_ok()
    }
}

/// Final state of one submission attempt.
#[derive(Debug)]
enum SubmitResult {
    Gateway(SubmitOutcome),
    /// The lease deadline passed before the candidate was POSTed; nothing was
    /// sent and the WAL has no record to replay.
    Expired,
    /// Transport or HTTP failure. The WAL record is kept for a later replay.
    Failed(String),
    /// The durable record could not be written, so the candidate was never
    /// POSTed.
    Wal(String),
    /// The gateway closed the lease (expired/released); every other candidate
    /// for that lease is dropped instead of POSTed.
    Closed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SubmitTotals {
    /// POSTs actually attempted (a timed-out POST counts: it may have landed).
    posts: u64,
    accepted: u64,
    duplicate: u64,
    rejected: u64,
    /// Skipped locally because the lease deadline had passed.
    expired: u64,
    /// Transport/HTTP failures; the WAL entry is retained.
    failed: u64,
    wal_errors: u64,
    unauthorized: u64,
    /// Dropped because the gateway had already closed the lease.
    cancelled: u64,
    failures: Vec<String>,
}

impl SubmitTotals {
    fn record(&mut self, result: &SubmitResult) {
        match result {
            SubmitResult::Gateway(SubmitOutcome::Accepted) => {
                self.posts += 1;
                self.accepted += 1;
            }
            SubmitResult::Gateway(SubmitOutcome::Duplicate) => {
                self.posts += 1;
                self.duplicate += 1;
            }
            SubmitResult::Gateway(SubmitOutcome::Rejected(reason)) => {
                self.posts += 1;
                self.rejected += 1;
                self.note(reason);
            }
            SubmitResult::Gateway(SubmitOutcome::Unauthorized) => {
                self.posts += 1;
                self.unauthorized += 1;
            }
            SubmitResult::Expired => self.expired += 1,
            SubmitResult::Failed(reason) => {
                self.posts += 1;
                self.failed += 1;
                self.note(reason);
            }
            SubmitResult::Wal(reason) => {
                self.wal_errors += 1;
                self.note(reason);
            }
            SubmitResult::Closed => self.cancelled += 1,
        }
    }

    fn note(&mut self, reason: &str) {
        if self.failures.len() < 16 {
            self.failures.push(reason.to_string());
        }
    }
}

/// Bounded concurrent submit path.
///
/// Candidates are queued in discovery order. `max_inflight` POSTs run at once,
/// but at most one per `(identity, tick)`: the upstream submitter keeps a
/// single publish slot per identity per tick, so overlapping two candidates
/// there would only make one supersede the other. Different identities/tick
/// keys still overlap, which is where the throughput comes from.
struct Submitter {
    api: Api,
    token: String,
    wal: Arc<PendingCandidates>,
    rx: mpsc::Receiver<SubmitJob>,
    rx_closed: bool,
    queue: VecDeque<SubmitJob>,
    inflight: JoinSet<(SubmitJob, SubmitResult)>,
    busy: HashSet<SubmitKey>,
    limit: usize,
    totals: SubmitTotals,
    /// Jobs whose POST was refused with 401; kept so a re-registration can
    /// retry them without a restart.
    unauthorized: Vec<SubmitJob>,
    auth_failed: bool,
    /// Leases the gateway has already closed; further candidates are dead on
    /// arrival and must not consume a verifier replay.
    closed_leases: HashSet<String>,
}

impl Submitter {
    fn new(
        api: Api,
        token: String,
        wal: Arc<PendingCandidates>,
        limit: usize,
        rx: mpsc::Receiver<SubmitJob>,
    ) -> Self {
        Self {
            api,
            token,
            wal,
            rx,
            rx_closed: false,
            queue: VecDeque::new(),
            inflight: JoinSet::new(),
            busy: HashSet::new(),
            limit: limit.clamp(1, MAX_SUBMIT_CONCURRENCY),
            totals: SubmitTotals::default(),
            unauthorized: Vec::new(),
            auth_failed: false,
            closed_leases: HashSet::new(),
        }
    }

    fn auth_failed(&self) -> bool {
        self.auth_failed
    }

    fn remaining(&self) -> usize {
        self.queue.len() + self.inflight.len() + self.unauthorized.len()
    }

    /// After a successful re-registration, resume with the new token and put
    /// every credential-rejected job back at the head of the queue.
    fn retoken(&mut self, token: String) {
        self.token = token;
        self.auth_failed = false;
        for job in self.unauthorized.drain(..).rev() {
            self.queue.push_front(job);
        }
        self.dispatch();
    }

    /// Queue one job without letting a bounded channel stall the producer.
    /// While the channel is full, keep draining completions and starting
    /// POSTs; a full channel always means the receiver has work available.
    async fn enqueue(&mut self, tx: &mpsc::Sender<SubmitJob>, mut job: SubmitJob) {
        loop {
            match tx.try_send(job) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Full(returned)) => {
                    job = returned;
                    self.pump_once().await;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => return,
            }
        }
    }

    async fn pump_once(&mut self) {
        self.dispatch();
        let event = {
            let rx = &mut self.rx;
            let inflight = &mut self.inflight;
            let rx_closed = self.rx_closed;
            tokio::select! {
                incoming = rx.recv(), if !rx_closed => FlushEvent::Job(incoming),
                Some(joined) = inflight.join_next(), if !inflight.is_empty() => FlushEvent::Done(joined),
                else => FlushEvent::None,
            }
        };
        match event {
            FlushEvent::Job(Some(job)) => self.queue.push_back(job),
            FlushEvent::Job(None) => self.rx_closed = true,
            FlushEvent::Done(joined) => self.complete(joined.expect("submission task panicked")),
            FlushEvent::None => {}
        }
    }

    /// Drive the pipeline while a blocking scan runs. Returns once the scan has
    /// finished; queued/in-flight submissions are drained by `flush`.
    async fn drive_scan(&mut self, mut scan: JoinHandle<ScanResult>) -> ScanResult {
        loop {
            self.dispatch();
            let event = {
                let rx = &mut self.rx;
                let inflight = &mut self.inflight;
                let rx_closed = self.rx_closed;
                tokio::select! {
                    joined = &mut scan => DriveEvent::Scan(joined),
                    incoming = rx.recv(), if !rx_closed => DriveEvent::Job(incoming),
                    Some(joined) = inflight.join_next(), if !inflight.is_empty() => DriveEvent::Done(joined),
                    else => DriveEvent::None,
                }
            };
            match event {
                DriveEvent::Scan(joined) => {
                    return joined.expect("nonce scan worker panicked");
                }
                DriveEvent::Job(Some(job)) => self.queue.push_back(job),
                DriveEvent::Job(None) => self.rx_closed = true,
                DriveEvent::Done(joined) => {
                    self.complete(joined.expect("submission task panicked"))
                }
                DriveEvent::None => break,
            }
        }
        panic!("nonce scan task disappeared without a result")
    }

    /// Drain everything that arrived, up to the point where only a credential
    /// failure keeps work back. Returns the totals accumulated so far.
    async fn flush(&mut self) -> SubmitTotals {
        loop {
            self.dispatch();
            if self.auth_failed && self.inflight.is_empty() {
                break;
            }
            if self.queue.is_empty() && self.inflight.is_empty() && self.rx_closed {
                break;
            }
            let event = {
                let rx = &mut self.rx;
                let inflight = &mut self.inflight;
                let rx_closed = self.rx_closed;
                tokio::select! {
                    incoming = rx.recv(), if !rx_closed => FlushEvent::Job(incoming),
                    Some(joined) = inflight.join_next(), if !inflight.is_empty() => FlushEvent::Done(joined),
                    else => FlushEvent::None,
                }
            };
            match event {
                FlushEvent::Job(Some(job)) => self.queue.push_back(job),
                FlushEvent::Job(None) => self.rx_closed = true,
                FlushEvent::Done(joined) => {
                    self.complete(joined.expect("submission task panicked"))
                }
                FlushEvent::None => {
                    if self.inflight.is_empty() && self.rx_closed {
                        break;
                    }
                }
            }
        }
        self.totals.clone()
    }

    /// Start as many POSTs as the concurrency and per-key rules allow. A job
    /// whose deadline has passed is discarded without a POST.
    fn dispatch(&mut self) {
        if self.auth_failed {
            return;
        }
        while self.inflight.len() < self.limit {
            let Some(index) = self
                .queue
                .iter()
                .position(|job| !self.busy.contains(&job.key))
            else {
                break;
            };
            let job = self.queue.remove(index).expect("queue index in range");
            if self.closed_leases.contains(&job.candidate.lease_id) {
                if let Err(error) = self.wal.clear(&job.candidate) {
                    debug!(error = %error, "failed to clear closed-lease candidate from the WAL");
                }
                self.totals.record(&SubmitResult::Closed);
                continue;
            }
            if deadline_passed(job.deadline) {
                // The record (if this job was a WAL replay) can never be
                // accepted now; drop it rather than POSTing into a closed
                // lease or replaying it on the next start.
                if let Err(error) = self.wal.clear(&job.candidate) {
                    debug!(error = %error, "failed to clear expired candidate from the WAL");
                }
                self.totals.record(&SubmitResult::Expired);
                continue;
            }
            self.busy.insert(job.key.clone());
            let api = self.api.clone();
            let token = self.token.clone();
            let wal = Arc::clone(&self.wal);
            self.inflight.spawn(async move {
                let result = submit_one(&api, &token, &wal, &job).await;
                (job, result)
            });
        }
    }

    fn complete(&mut self, (job, result): (SubmitJob, SubmitResult)) {
        self.busy.remove(&job.key);
        let (status, reason) = match &result {
            SubmitResult::Gateway(SubmitOutcome::Accepted) => ("accepted", None),
            SubmitResult::Gateway(SubmitOutcome::Duplicate) => ("duplicate", None),
            SubmitResult::Gateway(SubmitOutcome::Rejected(reason)) => {
                ("rejected", Some(reason.as_str()))
            }
            SubmitResult::Gateway(SubmitOutcome::Unauthorized) => ("unauthorized", None),
            SubmitResult::Expired => ("expired", None),
            SubmitResult::Failed(reason) => ("failed", Some(reason.as_str())),
            SubmitResult::Wal(reason) => ("wal", Some(reason.as_str())),
            SubmitResult::Closed => ("closed", None),
        };
        ui::emit_if_ui(serde_json::json!({
            "event": "submission",
            "lease_id": job.candidate.lease_id,
            "nonce": job.candidate.nonce,
            "score": job.candidate.score,
            "status": status,
            "reason": reason,
        }));
        if let SubmitResult::Gateway(SubmitOutcome::Rejected(reason)) = &result {
            debug!(lease_id = %job.candidate.lease_id, nonce = job.candidate.nonce, %reason, "candidate rejected");
            if is_closed_lease_reason(reason) {
                self.cancel_lease(&job.candidate.lease_id);
            }
        }
        if matches!(result, SubmitResult::Gateway(SubmitOutcome::Unauthorized)) {
            self.auth_failed = true;
            self.unauthorized.push(job);
        }
        self.totals.record(&result);
    }

    /// Every candidate for a lease the gateway has closed is undeliverable.
    /// Drop the queued ones without a POST; the gateway is the authority here.
    fn cancel_lease(&mut self, lease_id: &str) {
        self.closed_leases.insert(lease_id.to_string());
        let mut kept = VecDeque::new();
        while let Some(job) = self.queue.pop_front() {
            if job.candidate.lease_id == lease_id {
                let _ = self.wal.clear(&job.candidate);
                self.totals.record(&SubmitResult::Closed);
            } else {
                kept.push_back(job);
            }
        }
        self.queue = kept;
    }
}

enum DriveEvent {
    Scan(std::result::Result<ScanResult, tokio::task::JoinError>),
    Job(Option<SubmitJob>),
    Done(std::result::Result<(SubmitJob, SubmitResult), tokio::task::JoinError>),
    None,
}

enum FlushEvent {
    Job(Option<SubmitJob>),
    Done(std::result::Result<(SubmitJob, SubmitResult), tokio::task::JoinError>),
    None,
}

/// Persist, POST, then clear only on a terminal verdict. The record is written
/// before the request so a crash can never deliver a candidate the WAL does not
/// know about; a transport failure keeps it for the startup replay.
async fn submit_one(
    api: &Api,
    token: &str,
    wal: &PendingCandidates,
    job: &SubmitJob,
) -> SubmitResult {
    if deadline_passed(job.deadline) {
        return SubmitResult::Expired;
    }
    if let Err(error) = wal.record(&job.candidate) {
        return SubmitResult::Wal(error.to_string());
    }

    let posted = match job.deadline {
        Some(deadline) => {
            let deadline = tokio::time::Instant::from_std(deadline);
            match tokio::time::timeout_at(deadline, api.submit_candidate(token, &job.candidate))
                .await
            {
                Ok(result) => result,
                Err(_) => {
                    // The POST may already have reached the gateway. Keeping
                    // the record is safe: a replay returns the stored verdict.
                    return SubmitResult::Failed("submission deadline elapsed".to_string());
                }
            }
        }
        None => api.submit_candidate(token, &job.candidate).await,
    };

    match posted {
        Ok(outcome) => {
            if !matches!(outcome, SubmitOutcome::Unauthorized) {
                if let Err(error) = wal.clear(&job.candidate) {
                    warn!(
                        lease_id = %job.candidate.lease_id,
                        nonce = job.candidate.nonce,
                        error = %error,
                        "failed to clear delivered candidate from the WAL"
                    );
                }
            }
            SubmitResult::Gateway(outcome)
        }
        Err(error) => SubmitResult::Failed(error.to_string()),
    }
}

/// The gateway refused the candidate because the lease itself is no longer
/// open; submitting its siblings would only burn verifier replays.
fn is_closed_lease_reason(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    reason.contains("lease_expired")
        || reason.contains("lease_revoked")
        || reason.contains("lease_not_found")
        || reason.contains("revoked")
}

fn deadline_passed(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|deadline| Instant::now() >= deadline)
}

/// Turn a lease's absolute tick expiry into a local wall-clock deadline. The
/// gateway summary is an indexed snapshot, so its age is added back first.
/// Returns `None` when the gateway did not provide a usable clock; the gateway
/// still rejects late candidates, this only stops wasting in-flight slots.
fn lease_submit_deadline(lease: &Lease, now: Instant, tick_millis: u64) -> Option<Instant> {
    if lease.expires_at_tick == 0 {
        return None;
    }
    if lease.expires_at_tick <= lease.anchor_tick {
        return Some(now);
    }
    let ttl_ticks = lease.expires_at_tick - lease.anchor_tick;
    if ttl_ticks < MIN_LOCAL_DEADLINE_TICKS {
        return None;
    }
    let remaining_ms = ttl_ticks.saturating_mul(tick_millis.max(1));
    let safe_ms = remaining_ms / DEADLINE_SAFETY_DEN * DEADLINE_SAFETY_NUM;
    Some(now + Duration::from_millis(safe_ms))
}

fn apply_totals(metrics: &mut CycleMetrics, totals: &SubmitTotals) {
    metrics.candidates += totals.posts + totals.expired + totals.wal_errors + totals.cancelled;
    metrics.submitted += totals.posts;
    metrics.accepted += totals.accepted + totals.duplicate;
    metrics.rejected += totals.rejected;
}

#[derive(Clone, Debug)]
struct Candidate {
    scored: Scored,
    offset: u64,
}

/// A nonce scan over one lease. Offsets are split across CPU workers and the
/// selected GPUs; each GPU walks its share in one kernel launch. The struct
/// owns its inputs so the scan can run on a blocking thread while the submit
/// pipeline keeps POSTing on the async side.
struct ScanRequest {
    lease_id: String,
    pubkey: [u8; 32],
    base_nonce: [u8; 32],
    anchor: Option<[u8; 32]>,
    parent: Option<(Arc<Vec<u8>>, u32)>,
    count: u64,
    shift_limit: u32,
    cpu_workers: usize,
    gpu_devices: Vec<GpuDescriptor>,
    targets: Vec<u8>,
    control: u32,
    output: u32,
    advance_threshold: u32,
    /// Admissibility gates: empty for a root lease, otherwise every parent
    /// gate the child must strictly beat.
    gates: Vec<(u32, u32)>,
    solution_threshold: u32,
    /// Stop a CPU worker once this many admissible candidates exist. A
    /// 1000-nonce lease is hours of scalar walking; the miner submits the set
    /// it has instead of scanning the whole range first.
    candidate_limit: usize,
    /// `auto` may re-run a failed GPU share on CPU (with a reported reason);
    /// explicit `gpu`/`both` fail instead of silently downgrading.
    allow_gpu_fallback: bool,
    /// Abort a parent lease once `checkpoint` offsets are walked without a
    /// candidate that advances past the parent or clears the floor.
    early: Option<EarlyExit>,
    /// Local lease deadline; producers stop walking and offering past it.
    deadline: Option<Instant>,
    /// Channel to the submit pipeline. Gated hits are offered as soon as they
    /// are produced, not after the whole range.
    sink: SubmitSink,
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
    /// A CPU worker stopped once it held the configured candidate set.
    budget_stopped: bool,
    /// The lease deadline stopped the walk.
    deadline_stopped: bool,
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
            budget_stopped: false,
            deadline_stopped: false,
            elapsed: Duration::ZERO,
        }
    }
}

/// One rule shared by the scan budget and the submit filter: a root child
/// clears the frame-0 floor, a parented child strictly beats every parent gate.
fn is_admissible(shift: u32, error: u32, gates: &[(u32, u32)], solution_threshold: u32) -> bool {
    if gates.is_empty() {
        shift > 0 || error <= solution_threshold
    } else {
        gates.iter().all(|&(parent_shift, parent_error)| {
            scoring::strictly_better(shift, error, parent_shift, parent_error)
        })
    }
}

/// Smart-exit thresholds for a parent lease. A root lease never carries one.
#[derive(Clone, Debug)]
struct EarlyExit {
    /// Offsets that must be evaluated before the first (and only) decision.
    checkpoint: u64,
    /// Every parent gate the child must strictly beat: the recorded node (when
    /// it carries a score) and the parent re-rated on this task data.
    gates: Vec<(u32, u32)>,
}

impl EarlyExit {
    /// A promising candidate could still be admissible; aborting such a scan
    /// would throw away the lease's winner. The comparison is the same one the
    /// submit filter applies, so the two can never disagree.
    fn is_promising(&self, best: Option<(u32, u32, u64)>) -> bool {
        best.is_some_and(|(shift, error, _)| is_admissible(shift, error, &self.gates, 0))
    }
}

/// Shared scan progress. CPU workers update it per offset and stop when the
/// smart exit fires; GPU rounds poll `should_stop` between launches.
struct ScanControl {
    processed: AtomicU64,
    stop: AtomicBool,
    best: Mutex<Option<(u32, u32, u64)>>,
    early: Option<EarlyExit>,
    gates: Vec<(u32, u32)>,
    solution_threshold: u32,
    candidate_limit: usize,
    admissible: AtomicU64,
    budget_hit: AtomicBool,
    deadline: Option<Instant>,
}

impl ScanControl {
    fn new(
        early: Option<EarlyExit>,
        gates: &[(u32, u32)],
        solution_threshold: u32,
        candidate_limit: usize,
        deadline: Option<Instant>,
    ) -> Self {
        Self {
            processed: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            best: Mutex::new(None),
            early,
            gates: gates.to_vec(),
            solution_threshold,
            candidate_limit: candidate_limit.max(1),
            admissible: AtomicU64::new(0),
            budget_hit: AtomicBool::new(false),
            deadline,
        }
    }

    fn budget_hit(&self) -> bool {
        self.budget_hit.load(Ordering::Relaxed)
    }

    fn deadline_stopped(&self) -> bool {
        deadline_passed(self.deadline)
    }

    fn should_stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.deadline_stopped()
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
    /// canonical or the walk was refused) and apply the smart exit. Returns
    /// `true` when the result is admissible and within the per-lease submission
    /// budget, so the caller should offer it to the submit pipeline.
    fn observe(&self, result: Option<(u32, u32, u64)>) -> bool {
        let mut submit = false;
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
            if is_admissible(shift, error, &self.gates, self.solution_threshold) {
                let count = self.admissible.fetch_add(1, Ordering::Relaxed) + 1;
                submit = count <= self.candidate_limit as u64;
                if count >= self.candidate_limit as u64 {
                    self.budget_hit.store(true, Ordering::Relaxed);
                }
            }
        }
        let processed = self.processed.fetch_add(1, Ordering::Relaxed) + 1;
        let Some(early) = self.early.as_ref() else {
            return submit;
        };
        if self.should_stop() || processed < early.checkpoint {
            return submit;
        }
        if !early.is_promising(*best) {
            self.stop.store(true, Ordering::Relaxed);
        }
        submit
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
    request: &ScanRequest,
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

fn run_scan(request: ScanRequest, mut engines: Vec<Engine>) -> ScanResult {
    let cpu_workers = request.cpu_workers.min(engines.len());
    let producers = cpu_workers + request.gpu_devices.len();
    if producers == 0 {
        return ScanResult::failed(engines, "no scan worker was configured".to_string());
    }
    let started = Instant::now();
    let control = Arc::new(ScanControl::new(
        request.early.clone(),
        &request.gates,
        request.solution_threshold,
        request.candidate_limit,
        request.deadline,
    ));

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
                    match build_job(engine, &request, &nonce, root.as_deref()) {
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
                targets: request.targets.clone(),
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

    // Borrow the owned request for the scan threads; the submission sink is
    // shared by reference and is `Sync`.
    let request = &request;

    // The first scalar walk can take longer than a lease poll interval. Print
    // a start event per CPU worker before any walk begins so a fresh install
    // never looks hung between "building engine pool" and the first progress.
    for worker in 0..cpu_workers {
        let (start, _) = cpu_range(worker);
        report_progress(
            &request.lease_id,
            "cpu",
            Some(worker),
            start,
            0,
            control.best(),
            started,
        );
    }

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
            ui::emit(serde_json::json!({
                "event": "gpu_progress",
                "lease_id": lease_id,
                "device": event.device,
                "walks": event.walks,
                "done": event.done,
                "elapsed_ms": event.elapsed_ms as u64,
            }));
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
                        let submit = control.observe(if outcome.valid {
                            Some((outcome.shift, outcome.error, outcome.offset))
                        } else {
                            None
                        });
                        if !outcome.valid {
                            continue;
                        }
                        let mut scored = Scored {
                            error: outcome.error,
                            shift: outcome.shift,
                            ticks: outcome.ticks,
                            ann: outcome.ann,
                            valid: true,
                        };
                        if submit {
                            // Diagnostics only: reproduce the GPU result with
                            // the scalar oracle before it leaves the process.
                            if request.sink.local_oracle {
                                let verified = engines.first_mut().map(|engine| {
                                    score_nonce(
                                        engine,
                                        request.pubkey,
                                        &outcome.nonce,
                                        request.anchor,
                                        request.parent.as_ref(),
                                        request.shift_limit,
                                    )
                                });
                                match verified {
                                    Some(Ok(verified))
                                        if verified.error == scored.error
                                            && verified.shift == scored.shift
                                            && verified.ann == scored.ann =>
                                    {
                                        scored = verified;
                                    }
                                    Some(Ok(_)) => {
                                        return ScanResult {
                                            engines,
                                            candidates,
                                            error: Some(format!(
                                                "GPU result for offset {} ({}) disagrees with the scalar oracle; refusing to submit",
                                                outcome.offset, outcome.device
                                            )),
                                            processed: control.processed(),
                                            best: control.best(),
                                            stopped_early: control.should_stop(),
                                            budget_stopped: control.budget_hit(),
                                            deadline_stopped: control.deadline_stopped(),
                                            elapsed: started.elapsed(),
                                        };
                                    }
                                    Some(Err(verify_error)) => {
                                        return ScanResult {
                                            engines,
                                            candidates,
                                            error: Some(format!(
                                                "GPU result for offset {} could not be replayed: {verify_error}",
                                                outcome.offset
                                            )),
                                            processed: control.processed(),
                                            best: control.best(),
                                            stopped_early: control.should_stop(),
                                            budget_stopped: control.budget_hit(),
                                            deadline_stopped: control.deadline_stopped(),
                                            elapsed: started.elapsed(),
                                        };
                                    }
                                    None => {}
                                }
                            }
                            if !request.sink.offer(
                                &request.lease_id,
                                outcome.offset,
                                outcome.nonce,
                                &scored,
                            ) {
                                return ScanResult {
                                    engines,
                                    candidates,
                                    error: Some(
                                        "submit pipeline closed while the scan was running"
                                            .to_string(),
                                    ),
                                    processed: control.processed(),
                                    best: control.best(),
                                    stopped_early: control.should_stop(),
                                    budget_stopped: control.budget_hit(),
                                    deadline_stopped: control.deadline_stopped(),
                                    elapsed: started.elapsed(),
                                };
                            }
                        }
                        candidates.push(Candidate {
                            scored,
                            offset: outcome.offset,
                        });
                    }
                    let best = control.best();
                    let seconds = started.elapsed().as_secs_f64();
                    ui::emit_progress_if_ui(serde_json::json!({
                        "event": "scan_progress",
                        "lease_id": request.lease_id,
                        "device": "gpu",
                        "worker": null,
                        "offset": 0,
                        "walks": control.processed(),
                        "best_shift": best.map(|(shift, _, _)| shift),
                        "best_error": best.map(|(_, error, _)| error),
                        "elapsed_ms": started.elapsed().as_millis() as u64,
                        "walks_per_sec": if seconds > 0.0 {
                            ((control.processed() as f64 / seconds) * 100.0).round() / 100.0
                        } else {
                            0.0
                        },
                    }));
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
                            budget_stopped: control.budget_hit(),
                            deadline_stopped: control.deadline_stopped(),
                            elapsed: started.elapsed(),
                        };
                    }
                    report_status(
                        &request.lease_id,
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
                                    let submit = control.observe(if scored.valid {
                                        Some((scored.shift, scored.error, offset))
                                    } else {
                                        None
                                    });
                                    if submit
                                        && !request.sink.offer(
                                            &request.lease_id,
                                            offset,
                                            nonce,
                                            &scored,
                                        )
                                    {
                                        error = Some(
                                            "submit pipeline closed while the scan was running"
                                                .to_string(),
                                        );
                                        break;
                                    }
                                    if scored.valid {
                                        candidates.push(Candidate { scored, offset });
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
        budget_stopped: control.budget_hit(),
        deadline_stopped: control.deadline_stopped(),
        elapsed: started.elapsed(),
    }
}

fn cpu_scan_worker(
    mut engine: Engine,
    request: &ScanRequest,
    worker: usize,
    start: u64,
    end: u64,
    started: Instant,
    control: &ScanControl,
) -> (Engine, Vec<Candidate>, Option<String>) {
    let mut found = Vec::new();
    let mut walks = 0u64;
    for offset in start..end {
        if control.should_stop() || control.budget_hit() {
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
                    let submit = control.observe(if scored.valid {
                        Some((scored.shift, scored.error, offset))
                    } else {
                        None
                    });
                    if submit
                        && !request
                            .sink
                            .offer(&request.lease_id, offset, nonce, &scored)
                    {
                        return (
                            engine,
                            found,
                            Some("submit pipeline closed while the scan was running".to_string()),
                        );
                    }
                    if scored.valid {
                        found.push(Candidate { scored, offset });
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
        if walks == 1 || walks % PROGRESS_INTERVAL == 0 {
            report_progress(
                &request.lease_id,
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
    ui::emit(progress_payload(
        lease_id,
        device,
        worker,
        offset,
        walks,
        best,
        started.elapsed(),
    ));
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
    ui::emit(serde_json::json!({
        "status": status,
        "lease_id": lease_id,
        "reason": reason,
    }));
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

/// Candidates to submit per lease: a small bounded set, never zero. The
/// default keeps a lease broad enough to fill several tree children without
/// dumping an unbounded backlog on the verifier.
fn parse_candidates_per_lease(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .map(|value| value.min(MAX_CANDIDATES_PER_LEASE))
        .unwrap_or(DEFAULT_CANDIDATES_PER_LEASE)
}

/// Concurrent candidate POSTs, clamped so a typo cannot open an unbounded
/// number of verifier replays.
fn parse_submit_concurrency(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .map(|value| value.clamp(1, MAX_SUBMIT_CONCURRENCY))
        .unwrap_or(DEFAULT_SUBMIT_CONCURRENCY)
}

fn parse_tick_millis(raw: Option<&str>) -> u64 {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_TICK_MILLIS)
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
    ui::emit(attempt_payload(
        lease_id, plan, walks, best, remaining, exit, elapsed,
    ));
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
            "--threads {threads} is not safe on this host: one {ENGINE_POOL_MIB} MiB seed pool is shared by every worker, each worker needs about {ENGINE_WORKER_MIB} MiB, and {MIN_FREE_MIB} MiB must stay free; {threads} workers need about {} MiB but only {} MiB is available. Use a lower --threads",
            required / MIB,
            available / MIB
        );
    }
    Ok(())
}

fn required_memory_bytes(threads: usize) -> u64 {
    (ENGINE_POOL_MIB + threads as u64 * ENGINE_WORKER_MIB + MIN_FREE_MIB) * MIB
}

/// Default CPU worker count: one fewer than the physical core count, so a
/// fresh CPU miner uses the host without oversubscribing hyperthreads.
pub fn default_cpu_threads() -> usize {
    let cores = physical_core_count().unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1)
    });
    cores.saturating_sub(1).max(1)
}

/// Physical cores from Linux `/proc/cpuinfo`. Falls back to logical CPUs when
/// the topology fields are absent (for example on some ARM hosts).
fn physical_core_count() -> Option<usize> {
    physical_core_count_from(&std::fs::read_to_string("/proc/cpuinfo").ok()?)
}

fn physical_core_count_from(text: &str) -> Option<usize> {
    let mut cores = HashSet::new();
    let mut physical = None;
    let mut core = None;
    let mut flush = |physical: &mut Option<u32>, core: &mut Option<u32>| {
        if let Some(core) = core.take() {
            cores.insert((physical.take().unwrap_or(0), core));
        } else {
            *physical = None;
        }
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            flush(&mut physical, &mut core);
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "physical id" => physical = value.trim().parse::<u32>().ok(),
            "core id" => core = value.trim().parse::<u32>().ok(),
            _ => {}
        }
    }
    flush(&mut physical, &mut core);
    (!cores.is_empty()).then_some(cores.len())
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
        DEFAULT_CANDIDATES_PER_LEASE, DEFAULT_EARLY_EXIT_FRACTION, DEFAULT_REROOT_PROBE,
        DEFAULT_SUBMIT_CONCURRENCY, DEFAULT_TICK_MILLIS, ENGINE_POOL_MIB, ENGINE_WORKER_MIB,
        EarlyExit, EngineAction, EngineKey, MAX_CANDIDATES_PER_LEASE, MAX_SUBMIT_CONCURRENCY, MIB,
        MIN_FREE_MIB, ReleaseTracker, ResolvedPlan, ScanControl, ScanResult, SubmitJob, Submitter,
        check_threads_memory, decode_targets, early_exit_checkpoint, engine_action, is_admissible,
        lease_submit_deadline, once_failure_message, parse_candidates_per_lease,
        parse_early_exit_fraction, parse_flag, parse_reroot_probe, parse_submit_concurrency,
        parse_tick_millis, physical_core_count_from, progress_payload, required_memory_bytes,
        resolve_plan, submission_key,
    };
    use crate::api::{Api, CandidateRequest, SearchPlan};
    use crate::scoring::{self, EngineConfig, strictly_better};
    use crate::wal::PendingCandidates;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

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
    fn child_gate_matches_the_verifier_strictly_better_rule() {
        // Higher shift wins regardless of error; equal shift needs a lower
        // error; a lower shift never beats the parent.
        assert!(strictly_better(69, 9000, 68, 100));
        assert!(strictly_better(68, 99, 68, 100));
        assert!(!strictly_better(68, 100, 68, 100));
        assert!(!strictly_better(68, 101, 68, 100));
        assert!(!strictly_better(67, 1, 68, 100));
    }

    #[test]
    fn smart_exit_never_aborts_a_promising_candidate() {
        // Recorded parent (68, 8500) plus its re-rating on this task (68, 8600):
        // both gates must be beaten.
        let early = EarlyExit {
            checkpoint: 2,
            gates: vec![(68, 8500), (68, 8600)],
        };
        let control = ScanControl::new(Some(early.clone()), &[], 8000, usize::MAX, None);
        // Below the checkpoint the decision is not taken yet.
        control.observe(Some((68, 8700, 0)));
        assert!(!control.should_stop());
        // At the checkpoint a child that does not advance and misses every
        // parent gate stops the scan.
        control.observe(Some((68, 8700, 1)));
        assert!(control.should_stop());

        // A child that advances past the parent keeps the scan alive.
        let control = ScanControl::new(Some(early.clone()), &[], 8000, usize::MAX, None);
        control.observe(Some((69, 9000, 0)));
        control.observe(Some((69, 9000, 1)));
        assert!(!control.should_stop());

        // A same-shift improvement over both gates keeps it alive.
        let control = ScanControl::new(Some(early.clone()), &[], 8000, usize::MAX, None);
        control.observe(Some((68, 8400, 0)));
        control.observe(None);
        assert!(!control.should_stop());

        // Beating only the recorded gate is not enough: the re-rated gate is
        // the stricter one here.
        let control = ScanControl::new(Some(early), &[], 8000, usize::MAX, None);
        control.observe(Some((68, 8550, 0)));
        control.observe(Some((68, 8550, 1)));
        assert!(control.should_stop());

        // Without an early exit nothing ever stops.
        let control = ScanControl::new(None, &[], 8000, usize::MAX, None);
        for offset in 0..4 {
            control.observe(Some((68, 8700, offset)));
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
    fn lease_targets_retarget_the_pool_instead_of_rebuilding_it() {
        let config = EngineConfig::default();
        let key = EngineKey {
            seed: [7; 32],
            config,
        };
        let other_seed = EngineKey {
            seed: [8; 32],
            config,
        };
        // First lease builds; the same seed/config with new targets only
        // repoints the existing engines (the old key carried targets, so every
        // lease paid for a 512 MiB pool rebuild).
        assert_eq!(
            engine_action(None, None, &key, &[0, 1], 0, 1),
            EngineAction::Build
        );
        assert_eq!(
            engine_action(Some(&key), Some(&[0, 1]), &key, &[1, 0], 1, 1),
            EngineAction::Retarget
        );
        assert_eq!(
            engine_action(Some(&key), Some(&[0, 1]), &key, &[0, 1], 1, 1),
            EngineAction::Reuse
        );
        // A seed, config or pool-size change still rebuilds.
        assert_eq!(
            engine_action(Some(&key), Some(&[0, 1]), &other_seed, &[0, 1], 1, 1),
            EngineAction::Build
        );
        assert_eq!(
            engine_action(Some(&key), Some(&[0, 1]), &key, &[0, 1], 1, 2),
            EngineAction::Build
        );
        let other_config = EngineKey {
            seed: [7; 32],
            config: EngineConfig {
                shift_limit: 1,
                ..config
            },
        };
        assert_eq!(
            engine_action(Some(&key), Some(&[0, 1]), &other_config, &[0, 1], 1, 1),
            EngineAction::Build
        );
    }

    #[test]
    fn a_lease_submits_several_admissible_candidates() {
        assert!((2..=8).contains(&DEFAULT_CANDIDATES_PER_LEASE));
        assert_eq!(
            parse_candidates_per_lease(None),
            DEFAULT_CANDIDATES_PER_LEASE
        );
        assert_eq!(
            parse_candidates_per_lease(Some("0")),
            DEFAULT_CANDIDATES_PER_LEASE
        );
        assert_eq!(
            parse_candidates_per_lease(Some("nope")),
            DEFAULT_CANDIDATES_PER_LEASE
        );
        assert_eq!(parse_candidates_per_lease(Some("3")), 3);
        assert_eq!(
            parse_candidates_per_lease(Some("999")),
            MAX_CANDIDATES_PER_LEASE
        );
    }

    #[test]
    fn candidate_budget_stops_a_long_cpu_scan_without_the_smart_exit() {
        // A 1000-nonce root lease used to walk every nonce (hours) before the
        // first submission. Two admissible results end the CPU scan.
        let control = ScanControl::new(None, &[], 8000, 2, None);
        control.observe(Some((0, 9000, 0))); // below the floor: not admissible
        assert!(!control.budget_hit());
        control.observe(Some((0, 8000, 1)));
        assert!(!control.budget_hit());
        control.observe(Some((0, 7000, 2)));
        assert!(control.budget_hit());
        // The budget does not set the smart-exit stop: a GPU producer keeps
        // scanning its share for a better child.
        assert!(!control.should_stop());

        // The budget and the submit filter share one admissibility rule.
        assert!(is_admissible(0, 8000, &[], 8000));
        assert!(!is_admissible(0, 8001, &[], 8000));
        assert!(is_admissible(68, 900, &[(68, 1000)], 8000));
        assert!(!is_admissible(68, 1000, &[(68, 1000)], 8000));
        assert!(!is_admissible(68, 900, &[(68, 1000), (69, 900)], 8000));
    }

    #[test]
    fn worker_memory_is_one_shared_pool_plus_a_small_budget_per_thread() {
        assert_eq!(
            required_memory_bytes(2),
            (ENGINE_POOL_MIB + 2 * ENGINE_WORKER_MIB + MIN_FREE_MIB) * MIB
        );
        // Additional threads only add their own small working set, not a pool.
        assert_eq!(
            required_memory_bytes(8) - required_memory_bytes(4),
            4 * ENGINE_WORKER_MIB * MIB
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

    #[test]
    fn physical_cores_ignore_hyperthreads_and_fall_back_cleanly() {
        let info = "\
processor\t: 0
physical id\t: 0
core id\t\t: 0

processor\t: 1
physical id\t: 0
core id\t\t: 0

processor\t: 2
physical id\t: 0
core id\t\t: 1

processor\t: 3
physical id\t: 1
core id\t\t: 0
";
        assert_eq!(physical_core_count_from(info), Some(3));
        // ARM-style cpuinfo has no topology fields; the caller falls back.
        assert_eq!(
            physical_core_count_from("processor\t: 0\n\nprocessor\t: 1\n"),
            None
        );
    }

    #[test]
    fn submit_tuning_parses_and_clamps() {
        assert_eq!(parse_submit_concurrency(None), DEFAULT_SUBMIT_CONCURRENCY);
        assert_eq!(
            parse_submit_concurrency(Some("0")),
            DEFAULT_SUBMIT_CONCURRENCY
        );
        assert_eq!(
            parse_submit_concurrency(Some("x")),
            DEFAULT_SUBMIT_CONCURRENCY
        );
        assert_eq!(parse_submit_concurrency(Some("6")), 6);
        assert_eq!(
            parse_submit_concurrency(Some("999")),
            MAX_SUBMIT_CONCURRENCY
        );
        assert_eq!(parse_tick_millis(None), DEFAULT_TICK_MILLIS);
        assert_eq!(parse_tick_millis(Some("0")), DEFAULT_TICK_MILLIS);
        assert_eq!(parse_tick_millis(Some("750")), 750);
    }

    #[test]
    fn lease_deadline_bounds_long_leases_and_leaves_short_ones_to_the_gateway() {
        let now = Instant::now();
        let mut lease = crate::api::Lease {
            lease_id: "l_deadline".to_string(),
            identity: "ID".to_string(),
            epoch: 5,
            anchor_tick: 900,
            nonce_start: 0,
            nonce_count: 1,
            task_hash: String::new(),
            expires_at_tick: 1_000,
            task: None,
        };
        // 100 ticks at the 1 s target, stopping a quarter early.
        let deadline = lease_submit_deadline(&lease, now, 1_000).unwrap();
        assert_eq!(deadline.duration_since(now), Duration::from_secs(75));

        // A faster observed tick shortens the wall-clock budget.
        let deadline = lease_submit_deadline(&lease, now, 500).unwrap();
        assert_eq!(deadline.duration_since(now), Duration::from_millis(37_500));

        // A production-sized lease (7200 ticks) is bounded; a fixture-sized
        // one is not, because ticks are not a wall clock without a tick source.
        lease.expires_at_tick = 900 + 7_200;
        assert!(lease_submit_deadline(&lease, now, 1_000).is_some());
        lease.expires_at_tick = 900 + 10;
        assert!(lease_submit_deadline(&lease, now, 1_000).is_none());

        // A lease whose expiry is not after its anchor is already closed.
        lease.expires_at_tick = 900;
        assert_eq!(lease_submit_deadline(&lease, now, 1_000), Some(now));

        // No advertised expiry: no local bound.
        lease.expires_at_tick = 0;
        assert!(lease_submit_deadline(&lease, now, 1_000).is_none());
    }

    /// Minimal in-process HTTP gateway: accepts candidate POSTs, holds each
    /// for `latency`, and records per-lease concurrency plus WAL visibility.
    struct MockGateway {
        url: String,
        state: Arc<MockState>,
        task: tokio::task::JoinHandle<()>,
    }

    #[derive(Default)]
    struct MockState {
        requests: AtomicU64,
        live_total: AtomicUsize,
        max_total: AtomicUsize,
        live: Mutex<HashMap<String, usize>>,
        max_per_lease: Mutex<HashMap<String, usize>>,
        first_request: Mutex<Option<Instant>>,
        saw_wal_record: AtomicBool,
        wal_dir: Option<PathBuf>,
    }

    impl Drop for MockGateway {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn start_mock(
        latency: Duration,
        verdict: &'static str,
        hang: bool,
        wal_dir: Option<PathBuf>,
    ) -> MockGateway {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(MockState {
            wal_dir,
            ..MockState::default()
        });
        let shared = Arc::clone(&state);
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let state = Arc::clone(&shared);
                tokio::spawn(async move {
                    serve_candidate(stream, state, latency, verdict, hang).await;
                });
            }
        });
        MockGateway { url, state, task }
    }

    async fn serve_candidate(
        mut stream: tokio::net::TcpStream,
        state: Arc<MockState>,
        latency: Duration,
        verdict: &'static str,
        hang: bool,
    ) {
        use tokio::io::AsyncWriteExt;

        let Some((_headers, body)) = read_http(&mut stream).await else {
            return;
        };
        let lease_id = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| value["lease_id"].as_str().map(str::to_owned))
            .unwrap_or_default();
        state.requests.fetch_add(1, Ordering::SeqCst);
        state
            .first_request
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get_or_insert_with(Instant::now);
        {
            let mut live = state
                .live
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let entry = live.entry(lease_id.clone()).or_insert(0);
            *entry += 1;
            let mut max = state
                .max_per_lease
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let per_lease = max.entry(lease_id.clone()).or_insert(0);
            *per_lease = (*per_lease).max(*entry);
        }
        let live_total = state.live_total.fetch_add(1, Ordering::SeqCst) + 1;
        state.max_total.fetch_max(live_total, Ordering::SeqCst);
        if let Some(dir) = &state.wal_dir {
            let recorded = std::fs::read_dir(dir)
                .map(|entries| {
                    entries.flatten().any(|entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with("candidate-")
                    })
                })
                .unwrap_or(false);
            if recorded {
                state.saw_wal_record.store(true, Ordering::SeqCst);
            }
        }

        if hang {
            // Let the client's deadline cut the request; the server side just
            // holds the connection so no verdict is produced in time.
            tokio::time::sleep(Duration::from_secs(30)).await;
            return;
        }
        tokio::time::sleep(latency).await;
        {
            let mut live = state
                .live
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(entry) = live.get_mut(&lease_id) {
                *entry -= 1;
            }
        }
        state.live_total.fetch_sub(1, Ordering::SeqCst);

        let body = match verdict {
            "duplicate" => r#"{"status":"rejected","reason":"duplicate_candidate"}"#.to_string(),
            "rejected" => r#"{"status":"rejected","reason":"bar_not_met"}"#.to_string(),
            "expired" => r#"{"status":"rejected","reason":"lease_expired"}"#.to_string(),
            _ => r#"{"status":"accepted"}"#.to_string(),
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes()).await;
    }

    async fn read_http(stream: &mut tokio::net::TcpStream) -> Option<(String, Vec<u8>)> {
        use tokio::io::AsyncReadExt;

        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(header_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                let content_length = headers
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let body_start = header_end + 4;
                while buffer.len() < body_start + content_length {
                    let read = stream.read(&mut chunk).await.ok()?;
                    if read == 0 {
                        return None;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
                return Some((
                    headers,
                    buffer[body_start..body_start + content_length].to_vec(),
                ));
            }
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    fn submit_job(lease: &str, nonce: u64, deadline: Option<Instant>) -> SubmitJob {
        SubmitJob::new(
            CandidateRequest {
                lease_id: lease.to_string(),
                worker_id: "w_test".to_string(),
                nonce,
                score: 4_000,
                payload_hash: "ab".repeat(32),
                nonce_hex: Some("00".repeat(32)),
                child_ann_hash: Some("deadbeef".to_string()),
            },
            submission_key(lease, lease, 7),
            deadline,
        )
    }

    async fn run_pipeline(
        url: &str,
        wal_dir: &std::path::Path,
        concurrency: usize,
        jobs: Vec<SubmitJob>,
    ) -> (super::SubmitTotals, Duration) {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let wal = Arc::new(PendingCandidates::open(wal_dir).unwrap());
        let api = Api::new_with_transport(url.to_string(), false).unwrap();
        let mut submitter = Submitter::new(api, "token".to_string(), wal, concurrency, rx);
        let started = Instant::now();
        for job in jobs {
            tx.send(job).await.unwrap();
        }
        drop(tx);
        let totals = submitter.flush().await;
        (totals, started.elapsed())
    }

    #[tokio::test]
    async fn pipeline_posts_one_at_a_time_per_identity_tick_and_overlaps_keys() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = start_mock(Duration::from_millis(50), "accepted", false, None).await;
        let mut jobs = Vec::new();
        for lease in ["lease-a", "lease-b", "lease-c"] {
            for nonce in 0..3u64 {
                jobs.push(submit_job(lease, nonce, None));
            }
        }
        let (totals, elapsed) = run_pipeline(&gateway.url, dir.path(), 8, jobs).await;
        assert_eq!(totals.accepted, 9);
        assert_eq!(totals.posts, 9);
        let max_per_lease = gateway
            .state
            .max_per_lease
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        assert_eq!(max_per_lease.len(), 3);
        assert!(
            max_per_lease.values().all(|live| *live == 1),
            "same identity/tick must never overlap: {max_per_lease:?}"
        );
        assert!(
            gateway.state.max_total.load(Ordering::SeqCst) > 1,
            "distinct identities must overlap"
        );
        // Three serial rounds of 50 ms instead of nine.
        assert!(
            elapsed < Duration::from_millis(450),
            "per-key serialisation should need three rounds, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn enqueue_drains_more_jobs_than_the_channel_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = start_mock(Duration::from_millis(1), "accepted", false, None).await;
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let wal = Arc::new(PendingCandidates::open(dir.path()).unwrap());
        let api = Api::new_with_transport(gateway.url.clone(), false).unwrap();
        let mut submitter = Submitter::new(api, "token".to_string(), wal, 4, rx);
        for nonce in 0..100u64 {
            // 100 jobs through a 4-deep channel: the producer must keep
            // draining instead of deadlocking on a full queue.
            submitter
                .enqueue(&tx, submit_job(&format!("lease-{nonce}"), nonce, None))
                .await;
        }
        drop(tx);
        let totals = submitter.flush().await;
        assert_eq!(totals.accepted, 100);
        assert_eq!(gateway.state.requests.load(Ordering::SeqCst), 100);
    }

    #[tokio::test]
    async fn pipeline_submits_while_the_scan_is_still_running() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = start_mock(Duration::from_millis(60), "accepted", false, None).await;
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let wal = Arc::new(PendingCandidates::open(dir.path()).unwrap());
        let api = Api::new_with_transport(gateway.url.clone(), false).unwrap();
        let mut submitter = Submitter::new(api, "token".to_string(), wal, 2, rx);
        let started = Instant::now();
        let scan = tokio::task::spawn_blocking(move || {
            tx.blocking_send(submit_job("lease-live", 0, None)).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            ScanResult {
                engines: Vec::new(),
                candidates: Vec::new(),
                error: None,
                processed: 1,
                best: None,
                stopped_early: false,
                budget_stopped: false,
                deadline_stopped: false,
                elapsed: Duration::from_millis(300),
            }
        });
        let _scan = submitter.drive_scan(scan).await;
        let first = gateway
            .state
            .first_request
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .expect("the candidate was posted");
        assert!(
            first.duration_since(started) < Duration::from_millis(200),
            "the hit must be POSTed before the scan finishes, first request after {:?}",
            first.duration_since(started)
        );
        let totals = submitter.flush().await;
        assert_eq!(totals.accepted, 1);
    }

    #[tokio::test]
    async fn a_closed_lease_cancels_its_remaining_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = start_mock(Duration::from_millis(5), "expired", false, None).await;
        let jobs: Vec<_> = (0..3u64)
            .map(|nonce| submit_job("lease-closed", nonce, None))
            .collect();
        let (totals, _) = run_pipeline(&gateway.url, dir.path(), 4, jobs).await;
        assert_eq!(totals.rejected, 1);
        assert_eq!(totals.cancelled, 2);
        assert_eq!(totals.posts, 1, "siblings must not reach the verifier");
        assert_eq!(gateway.state.requests.load(Ordering::SeqCst), 1);
        let wal = PendingCandidates::open(dir.path()).unwrap();
        assert!(wal.pending().unwrap().is_empty());
    }

    #[tokio::test]
    async fn expired_candidates_are_never_posted_or_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = start_mock(Duration::from_millis(10), "accepted", false, None).await;
        let wal = PendingCandidates::open(dir.path()).unwrap();
        let candidate = submit_job("lease-expired", 1, None).candidate;
        wal.record(&candidate).unwrap();
        let expired = SubmitJob::new(
            candidate.clone(),
            submission_key("ID", "lease-expired", 3),
            Some(Instant::now() - Duration::from_millis(1)),
        );
        let (totals, _) = run_pipeline(&gateway.url, dir.path(), 4, vec![expired]).await;
        assert_eq!(totals.expired, 1);
        assert_eq!(totals.posts, 0);
        assert_eq!(gateway.state.requests.load(Ordering::SeqCst), 0);
        assert!(
            wal.pending().unwrap().is_empty(),
            "an expired replay is dropped, not retried forever"
        );
    }

    #[tokio::test]
    async fn wal_is_written_before_the_post_and_cleared_on_a_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let wal = PendingCandidates::open(dir.path()).unwrap();
        let wal_dir = wal.dir().to_path_buf();
        let gateway =
            start_mock(Duration::from_millis(20), "duplicate", false, Some(wal_dir)).await;
        let (totals, _) = run_pipeline(
            &gateway.url,
            dir.path(),
            2,
            vec![submit_job("lease-dup", 2, None)],
        )
        .await;
        assert_eq!(totals.duplicate, 1);
        assert!(
            gateway.state.saw_wal_record.load(Ordering::SeqCst),
            "the candidate must be durable before the gateway sees it"
        );
        assert!(
            wal.pending().unwrap().is_empty(),
            "a duplicate verdict is terminal and clears the record"
        );
    }

    #[tokio::test]
    async fn a_timed_out_post_keeps_its_wal_record() {
        let dir = tempfile::tempdir().unwrap();
        let gateway = start_mock(Duration::from_secs(30), "accepted", true, None).await;
        let deadline = Instant::now() + Duration::from_millis(150);
        let (totals, elapsed) = run_pipeline(
            &gateway.url,
            dir.path(),
            2,
            vec![submit_job("lease-hang", 5, Some(deadline))],
        )
        .await;
        assert_eq!(totals.failed, 1);
        assert_eq!(totals.posts, 1);
        assert!(elapsed < Duration::from_secs(2));
        let wal = PendingCandidates::open(dir.path()).unwrap();
        assert_eq!(
            wal.pending().unwrap().len(),
            1,
            "an unanswered POST must stay replayable"
        );
    }

    #[tokio::test]
    async fn concurrent_submissions_per_hour_beat_serial_verifier_latency() {
        const JOBS: u64 = 24;
        const LATENCY_MS: u64 = 40;
        // Serial baseline: one verifier replay at a time.
        let serial_dir = tempfile::tempdir().unwrap();
        let serial_gateway =
            start_mock(Duration::from_millis(LATENCY_MS), "accepted", false, None).await;
        let serial_jobs: Vec<_> = (0..JOBS)
            .map(|index| submit_job(&format!("serial-{index}"), index, None))
            .collect();
        let (serial_totals, serial_elapsed) =
            run_pipeline(&serial_gateway.url, serial_dir.path(), 1, serial_jobs).await;
        assert_eq!(serial_totals.accepted, JOBS);

        // Bounded concurrency across distinct identities.
        let concurrent_dir = tempfile::tempdir().unwrap();
        let concurrent_gateway =
            start_mock(Duration::from_millis(LATENCY_MS), "accepted", false, None).await;
        let concurrent_jobs: Vec<_> = (0..JOBS)
            .map(|index| submit_job(&format!("concurrent-{index}"), index, None))
            .collect();
        let (concurrent_totals, concurrent_elapsed) = run_pipeline(
            &concurrent_gateway.url,
            concurrent_dir.path(),
            6,
            concurrent_jobs,
        )
        .await;
        assert_eq!(concurrent_totals.accepted, JOBS);
        assert!(
            concurrent_gateway.state.max_total.load(Ordering::SeqCst) <= 6,
            "the in-flight bound must hold"
        );

        let serial_per_hour = JOBS as f64 / serial_elapsed.as_secs_f64() * 3_600.0;
        let concurrent_per_hour = JOBS as f64 / concurrent_elapsed.as_secs_f64() * 3_600.0;
        println!(
            "submit throughput: serial {serial_per_hour:.0}/h ({serial_elapsed:?}), \
             concurrency 6 {concurrent_per_hour:.0}/h ({concurrent_elapsed:?}), \
             verifier latency {LATENCY_MS} ms"
        );
        assert!(
            concurrent_elapsed * 2 < serial_elapsed,
            "bounded concurrency must more than double throughput: serial {serial_elapsed:?}, \
             concurrent {concurrent_elapsed:?}"
        );
    }
}
