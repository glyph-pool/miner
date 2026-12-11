//! C ABI loader for the native scorer library.
//!
//! There is no subprocess and no sidecar: the same shared library is opened
//! with `libloading` and called in-process. The library is searched explicitly
//! and every failure is typed, so a missing or incompatible library is a state
//! the miner can report instead of a crash.
//!
//! ABI assumed by the miner (v2):
//!
//! ```c
//! const char *glyph_scorer_version(void);
//! uint32_t glyph_scorer_abi_version(void);
//! const char *glyph_scorer_cpu_backend(void);
//! uint32_t glyph_scorer_cpu_feature_mask(void);
//! uint32_t glyph_scorer_capabilities(void);
//! int32_t glyph_scorer_select_backend(uint32_t requested, uint32_t *out_selected,
//!                                     char *error, size_t error_len);
//! int32_t glyph_scorer_init(const uint8_t *mining_seed, size_t seed_len,
//!                           char *error, size_t error_len);
//! int32_t glyph_score_with_parent(
//!     const uint8_t *targets, size_t targets_len, uint32_t shift_limit,
//!     const uint8_t *parent_ann, size_t parent_ann_len, uint32_t parent_shift,
//!     const uint8_t *public_key, const uint8_t *nonce,
//!     const uint8_t *anchor_digest, uint32_t threshold,
//!     uint32_t *out_score, uint32_t *out_shift, uint32_t *out_ranking,
//!     uint32_t *out_parent_error, uint32_t *out_parent_shift,
//!     char *error, size_t error_len);
//! int32_t glyph_score(same inputs, three outputs, error, error_len);
//! void glyph_scorer_shutdown(void);
//! ```
//!
//! Returns 0 on success, negative on failure. The active context from
//! `glyph_scorer_init` carries the mining seed; threshold is the provider's
//! maximum allowed error count. `glyph_score_with_parent` is the normal path
//! because the depth gate needs the parent re-rating; `glyph_score` remains
//! only as a root fallback when that symbol is absent.

use std::ffi::{CStr, c_char};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use gpp_core::Error;
use libloading::Library;

use crate::constants::{ERROR_CAPACITY, SCORER_ABI_VERSION};
use crate::device::{Device, SCORER_BACKEND_CPU};

type VersionFn = unsafe extern "C" fn() -> *const c_char;
type AbiVersionFn = unsafe extern "C" fn() -> u32;
type BackendFn = unsafe extern "C" fn() -> *const c_char;
type FeatureMaskFn = unsafe extern "C" fn() -> u32;
type CapabilitiesFn = unsafe extern "C" fn() -> u32;
type SelectBackendFn = unsafe extern "C" fn(u32, *mut u32, *mut c_char, usize) -> i32;
type InitFn = unsafe extern "C" fn(*const u8, usize, *mut c_char, usize) -> i32;
type ShutdownFn = unsafe extern "C" fn();
type ScoreWithParentFn = unsafe extern "C" fn(
    *const u8,
    usize,
    u32,
    *const u8,
    usize,
    u32,
    *const u8,
    *const u8,
    *const u8,
    u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut c_char,
    usize,
) -> i32;
type AnnShapeFn = unsafe extern "C" fn(
    *const u8,
    usize,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut c_char,
    usize,
) -> i32;
type ProbeFn = unsafe extern "C" fn(
    *const u8,
    usize,
    u32,
    *const u8,
    usize,
    u32,
    *const u32,
    *const u32,
    usize,
    *mut u32,
    *mut u32,
    *mut c_char,
    usize,
) -> i32;

type CraftFn = unsafe extern "C" fn(
    *const u8,
    *const u8,
    *const u8,
    usize,
    u32,
    u32,
    *const c_char,
    usize,
    u64,
    u32,
    u64,
    u32,
    u32,
    *mut u64,
    *mut u32,
    usize,
    *mut usize,
    *mut u64,
    *mut c_char,
    usize,
) -> i32;
type ScoreBatchActiveFn = unsafe extern "C" fn(
    *const u8,
    usize,
    u32,
    *const u8,
    usize,
    u32,
    *const u8,
    *const u8,
    usize,
    *const u8,
    *mut u32,
    *mut u32,
    *mut c_char,
    usize,
) -> i32;
type ParentRatingFn = unsafe extern "C" fn(
    *const u8,
    usize,
    u32,
    *const u8,
    usize,
    u32,
    *mut u32,
    *mut u32,
    *mut c_char,
    usize,
) -> i32;
type ScoreFn = unsafe extern "C" fn(
    *const u8,
    usize,
    u32,
    *const u8,
    usize,
    u32,
    *const u8,
    *const u8,
    *const u8,
    u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut c_char,
    usize,
) -> i32;

