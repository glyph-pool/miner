//! Mining supervisor: GPP client ownership, artifact pipeline, scorer thread,
//! job deadlines, hashrate, candidate submission and snapshot publication.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use glyph_scorer::Device;
use gpp_client::{Command, ConnectionState, Event};
use gpp_core::Error;
use tokio::sync::mpsc;

use crate::MiningConfig;
use crate::artifact::{TASK_WINDOW_WIDTH, TaskDescriptor, load_verified_task_artifact};
use crate::hardware::HardwareSampler;
use crate::scorer::{CandidateRejection, ScoredCandidate, ScorerEvent, ScorerTask, spawn_scorer};
use crate::share_state::{PendingShareRecord, ShareStateStore, ShareTotals};
use crate::view::{
    AnnRootView, AnnState, AnnView, ArtifactState, ArtifactView, CreditView, EpochView, ErrorView,
    JobView, LogLevel, MAX_VERDICTS, MiningRunState, MiningSnapshot, NonceRangeView, ScorerState,
    ScorerView, SharesView, ThresholdsView, VerdictView, WorkerView, mask_rig_id,
};

const HASHRATE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_VERDICT_TRACKING: usize = 512;
const MAX_PARENT_SHIFT: u8 = 168;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
const HASHRATE_CAPABILITY: &str = "gpp/hashrate-1";

const FATAL_ARTIFACT_CODES: [&str; 4] = [
    "artifact.hash_mismatch",
    "artifact.invalid",
    "artifact.targets_length",
    "artifact.size_mismatch",
];

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or_default()
}

fn gpp_endpoint(ws_url: &str) -> String {
    let base = ws_url.trim_end_matches('/');
    if base.ends_with("/gpp/v1") {
        base.to_string()
    } else {
        format!("{base}/gpp/v1")
    }
}

fn error_view(error: &Error, at: u64) -> ErrorView {
    ErrorView::new(at, error.code.clone(), error.message.clone())
}

fn plain_error(code: &str, message: impl Into<String>, at: u64) -> ErrorView {
    ErrorView::new(at, code, message)
}

/// Side effects the runtime must execute after a state transition.
pub(crate) enum Action {
    Client(Command),
    StartWorker(Box<ScorerTask>),
    StopWorker,
    SetMode(Option<String>),
}

pub(crate) struct ArtifactFailure {
    pub code: String,
    pub message: String,
    pub fatal: bool,
    pub from_cache: bool,
}

impl ArtifactFailure {
    fn from_error(error: &Error, from_cache: bool) -> Self {
        Self {
            code: error.code.clone(),
            message: error.message.clone(),
            fatal: FATAL_ARTIFACT_CODES.contains(&error.code.as_str()),
            from_cache,
        }
    }

    fn view(&self, at: u64) -> ErrorView {
        plain_error(&self.code, self.message.clone(), at)
    }
}

pub(crate) struct ArtifactResult {
    pub generation: u64,
    pub result: Result<(gpp_core::TaskArtifact, bool), ArtifactFailure>,
}

struct ActiveJob {
    job_id: String,
    epoch: u64,
    issued_at: u64,
    deadline: u64,
    algorithm_id: String,
    algorithm_version: String,
    anchor_tick: u64,
    anchor_digest: [u8; 32],
    seed: [u8; 32],
    parent_tick: u64,
    parent_index: u32,
    parent_score: String,
    parent_ann: Vec<u8>,
    parent_shift: Option<u8>,
    parent_is_root: bool,
    pool_threshold: String,
    network_threshold: String,
    artifact_url: String,
    artifact_size: u64,
    nonce_min: String,
    nonce_max: String,
    /// Provider mutation-budget rule (`job.nonce.min/max` = `kMin/kMax`). The
    /// numeric search window uses the same bounds, and every generated nonce
    /// keeps its `K` byte inside them.
    k_min: u8,
    k_max: u8,
    walk: Option<gpp_core::Walk>,
    task: Option<gpp_core::TaskArtifact>,
    shift_limit: Option<u8>,
}

impl ActiveJob {
    fn from_job(job: &gpp_core::Job, parent_shift: Option<u8>) -> Self {
        let root = job.parent.tick == 0 && job.parent.index == 0xffff_ffff;
        let k_min = job.nonce.min.parse::<u64>().unwrap_or(0);
        let k_max = job.nonce.max.parse::<u64>().unwrap_or(u64::from(u8::MAX));
        let (k_min, k_max) = if k_min <= k_max {
            (
                u8::try_from(k_min).unwrap_or(0),
                u8::try_from(k_max).unwrap_or(u8::MAX),
            )
        } else {
            (0, u8::MAX)
        };
        Self {
            job_id: job.job_id.clone(),
            epoch: job.epoch,
            issued_at: job.issued_at,
            deadline: job.deadline,
            algorithm_id: job.algorithm.id.clone(),
            algorithm_version: job.algorithm.version.clone(),
            anchor_tick: job.anchor.tick,
            anchor_digest: job.anchor.digest,
            seed: job.seed,
            parent_tick: job.parent.tick,
            parent_index: job.parent.index,
            parent_score: job.parent.score.clone(),
            parent_ann: job.parent.ann.clone(),
            parent_shift,
            parent_is_root: root,
            pool_threshold: job.thresholds.pool.clone(),
            network_threshold: job.thresholds.network.clone(),
            artifact_url: job.task.artifact_url.clone(),
            artifact_size: job.task.size_bytes,
            nonce_min: job.nonce.min.clone(),
            nonce_max: job.nonce.max.clone(),
            k_min,
            k_max,
            walk: job.walk.clone(),
            task: None,
            shift_limit: None,
        }
    }

    fn view(&self) -> JobView {
        JobView {
            job_id: self.job_id.clone(),
            algorithm_id: self.algorithm_id.clone(),
            algorithm_version: self.algorithm_version.clone(),
            epoch: self.epoch,
            issued_at: self.issued_at,
            deadline: self.deadline,
            parent_tick: self.parent_tick,
            parent_index: self.parent_index,
            parent_score: self.parent_score.clone(),
            parent_ann_bytes: self.parent_ann.len(),
            parent_shift: self.parent_shift,
            anchor_tick: self.anchor_tick,
            artifact_url: self.artifact_url.clone(),
            artifact_size: self.artifact_size,
            thresholds: ThresholdsView {
                pool: self.pool_threshold.clone(),
                network: self.network_threshold.clone(),
            },
            nonce_range: NonceRangeView {
                min: self.nonce_min.clone(),
                max: self.nonce_max.clone(),
            },
        }
    }

    fn ann_view(&self) -> AnnView {
        AnnView {
            state: AnnState::Ready,
            tree: None,
            root: Some(AnnRootView {
                id: format!("{}:{}", self.parent_tick, self.parent_index),
                parent_id: None,
                depth: 0,
                score: self.parent_score.clone(),
                shift: self.parent_shift,
            }),
            ann_bytes: self.parent_ann.len(),
            preview: Some(std::sync::Arc::new(self.parent_ann.clone())),
        }
    }
}

/// Pure state machine: every input is an owned value and a timestamp, every
/// output is an immutable snapshot or a list of side effects. Tests drive it
/// directly with fakes.
pub(crate) struct Session {
    snapshot: MiningSnapshot,
    library_paths: Vec<PathBuf>,
    device: Device,
    threads: usize,
    started: bool,
    stopped: bool,
    paused: bool,
    client_available: bool,
    client_ready: bool,
    job: Option<ActiveJob>,
    /// Successor issued by the pool while the active job still mines. It only
    /// replaces `job` once its artifact is verified (warm switch).
    next_job: Option<ActiveJob>,
    /// The job replaced by the last warm switch. A GPU batch can still be
    /// walking it, so its candidates are accepted until its deadline, matching
    /// the pool's old-job grace window. At most one retired job is kept; a new
    /// switch or an explicit cancellation supersedes it.
    retired_job: Option<ActiveJob>,
    /// Monotonic timestamp of the last candidate submitted to the pool.
    last_share_at: u64,
    job_generation: u64,
    next_artifact_generation: u64,
    /// Monotonic artifact-generation source; `job_generation` and
    /// `next_artifact_generation` are never equal.
    generation_seq: u64,
    /// Generation of the fetch scheduled by the last `begin_job` call.
    last_fetch_generation: u64,
    worker_active: bool,
    next_nonce: Option<u64>,
    verdicts: HashMap<String, VerdictView>,
    verdict_order: VecDeque<String>,
    /// Every share ID this process submitted. Provider finals can arrive after
    /// a job change has removed the pending record, but must still count here.
    submitted_shares: HashSet<String>,
    pending_records: VecDeque<String>,
    store: Option<ShareStateStore>,
    share_totals: ShareTotals,
    /// Last measured rate. Job rotation briefly stops the worker; keep showing
    /// the last real measurement instead of flickering the dashboard to zero.
    last_rate: Option<String>,
    hashrate_baseline: Option<(u64, u64)>,
    hardware: HardwareSampler,
}

impl Session {
    pub(crate) fn new(config: &MiningConfig, at: u64) -> Self {
        let rig_id = config.rig_id.trim();
        let rig_configured = !rig_id.is_empty();
        let device = config.device;
        let endpoint = gpp_endpoint(&config.ws_url);
        let mut snapshot =
            MiningSnapshot::initial(rig_configured, mask_rig_id(rig_id), endpoint, device);
        snapshot.accounting_mode = config.accounting_mode.clone();
        snapshot.updated_at = at;

        let store = config.share_state_path.clone().map(ShareStateStore::new);
        let mut session = Self {
            snapshot,
            library_paths: config.scorer_paths.clone(),
            device,
            threads: config.threads,
            started: false,
            stopped: false,
            paused: false,
            client_available: rig_configured,
            client_ready: false,
            job: None,
            next_job: None,
            retired_job: None,
            last_share_at: 0,
            job_generation: 0,
            next_artifact_generation: 0,
            generation_seq: 0,
            last_fetch_generation: 0,
            worker_active: false,
            next_nonce: None,
            verdicts: HashMap::new(),
            verdict_order: VecDeque::new(),
            submitted_shares: HashSet::new(),
            pending_records: VecDeque::new(),
            store,
            share_totals: ShareTotals::default(),
            last_rate: None,
            hashrate_baseline: None,
            hardware: HardwareSampler::new(),
        };
        session.snapshot.scorer.library_path = session
            .library_paths
            .first()
            .map(|path| path.display().to_string());
        if !rig_configured {
            session.snapshot.connection = ConnectionState::Closed;
            session.push_error(plain_error(
                "auth.rig_token_missing",
                "no rig ID is configured",
                at,
            ));
        }
        if let Some(store) = &session.store {
            let loaded = store.load();
            if loaded.corrupt {
                session.push_error(plain_error(
                    "mining.queue_corrupt",
                    "the persisted pending-share queue was discarded as unreadable",
                    at,
                ));
            }
            session
                .pending_records
                .extend(loaded.records.iter().map(|record| record.share_id.clone()));
            session.share_totals = loaded.totals;
            session.snapshot.shares.accepted = loaded.totals.accepted;
            session.snapshot.shares.rejected = loaded.totals.rejected;
            session.snapshot.shares.queued = session.pending_records.len() as u64;
        }
        session
    }

    pub(crate) fn snapshot(&self) -> &MiningSnapshot {
        &self.snapshot
    }

    #[cfg(test)]
    pub(crate) fn job_generation(&self) -> u64 {
        self.job_generation
    }

    /// Generation of the artifact fetch started by the last `begin_job`.
    pub(crate) fn last_fetch_generation(&self) -> u64 {
        self.last_fetch_generation
    }

    fn next_generation(&mut self) -> u64 {
        self.generation_seq = self.generation_seq.saturating_add(1);
        self.generation_seq
    }

    fn accepts_job(&self, job_id: &str) -> bool {
        self.job.as_ref().is_some_and(|job| job.job_id == job_id)
            || self
                .next_job
                .as_ref()
                .is_some_and(|job| job.job_id == job_id)
    }

    fn touch(&mut self, at: u64) {
        self.snapshot.updated_at = at;
    }

    fn push_error(&mut self, error: ErrorView) {
        self.snapshot.push_error(error);
    }

    pub(crate) fn set_client_available(&mut self, available: bool) {
        self.client_available = available;
        if !available {
            self.client_ready = false;
        }
    }

