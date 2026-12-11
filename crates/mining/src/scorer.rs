//! Dedicated scorer thread.
//!
//! The library handle, `init` context and scoring loop live on one plain OS
//! thread. The runtime only sees bounded, owned events; it never touches the
//! scorer handle and never blocks on a score call.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use glyph_scorer::{CraftRequest, Device, ScoreInput, Scorer};
use tokio::sync::mpsc;

use crate::nonce::{
    CounterCraft, NONCE_LEN, OsRandom, WalkSampler, cut_spec, generate_nonce, next_numeric_nonce,
};
use crate::view::BestView;

/// `0xffff_ffff` is Core's "parent rating unavailable" sentinel.
pub const PARENT_RATING_UNAVAILABLE: u32 = 0xffff_ffff;
const EVENT_CAPACITY: usize = 256;

#[derive(Clone, Debug)]
pub struct ScorerTask {
    pub library_paths: Vec<PathBuf>,
    pub device: Device,
    pub job_id: String,
    pub mining_seed: [u8; 32],
    pub targets: Vec<u8>,
    pub shift_limit: u8,
    pub parent_ann: Vec<u8>,
    pub parent_shift: u8,
    pub parent_is_root: bool,
    pub public_key: [u8; 32],
    pub anchor_digest: [u8; 32],
    pub threshold: u64,
    pub nonce_min: u64,
    pub nonce_max: u64,
    /// Optional per-job walk recipe. Absent keeps the legacy random-arm nonce
    /// sampler unchanged.
    pub walk: Option<gpp_core::Walk>,
    /// Provider mutation-budget bounds (`job.nonce.min..=max`, `kMax <= 255`).
    /// Every generated nonce keeps `K` inside them; the pool rejects a nonce
    /// whose mutation budget exceeds the provider rule.
    pub k_min: u8,
    pub k_max: u8,
    /// Worker threads sharing one initialized scorer context.
    pub threads: usize,
    pub progress_interval: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScoredCandidate {
    /// Job the candidate was scored against. A candidate that outlives its job
    /// is never resubmitted under the replacement job.
    pub job_id: String,
    pub nonce: String,
    pub solution: [u8; NONCE_LEN],
    pub score: u32,
    pub shift: u8,
    pub ranking: String,
    pub parent_error: u32,
    pub parent_shift: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ScorerEvent {
    Initializing,
    Ready {
        version: String,
        library_path: String,
        abi_version: u32,
        backend: String,
        feature_mask: Option<u32>,
        device: Device,
        capabilities: Option<u32>,
    },
    Unavailable {
        code: String,
        message: String,
    },
    Progress {
        attempts: u64,
        elapsed_ms: u64,
        best: Option<BestView>,
        candidates: u64,
        rejected: u64,
        last_rejection: Option<CandidateRejection>,
        next_nonce: Option<u64>,
    },
    Candidate(ScoredCandidate),
    Fatal {
        code: String,
        message: String,
    },
    Stopped {
        attempts: u64,
        elapsed_ms: u64,
        next_nonce: Option<u64>,
    },
}

#[derive(Debug)]
pub struct ScorerWorkerHandle {
    pub stop: Arc<AtomicBool>,
    pub events: mpsc::Receiver<ScorerEvent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateRejection {
    ShiftAboveLimit,
    ScoreBelowFloor,
    ParentRatingUnavailable,
    ParentShiftMismatch,
    ParentNotBeaten,
}

impl CandidateRejection {
    /// Stable diagnostic label; surfaced in the worker snapshot and log.
    pub const fn as_str(self) -> &'static str {
        match self {
            CandidateRejection::ShiftAboveLimit => "shift_above_limit",
            CandidateRejection::ScoreBelowFloor => "score_below_floor",
            CandidateRejection::ParentRatingUnavailable => "parent_rating_unavailable",
            CandidateRejection::ParentShiftMismatch => "parent_shift_mismatch",
            CandidateRejection::ParentNotBeaten => "parent_not_beaten",
        }
    }
}

/// Cross-thread counters for one worker. Progress samples report totals, so a
/// multi-threaded CPU worker never publishes a single thread's slice as the
/// job-wide candidate count.
#[derive(Default)]
struct CandidateCounters {
    attempts: AtomicU64,
    candidates: AtomicU64,
    rejected: AtomicU64,
    last_rejection: Mutex<Option<CandidateRejection>>,
}

impl CandidateCounters {
    fn attempt(&self) {
        self.attempts.fetch_add(1, Ordering::Relaxed);
    }

    fn candidate(&self) {
        self.candidates.fetch_add(1, Ordering::Relaxed);
    }

    fn reject(&self, rejection: CandidateRejection) {
        self.rejected.fetch_add(1, Ordering::Relaxed);
        let mut last = self
            .last_rejection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *last = Some(rejection);
    }

    fn totals(&self) -> (u64, u64, u64, Option<CandidateRejection>) {
        let last = *self
            .last_rejection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (
            self.attempts.load(Ordering::Relaxed),
            self.candidates.load(Ordering::Relaxed),
            self.rejected.load(Ordering::Relaxed),
            last,
        )
    }
}

/// Local depth gate. A candidate must stay inside the shift limit, clear the
/// frame-0 error floor (`shift > 0 || score <= threshold`), and — unless the
/// parent is the virtual root — strictly beat the parent re-rated on the
/// child's task data (higher shift, then lower error). Missing ratings fail
/// closed.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_candidate(
    score: u32,
    shift: u8,
    parent_error: Option<u32>,
    parent_shift: Option<u8>,
    shift_limit: u8,
    threshold: u64,
    parent_is_root: bool,
    job_parent_shift: u8,
) -> Result<(), CandidateRejection> {
    if shift > shift_limit {
        return Err(CandidateRejection::ShiftAboveLimit);
    }
    if !(shift > 0 || u64::from(score) <= threshold) {
        return Err(CandidateRejection::ScoreBelowFloor);
    }
    if parent_is_root {
        return Ok(());
    }
    let (Some(parent_error), Some(parent_shift)) = (parent_error, parent_shift) else {
        return Err(CandidateRejection::ParentRatingUnavailable);
    };
    if parent_error == PARENT_RATING_UNAVAILABLE {
        return Err(CandidateRejection::ParentRatingUnavailable);
    }
    if parent_shift != job_parent_shift {
        return Err(CandidateRejection::ParentShiftMismatch);
    }
    if shift != parent_shift {
        return if shift > parent_shift {
            Ok(())
        } else {
            Err(CandidateRejection::ParentNotBeaten)
        };
    }
    if score < parent_error {
        Ok(())
    } else {
        Err(CandidateRejection::ParentNotBeaten)
    }
}

/// Higher shift, then lower error. A tie keeps the first candidate.
pub fn candidate_beats_best(candidate: (u32, u8), best: (u32, u8)) -> bool {
    let (candidate_score, candidate_shift) = candidate;
    let (best_score, best_shift) = best;
    if candidate_shift != best_shift {
        candidate_shift > best_shift
    } else {
        candidate_score < best_score
    }
}

/// Spawn the scoring thread. The thread exits on `stop`, on nonce exhaustion,
/// or when its event receiver is dropped.
pub fn spawn_scorer(task: ScorerTask) -> ScorerWorkerHandle {
    let (sender, events) = mpsc::channel(EVENT_CAPACITY);
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    std::thread::Builder::new()
        .name(format!("scorer-{}", task.job_id))
        .spawn(move || run_scorer(task, thread_stop, sender))
        .expect("cannot spawn the scorer thread");
    ScorerWorkerHandle { stop, events }
}

fn send_important(sender: &mpsc::Sender<ScorerEvent>, event: ScorerEvent) -> bool {
    sender.blocking_send(event).is_ok()
}

fn send_progress(sender: &mpsc::Sender<ScorerEvent>, event: ScorerEvent) {
    // Progress is advisory: a saturated channel drops the sample rather than
    // stalling the scorer.
    let _ = sender.try_send(event);
}

fn run_scorer(task: ScorerTask, stop: Arc<AtomicBool>, sender: mpsc::Sender<ScorerEvent>) {
    let paths: Vec<PathBuf> = task
        .library_paths
        .iter()
        .filter(|path| !path.as_os_str().is_empty())
        .cloned()
        .collect();
    if paths.is_empty() {
        let _ = send_important(
            &sender,
            ScorerEvent::Unavailable {
                code: "scorer.library_missing".into(),
                message: "no scorer library is configured; set GLYPH_SCORER_LIB or reinstall glyph-miner with install.sh".into(),
            },
        );
        return;
    }
    let scorer = match Scorer::load(&paths, task.device) {
        Ok(scorer) => scorer,
        Err(error) => {
            let message = if paths.len() == 1 {
                format!(
                    "cannot load the scorer library {}: {}",
                    paths[0].display(),
                    error.message
                )
            } else {
                format!(
                    "cannot load the scorer library; tried {}",
                    paths
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            };
            let code = if error.code.is_empty() {
                "scorer.unavailable".to_string()
            } else {
                error.code
            };
            let _ = send_important(&sender, ScorerEvent::Unavailable { code, message });
            return;
        }
    };

    if !send_important(&sender, ScorerEvent::Initializing) {
        return;
    }
    if let Err(error) = scorer.init(&task.mining_seed) {
        let _ = send_important(
            &sender,
            ScorerEvent::Unavailable {
                code: if error.code.is_empty() {
                    "scorer.unavailable".into()
                } else {
                    error.code
                },
                message: error.message,
            },
        );
        return;
    }

    let metadata = scorer.metadata();
    if !send_important(
        &sender,
        ScorerEvent::Ready {
            version: metadata.version.clone(),
            library_path: metadata.path.display().to_string(),
            abi_version: metadata.abi,
            backend: metadata.backend.clone(),
            feature_mask: metadata.feature_mask,
            device: task.device,
            capabilities: metadata.capabilities,
        },
    ) {
        return;
    }

    if task.nonce_min > task.nonce_max {
        let _ = send_important(
            &sender,
            ScorerEvent::Fatal {
                code: "mining.nonce_range".into(),
                message: "job nonce min exceeds max".into(),
            },
        );
        return;
    }

    let threads = if matches!(task.device, Device::Gpu | Device::Auto) && scorer.supports_batch() {
        1
    } else {
        task.threads.clamp(1, 256)
    };
    let started = Instant::now();
    let scorer = Arc::new(scorer);
    let counters = Arc::new(CandidateCounters::default());
    let results: Vec<ThreadResult> =
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(threads);
            let total = (u128::from(task.nonce_max) - u128::from(task.nonce_min) + 1).max(1);
            let chunk = total.div_ceil(threads as u128);
            for index in 0..threads {
                let offset = chunk * index as u128;
                if offset >= total {
                    break;
                }
                let start = u128::from(task.nonce_min) + offset;
                let end = (start + chunk - 1).min(u128::from(task.nonce_max));
                let (Ok(start), Ok(end)) = (u64::try_from(start), u64::try_from(end)) else {
                    continue;
                };
                let scorer = Arc::clone(&scorer);
                let counters = Arc::clone(&counters);
                let task = &task;
                let stop = Arc::clone(&stop);
                let sender = sender.clone();
                handles.push(scope.spawn(move || {
                    score_range(&scorer, task, &counters, start, end, &stop, &sender)
                }));
            }
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .collect()
        });