/// Library paths plus the configured device mode.
#[derive(Debug, Clone)]
pub struct ScorerConfig {
    pub library_paths: Vec<PathBuf>,
    pub device: Device,
}

/// One scoring request bound to a job.
#[derive(Debug, Clone)]
pub struct ScoreInput {
    pub targets: Vec<u8>,
    pub shift_limit: u8,
    pub parent_ann: Vec<u8>,
    pub parent_shift: u8,
    pub parent_is_root: bool,
    pub public_key: [u8; 32],
    pub nonce: [u8; 32],
    pub anchor_digest: [u8; 32],
    pub threshold: u64,
}

/// A successful rating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Score {
    /// Wrong-output count, 0..8760; lower is better.
    pub score: u32,
    pub shift: u8,
    /// Decimal string, because it is distinct from the local depth comparison.
    pub ranking: String,
    /// Parent network rating on the child's task frames, before mutation.
    /// `0xffff_ffff` is core's sentinel for "parent could not be rated" and
    /// must reject the candidate.
    pub parent_error: u32,
    /// Parent shift from the same re-rating; 0 on the root fallback.
    pub parent_shift: u8,
}

/// Immutable facts about the loaded library.
#[derive(Debug, Clone)]
pub struct ScorerMetadata {
    pub version: String,
    pub abi: u32,
    pub backend: String,
    pub features: u32,
    pub feature_mask: Option<u32>,
    pub capabilities: Option<u32>,
    pub path: PathBuf,
}

/// Structural summary used by the decoupling planner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnShape {
    pub core: u32,
    pub cone: u32,
    pub readers: u32,
    pub coupled: bool,
    pub free: u32,
}

/// One native craft search. The scorer hashes nonce candidates against the
/// active mining seed and returns the first `want` counters whose walk changes
/// satisfy `spec` (`cut:S:s,s` for root cut walks).
#[derive(Debug, Clone)]
pub struct CraftRequest<'a> {
    pub public_key: &'a [u8; 32],
    pub anchor_digest: &'a [u8; 32],
    pub parent_ann: &'a [u8],
    pub changes_per_step: u8,
    pub mutation_budget: u8,
    pub spec: &'a str,
    pub salt: u64,
    pub want: u32,
    pub max_tries: u64,
    pub threads: u32,
    pub deadline_ms: u32,
}

/// A crafted nonce counter and the mutation budget the scorer reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CraftHit {
    pub counter: u64,
    pub mutation_budget: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CraftResult {
    pub hits: Vec<CraftHit>,
    pub tries: u64,
}

/// A loaded scorer library with an initialized context.
pub struct Scorer {
    metadata: ScorerMetadata,
    // Kept alive for the lifetime of the symbol pointers below.
    _library: Library,
    init_fn: InitFn,
    shutdown_fn: Option<ShutdownFn>,
    score_with_parent: Option<ScoreWithParentFn>,
    score_only: Option<ScoreFn>,
    score_batch: Option<ScoreBatchActiveFn>,
    parent_rating: Option<ParentRatingFn>,
    ann_shape: Option<AnnShapeFn>,
    probe: Option<ProbeFn>,
    craft: Option<CraftFn>,
    shutdown_done: AtomicBool,
}