    pub(crate) fn start(&mut self, at: u64) -> Vec<Action> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        self.stopped = false;
        self.snapshot.push_log(at, LogLevel::Info, "mining started");
        self.touch(at);
        if !self.client_available {
            self.snapshot.connection = ConnectionState::Closed;
            self.push_error(plain_error(
                "auth.rig_token_missing",
                "no rig ID is configured",
                at,
            ));
            return Vec::new();
        }
        self.retry_scorer(at)
    }

    pub(crate) fn stop(&mut self, at: u64) -> Vec<Action> {
        self.stopped = true;
        self.started = false;
        self.snapshot.push_log(at, LogLevel::Info, "mining stopped");
        self.hashrate_baseline = None;
        self.worker_active = false;
        if matches!(
            self.snapshot.worker.state,
            MiningRunState::Running | MiningRunState::Starting
        ) {
            self.snapshot.worker.state = MiningRunState::Stopped;
            self.snapshot.worker.stop_reason = Some("stopped".into());
        }
        self.snapshot.connection = ConnectionState::Closed;
        self.snapshot.reconnecting = false;
        self.touch(at);
        vec![Action::StopWorker]
    }

    pub(crate) fn pause(&mut self, at: u64) -> Vec<Action> {
        if self.paused {
            return Vec::new();
        }
        self.paused = true;
        self.snapshot.paused = true;
        self.touch(at);
        self.stop_worker("paused by user", at);
        vec![Action::StopWorker]
    }

    pub(crate) fn resume(&mut self, at: u64) -> Vec<Action> {
        if !self.paused {
            return Vec::new();
        }
        self.paused = false;
        self.snapshot.paused = false;
        self.touch(at);
        self.retry_scorer(at)
    }

    pub(crate) fn reconnect(&mut self, at: u64) -> Vec<Action> {
        self.touch(at);
        if self.client_available {
            vec![Action::Client(Command::Reconnect)]
        } else {
            Vec::new()
        }
    }

    pub(crate) fn refresh(&mut self, at: u64) -> Vec<Action> {
        if !self.client_ready {
            return Vec::new();
        }
        self.touch(at);
        vec![Action::Client(Command::Ping)]
    }

    pub(crate) fn set_mode(&mut self, mode: Option<String>, at: u64) -> Vec<Action> {
        // Accounting mode is a client-handshake field; adopting it requires a
        // fresh session.
        self.snapshot.accounting_mode = mode.clone();
        self.touch(at);
        vec![Action::SetMode(mode)]
    }

    /// Replay durable shares for every job the engine still accepts (active and
    /// successor) after a process restart or a fresh client. The client outbox
    /// is idempotent by share id, so a second replay on reconnect is safe.
    /// Records for a job the engine no longer accepts, or from an older format,
    /// are released as stale instead of sitting in the queue forever.
    pub(crate) fn resubmit_pending(&mut self, at: u64) -> Vec<Action> {
        let Some(store) = &self.store else {
            return Vec::new();
        };
        let loaded = store.load();
        let mut actions = Vec::new();
        let mut kept = Vec::with_capacity(loaded.records.len());
        let mut dropped_count = 0u64;
        let mut last_drop_reason: Option<&'static str> = None;
        // A persisted outbox from a long run can be thousands of shares. The
        // client inflight window is 64; replaying more overflows it and turns
        // every share into a stale drop. Replay a bounded batch and summarize
        // the rest instead of flooding the queue.
        const REPLAY_LIMIT: usize = 32;
        for record in loaded.records {
            let drop_reason = if !self.accepts_job(&record.job_id) {
                Some("job_changed")
            } else if record.score.is_empty() {
                Some("unrecoverable")
            } else {
                None
            };
            if let Some(reason) = drop_reason {
                if let Some(position) = self
                    .pending_records
                    .iter()
                    .position(|candidate| candidate == &record.share_id)
                {
                    self.pending_records.remove(position);
                    self.snapshot.shares.stale += 1;
                    self.snapshot.shares.last_drop_reason = Some(reason.to_owned());
                    dropped_count += 1;
                    last_drop_reason = Some(reason);
                }
                continue;
            }
            let Ok(solution) = base64::engine::general_purpose::STANDARD.decode(&record.solution)
            else {
                continue;
            };
            let Ok(solution) = <[u8; 32]>::try_from(solution.as_slice()) else {
                continue;
            };
            if actions.len() >= REPLAY_LIMIT {
                dropped_count += 1;
                last_drop_reason = Some("queue_overflow");
                continue;
            }
            actions.push(Action::Client(Command::SubmitShare {
                share_id: record.share_id.clone(),
                message_id: record.message_id.clone(),
                share: gpp_core::Share {
                    job_id: record.job_id.clone(),
                    solution,
                    nonce: record.nonce.clone(),
                    score: record.score.clone(),
                    shift: record.shift,
                    ranking: record.ranking.clone(),
                    parent_error: record.parent_error.to_string(),
                    parent_shift: record.parent_shift,
                },
            }));
            kept.push(record);
        }
        let _ = store.replace(&kept);
        self.snapshot.shares.queued = self.pending_records.len() as u64;
        if dropped_count > 0 {
            self.snapshot.push_log(
                at,
                LogLevel::Warn,
                format!(
                    "{dropped_count} pending shares dropped · {}",
                    last_drop_reason.unwrap_or("unrecoverable")
                ),
            );
        }
        self.touch(at);
        actions
    }

    pub(crate) fn on_client_respawn(&mut self, at: u64) {
        self.next_job = None;
        self.retired_job = None;
        self.next_artifact_generation = 0;
        self.client_ready = false;
        self.snapshot.connection = ConnectionState::Connecting;
        self.snapshot.session_id = None;
        self.snapshot.capabilities.clear();
        self.snapshot.server_offset_ms = None;
        self.snapshot.rtt_ms = None;
        self.snapshot.reconnecting = true;
        self.stop_worker("connection reset", at);
        self.touch(at);
    }

    pub(crate) fn on_client_closed(&mut self, at: u64) {
        self.next_job = None;
        self.retired_job = None;
        self.next_artifact_generation = 0;
        self.client_ready = false;
        self.snapshot.connection = ConnectionState::Closed;
        self.snapshot.reconnecting = false;
        self.snapshot.connected_since = None;
        self.stop_worker("connection closed", at);
        self.touch(at);
    }

    fn stop_worker(&mut self, reason: &str, at: u64) {
        self.hashrate_baseline = None;
        self.worker_active = false;
        if matches!(
            self.snapshot.worker.state,
            MiningRunState::Running | MiningRunState::Starting
        ) {
            self.snapshot.worker.state = MiningRunState::Stopped;
            self.snapshot.worker.stop_reason = Some(reason.to_string());
        }
        self.touch(at);
    }

    pub(crate) fn on_client_event(&mut self, event: Event, at: u64) -> Vec<Action> {
        match event {
            Event::State(state) => self.on_state(state, at),
            Event::Welcome(welcome) => {
                self.snapshot.session_id = Some(welcome.session_id);
                self.snapshot.capabilities = welcome.capabilities;
                self.touch(at);
                Vec::new()
            }
            Event::Epoch(epoch) => {
                self.snapshot.epoch = Some(EpochView {
                    epoch: epoch.epoch,
                    phase: epoch.phase.clone(),
                    starts_at: epoch.starts_at,
                    ends_at: epoch.ends_at,
                });
                let mut actions = Vec::new();
                if epoch.phase != "mining" {
                    self.stop_worker("phase", at);
                    actions.push(Action::StopWorker);
                } else if self.job.is_some() && !self.worker_active {
                    actions.extend(self.retry_scorer(at));
                }
                if self
                    .job
                    .as_ref()
                    .is_some_and(|job| job.epoch != epoch.epoch)
                {
                    actions.extend(self.clear_job("epoch_changed", at));
                } else if self
                    .next_job
                    .as_ref()
                    .is_some_and(|job| job.epoch != epoch.epoch)
                {
                    self.next_job = None;
                    self.next_artifact_generation = 0;
                }
                self.touch(at);
                actions
            }
            Event::JobCancel(cancel) => {
                let active = self
                    .job
                    .as_ref()
                    .is_some_and(|job| job.job_id == cancel.job_id);
                let successor = self
                    .next_job
                    .as_ref()
                    .is_some_and(|job| job.job_id == cancel.job_id);
                let retired = self
                    .retired_job
                    .as_ref()
                    .is_some_and(|job| job.job_id == cancel.job_id);
                if active {
                    self.clear_job("job_cancelled", at)
                } else if retired {
                    self.retired_job = None;
                    self.snapshot.push_log(
                        at,
                        LogLevel::Info,
                        format!(
                            "retired job {} cancelled · its candidates stop submitting",
                            cancel.job_id
                        ),
                    );
                    self.touch(at);
                    Vec::new()
                } else if successor {
                    self.next_job = None;
                    self.next_artifact_generation = 0;
                    self.snapshot.push_log(
                        at,
                        LogLevel::Info,
                        format!(
                            "successor {} cancelled · the active job keeps mining",
                            cancel.job_id
                        ),
                    );
                    self.touch(at);
                    Vec::new()
                } else {
                    Vec::new()
                }
            }
            Event::Difficulty(_) => {
                self.touch(at);
                Vec::new()
            }
            Event::Credit(credit) => {
                self.snapshot.credit = Some(CreditView {
                    epoch: credit.epoch,
                    accepted_shares: credit.accepted_shares,
                    credited_score: credit.credited_score,
                    pending_score: credit.pending_score,
                });
                self.touch(at);
                Vec::new()
            }
            Event::Verdict(verdict) => self.apply_verdict(verdict, at),
            Event::Stats(_) => Vec::new(),
            Event::Latency { rtt_ms, offset_ms } => {
                self.snapshot.rtt_ms = Some(rtt_ms);
                self.snapshot.server_offset_ms = Some(offset_ms.round() as i64);
                self.touch(at);
                Vec::new()
            }
            Event::Error(error) => {
                self.push_error(error_view(&error, at));
                self.touch(at);
                Vec::new()
            }
            Event::ShareDropped { share_id, reason } => {
                let position = self
                    .pending_records
                    .iter()
                    .position(|candidate| candidate == &share_id);
                if let Some(position) = position {
                    self.pending_records.remove(position);
                    if let Some(store) = &self.store {
                        let _ = store.remove(share_id.as_str());
                    }
                    self.snapshot.shares.inflight = self.snapshot.shares.inflight.saturating_sub(1);
                    self.snapshot.shares.stale += 1;
                    self.snapshot.shares.queued = self.pending_records.len() as u64;
                    let first_reason =
                        self.snapshot.shares.last_drop_reason.as_deref() != Some(reason.as_str());
                    self.snapshot.shares.last_drop_reason = Some(reason.clone());
                    if first_reason || self.snapshot.shares.stale.is_multiple_of(1000) {
                        self.snapshot.push_log(
                            at,
                            LogLevel::Warn,
                            format!(
                                "share {share_id} dropped locally · {reason} · {} stale",
                                self.snapshot.shares.stale
                            ),
                        );
                    }
                    self.touch(at);
                }
                Vec::new()
            }
            Event::Closed { retryable } => {
                self.snapshot.connection = ConnectionState::Closed;
                self.snapshot.reconnecting = retryable;
                self.snapshot.connected_since = None;
                if !retryable {
                    self.stop_worker("connection closed", at);
                }
                self.touch(at);
                Vec::new()
            }
            Event::Job(_) => Vec::new(),
        }
    }

    fn on_state(&mut self, state: ConnectionState, at: u64) -> Vec<Action> {
        if self.snapshot.connection != state {
            let level = if state == ConnectionState::Closed {
                LogLevel::Warn
            } else {
                LogLevel::Info
            };
            self.snapshot
                .push_log(at, level, format!("connection {}", state_label(state)));
        }
        self.client_ready = matches!(state, ConnectionState::Ready | ConnectionState::Unassigned);
        self.snapshot.connection = state;
        if state == ConnectionState::Closed {
            self.snapshot.connected_since = None;
            self.snapshot.reconnecting = false;
        } else if self.snapshot.connected_since.is_none()
            && matches!(state, ConnectionState::Ready | ConnectionState::Unassigned)
        {
            self.snapshot.connected_since = Some(at);
        }
        let mut actions = Vec::new();
        match state {
            ConnectionState::Degraded => {
                self.stop_worker("connection degraded", at);
                actions.push(Action::StopWorker);
            }
            ConnectionState::Closed => {
                self.stop_worker("connection closed", at);
                actions.push(Action::StopWorker);
            }
            ConnectionState::Ready => actions.extend(self.retry_scorer(at)),
            _ => {}
        }
        self.touch(at);
        actions
    }

    pub(crate) fn begin_job(&mut self, job: &gpp_core::Job, at: u64) -> Vec<Action> {
        let root = job.parent.tick == 0 && job.parent.index == 0xffff_ffff;
        let parent_shift = match job.parent.shift {
            Some(shift) if shift <= MAX_PARENT_SHIFT && (!root || shift == 0) => Some(shift),
            None if root => Some(0),
            _ => None,
        };
        let generation = self.next_generation();
        self.last_fetch_generation = generation;

        if self
            .job
            .as_ref()
            .is_some_and(|active| active.job_id != job.job_id)
        {
            // Warm path: the active worker keeps mining while the successor's
            // artifact is fetched and verified.
            if self
                .next_job
                .as_ref()
                .is_some_and(|next| next.job_id == job.job_id)
            {
                // Redelivery of the successor already being prepared.
                self.last_fetch_generation = self.next_artifact_generation;
                return Vec::new();
            }
            self.next_job = Some(ActiveJob::from_job(job, parent_shift));
            self.next_artifact_generation = generation;
            self.snapshot.push_log(
                at,
                LogLevel::Info,
                format!(
                    "job {} queued · epoch {} · active job keeps mining until the artifact verifies",
                    job.job_id, job.epoch
                ),
            );
            self.touch(at);
            return Vec::new();
        }

        // Cold path: no active job (first job, or a replay of the active job
        // after a reconnect). Install now and fetch the artifact.
        self.next_job = None;
        self.retired_job = None;
        self.next_artifact_generation = 0;
        self.job_generation = generation;
        // job.nonce.min/max are the provider's mutation-budget (K) bounds, not
        // a search range. The numeric hint is local and must sweep the full
        // u64 space; otherwise a 1024-nonce GPU batch is clipped to 256.
        self.next_nonce = Some(0);
        self.hashrate_baseline = None;
        self.worker_active = false;

        let active = ActiveJob::from_job(job, parent_shift);
        let job_view = active.view();
        let ann_view = active.ann_view();
        self.job = Some(active);
        self.snapshot.push_log(
            at,
            LogLevel::Info,
            format!(
                "job {} · epoch {} · anchor {}",
                job.job_id, job.epoch, job.anchor.tick
            ),
        );
        self.snapshot.job = Some(job_view);
        self.snapshot.artifact = ArtifactView {
            state: ArtifactState::Fetching,
            ..ArtifactView::empty()
        };
        self.snapshot.scorer = ScorerView::empty(self.device);
        self.snapshot.scorer.library_path = self
            .library_paths
            .first()
            .map(|path| path.display().to_string());
        self.snapshot.worker = WorkerView::empty();
        self.snapshot.shares.inflight = 0;
        self.snapshot.shares.queued = self.pending_records.len() as u64;
        self.snapshot.shares.queue_full = false;
        self.snapshot.ann = ann_view;
        self.touch(at);
        vec![Action::StopWorker]
    }

    pub(crate) fn apply_artifact(
        &mut self,
        generation: u64,
        at: u64,
        result: Result<(gpp_core::TaskArtifact, bool), ArtifactFailure>,
    ) -> Vec<Action> {
        if generation != self.job_generation {
            if self.next_job.is_some() && generation == self.next_artifact_generation {
                return self.apply_successor_artifact(generation, at, result);
            }
            // A stale successor generation (replaced or cancelled) is
            // discarded without touching the active job.
            return Vec::new();
        }
        let (artifact, from_cache) = match result {
            Ok(value) => value,
            Err(failure) => {
                let view = failure.view(at);
                if failure.fatal {
                    return self.drop_unusable_job(view, failure.from_cache, at);
                }
                self.push_error(view.clone());
                self.snapshot.artifact = ArtifactView {
                    state: ArtifactState::Error,
                    from_cache: failure.from_cache,
                    error: Some(view.clone()),
                    ..ArtifactView::empty()
                };
                self.snapshot.worker = WorkerView {
                    state: MiningRunState::Error,
                    error: Some(view),
                    ..WorkerView::empty()
                };
                self.touch(at);
                return Vec::new();
            }
        };

        let shift_limit = artifact.shift_limit;
        if artifact.targets.len() != TASK_WINDOW_WIDTH + shift_limit as usize {
            let error = plain_error(
                "artifact.targets_length",
                format!(
                    "the task carries {} targets but shift limit {} requires {}",
                    artifact.targets.len(),
                    shift_limit,
                    TASK_WINDOW_WIDTH + shift_limit as usize
                ),
                at,
            );
            return self.drop_unusable_job(error, from_cache, at);
        }

        self.snapshot.push_log(
            at,
            LogLevel::Info,
            format!(
                "task verified · {} targets · shift limit {shift_limit}",
                artifact.targets.len()
            ),
        );
        self.snapshot.artifact = ArtifactView {
            state: ArtifactState::Verified,
            from_cache,
            targets_length: Some(artifact.targets.len()),
            shift_limit: Some(shift_limit),
            public_key_available: true,
            error: None,
        };
        let Some(job) = self.job.as_mut() else {
            return Vec::new();
        };
        job.shift_limit = Some(shift_limit);
        job.task = Some(artifact);
        self.touch(at);

        let mining_seed_available = self
            .job
            .as_ref()
            .and_then(|job| job.task.as_ref())
            .is_some_and(|task| task.mining_seed.is_some());
        if !mining_seed_available {
            let error = plain_error(
                "artifact.missing_seed",
                "the task artifact did not include the epoch mining seed (spectrumDigest)",
                at,
            );
            self.push_error(error.clone());
            self.snapshot.worker = WorkerView {
                state: MiningRunState::Error,
                stop_reason: Some("epoch mining seed unavailable".into()),
                error: Some(error),
                ..WorkerView::empty()
            };
            self.touch(at);
            return Vec::new();
        }

        let Some(job) = self.job.as_ref() else {
            return Vec::new();
        };
        let Some(parent_shift) = job.parent_shift else {
            let error = plain_error(
                "mining.parent_shift",
                "the job parent shift is missing or invalid (root shift is 0; non-root jobs must send parent.shift)",
                at,
            );
            self.push_error(error.clone());
            self.snapshot.worker = WorkerView {
                state: MiningRunState::Error,
                stop_reason: Some("parent shift unavailable".into()),
                error: Some(error),
                ..WorkerView::empty()
            };
            self.touch(at);
            return Vec::new();
        };
        if parent_shift > shift_limit {
            let error = plain_error(
                "mining.parent_shift",
                format!(
                    "the parent shift {parent_shift} exceeds the task shift limit {shift_limit}"
                ),
                at,
            );
            self.push_error(error.clone());
            self.snapshot.worker = WorkerView {
                state: MiningRunState::Error,
                stop_reason: Some("parent shift exceeds the task shift limit".into()),
                error: Some(error),
                ..WorkerView::empty()
            };
            self.touch(at);
            return Vec::new();
        }
        if job.deadline <= at {
            self.snapshot.worker = WorkerView {
                state: MiningRunState::Stopped,
                stop_reason: Some("job deadline passed".into()),
                ..WorkerView::empty()
            };
            self.touch(at);
            return Vec::new();
        }
        let nonce_ok = self.next_nonce.is_some();
        if !nonce_ok {
            let error = plain_error(
                "mining.nonce_range",
                "the job nonce range is missing or invalid",
                at,
            );
            self.push_error(error.clone());
            self.snapshot.worker = WorkerView {
                state: MiningRunState::Error,
                stop_reason: Some("invalid job nonce range".into()),
                error: Some(error),
                ..WorkerView::empty()
            };
            self.touch(at);
            return Vec::new();
        }
        self.retry_scorer(at)
    }

    /// Applies a verified successor artifact: stop the active worker, install
    /// the successor and start its worker (warm switch). A failure or a stale
    /// generation discards only the successor; the active job keeps mining.
    fn apply_successor_artifact(
        &mut self,
        generation: u64,
        at: u64,
        result: Result<(gpp_core::TaskArtifact, bool), ArtifactFailure>,
    ) -> Vec<Action> {
        let Some(mut next) = self.next_job.take() else {
            return Vec::new();
        };
        self.next_artifact_generation = 0;
        if self.job.is_none() {
            // The active job disappeared (cancel/epoch) while the successor
            // artifact was in flight; there is nothing to switch from.
            self.touch(at);
            return Vec::new();
        }
        let (artifact, from_cache) = match result {
            Ok(value) => value,
            Err(failure) => {
                let view = failure.view(at);
                self.snapshot.push_log(
                    at,
                    LogLevel::Warn,
                    format!(
                        "successor {} discarded · {} · {}",
                        next.job_id, failure.code, failure.message
                    ),
                );
                self.push_error(view);
                self.touch(at);
                return Vec::new();
            }
        };
        if let Some(error) = successor_artifact_problem(&next, &artifact, at) {
            self.snapshot.push_log(
                at,
                LogLevel::Warn,
                format!(
                    "successor {} discarded · {} · {}",
                    next.job_id, error.code, error.message
                ),
            );
            self.push_error(error);
            self.touch(at);
            return Vec::new();
        }
        let shift_limit = artifact.shift_limit;
        let targets_length = artifact.targets.len();
        next.task = Some(artifact);
        next.shift_limit = Some(shift_limit);
        let job_view = next.view();
        let ann_view = next.ann_view();
        let job_id = next.job_id.clone();
        // Retire the job being replaced instead of discarding it: its batch may
        // still be in flight and may submit until its deadline.
        self.retired_job = self.job.take().filter(|job| job.deadline > at);
        self.job = Some(next);
        self.job_generation = generation;
        self.next_nonce = Some(0);
        self.worker_active = false;
        self.hashrate_baseline = None;
        self.snapshot.push_log(
            at,
            LogLevel::Info,
            format!(
                "warm switch · job {job_id} · {targets_length} targets · shift limit {shift_limit}"
            ),
        );
        self.snapshot.job = Some(job_view);
        self.snapshot.artifact = ArtifactView {
            state: ArtifactState::Verified,
            from_cache,
            targets_length: Some(targets_length),
            shift_limit: Some(shift_limit),
            public_key_available: true,
            error: None,
        };
        self.snapshot.ann = ann_view;
        self.snapshot.scorer = ScorerView::empty(self.device);
        self.snapshot.scorer.library_path = self
            .library_paths
            .first()
            .map(|path| path.display().to_string());
        self.snapshot.worker = WorkerView::empty();
        self.snapshot.shares.queued = self.pending_records.len() as u64;
        self.snapshot.shares.queue_full = false;
        self.touch(at);
        let mut actions = vec![Action::StopWorker];
        actions.extend(self.retry_scorer(at));
        actions
    }

    fn drop_unusable_job(&mut self, error: ErrorView, from_cache: bool, at: u64) -> Vec<Action> {
        self.push_error(error.clone());
        self.job = None;
        self.next_job = None;
        self.retired_job = None;
        self.next_artifact_generation = 0;
        self.job_generation = self.next_generation();
        self.next_nonce = None;
        self.worker_active = false;
        self.snapshot.job = None;
        self.snapshot.artifact = ArtifactView {
            state: ArtifactState::Error,
            from_cache,
            error: Some(error.clone()),
            ..ArtifactView::empty()
        };
        self.snapshot.ann = AnnView::empty();
        self.snapshot.worker = WorkerView {
            state: MiningRunState::Error,
            stop_reason: Some("artifact rejected".into()),
            error: Some(error),
            ..WorkerView::empty()
        };
        self.touch(at);
        vec![Action::StopWorker]
    }

    pub(crate) fn clear_job(&mut self, reason: &str, at: u64) -> Vec<Action> {
        self.job = None;
        self.next_job = None;
        self.retired_job = None;
        self.next_artifact_generation = 0;
        self.job_generation = self.next_generation();
        self.next_nonce = None;
        self.worker_active = false;
        self.hashrate_baseline = None;
        self.snapshot.job = None;
        self.snapshot.artifact = ArtifactView::empty();
        self.snapshot.scorer = ScorerView::empty(self.device);
        self.snapshot.worker = WorkerView::empty();
        self.snapshot.ann = AnnView::empty();
        self.touch(at);
        let _ = reason;
        vec![Action::StopWorker]
    }

    fn retry_scorer(&mut self, at: u64) -> Vec<Action> {
        if self.stopped || !self.started || self.paused || !self.client_ready {
            return Vec::new();
        }
        if self
            .snapshot
            .epoch
            .as_ref()
            .is_some_and(|epoch| epoch.phase != "mining")
        {
            return Vec::new();
        }
        let Some(job) = self.job.as_ref() else {
            return Vec::new();
        };
        if job.deadline <= at {
            return Vec::new();
        }
        let Some(shift_limit) = job.shift_limit else {
            return Vec::new();
        };
        let Some(parent_shift) = job.parent_shift else {
            return Vec::new();
        };
        let Some(task) = job.task.as_ref() else {
            return Vec::new();
        };
        let Some(mining_seed) = task.mining_seed else {
            return Vec::new();
        };
        let Some(next_nonce) = self.next_nonce else {
            return Vec::new();
        };
        let nonce_max = u64::MAX;
        let Ok(threshold) = job.pool_threshold.parse::<u64>() else {
            let error = plain_error(
                "mining.threshold",
                format!(
                    "the job pool threshold {:?} is not an unsigned integer",
                    job.pool_threshold
                ),
                at,
            );
            self.push_error(error.clone());
            self.snapshot.worker = WorkerView {
                state: MiningRunState::Error,
                stop_reason: Some("invalid pool threshold".into()),
                error: Some(error),
                ..WorkerView::empty()
            };
            return Vec::new();
        };
        let public_key = task.public_key.unwrap_or(job.seed);
        let scorer_task = ScorerTask {
            library_paths: self.library_paths.clone(),
            device: self.device,
            threads: self.threads,
            job_id: job.job_id.clone(),
            mining_seed,
            targets: task.targets.clone(),
            shift_limit,
            parent_ann: job.parent_ann.clone(),
            parent_shift,
            parent_is_root: job.parent_is_root,
            public_key,
            anchor_digest: job.anchor_digest,
            threshold,
            nonce_min: next_nonce,
            nonce_max,
            walk: job.walk.clone(),
            k_min: job.k_min,
            k_max: job.k_max,
            progress_interval: PROGRESS_INTERVAL,
        };
        self.worker_active = true;
        self.hashrate_baseline = None;
        self.snapshot.worker = WorkerView {
            state: MiningRunState::Starting,
            ..WorkerView::empty()
        };
        self.snapshot.scorer.state = ScorerState::Loading;
        self.touch(at);
        vec![Action::StartWorker(Box::new(scorer_task))]
    }

    pub(crate) fn on_worker_event(&mut self, event: ScorerEvent, at: u64) -> Vec<Action> {
        match event {
            ScorerEvent::Initializing => {
                self.snapshot.scorer.state = ScorerState::Loading;
                self.touch(at);
                Vec::new()
            }
            ScorerEvent::Ready {
                version,
                library_path,
                abi_version,
                backend,
                feature_mask,
                device,
                capabilities,
            } => {
                self.snapshot.push_log(
                    at,
                    LogLevel::Info,
                    format!("scorer ready · {backend} · ABI {abi_version} · {version}"),
                );
                self.snapshot.scorer = ScorerView {
                    state: ScorerState::Ready,
                    version: Some(version),
                    library_path: Some(library_path),
                    abi_version: Some(abi_version),
                    backend: Some(backend),
                    feature_mask,
                    device,
                    capabilities,
                    error: None,
                };
                self.snapshot.worker.state = MiningRunState::Running;
                self.snapshot.worker.error = None;
                self.touch(at);
                Vec::new()
            }
            ScorerEvent::Unavailable { code, message } => {
                let error = plain_error(&code, message, at);
                self.push_error(error.clone());
                self.snapshot.scorer = ScorerView {
                    state: ScorerState::Unavailable,
                    library_path: self
                        .library_paths
                        .first()
                        .map(|path| path.display().to_string()),
                    device: self.device,
                    error: Some(error.clone()),
                    ..ScorerView::empty(self.device)
                };
                self.snapshot.worker = WorkerView {
                    state: MiningRunState::Error,
                    stop_reason: Some("scorer unavailable".into()),
                    error: Some(error),
                    ..WorkerView::empty()
                };
                self.worker_active = false;
                self.touch(at);
                Vec::new()
            }
            ScorerEvent::Progress {
                attempts,
                elapsed_ms,
                best,
                candidates,
                rejected,
                last_rejection,
                next_nonce,
            } => {
                if let Some(next) = next_nonce {
                    self.next_nonce = Some(next);
                }
                let reason = last_rejection
                    .map(CandidateRejection::as_str)
                    .filter(|_| rejected > 0)
                    .map(str::to_owned);
                if let Some(reason) = &reason
                    && self.snapshot.worker.last_rejection.as_deref() != Some(reason.as_str())
                {
                    self.snapshot.push_log(
                        at,
                        LogLevel::Info,
                        format!(
                            "candidates {candidates} · rejected {rejected} · last reason {reason}"
                        ),
                    );
                }
                self.snapshot.worker = WorkerView {
                    state: MiningRunState::Running,
                    attempts,
                    elapsed_ms,
                    attempts_per_second: rate(attempts, elapsed_ms),
                    candidates,
                    rejected,
                    last_rejection: reason,
                    best,
                    error: None,
                    stop_reason: None,
                };
                self.touch(at);
                Vec::new()
            }
            ScorerEvent::Candidate(candidate) => self.submit_candidate(candidate, at),
            ScorerEvent::Fatal { code, message } => {
                let error = plain_error(&code, message, at);
                self.push_error(error.clone());
                self.snapshot.worker.state = MiningRunState::Error;
                self.snapshot.worker.stop_reason = Some("scorer failure".into());
                self.snapshot.worker.error = Some(error);
                self.worker_active = false;
                self.touch(at);
                Vec::new()
            }
            ScorerEvent::Stopped {
                attempts,
                elapsed_ms,
                next_nonce,
            } => {
                self.next_nonce = next_nonce;
                self.worker_active = false;
                self.hashrate_baseline = None;
                let state = if self.snapshot.worker.state == MiningRunState::Error {
                    MiningRunState::Error
                } else {
                    MiningRunState::Stopped
                };
                self.snapshot.worker.state = state;
                self.snapshot.worker.attempts = attempts;
                self.snapshot.worker.elapsed_ms = elapsed_ms;
                self.snapshot.worker.attempts_per_second = rate(attempts, elapsed_ms);
                if self.snapshot.worker.stop_reason.is_none() {
                    self.snapshot.worker.stop_reason = Some("nonce range exhausted".into());
                }
                self.touch(at);
                Vec::new()
            }
        }
    }

    fn submit_candidate(&mut self, candidate: ScoredCandidate, at: u64) -> Vec<Action> {
        if self.stopped || !self.started || self.paused || !self.client_ready {
            return Vec::new();
        }
        // The GPU walks one job at a time, but a batch can finish while the
        // pool is preparing the successor, or after a warm switch left it
        // walking the retired job. Accept the active job, a successor already
        // issued by the pool, and the retired job until its deadline.
        let job = self
            .job
            .as_ref()
            .filter(|job| job.job_id == candidate.job_id)
            .or_else(|| {
                self.next_job
                    .as_ref()
                    .filter(|job| job.job_id == candidate.job_id)
            })
            .or_else(|| {
                self.retired_job
                    .as_ref()
                    .filter(|job| job.job_id == candidate.job_id)
            });
        let Some(job) = job else {
            // The candidate was walked against another job's artifact and
            // anchor. Submitting it under the active job id would make the
            // pool re-score the solution against the wrong task and reject it.
            self.drop_candidate("stale_job", at);
            return Vec::new();
        };
        let share_interval_ms = std::env::var("GLYPH_SHARE_INTERVAL_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        if share_interval_ms > 0 {
            if self.last_share_at == 0 {
                // Stagger the first share across workers so a fleet restart does
                // not submit every lane at the same instant.
                let jitter = (u64::from(std::process::id()) * 2_654_435_761) % share_interval_ms;
                self.last_share_at = at.saturating_sub(share_interval_ms).saturating_add(jitter);
            }
            if at.saturating_sub(self.last_share_at) < share_interval_ms {
                self.drop_candidate("rate_limited", at);
                return Vec::new();
            }
        }
        if job.deadline <= at {
            // The grace window closed; stop retaining the retired job.
            if self
                .retired_job
                .as_ref()
                .is_some_and(|job| job.deadline <= at)
            {
                self.retired_job = None;
            }
            self.drop_candidate("deadline", at);
            return Vec::new();
        }
        self.last_share_at = at;
        let job_id = job.job_id.clone();
        let share = gpp_core::Share {
            job_id: job_id.clone(),
            solution: candidate.solution,
            nonce: candidate.nonce.clone(),
            score: candidate.score.to_string(),
            shift: candidate.shift,
            ranking: candidate.ranking.clone(),
            parent_error: candidate.parent_error.to_string(),
            parent_shift: candidate.parent_shift,
        };

        let share_id = gpp_core::new_uuid_v7();
        let message_id = gpp_core::new_ulid();
        if let Some(store) = &self.store {
            let record = PendingShareRecord {
                share_id: share_id.clone(),
                message_id: message_id.clone(),
                job_id: job_id.clone(),
                nonce: candidate.nonce.clone(),
                solution: base64::engine::general_purpose::STANDARD.encode(candidate.solution),
                ts: at,
                attempts: 0,
                score: candidate.score.to_string(),
                shift: candidate.shift,
                ranking: candidate.ranking.clone(),
                parent_error: candidate.parent_error,
                parent_shift: candidate.parent_shift,
            };
            if let Err(error) = store.put(record) {
                self.push_error(plain_error(
                    "mining.queue_persist",
                    format!("cannot persist the pending share: {error}"),
                    at,
                ));
                // Never send a share that is not durable.
                return Vec::new();
            }
        }
        self.submitted_shares.insert(share_id.clone());
        self.pending_records.push_back(share_id.clone());
        self.snapshot.shares.queued = self.pending_records.len() as u64;

        // A share is an internal queue event, not a user-facing milestone. The
        // summary carries the counters; only periodic samples reach the log.
        if self.snapshot.shares.submitted.is_multiple_of(100) {
            self.snapshot.push_log(
                at,
                LogLevel::Info,
                format!(
                    "share {} queued · score {} · shift {}/168",
                    share_id, share.score, share.shift
                ),
            );
        }
        self.snapshot.shares.submitted += 1;
        self.snapshot.shares.inflight += 1;
        self.touch(at);
        vec![Action::Client(Command::SubmitShare {
            share_id,
            message_id,
            share,
        })]
    }

    /// A candidate the engine refuses to turn into a share. Counted and
    /// surfaced so a silent GPU batch cannot look like an idle worker.
    fn drop_candidate(&mut self, reason: &str, at: u64) {
        self.snapshot.shares.dropped += 1;
        if self.snapshot.shares.last_drop_reason.as_deref() != Some(reason) {
            self.snapshot.shares.last_drop_reason = Some(reason.to_string());
            self.snapshot
                .push_log(at, LogLevel::Warn, format!("candidate dropped · {reason}"));
        }
        self.touch(at);
    }

    pub(crate) fn note_queue_full(&mut self, at: u64) {
        self.snapshot.shares.submitted = self.snapshot.shares.submitted.saturating_sub(1);
        self.snapshot.shares.inflight = self.snapshot.shares.inflight.saturating_sub(1);
        if let Some(share_id) = self.pending_records.pop_back()
            && let Some(store) = &self.store
        {
            let _ = store.remove(&share_id);
        }
        self.snapshot.shares.queued = self.pending_records.len() as u64;
        if !self.snapshot.shares.queue_full {
            self.push_error(plain_error(
                "pool.queue_full",
                "the pending share queue is full",
                at,
            ));
        }
        self.snapshot.shares.queue_full = true;
        self.stop_worker("queue full — submission paused", at);
    }

    fn apply_verdict(&mut self, verdict: gpp_core::Verdict, at: u64) -> Vec<Action> {
        // Provider-final verdicts are polled per user, so every lane sees the
        // whole rig's stream. A worker may only count a provider result for a
        // share it actually submitted; otherwise each lane would count the
        // same accepted share and the dashboard would multiply the total.
        if verdict.stage == "provider"
            && !self.submitted_shares.contains(&verdict.share_id)
            && !self.verdicts.contains_key(&verdict.share_id)
        {
            return Vec::new();
        }
        if self
            .verdicts
            .get(&verdict.share_id)
            .is_some_and(|previous| previous.final_)
        {
            return Vec::new();
        }
        let final_ = verdict.final_;
        self.snapshot.push_log(
            at,
            if verdict.status == "accepted" {
                LogLevel::Info
            } else {
                LogLevel::Warn
            },
            format!(
                "verdict {} · {} · {}{}",
                verdict.share_id,
                verdict.status,
                verdict.stage,
                verdict
                    .reason_code
                    .as_ref()
                    .map(|reason| format!(" · {reason}"))
                    .unwrap_or_default()
            ),
        );
        let was_queue_full = self.snapshot.shares.queue_full;
        let view = VerdictView {
            at,
            share_id: verdict.share_id.clone(),
            status: verdict.status,
            stage: verdict.stage,
            final_: verdict.final_,
            reason_code: verdict.reason_code,
            score: verdict.score,
            credit: verdict.credit,
        };
        if self
            .verdicts
            .insert(verdict.share_id.clone(), view.clone())
            .is_none()
        {
            self.verdict_order.push_back(verdict.share_id.clone());
        }
        while self.verdict_order.len() > MAX_VERDICT_TRACKING {
            if let Some(oldest) = self.verdict_order.pop_front() {
                self.verdicts.remove(&oldest);
            }
        }

        let (mut _accepted, mut _rejected, mut stale, mut provider_pending) = (0, 0, 0, 0);
        for entry in self.verdicts.values() {
            if !entry.final_ {
                if entry.status == "accepted" {
                    provider_pending += 1;
                }
            } else if entry.status == "accepted" {
                _accepted += 1;
            } else if entry.status == "rejected" {
                _rejected += 1;
            } else {
                stale += 1;
            }
        }

        if verdict.final_ {
            let position = self
                .pending_records
                .iter()
                .position(|share_id| share_id == &verdict.share_id);
            if let Some(position) = position
                && let Some(share_id) = self.pending_records.remove(position)
                && let Some(store) = &self.store
            {
                let _ = store.remove(share_id.as_str());
            }
        }

        if final_ {
            if view.status == "accepted" {
                self.share_totals.accepted = self.share_totals.accepted.saturating_add(1);
            } else if view.status == "rejected" {
                self.share_totals.rejected = self.share_totals.rejected.saturating_add(1);
            }
            if let Some(store) = &self.store {
                let _ = store.update_totals(self.share_totals);
            }
        }

        let mut verdicts = self.snapshot.shares.verdicts.clone();
        verdicts.insert(0, view.clone());
        verdicts.truncate(MAX_VERDICTS);
        let inflight = if final_ {
            self.snapshot.shares.inflight.saturating_sub(1)
        } else {
            self.snapshot.shares.inflight
        };
        self.snapshot.shares = SharesView {
            submitted: self.snapshot.shares.submitted,
            inflight,
            queued: self.pending_records.len() as u64,
            accepted: self.share_totals.accepted,
            rejected: self.share_totals.rejected,
            stale,
            provider_pending,
            duplicates: self.snapshot.shares.duplicates + u64::from(verdict.duplicate),
            dropped: self.snapshot.shares.dropped,
            last_drop_reason: self.snapshot.shares.last_drop_reason.clone(),
            queue_full: false,
            verdicts,
            last_verdict: Some(view),
        };
        self.touch(at);
        if was_queue_full && !self.paused {
            self.retry_scorer(at)
        } else {
            Vec::new()
        }
    }

    pub(crate) fn deadline_ms(&self, at: u64) -> Option<u64> {
        if !self.worker_active {
            return None;
        }
        self.job.as_ref().map(|job| job.deadline.saturating_sub(at))
    }

    pub(crate) fn on_deadline(&mut self, at: u64) -> Vec<Action> {
        if self
            .retired_job
            .as_ref()
            .is_some_and(|job| job.deadline <= at)
        {
            self.retired_job = None;
        }
        let expired = self.job.as_ref().is_some_and(|job| job.deadline <= at);
        if !expired {
            return Vec::new();
        }
        if !self.worker_active {
            return Vec::new();
        }
        self.stop_worker("deadline", at);
        vec![Action::StopWorker]
    }

    /// Advisory diagnostics for the current tick. Source values come from the
    /// live snapshot; a field whose source is absent stays `None` instead of a
    /// fabricated zero.
    fn miner_details(&self, at: u64) -> gpp_core::MinerDetails {
        let snapshot = &self.snapshot;
        let job = snapshot.job.as_ref();
        let shares = &snapshot.shares;
        gpp_core::MinerDetails {
            algorithm: job.map(|job| format!("{}/{}", job.algorithm_id, job.algorithm_version)),
            endpoint: Some(snapshot.endpoint.clone()).filter(|endpoint| !endpoint.is_empty()),
            uptime_seconds: snapshot
                .connected_since
                .map(|since| at.saturating_sub(since) / 1_000),
            attempts: Some(snapshot.worker.attempts),
            candidates: Some(snapshot.worker.candidates),
            best_score: snapshot
                .worker
                .best
                .as_ref()
                .map(|best| best.score.to_string()),
            shares: Some(gpp_core::MinerDetailsShares {
                inflight: Some(shares.inflight),
                queued: Some(shares.queued),
                stale: Some(shares.stale),
                duplicates: Some(shares.duplicates),
                provider_pending: Some(shares.provider_pending),
            }),
            job_deadline: job.map(|job| job.deadline),
            phase: snapshot.epoch.as_ref().map(|epoch| epoch.phase.clone()),
            pool_threshold: job.map(|job| job.thresholds.pool.clone()),
            network_threshold: job.map(|job| job.thresholds.network.clone()),
            rtt_ms: snapshot.rtt_ms.map(gpp_core::message::metric_string),
        }
    }

    pub(crate) fn on_hashrate_tick(&mut self, at: u64) -> Option<Command> {
        if self.stopped || !self.started || !self.client_ready {
            return None;
        }
        if !self
            .snapshot
            .capabilities
            .iter()
            .any(|capability| capability == HASHRATE_CAPABILITY)
        {
            return None;
        }
        if self.snapshot.worker.state != MiningRunState::Running {
            let (state, error_code, error_message) = match &self.snapshot.worker.error {
                Some(error) => (
                    "error",
                    Some(error.code.clone()),
                    Some(error.message.clone()),
                ),
                None => ("idle", None, None),
            };
            let display_rate = if matches!(
                self.snapshot.worker.state,
                MiningRunState::Idle | MiningRunState::Starting | MiningRunState::Stopped
            ) {
                self.last_rate.as_deref().unwrap_or("0.0").to_owned()
            } else {
                "0.0".to_owned()
            };
            let devices = self.hardware.devices(self.device, &display_rate);
            self.snapshot.hashrate = Some(crate::view::HashrateView {
                sampled_at: at,
                window_ms: 1_000,
                hashes_per_second: display_rate.clone(),
                devices: devices
                    .iter()
                    .map(crate::view::HashrateDeviceView::from)
                    .collect(),
            });
            self.touch(at);
            return Some(Command::Hashrate(Box::new(gpp_core::Hashrate {
                sampled_at: at,
                window_ms: 1_000,
                hashes_per_second: display_rate,
                devices,
                backend: Some(self.device.as_str().to_owned()),
                threads: Some(self.threads.min(256) as u16),
                job_id: self.snapshot.job.as_ref().map(|job| job.job_id.clone()),
                shares: Some(gpp_core::HashrateShares {
                    submitted: self.snapshot.shares.submitted,
                    accepted: self.snapshot.shares.accepted,
                    rejected: self.snapshot.shares.rejected,
                }),
                state: Some(state.to_owned()),
                error_code,
                error_message,
                details: Some(self.miner_details(at)),
            })));
        }
        let attempts = self.snapshot.worker.attempts;
        match self.hashrate_baseline {
            None => {
                self.hashrate_baseline = Some((attempts, at));
                // Publish a zero sample immediately. Without it a worker still
                // inside its first CUDA batch is invisible to the pool, and a
                // 12-GPU rig shows only the few lanes that already finished.
                let rate = self.last_rate.clone().unwrap_or_else(|| "0.0".to_owned());
                self.hashrate_command(at, &rate, 1_000, "running", None, None)
            }
            Some((baseline_attempts, baseline_at)) => {
                let elapsed = at.saturating_sub(baseline_at);
                let delta = attempts.saturating_sub(baseline_attempts);
                if elapsed < 1000 || delta == 0 {
                    if elapsed >= 1000 {
                        self.hashrate_baseline = Some((attempts, at));
                    }
                    let rate = self.last_rate.clone().unwrap_or_else(|| "0.0".to_owned());
                    return self.hashrate_command(at, &rate, 1_000, "running", None, None);
                }
                let window_ms = elapsed.min(3_600_000);
                let per_second = format!("{:.1}", delta as f64 / (elapsed as f64 / 1000.0));
                self.hashrate_baseline = Some((attempts, at));
                self.last_rate = Some(per_second.clone());
                self.hashrate_command(at, &per_second, window_ms, "running", None, None)
            }
        }
    }

    fn hashrate_command(
        &mut self,
        at: u64,
        hashes_per_second: &str,
        window_ms: u64,
        state: &str,
        error_code: Option<String>,
        error_message: Option<String>,
    ) -> Option<Command> {
        let devices = self.hardware.devices(self.device, hashes_per_second);
        self.snapshot.hashrate = Some(crate::view::HashrateView {
            sampled_at: at,
            window_ms,
            hashes_per_second: hashes_per_second.to_owned(),
            devices: devices
                .iter()
                .map(crate::view::HashrateDeviceView::from)
                .collect(),
        });
        self.touch(at);
        Some(Command::Hashrate(Box::new(gpp_core::Hashrate {
            sampled_at: at,
            window_ms,
            hashes_per_second: hashes_per_second.to_owned(),
            devices,
            backend: Some(self.device.as_str().to_owned()),
            threads: Some(self.threads.min(256) as u16),
            job_id: self.snapshot.job.as_ref().map(|job| job.job_id.clone()),
            shares: Some(gpp_core::HashrateShares {
                submitted: self.snapshot.shares.submitted,
                accepted: self.snapshot.shares.accepted,
                rejected: self.snapshot.shares.rejected,
            }),
            state: Some(state.to_owned()),
            error_code,
            error_message,
            details: Some(self.miner_details(at)),
        })))
    }
}