    let attempts = results.iter().map(|result| result.attempts).sum();
    let next_nonce = results.iter().filter_map(|result| result.next_nonce).min();
    let _ = send_important(
        &sender,
        ScorerEvent::Stopped {
            attempts,
            elapsed_ms: started.elapsed().as_millis() as u64,
            next_nonce: next_nonce.filter(|next| *next <= task.nonce_max),
        },
    );
}

/// Native craft search bound to one job. A missing symbol or a failed search
/// returns no counters; the sampler then keeps mining with fresh entropy.
struct ScorerCraft<'a> {
    scorer: &'a Scorer,
    task: &'a ScorerTask,
    spec: String,
    threads: u32,
    deadline_ms: u32,
}

impl CounterCraft for ScorerCraft<'_> {
    fn craft(&mut self, arm: gpp_core::WalkArm, want: usize) -> Vec<u64> {
        // The native ABI accepts at most 256 hits per call. Passing the GPU
        // queue refill (8192) directly made every GPU craft call fail before it
        // searched, so cut-walk jobs never received a crafted counter.
        let want = want.min(256);
        if !self.scorer.supports_craft() || want == 0 {
            return Vec::new();
        }
        let Some(walk) = &self.task.walk else {
            return Vec::new();
        };
        let request = CraftRequest {
            public_key: &self.task.public_key,
            anchor_digest: &self.task.anchor_digest,
            parent_ann: &self.task.parent_ann,
            changes_per_step: arm.l,
            mutation_budget: arm.k,
            spec: &self.spec,
            salt: walk.salt,
            want: u32::try_from(want).unwrap_or(u32::MAX),
            max_tries: if self.threads == 1 {
                2_000_000
            } else {
                50_000_000
            },
            threads: self.threads.max(1),
            deadline_ms: self.deadline_ms,
        };
        match self.scorer.craft(&request) {
            Ok(result) => result
                .hits
                .into_iter()
                .filter(|hit| hit.mutation_budget == u32::from(arm.k))
                .map(|hit| hit.counter)
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

fn sample_attempt(
    sampler: &mut Option<WalkSampler>,
    task: &ScorerTask,
    numeric: u64,
    random: &mut OsRandom,
    craft: &mut ScorerCraft<'_>,
) -> crate::nonce::NonceAttempt {
    match sampler {
        Some(sampler) => sampler.next(numeric, random, craft),
        None => generate_nonce(numeric, task.k_min, task.k_max, random),
    }
}

#[allow(clippy::too_many_arguments)]
fn score_gpu_range(
    scorer: &Scorer,
    task: &ScorerTask,
    counters: &CandidateCounters,
    input: &mut ScoreInput,
    start: u64,
    end: u64,
    numeric: &mut u64,
    next_numeric: &mut Option<u64>,
    random: &mut OsRandom,
    sampler: &mut Option<WalkSampler>,
    craft: &mut ScorerCraft<'_>,
    best: &mut Option<BestView>,
    stop: &AtomicBool,
    sender: &mpsc::Sender<ScorerEvent>,
    started: Instant,
    last_progress: &mut Instant,
) -> ThreadResult {
    let mut result = ThreadResult::default();
    // 1024 nonces need an 80 MiB host seed expansion and several CUDA waves.
    // A small default keeps the first result and every subsequent share
    // frequent on CPU-starved multi-GPU rigs; large rigs can raise it.
    let batch = std::env::var("GLYPH_GPU_BATCH")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(256)
        .clamp(1, 1024);
    if *numeric > end {
        return result;
    }

    // The CUDA kernel returns child ratings only, so the parent's rating on
    // this task data comes from one CPU re-rating per job. It is
    // nonce-independent (the unmutated parent replay), so it is not a
    // per-candidate CPU re-score. The recorded `job.parent.score` is the
    // parent's rating on its own frames and must never stand in for it: the
    // pool rates the parent on the child's frames and rejects every candidate
    // gated against the wrong number. A root job has no parent to beat, so the
    // re-rating is only needed for depth jobs.
    let (parent_error, parent_shift) = if task.parent_is_root {
        (PARENT_RATING_UNAVAILABLE, task.parent_shift)
    } else if let Ok((error, shift)) = scorer.parent_rating(
        &task.targets,
        u32::from(task.shift_limit),
        &task.parent_ann,
        u32::from(task.parent_shift),
    ) {
        (error, shift)
    } else {
        // Older scorer libraries have no parent kernel; keep the CPU fallback.
        let probe = generate_nonce(*numeric, task.k_min, task.k_max, random);
        input.nonce = probe.bytes;
        let parent = match scorer.score(input) {
            Ok(score) => score,
            Err(error) => {
                let _ = send_important(
                    sender,
                    ScorerEvent::Fatal {
                        code: if error.code.is_empty() {
                            "scorer.score".into()
                        } else {
                            error.code
                        },
                        message: error.message,
                    },
                );
                return result;
            }
        };
        if parent.parent_shift != task.parent_shift {
            let _ = send_important(
                sender,
                ScorerEvent::Fatal {
                    code: "scorer.parent_shift_mismatch".into(),
                    message: format!(
                        "the scorer re-rated the parent at shift {}, expected {}",
                        parent.parent_shift, task.parent_shift
                    ),
                },
            );
            return result;
        }
        (parent.parent_error, parent.parent_shift)
    };

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if *numeric > end {
            // The provider range is a small search window, not a hard stop.
            // Wrap it with fresh entropy until the job deadline or stop.
            *numeric = start;
            *next_numeric = Some(start);
        }
        let mut nonces = Vec::with_capacity(batch);
        let mut attempts = Vec::with_capacity(batch);
        let mut cursor = *numeric;
        let mut cursor_next = *next_numeric;
        loop {
            let attempt = sample_attempt(sampler, task, cursor, random, craft);
            nonces.push(attempt.bytes);
            attempts.push(attempt);
            if nonces.len() >= batch {
                cursor = cursor_next.unwrap_or(cursor);
                break;
            }
            let Some(next) = cursor_next else {
                cursor = end.saturating_add(1);
                break;
            };
            if next > end {
                cursor = end.saturating_add(1);
                break;
            }
            cursor = next;
            cursor_next = next_numeric_nonce(cursor, start, end);
        }

        let scores = match scorer.score_batch(input, &nonces, parent_error, parent_shift) {
            Ok(scores) => scores,
            Err(error) => {
                let _ = send_important(
                    sender,
                    ScorerEvent::Fatal {
                        code: if error.code.is_empty() {
                            "scorer.score_batch".into()
                        } else {
                            error.code
                        },
                        message: error.message,
                    },
                );
                break;
            }
        };
        for (attempt, rating) in attempts.into_iter().zip(scores) {
            result.attempts += 1;
            counters.attempt();
            match evaluate_candidate(
                rating.score,
                rating.shift,
                Some(rating.parent_error),
                Some(rating.parent_shift),
                task.shift_limit,
                task.threshold,
                task.parent_is_root,
                task.parent_shift,
            ) {
                Err(CandidateRejection::ParentShiftMismatch) => {
                    let _ = send_important(
                        sender,
                        ScorerEvent::Fatal {
                            code: "scorer.parent_shift_mismatch".into(),
                            message: format!(
                                "the scorer returned parent shift {}, expected {}",
                                rating.parent_shift, task.parent_shift
                            ),
                        },
                    );
                    return result;
                }
                Err(rejection) => counters.reject(rejection),
                Ok(()) => {
                    let beats = best.as_ref().is_none_or(|current| {
                        candidate_beats_best(
                            (rating.score, rating.shift),
                            (current.score, current.shift),
                        )
                    });
                    if beats {
                        *best = Some(BestView {
                            score: rating.score,
                            shift: rating.shift,
                            ranking: rating.ranking.clone(),
                            nonce: attempt.numeric_decimal.clone(),
                            parent_error: Some(rating.parent_error),
                            parent_shift: Some(rating.parent_shift),
                        });
                    }
                    counters.candidate();
                    let candidate = ScoredCandidate {
                        job_id: task.job_id.clone(),
                        nonce: attempt.numeric_decimal,
                        solution: attempt.bytes,
                        score: rating.score,
                        shift: rating.shift,
                        ranking: rating.ranking,
                        parent_error: rating.parent_error,
                        parent_shift: rating.parent_shift,
                    };
                    if !send_important(sender, ScorerEvent::Candidate(candidate)) {
                        return result;
                    }
                }
            }
        }
        *numeric = cursor;
        *next_numeric = if cursor > end {
            None
        } else {
            next_numeric_nonce(cursor, start, end)
        };
        result.next_nonce = *next_numeric;
        if last_progress.elapsed() >= task.progress_interval {
            *last_progress = Instant::now();
            let (attempts, candidates, rejected, last_rejection) = counters.totals();
            send_progress(
                sender,
                ScorerEvent::Progress {
                    attempts,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    best: best.clone(),
                    candidates,
                    rejected,
                    last_rejection,
                    next_nonce: *next_numeric,
                },
            );
        }
    }
    result
}

#[derive(Default)]
struct ThreadResult {
    attempts: u64,
    next_nonce: Option<u64>,
}

fn score_range(
    scorer: &Scorer,
    task: &ScorerTask,
    counters: &CandidateCounters,
    start: u64,
    end: u64,
    stop: &AtomicBool,
    sender: &mpsc::Sender<ScorerEvent>,
) -> ThreadResult {
    let mut result = ThreadResult::default();
    let mut input = ScoreInput {
        targets: task.targets.clone(),
        shift_limit: task.shift_limit,
        parent_ann: task.parent_ann.clone(),
        parent_shift: task.parent_shift,
        parent_is_root: task.parent_is_root,
        public_key: task.public_key,
        nonce: [0u8; NONCE_LEN],
        anchor_digest: task.anchor_digest,
        threshold: task.threshold,
    };
    let started = Instant::now();
    let mut last_progress = Instant::now();
    let mut best: Option<BestView> = None;
    let mut numeric = start;
    let mut next_numeric = next_numeric_nonce(numeric, start, end);
    let mut random = OsRandom;
    let gpu_batch = scorer.supports_batch() && matches!(task.device, Device::Gpu | Device::Auto);
    let mut sampler = task
        .walk
        .as_ref()
        .map(|walk| WalkSampler::new(walk, if gpu_batch { 256 } else { 64 }));
    let craft_spec = task
        .walk
        .as_ref()
        .and_then(|walk| match (&walk.cut, walk.cut_steps) {
            (Some(slots), Some(steps)) => Some(cut_spec(slots, steps)),
            _ => None,
        })
        .unwrap_or_default();
    let mut craft = ScorerCraft {
        scorer,
        task,
        spec: craft_spec,
        threads: if gpu_batch {
            u32::try_from(task.threads.clamp(1, 256)).unwrap_or(1)
        } else {
            1
        },
        // A GPU worker must never spend seconds crafting on a 2-core host;
        // the engine side owns deep craft search, miners only need a cheap
        // counter supply to keep the CUDA queue fed.
        deadline_ms: if gpu_batch { 100 } else { 500 },
    };

    if gpu_batch {
        return score_gpu_range(
            scorer,
            task,
            counters,
            &mut input,
            start,
            end,
            &mut numeric,
            &mut next_numeric,
            &mut random,
            &mut sampler,
            &mut craft,
            &mut best,
            stop,
            sender,
            started,
            &mut last_progress,
        );
    }

    while numeric <= end {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let attempt = sample_attempt(&mut sampler, task, numeric, &mut random, &mut craft);
        input.nonce = attempt.bytes;
        let rating = match scorer.score(&input) {
            Ok(rating) => rating,
            Err(error) => {
                let _ = send_important(
                    sender,
                    ScorerEvent::Fatal {
                        code: if error.code.is_empty() {
                            "scorer.score".into()
                        } else {
                            error.code
                        },
                        message: error.message,
                    },
                );
                break;
            }
        };
        result.attempts += 1;
        counters.attempt();
        match evaluate_candidate(
            rating.score,
            rating.shift,
            Some(rating.parent_error),
            Some(rating.parent_shift),
            task.shift_limit,
            task.threshold,
            task.parent_is_root,
            task.parent_shift,
        ) {
            Err(CandidateRejection::ParentShiftMismatch) => {
                let _ = send_important(
                    sender,
                    ScorerEvent::Fatal {
                        code: "scorer.parent_shift_mismatch".into(),
                        message: format!(
                            "the scorer returned parent shift {}, expected {}",
                            rating.parent_shift, task.parent_shift
                        ),
                    },
                );
                break;
            }
            Err(rejection) => counters.reject(rejection),
            Ok(()) => {
                let beats = best.as_ref().is_none_or(|current| {
                    candidate_beats_best(
                        (rating.score, rating.shift),
                        (current.score, current.shift),
                    )
                });
                if beats {
                    best = Some(BestView {
                        score: rating.score,
                        shift: rating.shift,
                        ranking: rating.ranking.clone(),
                        nonce: attempt.numeric_decimal.clone(),
                        parent_error: Some(rating.parent_error),
                        parent_shift: Some(rating.parent_shift),
                    });
                }
                counters.candidate();
                let candidate = ScoredCandidate {
                    job_id: task.job_id.clone(),
                    nonce: attempt.numeric_decimal.clone(),
                    solution: attempt.bytes,
                    score: rating.score,
                    shift: rating.shift,
                    ranking: rating.ranking,
                    parent_error: rating.parent_error,
                    parent_shift: rating.parent_shift,
                };
                if !send_important(sender, ScorerEvent::Candidate(candidate)) {
                    return result;
                }
            }
        }

        if next_numeric.is_none() {
            // The provider range is a small search window, not a hard stop.
            // Reuse it with fresh entropy until the job deadline or stop.
            numeric = start;
            next_numeric = Some(start);
        } else {
            numeric = next_numeric.unwrap_or(numeric);
            next_numeric = next_numeric_nonce(numeric, start, end);
        }
        result.next_nonce = next_numeric;

        if last_progress.elapsed() >= task.progress_interval {
            last_progress = Instant::now();
            let (attempts, candidates, rejected, last_rejection) = counters.totals();
            send_progress(
                sender,
                ScorerEvent::Progress {
                    attempts,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    best: best.clone(),
                    candidates,
                    rejected,
                    last_rejection,
                    next_nonce: next_numeric,
                },
            );
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_enforces_shift_limit_and_floor() {
        assert_eq!(
            evaluate_candidate(10, 20, None, None, 10, 100, true, 0),
            Err(CandidateRejection::ShiftAboveLimit)
        );
        assert_eq!(
            evaluate_candidate(150, 0, None, None, 10, 100, true, 0),
            Err(CandidateRejection::ScoreBelowFloor)
        );
        assert_eq!(
            evaluate_candidate(150, 1, None, None, 10, 100, true, 0),
            Ok(())
        );
        assert_eq!(
            evaluate_candidate(100, 0, None, None, 10, 100, true, 0),
            Ok(())
        );
    }

    #[test]
    fn gate_fails_closed_on_missing_or_mismatched_parent() {
        assert_eq!(
            evaluate_candidate(5, 2, None, None, 10, 100, false, 2),
            Err(CandidateRejection::ParentRatingUnavailable)
        );
        assert_eq!(
            evaluate_candidate(
                5,
                2,
                Some(PARENT_RATING_UNAVAILABLE),
                Some(2),
                10,
                100,
                false,
                2
            ),
            Err(CandidateRejection::ParentRatingUnavailable)
        );
        assert_eq!(
            evaluate_candidate(5, 2, Some(9), Some(3), 10, 100, false, 2),
            Err(CandidateRejection::ParentShiftMismatch)
        );
    }

    #[test]
    fn gate_requires_strictly_beating_the_parent() {
        // Deeper shift wins regardless of error.
        assert_eq!(
            evaluate_candidate(90, 3, Some(5), Some(2), 10, 100, false, 2),
            Ok(())
        );
        // Shallower shift never wins.
        assert_eq!(
            evaluate_candidate(1, 1, Some(5), Some(2), 10, 100, false, 2),
            Err(CandidateRejection::ParentNotBeaten)
        );
        // Same shift needs a strictly lower error.
        assert_eq!(
            evaluate_candidate(5, 2, Some(5), Some(2), 10, 100, false, 2),
            Err(CandidateRejection::ParentNotBeaten)
        );
        assert_eq!(
            evaluate_candidate(4, 2, Some(5), Some(2), 10, 100, false, 2),
            Ok(())
        );
    }

    #[test]
    fn best_prefers_shift_then_error() {
        assert!(candidate_beats_best((10, 3), (1, 2)));
        assert!(!candidate_beats_best((1, 2), (10, 3)));
        assert!(candidate_beats_best((4, 2), (5, 2)));
        assert!(!candidate_beats_best((5, 2), (4, 2)));
        assert!(!candidate_beats_best((4, 2), (4, 2)));
    }
}