impl Scorer {
    /// Loads the first candidate that opens and matches the pinned ABI, then
    /// validates the configured device against the library. Device selection
    /// is fail-closed: a gpu/auto request the library does not advertise is an
    /// error, never a silent CPU fallback.
    pub fn load(paths: &[PathBuf], device: Device) -> Result<Self, Error> {
        let candidates: Vec<&Path> = paths
            .iter()
            .map(PathBuf::as_path)
            .filter(|path| !is_blank_path(path))
            .collect();
        if candidates.is_empty() {
            return Err(Error::scorer(
                "scorer.library_missing",
                "no scorer library is configured; set GLYPH_SCORER_LIB or reinstall glyph-miner",
            ));
        }

        let mut failures: Vec<String> = Vec::new();
        let mut last_failure: Option<Error> = None;
        for candidate in &candidates {
            match Self::load_one(candidate, device) {
                Ok(scorer) => return Ok(scorer),
                Err(error) => {
                    failures.push(format!("{}: {}", candidate.display(), error.message));
                    last_failure = Some(error);
                }
            }
        }

        let code = match (&last_failure, candidates.len()) {
            (Some(error), 1) => error.code.clone(),
            _ => "scorer.unavailable".to_string(),
        };
        Err(Error::scorer(
            code,
            format!(
                "cannot load the scorer library; tried {}",
                failures.join("; ")
            ),
        ))
    }

    pub fn load_with_config(config: &ScorerConfig) -> Result<Self, Error> {
        Self::load(&config.library_paths, config.device)
    }

    fn load_one(path: &Path, device: Device) -> Result<Self, Error> {
        // SAFETY: opening a shared library is inherently unsafe; the ABI
        // signatures below are pinned to the scorer library version.
        let library = unsafe { Library::new(path) }.map_err(|cause| {
            Error::scorer(
                "scorer.unavailable",
                format!(
                    "cannot load the scorer library at {}: {cause}",
                    path.display()
                ),
            )
        })?;

        let version_symbol = unsafe { library.get::<VersionFn>(b"glyph_scorer_version\0") };
        let abi_symbol = unsafe { library.get::<AbiVersionFn>(b"glyph_scorer_abi_version\0") };
        let backend_symbol = unsafe { library.get::<BackendFn>(b"glyph_scorer_cpu_backend\0") };
        let init_symbol = unsafe { library.get::<InitFn>(b"glyph_scorer_init\0") };
        let score_with_parent_symbol =
            unsafe { library.get::<ScoreWithParentFn>(b"glyph_score_with_parent\0") };
        let score_symbol = unsafe { library.get::<ScoreFn>(b"glyph_score\0") };
        let score_batch = unsafe {
            library
                .get::<ScoreBatchActiveFn>(b"glyph_scorer_score_batch_active\0")
                .ok()
                .map(|symbol| *symbol)
        };
        let parent_rating = unsafe {
            library
                .get::<ParentRatingFn>(b"glyph_scorer_parent_rating_active ")
                .ok()
                .map(|symbol| *symbol)
        };
        let ann_shape = unsafe {
            library
                .get::<AnnShapeFn>(b"glyph_scorer_ann_shape\0")
                .ok()
                .map(|symbol| *symbol)
        };
        let probe = unsafe {
            library
                .get::<ProbeFn>(b"glyph_scorer_probe\0")
                .ok()
                .map(|symbol| *symbol)
        };
        let craft = unsafe {
            library
                .get::<CraftFn>(b"glyph_scorer_craft\0")
                .ok()
                .map(|symbol| *symbol)
        };
        let shutdown = unsafe { library.get::<ShutdownFn>(b"glyph_scorer_shutdown\0") }
            .ok()
            .map(|symbol| *symbol);

        let (Ok(version_fn), Ok(abi_fn), Ok(backend_fn), Ok(init_symbol)) =
            (version_symbol, abi_symbol, backend_symbol, init_symbol)
        else {
            return Err(Error::scorer(
                "scorer.abi_mismatch",
                "the scorer library does not export glyph_scorer_version, glyph_scorer_abi_version, glyph_scorer_cpu_backend, glyph_scorer_init and glyph_score_with_parent (or a root-only glyph_score fallback)",
            ));
        };

        let init_fn: InitFn = *init_symbol;
        let score_with_parent = score_with_parent_symbol.ok().map(|symbol| *symbol);
        let score_only = score_symbol.ok().map(|symbol| *symbol);
        if score_with_parent.is_none() && score_only.is_none() {
            return Err(Error::scorer(
                "scorer.abi_mismatch",
                "the scorer library exports neither glyph_score_with_parent nor glyph_score",
            ));
        }

        // SAFETY: symbol signatures are pinned by the ABI version check below.
        let abi = unsafe { abi_fn() };
        if abi != SCORER_ABI_VERSION {
            return Err(Error::scorer(
                "scorer.abi_mismatch",
                format!(
                    "the scorer library exports ABI {abi}; this miner requires ABI {SCORER_ABI_VERSION}"
                ),
            ));
        }

        // SAFETY: null-terminated static string per the ABI.
        let backend = unsafe { c_string(backend_fn()) }.ok_or_else(|| {
            Error::scorer(
                "scorer.version_unreadable",
                "glyph_scorer_cpu_backend failed",
            )
        })?;
        if backend != "avx512" && backend != "avx2" && backend != "scalar" {
            return Err(Error::scorer(
                "scorer.abi_mismatch",
                format!(
                    "the scorer library reported an unknown CPU backend: {}",
                    if backend.is_empty() {
                        "(empty)"
                    } else {
                        backend.as_str()
                    }
                ),
            ));
        }

        let feature_mask =
            unsafe { library.get::<FeatureMaskFn>(b"glyph_scorer_cpu_feature_mask\0") }
                .ok()
                // SAFETY: symbol signature pinned by the ABI.
                .map(|symbol| unsafe { (*symbol)() });

        let capabilities = unsafe { library.get::<CapabilitiesFn>(b"glyph_scorer_capabilities\0") }
            .ok()
            // SAFETY: symbol signature pinned by the ABI.
            .map(|symbol| unsafe { (*symbol)() });

        let select_backend = unsafe {
            library
                .get::<SelectBackendFn>(b"glyph_scorer_select_backend\0")
                .ok()
                .map(|symbol| *symbol)
        };
        let selected_mask = validate_backend(select_backend, capabilities, device.request_mask())?;
        let backend = if (selected_mask & crate::device::SCORER_BACKEND_GPU) != 0 {
            "cuda".to_string()
        } else {
            backend
        };

        // SAFETY: null-terminated static string per the ABI.
        let version = unsafe { c_string(version_fn()) }
            .filter(|version| !version.is_empty())
            .ok_or_else(|| {
                Error::scorer(
                    "scorer.version_unreadable",
                    "glyph_scorer_version returned no version",
                )
            })?;

        Ok(Scorer {
            metadata: ScorerMetadata {
                version,
                abi,
                backend,
                features: feature_mask.unwrap_or(0),
                feature_mask,
                capabilities,
                path: path.to_path_buf(),
            },
            _library: library,
            init_fn,
            shutdown_fn: shutdown,
            score_with_parent,
            score_only,
            score_batch,
            parent_rating,
            ann_shape,
            probe,
            craft,
            shutdown_done: AtomicBool::new(false),
        })
    }