/// Validation applied to a successor artifact before it may trigger the warm
/// switch. Any failure discards the successor and leaves the active job alone.
fn successor_artifact_problem(
    job: &ActiveJob,
    artifact: &gpp_core::TaskArtifact,
    at: u64,
) -> Option<ErrorView> {
    let shift_limit = artifact.shift_limit;
    if artifact.targets.len() != TASK_WINDOW_WIDTH + shift_limit as usize {
        return Some(plain_error(
            "artifact.targets_length",
            format!(
                "the task carries {} targets but shift limit {} requires {}",
                artifact.targets.len(),
                shift_limit,
                TASK_WINDOW_WIDTH + shift_limit as usize
            ),
            at,
        ));
    }
    if artifact.mining_seed.is_none() {
        return Some(plain_error(
            "artifact.missing_seed",
            "the task artifact did not include the epoch mining seed (spectrumDigest)",
            at,
        ));
    }
    let Some(parent_shift) = job.parent_shift else {
        return Some(plain_error(
            "mining.parent_shift",
            "the job parent shift is missing or invalid (root shift is 0; non-root jobs must send parent.shift)",
            at,
        ));
    };
    if parent_shift > shift_limit {
        return Some(plain_error(
            "mining.parent_shift",
            format!("the parent shift {parent_shift} exceeds the task shift limit {shift_limit}"),
            at,
        ));
    }
    if job.deadline <= at {
        return Some(plain_error(
            "mining.deadline_passed",
            "the successor job deadline passed before its artifact verified",
            at,
        ));
    }
    None
}