    pub fn metadata(&self) -> &ScorerMetadata {
        &self.metadata
    }

    /// Structural summary of a canonical ANN under the active context.
    pub fn ann_shape(&self, ann: &[u8]) -> Result<AnnShape, Error> {
        let Some(ann_shape) = self.ann_shape else {
            return Err(Error::scorer(
                "scorer.abi_mismatch",
                "this scorer library does not export glyph_scorer_ann_shape",
            ));
        };
        let mut core = 0u32;
        let mut cone = 0u32;
        let mut readers = 0u32;
        let mut coupled = 0u32;
        let mut free = 0u32;
        let mut error_buffer = [0 as c_char; ERROR_CAPACITY];
        let status = unsafe {
            ann_shape(
                ann.as_ptr(),
                ann.len(),
                &mut core,
                &mut cone,
                &mut readers,
                &mut coupled,
                &mut free,
                error_buffer.as_mut_ptr(),
                error_buffer.len(),
            )
        };
        if status != 0 {
            return Err(Error::scorer(
                "scorer.ann_shape",
                status_message(&error_buffer, "glyph_scorer_ann_shape", status),
            ));
        }
        Ok(AnnShape {
            core,
            cone,
            readers,
            coupled: coupled != 0,
            free,
        })
    }

    /// Exact single-rewire ratings. The caller supplies (slot, target) pairs;
    /// every candidate is replayed by the CPU reference engine.
    pub fn probe(
        &self,
        input: &ScoreInput,
        rewires: &[(u32, u32)],
    ) -> Result<Vec<(u32, u32)>, Error> {
        let Some(probe) = self.probe else {
            return Err(Error::scorer(
                "scorer.abi_mismatch",
                "this scorer library does not export glyph_scorer_probe",
            ));
        };
        if rewires.is_empty() {
            return Ok(Vec::new());
        }
        let mut slots = Vec::with_capacity(rewires.len());
        let mut targets = Vec::with_capacity(rewires.len());
        for &(slot, target) in rewires {
            slots.push(slot);
            targets.push(target);
        }
        let mut errors = vec![0u32; rewires.len()];
        let mut shifts = vec![0u32; rewires.len()];
        let mut error_buffer = [0 as c_char; ERROR_CAPACITY];
        let status = unsafe {
            probe(
                input.targets.as_ptr(),
                input.targets.len(),
                u32::from(input.shift_limit),
                input.parent_ann.as_ptr(),
                input.parent_ann.len(),
                u32::from(input.parent_shift),
                slots.as_ptr(),
                targets.as_ptr(),
                rewires.len(),
                errors.as_mut_ptr(),
                shifts.as_mut_ptr(),
                error_buffer.as_mut_ptr(),
                error_buffer.len(),
            )
        };
        if status != 0 {
            return Err(Error::scorer(
                "scorer.probe",
                status_message(&error_buffer, "glyph_scorer_probe", status),
            ));
        }
        Ok(errors.into_iter().zip(shifts).collect())
    }

    /// True when this library exposes the native craft search.
    pub fn supports_craft(&self) -> bool {
        self.craft.is_some()
    }

    /// Searches nonce counters whose walk changes satisfy `request.spec`.
    ///
    /// A deadline is not an error when the library already produced hits: the
    /// partial result is returned, and the caller can use it before a refill.
    pub fn craft(&self, request: &CraftRequest<'_>) -> Result<CraftResult, Error> {
        let Some(craft) = self.craft else {
            return Err(Error::scorer(
                "scorer.abi_mismatch",
                "this scorer library does not export glyph_scorer_craft",
            ));
        };
        if request.parent_ann.is_empty() {
            return Err(Error::scorer(
                "scorer.invalid_input",
                "parent ANN must not be empty",
            ));
        }
        if request.want == 0 {
            return Ok(CraftResult {
                hits: Vec::new(),
                tries: 0,
            });
        }
        let capacity = request.want as usize;
        let mut counters = vec![0u64; capacity];
        let mut ks = vec![0u32; capacity];
        let mut out_count = 0usize;
        let mut out_tries = 0u64;
        let mut error_buffer = [0 as c_char; ERROR_CAPACITY];
        // SAFETY: every pointer refers to a live buffer for the call; the
        // length arguments match those buffers; the spec is valid UTF-8.
        let status = unsafe {
            craft(
                request.public_key.as_ptr(),
                request.anchor_digest.as_ptr(),
                request.parent_ann.as_ptr(),
                request.parent_ann.len(),
                u32::from(request.changes_per_step),
                u32::from(request.mutation_budget),
                request.spec.as_ptr().cast::<c_char>(),
                request.spec.len(),
                request.salt,
                request.want,
                request.max_tries,
                request.threads,
                request.deadline_ms,
                counters.as_mut_ptr(),
                ks.as_mut_ptr(),
                capacity,
                &mut out_count,
                &mut out_tries,
                error_buffer.as_mut_ptr(),
                error_buffer.len(),
            )
        };
        let count = out_count.min(capacity);
        if status != 0 && count == 0 {
            return Err(Error::scorer(
                "scorer.craft",
                status_message(&error_buffer, "glyph_scorer_craft", status),
            ));
        }
        counters.truncate(count);
        ks.truncate(count);
        Ok(CraftResult {
            hits: counters
                .into_iter()
                .zip(ks)
                .map(|(counter, mutation_budget)| CraftHit {
                    counter,
                    mutation_budget,
                })
                .collect(),
            tries: out_tries,
        })
    }

    /// True when this library exposes the batched CUDA entry point.
    pub fn supports_batch(&self) -> bool {
        self.score_batch.is_some()
    }