fn rate(attempts: u64, elapsed_ms: u64) -> Option<f64> {
    if elapsed_ms == 0 {
        return None;
    }
    Some((attempts as f64 / elapsed_ms as f64 * 10_000.0).round() / 10.0)
}

impl Session {
    pub(crate) fn on_worker_gone(&mut self, at: u64) {
        if self.worker_active {
            self.worker_active = false;
            self.snapshot.worker.state = MiningRunState::Stopped;
            self.snapshot.worker.stop_reason = Some("scorer thread exited".into());
            self.touch(at);
        }
    }
}

/// Bounded snapshot publisher: the newest snapshot always wins, and a slow UI
/// never blocks the engine. A relay thread owns the public `sync_channel` and
/// blocks on it only when the UI has not drained the previous value.
#[derive(Clone)]
pub(crate) struct SnapshotSink {
    latest: Arc<Mutex<Option<MiningSnapshot>>>,
    notify: std_mpsc::SyncSender<()>,
}

impl SnapshotSink {
    pub(crate) fn new(out: std_mpsc::SyncSender<MiningSnapshot>) -> Self {
        let latest: Arc<Mutex<Option<MiningSnapshot>>> = Arc::new(Mutex::new(None));
        let (notify, notify_rx) = std_mpsc::sync_channel::<()>(1);
        let relay_latest = Arc::clone(&latest);
        std::thread::Builder::new()
            .name("mining-snapshots".into())
            .spawn(move || {
                while notify_rx.recv().is_ok() {
                    let snapshot = relay_latest
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take();
                    if let Some(snapshot) = snapshot
                        && out.send(snapshot).is_err()
                    {
                        return;
                    }
                }
            })
            .expect("cannot spawn the snapshot relay thread");
        Self { latest, notify }
    }