    /// Scores a batch of ant nonces. Parent ratings are supplied by the
    /// caller because the batch kernel returns child ratings only.
    /// Rate the unmutated parent on this task's frames. Implemented by a
    /// single-block CUDA kernel; avoids a full CPU walk in every GPU worker.
    pub fn parent_rating(
        &self,
        targets: &[u8],
        shift_limit: u32,
        parent_ann: &[u8],
        parent_shift: u32,
    ) -> Result<(u32, u8), Error> {
        let Some(parent_rating) = self.parent_rating else {
            return Err(Error::scorer(
                "scorer.parent_rating_unavailable",
                "the scorer library does not export glyph_scorer_parent_rating_active",
            ));
        };
        let mut error_buffer = [0 as c_char; 512];
        let mut out_error = 0u32;
        let mut out_shift = 0u32;
        // SAFETY: slices are valid for the call and output pointers are local.
        let status = unsafe {
            parent_rating(
                targets.as_ptr(),
                targets.len(),
                shift_limit,
                parent_ann.as_ptr(),
                parent_ann.len(),
                parent_shift,
                &mut out_error,
                &mut out_shift,
                error_buffer.as_mut_ptr(),
                error_buffer.len(),
            )
        };
        if status != 0 {
            return Err(Error::scorer(
                "scorer.parent_rating",
                status_message(&error_buffer, "glyph_scorer_parent_rating_active", status),
            ));
        }
        let shift = u8::try_from(out_shift)
            .map_err(|_| Error::scorer("scorer.invalid_shift", "parent shift is out of range"))?;
        Ok((out_error, shift))
    }

    pub fn score_batch(
        &self,
        input: &ScoreInput,
        nonces: &[[u8; 32]],
        parent_error: u32,
        parent_shift: u8,
    ) -> Result<Vec<Score>, Error> {
        let Some(score_batch) = self.score_batch else {
            return Err(Error::scorer(
                "scorer.abi_mismatch",
                "this scorer library does not export glyph_scorer_score_batch_active",
            ));
        };
        if nonces.is_empty() {
            return Ok(Vec::new());
        }
        let mut flat = Vec::with_capacity(nonces.len() * 32);
        for nonce in nonces {
            flat.extend_from_slice(nonce);
        }
        let mut errors = vec![0u32; nonces.len()];
        let mut shifts = vec![0u32; nonces.len()];
        let mut error_buffer = [0 as c_char; ERROR_CAPACITY];
        let status = unsafe {
            score_batch(
                input.targets.as_ptr(),
                input.targets.len(),
                u32::from(input.shift_limit),
                input.parent_ann.as_ptr(),
                input.parent_ann.len(),
                u32::from(input.parent_shift),
                input.public_key.as_ptr(),
                flat.as_ptr(),
                nonces.len(),
                input.anchor_digest.as_ptr(),
                errors.as_mut_ptr(),
                shifts.as_mut_ptr(),
                error_buffer.as_mut_ptr(),
                error_buffer.len(),
            )
        };
        if status != 0 {
            return Err(Error::scorer(
                "scorer.score_batch",
                status_message(&error_buffer, "glyph_scorer_score_batch_active", status),
            ));
        }
        Ok(errors
            .into_iter()
            .zip(shifts)
            .map(|(score, shift)| Score {
                score,
                shift: shift.min(u32::from(u8::MAX)) as u8,
                ranking: format!(
                    "{:08x}",
                    ((0xFFFFu32 - (shift & 0xFFFF)) << 16) | (score & 0xFFFF)
                ),
                parent_error,
                parent_shift,
            })
            .collect())
    }

    /// Initializes the epoch random pool from the job mining seed.
    pub fn init(&self, mining_seed: &[u8; 32]) -> Result<(), Error> {
        let mut error_buffer = [0 as c_char; ERROR_CAPACITY];
        // SAFETY: buffers are valid for the duration of the call and the seed
        // length matches the ABI.
        let status = unsafe {
            (self.init_fn)(
                mining_seed.as_ptr(),
                mining_seed.len(),
                error_buffer.as_mut_ptr(),
                error_buffer.len(),
            )
        };
        if status != 0 {
            return Err(Error::scorer(
                "scorer.init_failed",
                status_message(&error_buffer, "glyph_scorer_init", status),
            ));
        }
        Ok(())
    }

    /// Scores one candidate. `&self` allows repeated calls from a dedicated
    /// scoring thread while the library handle is shared.
    pub fn score(&self, input: &ScoreInput) -> Result<Score, Error> {
        if input.targets.is_empty() || input.parent_ann.is_empty() {
            return Err(Error::scorer(
                "scorer.invalid_input",
                "targets and parent ANN must not be empty",
            ));
        }
        if input.parent_shift > 168 {
            return Err(Error::scorer(
                "scorer.invalid_parent_shift",
                "parentShift must be in 0..168",
            ));
        }
        if input.parent_shift > input.shift_limit {
            return Err(Error::scorer(
                "scorer.invalid_parent_shift",
                "parentShift must not exceed shiftLimit",
            ));
        }
        if input.threshold > u64::from(u32::MAX) {
            return Err(Error::scorer(
                "scorer.threshold",
                "the scoring threshold does not fit uint32",
            ));
        }

        let mut out_score = 0u32;
        let mut out_shift = 0u32;
        let mut out_ranking = 0u32;
        let mut out_parent_error = 0u32;
        let mut out_parent_shift = 0u32;
        let mut error_buffer = [0 as c_char; ERROR_CAPACITY];
        let threshold = input.threshold as u32;
        let shift_limit = u32::from(input.shift_limit);
        let parent_shift = u32::from(input.parent_shift);

        let (call_name, status, has_parent) = if let Some(score_with_parent) =
            self.score_with_parent
        {
            // SAFETY: every slice is non-empty and valid for its length; output
            // pointers refer to live locals.
            let status = unsafe {
                score_with_parent(
                    input.targets.as_ptr(),
                    input.targets.len(),
                    shift_limit,
                    input.parent_ann.as_ptr(),
                    input.parent_ann.len(),
                    parent_shift,
                    input.public_key.as_ptr(),
                    input.nonce.as_ptr(),
                    input.anchor_digest.as_ptr(),
                    threshold,
                    &mut out_score,
                    &mut out_shift,
                    &mut out_ranking,
                    &mut out_parent_error,
                    &mut out_parent_shift,
                    error_buffer.as_mut_ptr(),
                    error_buffer.len(),
                )
            };
            ("glyph_score_with_parent", status, true)
        } else {
            if !input.parent_is_root {
                return Err(Error::scorer(
                    "scorer.abi_mismatch",
                    "glyph_score_with_parent is unavailable; refusing to score a non-root parent without a parent rating",
                ));
            }
            let Some(score_only) = self.score_only else {
                return Err(Error::scorer(
                    "scorer.abi_mismatch",
                    "no glyph_score symbol is available",
                ));
            };
            // SAFETY: same invariants as the parent-aware call.
            let status = unsafe {
                score_only(
                    input.targets.as_ptr(),
                    input.targets.len(),
                    shift_limit,
                    input.parent_ann.as_ptr(),
                    input.parent_ann.len(),
                    parent_shift,
                    input.public_key.as_ptr(),
                    input.nonce.as_ptr(),
                    input.anchor_digest.as_ptr(),
                    threshold,
                    &mut out_score,
                    &mut out_shift,
                    &mut out_ranking,
                    error_buffer.as_mut_ptr(),
                    error_buffer.len(),
                )
            };
            ("glyph_score", status, false)
        };

        if status != 0 {
            let code = scorer_error_code(status).unwrap_or("scorer.score_failed");
            return Err(Error::scorer(
                code,
                status_message(&error_buffer, call_name, status),
            ));
        }

        if out_score > 0xffff {
            return Err(Error::scorer(
                "scorer.invalid_result",
                format!("{call_name} returned out-of-range outputs"),
            ));
        }
        let shift = u8::try_from(out_shift).map_err(|_| {
            Error::scorer(
                "scorer.invalid_result",
                format!("{call_name} returned out-of-range shift {out_shift}"),
            )
        })?;

        let (parent_error, parent_shift) = if has_parent {
            let parent_unrated = out_parent_error == crate::rating::PARENT_RATING_UNAVAILABLE;
            let parent_shift = if parent_unrated {
                0
            } else if out_parent_shift > 168 {
                return Err(Error::scorer(
                    "scorer.invalid_result",
                    format!("{call_name} returned out-of-range outputs"),
                ));
            } else {
                out_parent_shift as u8
            };
            (out_parent_error, parent_shift)
        } else {
            (0, 0)
        };

        Ok(Score {
            score: out_score,
            shift,
            ranking: out_ranking.to_string(),
            parent_error,
            parent_shift,
        })
    }