    pub(crate) fn publish(&self, snapshot: MiningSnapshot) {
        *self
            .latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(snapshot);
        let _ = self.notify.try_send(());
    }
}

enum Incoming {
    Deadline,
    Hashrate,
    Client(Option<Event>),
    Worker(Option<ScorerEvent>),
    Artifact(Option<ArtifactResult>),
    Command(Option<Option<crate::MiningCommand>>),
}

async fn recv_optional<T>(receiver: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn wait_deadline(deadline_ms: Option<u64>) {
    match deadline_ms {
        Some(0) => {}
        Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
        None => std::future::pending().await,
    }
}

fn state_label(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connecting => "connecting",
        ConnectionState::Handshaking => "handshaking",
        ConnectionState::Ready => "ready",
        ConnectionState::Unassigned => "unassigned",
        ConnectionState::Degraded => "degraded",
        ConnectionState::Closed => "closed",
    }
}

fn platform_name() -> String {
    match std::env::consts::OS {
        "linux" => "linux",
        "windows" => "windows",
        "macos" => "macos",
        _ => "other",
    }
    .to_string()
}

fn arch_name() -> String {
    match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        _ => "other",
    }
    .to_string()
}

struct Engine {
    config: MiningConfig,
    session: Session,
    sink: SnapshotSink,
    client_events: Option<mpsc::Receiver<Event>>,
    client_commands: Option<mpsc::Sender<Command>>,
    worker_events: Option<mpsc::Receiver<ScorerEvent>>,
    worker_stop: Option<Arc<AtomicBool>>,
    artifact_tx: mpsc::Sender<ArtifactResult>,
    artifact_rx: mpsc::Receiver<ArtifactResult>,
}

impl Engine {
    fn new(config: MiningConfig, sink: SnapshotSink) -> Self {
        let session = Session::new(&config, now_ms());
        let (artifact_tx, artifact_rx) = mpsc::channel(4);
        let mut engine = Self {
            config,
            session,
            sink,
            client_events: None,
            client_commands: None,
            worker_events: None,
            worker_stop: None,
            artifact_tx,
            artifact_rx,
        };
        engine.publish();
        if !engine.config.rig_id.trim().is_empty() {
            let accounting = engine.config.accounting_mode.clone();
            engine.spawn_client(accounting);
        }
        engine
    }

    fn publish(&self) {
        self.sink.publish(self.session.snapshot().clone());
    }

    fn spawn_client(&mut self, accounting_mode: Option<String>) {
        let client = gpp_client::spawn(gpp_client::ClientConfig {
            ws_url: self.config.ws_url.clone(),
            rig_id: self.config.rig_id.trim().to_string(),
            lane: self.config.lane,
            accounting_mode,
            client_version: self.config.client_version.clone(),
            platform: platform_name(),
            arch: arch_name(),
        });
        self.client_events = Some(client.events);
        self.client_commands = Some(client.commands);
        self.session.set_client_available(true);
    }

    fn respawn_client(&mut self, accounting_mode: Option<String>) {
        if let Some(commands) = self.client_commands.take() {
            let _ = commands.try_send(Command::Stop);
        }
        self.client_events = None;
        self.session.on_client_respawn(now_ms());
        if self.config.rig_id.trim().is_empty() {
            return;
        }
        self.spawn_client(accounting_mode);
    }

    fn stop_worker(&mut self) {
        if let Some(stop) = self.worker_stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.worker_events = None;
    }

    fn apply_actions(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Client(command) => {
                    let is_share = matches!(&command, Command::SubmitShare { .. });
                    let sender = self.client_commands.clone();
                    match sender {
                        Some(commands) => match commands.try_send(command) {
                            Ok(()) => {}
                            Err(mpsc::error::TrySendError::Full(_)) => {
                                if is_share {
                                    self.session.note_queue_full(now_ms());
                                    self.stop_worker();
                                }
                            }
                            Err(mpsc::error::TrySendError::Closed(_)) => {
                                self.client_events = None;
                                self.client_commands = None;
                                self.session.on_client_closed(now_ms());
                                self.stop_worker();
                            }
                        },
                        None => {
                            if is_share {
                                self.session.note_queue_full(now_ms());
                                self.stop_worker();
                            }
                        }
                    }
                }
                Action::StopWorker => self.stop_worker(),
                Action::StartWorker(task) => {
                    self.stop_worker();
                    let worker = spawn_scorer(*task);
                    self.worker_events = Some(worker.events);
                    self.worker_stop = Some(worker.stop);
                }
                Action::SetMode(mode) => self.respawn_client(mode),
            }
        }
    }

    fn begin_job(&mut self, job: gpp_core::Job, at: u64) {
        let descriptor = TaskDescriptor::from(&job.task);
        let actions = self.session.begin_job(&job, at);
        self.apply_actions(actions);
        let replay = self.session.resubmit_pending(at);
        self.apply_actions(replay);
        let generation = self.session.last_fetch_generation();
        let cache_dir = self.config.cache_dir.clone();
        let sender = self.artifact_tx.clone();
        tokio::spawn(async move {
            let result = fetch_and_decode(&descriptor, cache_dir.as_deref()).await;
            let _ = sender.send(ArtifactResult { generation, result }).await;
        });
    }

    fn handle_command(&mut self, command: crate::MiningCommand, at: u64) -> bool {
        let actions = match command {
            crate::MiningCommand::Start => self.session.start(at),
            crate::MiningCommand::Pause => self.session.pause(at),
            crate::MiningCommand::Resume => self.session.resume(at),
            crate::MiningCommand::Stop => {
                let actions = self.session.stop(at);
                self.apply_actions(actions);
                self.stop_worker();
                if let Some(commands) = &self.client_commands {
                    let _ = commands.try_send(Command::Stop);
                }
                return false;
            }
            crate::MiningCommand::Reconnect => self.session.reconnect(at),
            crate::MiningCommand::Refresh => self.session.refresh(at),
            crate::MiningCommand::SetMode(mode) => self.session.set_mode(mode, at),
        };
        self.apply_actions(actions);
        true
    }

    async fn run_loop(&mut self, mut commands: mpsc::Receiver<Option<crate::MiningCommand>>) {
        let mut hashrate = tokio::time::interval(HASHRATE_INTERVAL);
        hashrate.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let at = now_ms();
            let deadline = self.session.deadline_ms(at);
            let mut client_events = self.client_events.take();
            let mut worker_events = self.worker_events.take();
            let incoming = tokio::select! {
                _ = wait_deadline(deadline) => Incoming::Deadline,
                _ = hashrate.tick() => Incoming::Hashrate,
                event = recv_optional(&mut client_events) => Incoming::Client(event),
                event = recv_optional(&mut worker_events) => Incoming::Worker(event),
                result = self.artifact_rx.recv() => Incoming::Artifact(result),
                command = commands.recv() => Incoming::Command(command),
            };
            self.client_events = client_events;
            self.worker_events = worker_events;

            match incoming {
                Incoming::Deadline => {
                    let actions = self.session.on_deadline(now_ms());
                    self.apply_actions(actions);
                }
                Incoming::Hashrate => {
                    if let Some(command) = self.session.on_hashrate_tick(now_ms())
                        && let Some(commands) = &self.client_commands
                    {
                        let _ = commands.try_send(command);
                    }
                }
                Incoming::Client(Some(Event::Job(job))) => {
                    self.begin_job(*job, now_ms());
                }
                Incoming::Client(Some(event)) => {
                    let actions = self.session.on_client_event(event, now_ms());
                    self.apply_actions(actions);
                }
                Incoming::Client(None) => {
                    self.client_events = None;
                    self.client_commands = None;
                    self.session.on_client_closed(now_ms());
                    self.stop_worker();
                }
                Incoming::Worker(Some(event)) => {
                    let actions = self.session.on_worker_event(event, now_ms());
                    self.apply_actions(actions);
                }
                Incoming::Worker(None) => {
                    self.worker_events = None;
                    self.worker_stop = None;
                    self.session.on_worker_gone(now_ms());
                }
                Incoming::Artifact(Some(result)) => {
                    let actions =
                        self.session
                            .apply_artifact(result.generation, now_ms(), result.result);
                    self.apply_actions(actions);
                }
                Incoming::Artifact(None) => {}
                Incoming::Command(Some(Some(command))) => {
                    if !self.handle_command(command, now_ms()) {
                        break;
                    }
                }
                Incoming::Command(Some(None)) | Incoming::Command(None) => break,
            }
            self.publish();
        }
        self.stop_worker();
        self.publish();
    }
}

async fn fetch_and_decode(
    descriptor: &TaskDescriptor,
    cache_dir: Option<&std::path::Path>,
) -> Result<(gpp_core::TaskArtifact, bool), ArtifactFailure> {
    let verified = load_verified_task_artifact(descriptor, cache_dir)
        .await
        .map_err(|error| ArtifactFailure::from_error(&error, false))?;
    match gpp_core::decode_task_artifact(&verified.bytes) {
        Ok(task) => Ok((task, verified.from_cache)),
        Err(error) => Err(ArtifactFailure::from_error(&error, verified.from_cache)),
    }
}