    /// Releases the library's global context. Safe to call more than once;
    /// also called when the handle is dropped.
    pub fn shutdown(&self) {
        if self.shutdown_done.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(shutdown) = self.shutdown_fn {
            // SAFETY: the symbol is exported by the pinned ABI and has no
            // arguments.
            unsafe { shutdown() };
        }
    }
}

impl std::fmt::Debug for Scorer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scorer")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

impl Drop for Scorer {
    fn drop(&mut self) {
        // The library keeps one global context shared by every Scorer handle in
        // this process. Dropping an old job's handle must not clear the context
        // a replacement job just initialized; the next init replaces it and the
        // process exit releases it.
    }
}

/// Empty and whitespace-only candidate paths are treated as unset.
fn is_blank_path(path: &Path) -> bool {
    path.to_str()
        .map(|value| value.trim().is_empty())
        .unwrap_or_else(|| path.as_os_str().is_empty())
}

fn validate_backend(
    select_backend: Option<SelectBackendFn>,
    capabilities: Option<u32>,
    requested: u32,
) -> Result<u32, Error> {
    let Some(select_backend) = select_backend else {
        // ABI v2 libraries export select_backend. Without it, only an
        // unambiguous CPU request is accepted; GPU/auto fail closed because the
        // selection cannot be validated.
        let advertised = capabilities.unwrap_or(SCORER_BACKEND_CPU);
        let cpu_selected =
            requested == SCORER_BACKEND_CPU && (advertised & SCORER_BACKEND_CPU) != 0;
        if !cpu_selected {
            return Err(Error::scorer(
                "scorer.backend_unavailable",
                format!(
                    "this scorer library does not support the requested device mask {requested} (capabilities {advertised})"
                ),
            ));
        }
        return Ok(SCORER_BACKEND_CPU);
    };

    let mut selected = 0u32;
    let mut error_buffer = [0 as c_char; ERROR_CAPACITY];
    // SAFETY: output pointers refer to live locals and the buffer length is
    // passed alongside it.
    let status = unsafe {
        select_backend(
            requested,
            &mut selected,
            error_buffer.as_mut_ptr(),
            error_buffer.len(),
        )
    };
    if status != 0 {
        let code = scorer_error_code(status).unwrap_or("scorer.backend_unavailable");
        return Err(Error::scorer(
            code,
            status_message(&error_buffer, "glyph_scorer_select_backend", status),
        ));
    }
    if selected == 0 || selected != requested {
        return Err(Error::scorer(
            "scorer.backend_unavailable",
            format!(
                "glyph_scorer_select_backend selected mask {selected} for request {requested}; refusing a partial or substituted device"
            ),
        ));
    }
    Ok(selected)
}

/// The C error buffer is NUL-terminated; read up to the first NUL and trim.
fn status_message(buffer: &[c_char], call: &str, status: i32) -> String {
    // SAFETY: buffer is a live array of c_char; the byte slice is valid for its
    // length. The ABI promises NUL termination within the buffer.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len()) };
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    let message = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
    if message.is_empty() {
        format!("{call} returned {status}")
    } else {
        message
    }
}

/// # Safety
/// `pointer` must be null or point to a NUL-terminated string that stays valid
/// for the read.
unsafe fn c_string(pointer: *const c_char) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: caller guarantees a valid NUL-terminated string.
    Some(
        unsafe { CStr::from_ptr(pointer) }
            .to_string_lossy()
            .trim()
            .to_string(),
    )
}

fn scorer_error_code(status: i32) -> Option<&'static str> {
    Some(match status {
        -1 => "scorer.invalid_argument",
        -2 => "scorer.no_context",
        -3 => "scorer.invalid_task",
        -4 => "scorer.task_hash_mismatch",
        -5 => "scorer.invalid_ann",
        -6 => "scorer.invalid_nonce",
        -7 => "scorer.invalid_parent_shift",
        -8 => "scorer.threshold_mismatch",
        -9 => "scorer.deadline_exceeded",
        -10 => "scorer.walk_timeout",
        -11 => "scorer.internal",
        -12 => "scorer.busy",
        -13 => "scorer.backend_unavailable",
        _ => return None,
    })
}