/// Start the mining supervisor. Blocks (on a dedicated thread) until the
/// command channel closes or a `Stop` command arrives.
pub(crate) fn run(
    config: MiningConfig,
    commands: std_mpsc::Receiver<crate::MiningCommand>,
    snapshots: std_mpsc::SyncSender<MiningSnapshot>,
) {
    let sink = SnapshotSink::new(snapshots);
    let worker_threads = if matches!(config.device, Device::Gpu | Device::Auto) {
        1
    } else {
        2
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => return,
    };
    runtime.block_on(async move {
        let (sender, receiver) = mpsc::channel::<Option<crate::MiningCommand>>(32);
        std::thread::Builder::new()
            .name("mining-commands".into())
            .spawn(move || {
                while let Ok(command) = commands.recv() {
                    if sender.blocking_send(Some(command)).is_err() {
                        return;
                    }
                }
                let _ = sender.blocking_send(None);
            })
            .expect("cannot spawn the command bridge thread");
        let mut engine = Engine::new(config, sink);
        engine.run_loop(receiver).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifact::TASK_WINDOW_WIDTH;
    use gpp_core::ArtifactSource;

    fn config() -> MiningConfig {
        MiningConfig {
            rig_id: "rig-0123456789".into(),
            lane: None,
            ws_url: "wss://pool.test".into(),
            scorer_paths: Vec::new(),
            device: Device::Cpu,
            threads: 1,
            accounting_mode: None,
            client_version: "test".into(),
            cache_dir: None,
            share_state_path: None,
            log_path: None,
        }
    }

    fn session() -> Session {
        Session::new(&config(), 1_000)
    }

    fn ready_session() -> Session {
        let mut session = session();
        session.start(1_000);
        session.on_client_event(Event::State(ConnectionState::Ready), 1_000);
        session
    }

    fn job(deadline: u64, parent_shift: Option<u8>, tick: u64, index: u32) -> gpp_core::Job {
        gpp_core::Job {
            job_id: gpp_core::new_ulid(),
            epoch: 1,
            issued_at: 900,
            deadline,
            anchor: gpp_core::Anchor {
                tick: 7,
                digest: [9u8; 32],
            },
            seed: [3u8; 32],
            parent: gpp_core::Parent {
                tick,
                index,
                score: "100".into(),
                shift: parent_shift,
                ann: vec![0u8; 8],
            },
            task: gpp_core::Task {
                topology_hash: [1u8; 32],
                data_hash: [2u8; 32],
                artifact_url: "https://example.test/artifact".into(),
                artifact_sha256: [4u8; 32],
                size_bytes: 1024,
            },
            thresholds: gpp_core::Thresholds {
                pool: "1000000".into(),
                network: "2000000".into(),
            },
            nonce: gpp_core::NonceRange {
                min: "10".into(),
                max: "1000".into(),
            },
            algorithm: gpp_core::Algorithm {
                id: "bpp9000".into(),
                version: "1.0.0".into(),
            },
            walk: None,
        }
    }

    fn artifact(shift_limit: u8, targets: usize) -> gpp_core::TaskArtifact {
        gpp_core::TaskArtifact {
            targets: vec![0u8; targets],
            shift_limit,
            mining_seed: Some([5u8; 32]),
            public_key: Some([6u8; 32]),
            epoch: Some(1),
            source: ArtifactSource::Raw,
        }
    }

    fn start_job(session: &mut Session, job: &gpp_core::Job, at: u64) {
        let actions = session.begin_job(job, at);
        assert!(
            matches!(actions.as_slice(), [Action::StopWorker]),
            "a cold job install stops the (idle) worker"
        );
        let generation = session.last_fetch_generation();
        let actions = session.apply_artifact(
            generation,
            at + 10,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), false)),
        );
        assert!(
            matches!(actions.as_slice(), [Action::StartWorker(_)]),
            "artifact should start the worker"
        );
    }

    /// Issues a successor without verifying its artifact, as the pool does.
    fn prepare_next(session: &mut Session, job: &gpp_core::Job, at: u64) -> u64 {
        let actions = session.begin_job(job, at);
        assert!(
            actions.is_empty(),
            "a successor must not stop the active worker"
        );
        session.last_fetch_generation()
    }

    fn worker_ready() -> ScorerEvent {
        ScorerEvent::Ready {
            version: "1".into(),
            library_path: "/tmp/lib.so".into(),
            abi_version: 1,
            backend: "cpu".into(),
            feature_mask: Some(1),
            device: Device::Cpu,
            capabilities: Some(1),
        }
    }

    fn candidate(job_id: &str) -> ScoredCandidate {
        ScoredCandidate {
            job_id: job_id.to_string(),
            nonce: "42".into(),
            solution: [7u8; 32],
            score: 3,
            shift: 3,
            ranking: "9".into(),
            parent_error: 8,
            parent_shift: 2,
        }
    }

    #[test]
    fn missing_rig_is_a_typed_closed_state() {
        let mut config = config();
        config.rig_id = "  ".into();
        let mut session = Session::new(&config, 1_000);
        assert_eq!(session.snapshot().connection, ConnectionState::Closed);
        assert!(!session.snapshot().rig_configured);
        assert_eq!(session.snapshot().errors[0].code, "auth.rig_token_missing");
        assert!(session.start(1_100).is_empty());
        assert_eq!(session.snapshot().errors[0].code, "auth.rig_token_missing");
    }

    #[test]
    fn connection_transitions_publish_and_stop_the_worker() {
        let mut session = ready_session();
        assert_eq!(session.snapshot().connection, ConnectionState::Ready);
        assert_eq!(session.snapshot().connected_since, Some(1_000));

        let actions = session.on_client_event(Event::State(ConnectionState::Degraded), 1_100);
        assert!(matches!(actions.as_slice(), [Action::StopWorker]));
        assert_eq!(session.snapshot().connection, ConnectionState::Degraded);

        session.on_client_event(Event::Closed { retryable: true }, 1_200);
        assert_eq!(session.snapshot().connection, ConnectionState::Closed);
        assert!(session.snapshot().reconnecting);
        assert_eq!(session.snapshot().connected_since, None);
    }

    #[test]
    fn verified_artifact_starts_scoring_and_candidates_submit() {
        let mut session = ready_session();
        let job = job(10_000, Some(2), 5, 7);
        let actions = session.begin_job(&job, 1_200);
        assert!(matches!(actions.as_slice(), [Action::StopWorker]));
        assert_eq!(session.snapshot().artifact.state, ArtifactState::Fetching);
        assert_eq!(
            session
                .snapshot()
                .ann
                .root
                .as_ref()
                .map(|root| root.id.as_str()),
            Some("5:7")
        );

        let generation = session.job_generation();
        let actions = session.apply_artifact(
            generation,
            1_300,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), true)),
        );
        assert!(matches!(actions.as_slice(), [Action::StartWorker(_)]));
        assert_eq!(session.snapshot().artifact.state, ArtifactState::Verified);
        assert!(session.snapshot().artifact.from_cache);
        assert_eq!(session.snapshot().worker.state, MiningRunState::Starting);

        session.on_worker_event(
            ScorerEvent::Ready {
                version: "1".into(),
                library_path: "/tmp/lib.so".into(),
                abi_version: 1,
                backend: "cpu".into(),
                feature_mask: Some(1),
                device: Device::Cpu,
                capabilities: Some(1),
            },
            1_400,
        );
        assert_eq!(session.snapshot().worker.state, MiningRunState::Running);

        let actions = session.on_worker_event(
            ScorerEvent::Candidate(ScoredCandidate {
                job_id: job.job_id.clone(),
                nonce: "42".into(),
                solution: [7u8; 32],
                score: 3,
                shift: 3,
                ranking: "9".into(),
                parent_error: 8,
                parent_shift: 2,
            }),
            1_500,
        );
        assert!(matches!(
            actions.as_slice(),
            [Action::Client(Command::SubmitShare { .. })]
        ));
        assert_eq!(session.snapshot().shares.submitted, 1);
        assert_eq!(session.snapshot().shares.inflight, 1);
    }

    #[test]
    fn successor_artifact_switches_warm() {
        let mut session = ready_session();
        let first = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &first, 1_200);
        session.on_worker_event(worker_ready(), 1_250);
        session.snapshot.capabilities = vec![HASHRATE_CAPABILITY.to_string()];
        assert!(session.on_hashrate_tick(1_300).is_some());
        assert!(session.snapshot().hashrate.is_some());
        assert_eq!(session.snapshot().worker.state, MiningRunState::Running);

        let second = job(20_000, Some(3), 6, 7);
        let actions = session.begin_job(&second, 1_400);
        assert!(
            actions.is_empty(),
            "a successor must not stop the active worker"
        );
        assert_eq!(
            session
                .snapshot()
                .job
                .as_ref()
                .map(|job| job.job_id.as_str()),
            Some(first.job_id.as_str())
        );
        assert_eq!(session.snapshot().worker.state, MiningRunState::Running);
        assert_eq!(session.snapshot().artifact.state, ArtifactState::Verified);

        let generation = session.last_fetch_generation();
        let actions = session.apply_artifact(
            generation,
            1_500,
            Ok((artifact(4, TASK_WINDOW_WIDTH + 4), true)),
        );
        assert!(
            matches!(
                actions.as_slice(),
                [Action::StopWorker, Action::StartWorker(_)]
            ),
            "the verified successor stops the old worker and starts its own"
        );
        assert_eq!(
            session
                .snapshot()
                .job
                .as_ref()
                .map(|job| job.job_id.as_str()),
            Some(second.job_id.as_str())
        );
        assert_eq!(session.snapshot().artifact.state, ArtifactState::Verified);
        assert!(session.snapshot().artifact.from_cache);
        assert_eq!(session.snapshot().worker.state, MiningRunState::Starting);
        assert!(
            session.snapshot().hashrate.is_some(),
            "the last hashrate/device state survives the switch"
        );
        assert_eq!(session.snapshot().device, Device::Cpu);
    }

    #[test]
    fn old_job_candidate_still_submits_while_the_successor_is_prepared() {
        let mut session = ready_session();
        let first = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &first, 1_200);
        let second = job(10_000, Some(2), 6, 7);
        prepare_next(&mut session, &second, 1_300);

        let actions =
            session.on_worker_event(ScorerEvent::Candidate(candidate(&first.job_id)), 1_400);
        match actions.as_slice() {
            [Action::Client(Command::SubmitShare { share, .. })] => {
                assert_eq!(share.job_id, first.job_id);
            }
            _ => panic!("the old job's candidate must submit"),
        }

        let actions =
            session.on_worker_event(ScorerEvent::Candidate(candidate(&second.job_id)), 1_450);
        match actions.as_slice() {
            [Action::Client(Command::SubmitShare { share, .. })] => {
                assert_eq!(share.job_id, second.job_id);
            }
            _ => panic!("the prepared successor's candidate must submit"),
        }
        assert_eq!(session.snapshot().shares.submitted, 2);
        assert_eq!(session.snapshot().shares.inflight, 2);
    }

    #[test]
    fn retired_job_candidate_submits_until_its_deadline() {
        let mut session = ready_session();
        let first = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &first, 1_200);
        let second = job(10_000, Some(2), 6, 7);
        let generation = prepare_next(&mut session, &second, 1_300);
        let actions = session.apply_artifact(
            generation,
            1_400,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), false)),
        );
        assert!(matches!(
            actions.as_slice(),
            [Action::StopWorker, Action::StartWorker(_)]
        ));
        assert_eq!(
            session.retired_job.as_ref().map(|job| job.job_id.as_str()),
            Some(first.job_id.as_str())
        );

        // The old job's GPU batch was still in flight across the warm switch;
        // it must submit under the old job id while the grace window is open.
        let actions =
            session.on_worker_event(ScorerEvent::Candidate(candidate(&first.job_id)), 1_500);
        match actions.as_slice() {
            [Action::Client(Command::SubmitShare { share, .. })] => {
                assert_eq!(share.job_id, first.job_id);
            }
            _ => panic!("the retired job's candidate must submit during grace"),
        }
        assert_eq!(session.snapshot().shares.submitted, 1);
        assert_eq!(session.snapshot().shares.inflight, 1);
        assert_eq!(session.snapshot().shares.dropped, 0);

        // After the retired job's deadline the candidate is dropped and the
        // slot is cleared.
        let actions =
            session.on_worker_event(ScorerEvent::Candidate(candidate(&first.job_id)), 10_001);
        assert!(actions.is_empty());
        assert!(session.retired_job.is_none());
        assert_eq!(
            session.snapshot().shares.last_drop_reason.as_deref(),
            Some("deadline")
        );
    }

    #[test]
    fn stale_successor_artifact_is_discarded() {
        let mut session = ready_session();
        let first = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &first, 1_200);
        let second = job(10_000, Some(2), 6, 7);
        let stale = prepare_next(&mut session, &second, 1_300);
        let third = job(10_000, Some(2), 7, 7);
        let fresh = prepare_next(&mut session, &third, 1_350);
        assert_ne!(stale, fresh);

        let actions = session.apply_artifact(
            stale,
            1_400,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), false)),
        );
        assert!(actions.is_empty(), "a replaced successor must be discarded");
        assert_eq!(
            session
                .snapshot()
                .job
                .as_ref()
                .map(|job| job.job_id.as_str()),
            Some(first.job_id.as_str())
        );
        assert_eq!(
            session.next_job.as_ref().map(|job| job.job_id.as_str()),
            Some(third.job_id.as_str())
        );

        let actions = session.apply_artifact(
            fresh,
            1_450,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), false)),
        );
        assert!(matches!(
            actions.as_slice(),
            [Action::StopWorker, Action::StartWorker(_)]
        ));
        assert_eq!(
            session
                .snapshot()
                .job
                .as_ref()
                .map(|job| job.job_id.as_str()),
            Some(third.job_id.as_str())
        );
    }

    #[test]
    fn job_cancel_stops_the_active_and_prepared_jobs() {
        let mut session = ready_session();
        let first = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &first, 1_200);
        let second = job(10_000, Some(2), 6, 7);
        prepare_next(&mut session, &second, 1_300);

        // Cancelling only the successor leaves the active job mining.
        let actions = session.on_client_event(
            Event::JobCancel(gpp_core::JobCancel {
                job_id: second.job_id.clone(),
                reason: "replaced".into(),
                replacement_job_id: None,
            }),
            1_400,
        );
        assert!(actions.is_empty());
        assert!(session.next_job.is_none());
        assert_eq!(
            session
                .snapshot()
                .job
                .as_ref()
                .map(|job| job.job_id.as_str()),
            Some(first.job_id.as_str())
        );

        let third = job(10_000, Some(2), 7, 7);
        prepare_next(&mut session, &third, 1_450);
        let actions = session.on_client_event(
            Event::JobCancel(gpp_core::JobCancel {
                job_id: first.job_id.clone(),
                reason: "replaced".into(),
                replacement_job_id: Some(third.job_id),
            }),
            1_500,
        );
        assert!(matches!(actions.as_slice(), [Action::StopWorker]));
        assert!(session.snapshot().job.is_none());
        assert!(session.next_job.is_none());
    }

    #[test]
    fn candidate_after_the_job_deadline_is_not_submitted() {
        let mut session = ready_session();
        let active = job(1_500, Some(2), 5, 7);
        start_job(&mut session, &active, 1_200);
        let actions =
            session.on_worker_event(ScorerEvent::Candidate(candidate(&active.job_id)), 1_600);
        assert!(actions.is_empty());
        assert_eq!(session.snapshot().shares.submitted, 0);
        assert_eq!(session.snapshot().shares.dropped, 1);
        assert_eq!(
            session.snapshot().shares.last_drop_reason.as_deref(),
            Some("deadline")
        );
    }

    #[test]
    fn progress_publishes_candidates_and_the_last_rejection_once() {
        let mut session = ready_session();
        let job = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &job, 1_200);

        let progress = |candidates: u64, rejected: u64| ScorerEvent::Progress {
            attempts: 4_096,
            elapsed_ms: 500,
            best: None,
            candidates,
            rejected,
            last_rejection: Some(CandidateRejection::ParentNotBeaten),
            next_nonce: Some(7),
        };
        session.on_worker_event(progress(3, 4_093), 1_300);
        assert_eq!(session.snapshot().worker.candidates, 3);
        assert_eq!(session.snapshot().worker.rejected, 4_093);
        assert_eq!(
            session.snapshot().worker.last_rejection.as_deref(),
            Some("parent_not_beaten")
        );
        let logged = |session: &Session| {
            session
                .snapshot()
                .logs
                .iter()
                .filter(|entry| entry.message.contains("last reason parent_not_beaten"))
                .count()
        };
        assert_eq!(logged(&session), 1);

        session.on_worker_event(progress(4, 4_094), 1_400);
        assert_eq!(logged(&session), 1, "a repeated reason is not re-logged");
    }

    #[test]
    fn deadline_stops_the_worker_once() {
        let mut session = ready_session();
        let job = job(2_000, Some(2), 5, 7);
        start_job(&mut session, &job, 1_200);

        assert_eq!(session.deadline_ms(1_500), Some(500));
        assert!(session.on_deadline(1_900).is_empty());

        let actions = session.on_deadline(2_000);
        assert!(matches!(actions.as_slice(), [Action::StopWorker]));
        assert_eq!(session.snapshot().worker.state, MiningRunState::Stopped);
        assert_eq!(
            session.snapshot().worker.stop_reason.as_deref(),
            Some("deadline")
        );
        assert!(session.on_deadline(2_100).is_empty());
    }

    #[test]
    fn job_cancel_clears_the_job() {
        let mut session = ready_session();
        let job = job(10_000, Some(2), 5, 7);
        let job_id = job.job_id.clone();
        start_job(&mut session, &job, 1_200);

        let actions = session.on_client_event(
            Event::JobCancel(gpp_core::JobCancel {
                job_id,
                reason: "replaced".into(),
                replacement_job_id: None,
            }),
            1_600,
        );
        assert!(matches!(actions.as_slice(), [Action::StopWorker]));
        assert!(session.snapshot().job.is_none());
        assert_eq!(session.snapshot().artifact.state, ArtifactState::None);
        assert_eq!(session.snapshot().ann.state, AnnState::None);
    }

    #[test]
    fn fatal_artifact_drops_the_job_without_starting_a_worker() {
        let mut session = ready_session();
        let job = job(10_000, Some(2), 5, 7);
        session.begin_job(&job, 1_200);
        let generation = session.job_generation();
        let actions = session.apply_artifact(generation, 1_300, Ok((artifact(3, 100), false)));
        assert!(matches!(actions.as_slice(), [Action::StopWorker]));
        assert!(session.snapshot().job.is_none());
        assert_eq!(session.snapshot().artifact.state, ArtifactState::Error);
        assert_eq!(
            session
                .snapshot()
                .artifact
                .error
                .as_ref()
                .map(|error| error.code.as_str()),
            Some("artifact.targets_length")
        );
        assert_eq!(session.snapshot().worker.state, MiningRunState::Error);
    }

    #[test]
    fn expired_job_never_starts_a_worker() {
        let mut session = ready_session();
        let job = job(1_000, Some(2), 5, 7);
        session.begin_job(&job, 1_000);
        let generation = session.job_generation();
        let actions = session.apply_artifact(
            generation,
            1_500,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), false)),
        );
        assert!(actions.is_empty());
        assert_eq!(session.snapshot().worker.state, MiningRunState::Stopped);
        assert_eq!(
            session.snapshot().worker.stop_reason.as_deref(),
            Some("job deadline passed")
        );
    }

    #[test]
    fn parent_shift_fails_closed() {
        let mut session = ready_session();
        // A non-root job without a parent shift fails closed.
        let job = job(10_000, None, 5, 7);
        session.begin_job(&job, 1_200);
        let generation = session.job_generation();
        let actions = session.apply_artifact(
            generation,
            1_300,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), false)),
        );
        assert!(actions.is_empty());
        assert_eq!(session.snapshot().worker.state, MiningRunState::Error);
        assert_eq!(
            session.snapshot().worker.stop_reason.as_deref(),
            Some("parent shift unavailable")
        );
    }

    #[test]
    fn artifact_waits_for_a_ready_connection() {
        let mut session = session();
        session.start(1_000);
        let job = job(10_000, Some(2), 5, 7);
        session.begin_job(&job, 1_200);
        let generation = session.job_generation();
        let actions = session.apply_artifact(
            generation,
            1_300,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), false)),
        );
        assert!(actions.is_empty());
        assert_eq!(session.snapshot().worker.state, MiningRunState::Idle);

        let actions = session.on_client_event(Event::State(ConnectionState::Ready), 1_400);
        assert!(matches!(actions.as_slice(), [Action::StartWorker(_)]));
    }

    #[test]
    fn search_hint_is_not_limited_by_k_bounds() {
        let mut session = ready_session();
        let mut job = job(10_000, Some(2), 5, 7);
        job.nonce.max = "1".into();
        session.begin_job(&job, 1_200);
        let generation = session.job_generation();
        let actions = session.apply_artifact(
            generation,
            1_300,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), false)),
        );
        assert!(matches!(actions.as_slice(), [Action::StartWorker(_)]));
        assert_eq!(session.snapshot().worker.state, MiningRunState::Starting);
    }

    #[test]
    fn stale_artifact_result_is_ignored() {
        let mut session = ready_session();
        let job = job(10_000, Some(2), 5, 7);
        session.begin_job(&job, 1_200);
        let stale = session.job_generation();
        session.begin_job(&job, 1_300);
        let actions = session.apply_artifact(
            stale,
            1_400,
            Ok((artifact(3, TASK_WINDOW_WIDTH + 3), false)),
        );
        assert!(actions.is_empty());
        assert_eq!(session.snapshot().artifact.state, ArtifactState::Fetching);
    }

    #[test]
    fn candidates_are_persisted_until_a_final_verdict() {
        use crate::share_state::ShareStateStore;
        let directory =
            std::env::temp_dir().join(format!("mining-session-store-{}", std::process::id()));
        let path = directory.join("pending-shares.json");
        let mut config = config();
        config.share_state_path = Some(path.clone());
        let mut session = Session::new(&config, 1_000);
        session.start(1_000);
        session.on_client_event(Event::State(ConnectionState::Ready), 1_000);
        let job = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &job, 1_200);
        session.on_worker_event(
            ScorerEvent::Ready {
                version: "1".into(),
                library_path: "/tmp/lib.so".into(),
                abi_version: 1,
                backend: "cpu".into(),
                feature_mask: Some(1),
                device: Device::Cpu,
                capabilities: Some(1),
            },
            1_400,
        );
        session.on_worker_event(
            ScorerEvent::Candidate(ScoredCandidate {
                job_id: job.job_id.clone(),
                nonce: "42".into(),
                solution: [7u8; 32],
                score: 3,
                shift: 3,
                ranking: "9".into(),
                parent_error: 8,
                parent_shift: 2,
            }),
            1_500,
        );
        let store = ShareStateStore::new(&path);
        let pending = store.load();
        assert_eq!(pending.records.len(), 1);
        assert_eq!(session.snapshot().shares.queued, 1);

        session.on_client_event(
            Event::Verdict(gpp_core::Verdict {
                share_id: pending.records[0].share_id.clone(),
                status: "accepted".into(),
                stage: "final".into(),
                final_: true,
                score: Some("3".into()),
                shift: Some(3),
                reason_code: None,
                duplicate: false,
                credit: None,
            }),
            1_600,
        );
        assert!(store.load().records.is_empty());
        assert_eq!(session.snapshot().shares.queued, 0);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn resubmit_retains_old_job_records_while_the_successor_is_prepared() {
        use crate::share_state::ShareStateStore;
        let directory =
            std::env::temp_dir().join(format!("mining-session-resubmit-{}", std::process::id()));
        let path = directory.join("pending-shares.json");
        let mut config = config();
        config.share_state_path = Some(path.clone());
        let mut session = Session::new(&config, 1_000);
        session.start(1_000);
        session.on_client_event(Event::State(ConnectionState::Ready), 1_000);
        let first = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &first, 1_200);
        session.on_worker_event(ScorerEvent::Candidate(candidate(&first.job_id)), 1_500);
        let store = ShareStateStore::new(&path);
        assert_eq!(store.load().records.len(), 1);

        let second = job(10_000, Some(2), 6, 8);
        prepare_next(&mut session, &second, 1_600);
        let replay = session.resubmit_pending(1_600);
        assert!(matches!(
            replay.as_slice(),
            [Action::Client(Command::SubmitShare { share, .. })] if share.job_id == first.job_id
        ));
        assert_eq!(
            store.load().records.len(),
            1,
            "the old job is still accepted"
        );

        session.on_client_event(
            Event::JobCancel(gpp_core::JobCancel {
                job_id: first.job_id.clone(),
                reason: "replaced".into(),
                replacement_job_id: Some(second.job_id),
            }),
            1_700,
        );
        let replay = session.resubmit_pending(1_700);
        assert!(replay.is_empty());
        assert!(store.load().records.is_empty());
        assert_eq!(
            session.snapshot().shares.last_drop_reason.as_deref(),
            Some("job_changed")
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn accepted_totals_survive_a_restart() {
        use crate::share_state::{ShareStateStore, ShareTotals};
        let directory =
            std::env::temp_dir().join(format!("mining-session-totals-{}", std::process::id()));
        let path = directory.join("pending-shares.json");
        ShareStateStore::new(&path)
            .update_totals(ShareTotals {
                accepted: 17,
                rejected: 4,
            })
            .unwrap();
        let mut config = config();
        config.share_state_path = Some(path.clone());
        let session = Session::new(&config, 1_000);
        assert_eq!(session.snapshot().shares.accepted, 17);
        assert_eq!(session.snapshot().shares.rejected, 4);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_locally_dropped_share_releases_its_durable_record() {
        use crate::share_state::ShareStateStore;
        let directory =
            std::env::temp_dir().join(format!("mining-session-drop-{}", std::process::id()));
        let path = directory.join("pending-shares.json");
        let mut config = config();
        config.share_state_path = Some(path.clone());
        let mut session = Session::new(&config, 1_000);
        session.start(1_000);
        session.on_client_event(Event::State(ConnectionState::Ready), 1_000);
        let job = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &job, 1_200);
        session.on_worker_event(
            ScorerEvent::Candidate(ScoredCandidate {
                job_id: job.job_id.clone(),
                nonce: "42".into(),
                solution: [7u8; 32],
                score: 3,
                shift: 3,
                ranking: "9".into(),
                parent_error: 8,
                parent_shift: 2,
            }),
            1_500,
        );
        let store = ShareStateStore::new(&path);
        let share_id = store.load().records[0].share_id.clone();
        session.on_client_event(
            Event::ShareDropped {
                share_id,
                reason: "job_changed".into(),
            },
            1_600,
        );
        assert!(store.load().records.is_empty());
        assert_eq!(session.snapshot().shares.queued, 0);
        assert_eq!(session.snapshot().shares.inflight, 0);
        assert_eq!(session.snapshot().shares.stale, 1);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn verdicts_update_counts_and_reap_the_pending_log() {
        let mut session = ready_session();
        let job = job(10_000, Some(2), 5, 7);
        start_job(&mut session, &job, 1_200);
        session.on_worker_event(
            ScorerEvent::Candidate(ScoredCandidate {
                job_id: job.job_id.clone(),
                nonce: "42".into(),
                solution: [7u8; 32],
                score: 3,
                shift: 3,
                ranking: "9".into(),
                parent_error: 8,
                parent_shift: 2,
            }),
            1_500,
        );
        let submitted_share_id = session
            .pending_records
            .back()
            .expect("candidate persisted")
            .clone();

        session.on_client_event(
            Event::Verdict(gpp_core::Verdict {
                share_id: submitted_share_id,
                status: "accepted".into(),
                stage: "provider".into(),
                final_: false,
                score: Some("3".into()),
                shift: Some(3),
                reason_code: None,
                duplicate: false,
                credit: None,
            }),
            1_600,
        );
        assert_eq!(session.snapshot().shares.provider_pending, 1);

        session.on_client_event(
            Event::Verdict(gpp_core::Verdict {
                share_id: gpp_core::new_uuid_v7(),
                status: "accepted".into(),
                stage: "final".into(),
                final_: true,
                score: Some("3".into()),
                shift: Some(3),
                reason_code: None,
                duplicate: true,
                credit: Some("10.5".into()),
            }),
            1_700,
        );
        assert_eq!(session.snapshot().shares.accepted, 1);
        assert_eq!(session.snapshot().shares.duplicates, 1);
        assert_eq!(session.snapshot().shares.inflight, 0);
        assert_eq!(session.snapshot().shares.verdicts.len(), 2);
        assert_eq!(
            session
                .snapshot()
                .shares
                .last_verdict
                .as_ref()
                .map(|v| v.final_),
            Some(true)
        );
    }
}
