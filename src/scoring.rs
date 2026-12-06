//! Safe wrapper over the native bpp9000 scoring engine.
//!
//! The engine owns the 512 MiB `random2` pool plus one working network. Rust
//! owns leases, task transport and scheduling; nothing here fabricates a score.

use anyhow::{Context, Result, anyhow, bail};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::str::FromStr;

pub const POPULATION: usize = 1024;
pub const SEQUENCE_LENGTH: usize = 8928;
pub const WINDOW_WIDTH: usize = 8760;
pub const SHIFT_CAP: u32 = 168;
pub const ADVANCE_THRESHOLD: u32 = 3504;
pub const SOLUTION_THRESHOLD: u32 = 4350;
pub const ANN_BYTES: usize = 34_816;
/// Mutation seeds per walk: MUTATIONS * MAX_CHANGES_PER_STEP.
pub const MUTATION_SEEDS: usize = 10_000;
pub const INVALID_ERROR: u32 = 0xFFFF_FFFF;

#[repr(C)]
struct EngineHandle {
    _private: [u8; 0],
}

/// Epoch parameters handed to the kernel. The engine refuses a population that
/// does not match its compiled layout, or thresholds outside the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineConfig {
    pub advance_threshold: u32,
    pub population: u32,
    pub solution_threshold: u32,
    pub shift_limit: u32,
}

impl Default for EngineConfig {
    /// Reference production values; live callers must pass the epoch's own
    /// values instead of relying on these.
    fn default() -> Self {
        Self {
            advance_threshold: ADVANCE_THRESHOLD,
            population: POPULATION as u32,
            solution_threshold: SOLUTION_THRESHOLD,
            shift_limit: SHIFT_CAP,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawConfig {
    advance_threshold: u32,
    population: u32,
    solution_threshold: u32,
    shift_limit: u32,
}

impl From<EngineConfig> for RawConfig {
    fn from(config: EngineConfig) -> Self {
        Self {
            advance_threshold: config.advance_threshold,
            population: config.population,
            solution_threshold: config.solution_threshold,
            shift_limit: config.shift_limit,
        }
    }
}

#[repr(C)]
struct RawResult {
    error: u32,
    shift: u32,
    ticks: u64,
    ann: [u8; ANN_BYTES],
}

unsafe extern "C" {
    fn gpm_avx2_available() -> c_int;
    fn gpm_avx512_available() -> c_int;
    fn gpm_engine_new(
        seed: *const u8,
        task_path: *const c_char,
        engine_kind: c_int,
        config: *const RawConfig,
        error: *mut c_char,
        error_len: usize,
    ) -> *mut EngineHandle;
    fn gpm_engine_free(handle: *mut EngineHandle);
    fn gpm_engine_kind(handle: *const EngineHandle) -> c_int;
    fn gpm_engine_config_read(handle: *const EngineHandle, config: *mut RawConfig);
    fn gpm_engine_load_targets(
        handle: *mut EngineHandle,
        targets: *const u8,
        count: usize,
        error: *mut c_char,
        error_len: usize,
    ) -> c_int;
    fn gpm_engine_root(handle: *mut EngineHandle, pubkey: *const u8, ann_out: *mut u8) -> c_int;
    fn gpm_engine_root_digest(
        handle: *mut EngineHandle,
        pubkey: *const u8,
        digest: *mut u8,
    ) -> c_int;
    fn gpm_engine_score(
        handle: *mut EngineHandle,
        pubkey: *const u8,
        nonce: *const u8,
        result: *mut RawResult,
    ) -> c_int;
    fn gpm_engine_score_from_parent(
        handle: *mut EngineHandle,
        parent_ann: *const u8,
        parent_shift: u32,
        pubkey: *const u8,
        nonce: *const u8,
        anchor: *const u8,
        limit: u32,
        result: *mut RawResult,
    ) -> c_int;
    fn gpm_engine_parent_rating(
        handle: *mut EngineHandle,
        parent_ann: *const u8,
        parent_shift: u32,
        limit: u32,
        result: *mut RawResult,
    ) -> c_int;
    fn gpm_ann_digest(ann: *const u8, out32: *mut u8);
    fn gpm_engine_mutation_seeds(
        handle: *mut EngineHandle,
        pubkey: *const u8,
        nonce: *const u8,
        anchor_or_null: *const u8,
        out: *mut u64,
    );
    fn gpm_engine_targets(handle: *mut EngineHandle, out: *mut u8, capacity: usize) -> c_int;
    fn gpm_engine_control_output(handle: *mut EngineHandle, control: *mut u32, output: *mut u32);
}

/// Tick kernel selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineKind {
    /// Runtime dispatch; currently the scalar oracle because the AVX2 gather
    /// kernel measures slower on the reference host.
    Auto,
    Scalar,
    Avx2,
    Avx512,
}

impl EngineKind {
    fn code(self) -> c_int {
        match self {
            EngineKind::Auto => 0,
            EngineKind::Scalar => 1,
            EngineKind::Avx2 => 2,
            EngineKind::Avx512 => 3,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            EngineKind::Auto => "auto",
            EngineKind::Scalar => "scalar",
            EngineKind::Avx2 => "avx2",
            EngineKind::Avx512 => "avx512",
        }
    }
}

impl FromStr for EngineKind {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "auto" => Ok(EngineKind::Auto),
            "scalar" => Ok(EngineKind::Scalar),
            "avx2" => Ok(EngineKind::Avx2),
            "avx512" => Ok(EngineKind::Avx512),
            other => Err(format!(
                "unknown engine '{other}' (auto|scalar|avx2|avx512)"
            )),
        }
    }
}

pub fn avx2_available() -> bool {
    // SAFETY: pure CPU feature probe.
    unsafe { gpm_avx2_available() != 0 }
}

pub fn avx512_available() -> bool {
    // SAFETY: pure CPU feature probe.
    unsafe { gpm_avx512_available() != 0 }
}

/// Fastest exact CPU kernel this host can run. `Auto` deliberately stays on
/// the scalar oracle, so mining must opt into the vector kernels explicitly.
/// The native constructor falls back to the widest usable kernel when a
/// requested one is unavailable.
pub fn fastest_cpu_engine() -> EngineKind {
    if avx512_available() {
        EngineKind::Avx512
    } else if avx2_available() {
        EngineKind::Avx2
    } else {
        EngineKind::Scalar
    }
}

/// One completed walk result.
#[derive(Clone, Debug)]
pub struct Scored {
    pub error: u32,
    pub shift: u32,
    pub ticks: u64,
    pub ann: Vec<u8>,
    pub valid: bool,
}

impl Scored {
    pub fn clears_floor(&self, threshold: u32) -> bool {
        self.valid && (self.shift > 0 || self.error <= threshold)
    }
}

pub struct Engine {
    handle: *mut EngineHandle,
}

// The engine is single-threaded mutable state; Send lets a worker move one
// engine into its own thread, but it is never shared concurrently.
unsafe impl Send for Engine {}

impl Engine {
    pub fn new(
        seed: [u8; 32],
        task: &Path,
        kind: EngineKind,
        config: EngineConfig,
    ) -> Result<Self> {
        Self::new_raw(seed, Some(task), kind, config)
    }

    /// Build an engine over a target sequence carried by a lease instead of a
    /// task file.
    pub fn from_targets(
        seed: [u8; 32],
        targets: &[u8],
        kind: EngineKind,
        config: EngineConfig,
    ) -> Result<Self> {
        let mut engine = Self::new_raw(seed, None, kind, config)?;
        engine.load_targets(targets)?;
        Ok(engine)
    }

    fn new_raw(
        seed: [u8; 32],
        task: Option<&Path>,
        kind: EngineKind,
        config: EngineConfig,
    ) -> Result<Self> {
        let path = match task {
            Some(task) => {
                let path = task
                    .to_str()
                    .context("task path is not valid UTF-8")?
                    .to_string();
                Some(CString::new(path).context("task path contains a NUL byte")?)
            }
            None => None,
        };
        let raw_config = RawConfig::from(config);
        let mut error = [0i8; 512];
        // SAFETY: `seed` is 32 bytes; the path, when present, is NUL-terminated;
        // config is a valid stack value, and the error buffer is valid for the
        // length passed.
        let handle = unsafe {
            gpm_engine_new(
                seed.as_ptr(),
                path.as_ref().map_or(std::ptr::null(), |path| path.as_ptr()),
                kind.code(),
                &raw_config,
                error.as_mut_ptr(),
                512,
            )
        };
        if handle.is_null() {
            // SAFETY: the C side always writes a NUL-terminated message on failure.
            let message = unsafe { CStr::from_ptr(error.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            bail!("failed to initialise scorer: {message}");
        }
        Ok(Self { handle })
    }

    /// The parameters the engine actually runs with.
    pub fn config(&self) -> EngineConfig {
        let mut raw = RawConfig {
            advance_threshold: 0,
            population: 0,
            solution_threshold: 0,
            shift_limit: 0,
        };
        // SAFETY: handle is live and raw is a valid out pointer.
        unsafe { gpm_engine_config_read(self.handle, &mut raw) };
        EngineConfig {
            advance_threshold: raw.advance_threshold,
            population: raw.population,
            solution_threshold: raw.solution_threshold,
            shift_limit: raw.shift_limit,
        }
    }

    pub fn kind(&self) -> EngineKind {
        // SAFETY: handle is live for the lifetime of the wrapper.
        match unsafe { gpm_engine_kind(self.handle) } {
            3 => EngineKind::Avx512,
            2 => EngineKind::Avx2,
            _ => EngineKind::Scalar,
        }
    }

    pub fn load_targets(&mut self, targets: &[u8]) -> Result<()> {
        let mut error = [0i8; 512];
        // SAFETY: targets slice is valid for its length.
        let ok = unsafe {
            gpm_engine_load_targets(
                self.handle,
                targets.as_ptr(),
                targets.len(),
                error.as_mut_ptr(),
                512,
            )
        };
        if ok == 0 {
            // SAFETY: the C side writes a NUL-terminated message on failure.
            let message = unsafe { CStr::from_ptr(error.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            bail!("failed to load targets: {message}");
        }
        Ok(())
    }

    pub fn root_ann(&mut self, pubkey: &[u8; 32]) -> Vec<u8> {
        let mut ann = vec![0u8; ANN_BYTES];
        // SAFETY: the C side writes exactly ANN_BYTES.
        unsafe { gpm_engine_root(self.handle, pubkey.as_ptr(), ann.as_mut_ptr()) };
        ann
    }

    pub fn root_ann_digest(&mut self, pubkey: &[u8; 32]) -> [u8; 32] {
        let mut digest = [0u8; 32];
        // SAFETY: the C side writes exactly 32 bytes.
        unsafe { gpm_engine_root_digest(self.handle, pubkey.as_ptr(), digest.as_mut_ptr()) };
        digest
    }

    /// The 1000x10 mutation seed table the walk for `(pubkey, nonce, anchor)`
    /// consumes. Used to hand a job to the CUDA kernel without re-deriving it
    /// (and without a 512 MiB pool per device).
    pub fn mutation_seeds(
        &mut self,
        pubkey: &[u8; 32],
        nonce: &[u8; 32],
        anchor: Option<&[u8; 32]>,
    ) -> Vec<u64> {
        let mut seeds = vec![0u64; MUTATION_SEEDS];
        // SAFETY: all inputs are 32 bytes; the C side writes MUTATION_SEEDS u64.
        unsafe {
            gpm_engine_mutation_seeds(
                self.handle,
                pubkey.as_ptr(),
                nonce.as_ptr(),
                anchor.map_or(std::ptr::null(), |anchor| anchor.as_ptr()),
                seeds.as_mut_ptr(),
            )
        };
        seeds
    }

    /// The target sequence the engine scored its task into.
    pub fn targets(&mut self) -> Vec<u8> {
        let mut targets = vec![0u8; SEQUENCE_LENGTH];
        // SAFETY: the buffer is SEQUENCE_LENGTH bytes and the C side checks it.
        let ok = unsafe { gpm_engine_targets(self.handle, targets.as_mut_ptr(), targets.len()) };
        assert!(ok != 0, "engine target export failed");
        targets
    }

    /// Fixed control/output neurons derived from the mining seed.
    pub fn control_output(&self) -> (u32, u32) {
        let mut control = 0u32;
        let mut output = 0u32;
        // SAFETY: both are valid out pointers.
        unsafe { gpm_engine_control_output(self.handle, &mut control, &mut output) };
        (control, output)
    }

    pub fn score(&mut self, pubkey: &[u8; 32], nonce: &[u8; 32]) -> Result<Scored> {
        let mut result: RawResult = unsafe { std::mem::zeroed() };
        // SAFETY: both inputs are 32 bytes; result is a valid out pointer.
        let valid = unsafe {
            gpm_engine_score(
                self.handle,
                pubkey.as_ptr(),
                nonce.as_ptr(),
                &mut result as *mut RawResult,
            )
        };
        Ok(Scored {
            error: result.error,
            shift: result.shift,
            ticks: result.ticks,
            ann: result.ann.to_vec(),
            valid: valid != 0,
        })
    }

    pub fn score_from_parent(
        &mut self,
        parent_ann: &[u8],
        parent_shift: u32,
        pubkey: &[u8; 32],
        nonce: &[u8; 32],
        anchor: &[u8; 32],
        limit: u32,
    ) -> Result<Scored> {
        if parent_ann.len() != ANN_BYTES {
            return Err(anyhow!(
                "parent network must be {ANN_BYTES} bytes, got {}",
                parent_ann.len()
            ));
        }
        let mut result: RawResult = unsafe { std::mem::zeroed() };
        // SAFETY: parent_ann has ANN_BYTES; the other inputs are 32 bytes.
        let valid = unsafe {
            gpm_engine_score_from_parent(
                self.handle,
                parent_ann.as_ptr(),
                parent_shift,
                pubkey.as_ptr(),
                nonce.as_ptr(),
                anchor.as_ptr(),
                limit,
                &mut result as *mut RawResult,
            )
        };
        Ok(Scored {
            error: result.error,
            shift: result.shift,
            ticks: result.ticks,
            ann: result.ann.to_vec(),
            valid: valid != 0,
        })
    }

    /// The rating of an existing network at `parent_shift`, with no mutations:
    /// the frame the verifier replays to re-rate a lease parent on this task
    /// data. A parent the kernel refuses is an error, not a score.
    pub fn parent_rating(
        &mut self,
        parent_ann: &[u8],
        parent_shift: u32,
        limit: u32,
    ) -> Result<(u32, u32)> {
        if parent_ann.len() != ANN_BYTES {
            return Err(anyhow!(
                "parent network must be {ANN_BYTES} bytes, got {}",
                parent_ann.len()
            ));
        }
        let mut result: RawResult = unsafe { std::mem::zeroed() };
        // SAFETY: parent_ann has ANN_BYTES and result is a valid out pointer.
        let valid = unsafe {
            gpm_engine_parent_rating(
                self.handle,
                parent_ann.as_ptr(),
                parent_shift,
                limit,
                &mut result as *mut RawResult,
            )
        };
        if valid == 0 {
            bail!("the engine refused to rate the parent network");
        }
        Ok((result.error, result.shift))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: handle was created by gpm_engine_new and is freed once.
        unsafe { gpm_engine_free(self.handle) };
    }
}

pub fn ann_digest(ann: &[u8]) -> [u8; 32] {
    assert_eq!(ann.len(), ANN_BYTES, "network must be {ANN_BYTES} bytes");
    let mut digest = [0u8; 32];
    // SAFETY: ann is ANN_BYTES, digest is 32 bytes.
    unsafe { gpm_ann_digest(ann.as_ptr(), digest.as_mut_ptr()) };
    digest
}

pub fn parse_hex32(value: &str) -> Result<[u8; 32]> {
    let trimmed = value.trim();
    let bytes =
        hex::decode(trimmed).with_context(|| format!("expected 32-byte hex, got '{trimmed}'"))?;
    if bytes.len() != 32 {
        bail!("expected 32 bytes, got {}", bytes.len());
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// A child beats a parent when it advances the shift, or matches the shift
/// with a lower error. The verifier applies the same rule to the recorded
/// parent node and to the parent re-rated on this task data.
pub fn strictly_better(shift: u32, error: u32, parent_shift: u32, parent_error: u32) -> bool {
    shift > parent_shift || (shift == parent_shift && error < parent_error)
}

pub fn nonce_l(nonce: &[u8; 32]) -> u8 {
    nonce[1] & 0x0F
}

pub fn nonce_mode(nonce: &[u8; 32]) -> u8 {
    (nonce[1] >> 4) & 0x03
}

/// Canonical nonce predicate from `score_bpp9000.h`: algo byte 1, L in 1..=10,
/// mode 2 (wiring), high bits clear, and K in 0..=1000 for ant children (0 for
/// standalone).
pub fn is_canonical_nonce(nonce: &[u8; 32], ant: bool) -> bool {
    let common = nonce[0] == 1
        && (1..=10).contains(&nonce_l(nonce))
        && nonce_mode(nonce) == 2
        && nonce[1] & 0xC0 == 0;
    if !common {
        return false;
    }
    if ant {
        nonce[2] as u32 <= 1000
    } else {
        nonce[2] == 0
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ANN_BYTES, Engine, EngineConfig, EngineKind, INVALID_ERROR, is_canonical_nonce, nonce_l,
        nonce_mode, parse_hex32,
    };

    fn nonce() -> [u8; 32] {
        let mut nonce = [0xABu8; 32];
        nonce[0] = 1;
        nonce[1] = 2 | (2 << 4);
        nonce[2] = 7;
        nonce
    }

    #[test]
    fn canonical_nonce_rules() {
        let mut good = nonce();
        good[2] = 0;
        assert!(is_canonical_nonce(&good, false));
        assert!(is_canonical_nonce(&good, true));
        assert_eq!(nonce_l(&good), 2);
        assert_eq!(nonce_mode(&good), 2);

        // K must be zero for standalone and <= 1000 for ant children.
        good[2] = 1;
        assert!(!is_canonical_nonce(&good, false));
        assert!(is_canonical_nonce(&good, true));
        good[2] = 0;
        assert!(is_canonical_nonce(&good, false));

        // Algo byte, L bounds, mode and the high nonce[1] bits.
        let mut bad = nonce();
        bad[0] = 2;
        assert!(!is_canonical_nonce(&bad, true));
        bad = nonce();
        bad[1] = 2 << 4;
        assert!(!is_canonical_nonce(&bad, true));
        bad = nonce();
        bad[1] = 11 | (2 << 4);
        assert!(!is_canonical_nonce(&bad, true));
        bad = nonce();
        bad[1] = 2 | (3 << 4);
        assert!(!is_canonical_nonce(&bad, true));
        bad = nonce();
        bad[1] |= 0x80;
        assert!(!is_canonical_nonce(&bad, true));
        // nonce[2] is a byte, so the ant K bound (<= 1000) always holds.
        bad = nonce();
        bad[2] = 255;
        assert!(is_canonical_nonce(&bad, true));
        assert!(!is_canonical_nonce(&bad, false));
    }

    #[test]
    fn score_serialises_as_integer() {
        let scored = super::Scored {
            error: 4254,
            shift: 3,
            ticks: 9,
            ann: vec![0u8; ANN_BYTES],
            valid: true,
        };
        let value = serde_json::json!({
            "score": scored.error,
            "shift": scored.shift,
        });
        assert!(value["score"].is_u64());
        assert_eq!(value["score"].as_u64(), Some(4254));
        assert_eq!(value["shift"].as_u64(), Some(3));
    }

    #[test]
    fn engine_refuses_mismatched_epoch_gates() {
        let task = std::path::Path::new("/nonexistent/bpp9000.task");
        let wrong_population = EngineConfig {
            population: 64,
            ..EngineConfig::default()
        };
        let err = match Engine::new([0u8; 32], task, EngineKind::Scalar, wrong_population) {
            Ok(_) => panic!("a mismatched population must be refused"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("population"), "{err}");

        let wrong_advance = EngineConfig {
            advance_threshold: 9000,
            ..EngineConfig::default()
        };
        assert!(Engine::new([0u8; 32], task, EngineKind::Scalar, wrong_advance).is_err());

        let wrong_solution = EngineConfig {
            solution_threshold: 100,
            ..EngineConfig::default()
        };
        assert!(Engine::new([0u8; 32], task, EngineKind::Scalar, wrong_solution).is_err());

        let wrong_shift = EngineConfig {
            shift_limit: 169,
            ..EngineConfig::default()
        };
        assert!(Engine::new([0u8; 32], task, EngineKind::Scalar, wrong_shift).is_err());
    }

    #[test]
    fn hex_parser_rejects_short_and_non_hex() {
        assert!(parse_hex32("00").is_err());
        assert!(parse_hex32(&"zz".repeat(32)).is_err());
        assert_eq!(parse_hex32(&"00".repeat(32)).unwrap(), [0u8; 32]);
    }

    #[test]
    fn invalid_sentinel_is_not_a_score() {
        assert_eq!(INVALID_ERROR, u32::MAX);
        let scored = super::Scored {
            error: INVALID_ERROR,
            shift: 0,
            ticks: 0,
            ann: Vec::new(),
            valid: false,
        };
        assert!(!scored.clears_floor(4350));
    }

    #[test]
    fn root_ann_digests_match_reference_vectors() {
        let Some(dir) = crate::vectors::testdata_dir() else {
            eprintln!("reference vectors not present; skipping root ANN digest check");
            return;
        };
        let seed = parse_hex32("8b12add89bc264e01038b61b784e0778a03cd3025e1faeedda6598f197ceccc0")
            .unwrap();
        let vectors = [
            (
                "039cc1f1560aa96daa994a2b296f22d7f2fc9503ce95321d0b8193079e5f93dc",
                "2f49ebba5d9c9b7e21b7b10e3e8a84a24711f2e22917404f28b958a1947f5496",
            ),
            (
                "d4aaeaf020007d1349590d77e2f779ad48f9a6cf720d04ca6a65fbbad81dc050",
                "495eb31a22e580190abd08a9b245e419c144a8a1d9caaeb4e074fb5612b05c8c",
            ),
            (
                "2cfd43630593e07902ff52948ce387aaf0e2bb0e11952f8a0c91a33672203bcc",
                "b67f8047c676f9d2acc703a2cc43b929c4fc216d3d55320e2fda41497fb4189b",
            ),
        ];
        let mut engine = Engine::new(
            seed,
            &dir.join("bpp9000.task"),
            EngineKind::Scalar,
            EngineConfig::default(),
        )
        .unwrap();
        for (pubkey, expected) in vectors {
            let pubkey = parse_hex32(pubkey).unwrap();
            let expected = parse_hex32(expected).unwrap();
            assert_eq!(engine.root_ann_digest(&pubkey), expected);
            assert_eq!(engine.root_ann(&pubkey).len(), ANN_BYTES);
        }
    }

    #[test]
    fn parent_rating_reproduces_a_stopped_walk() {
        let Some(dir) = crate::vectors::testdata_dir() else {
            eprintln!("reference vectors not present; skipping parent rating check");
            return;
        };
        let crate::vectors::Dataset::Ant(chains) =
            crate::vectors::load(&dir.join("gt_ant_production.csv")).unwrap()
        else {
            panic!("expected ant vectors");
        };
        let node = chains
            .iter()
            .find_map(|chain| chain.nodes.first())
            .expect("at least one ant node");
        let mut engine = Engine::new(
            node.seed,
            &dir.join("bpp9000.task"),
            EngineKind::Scalar,
            EngineConfig::default(),
        )
        .unwrap();
        let parent = engine.root_ann(&node.pubkey);
        let scored = engine
            .score_from_parent(
                &parent,
                0,
                &node.pubkey,
                &node.nonce,
                &node.anchor,
                crate::scoring::SHIFT_CAP,
            )
            .unwrap();
        assert!(scored.valid);
        // The walk stopped at exactly this rating, so rating the produced
        // network at that shift reproduces it: the verifier's re-rating rule.
        let (error, shift) = engine
            .parent_rating(&scored.ann, scored.shift, crate::scoring::SHIFT_CAP)
            .unwrap();
        assert_eq!((error, shift), (scored.error, scored.shift));
    }

    #[test]
    fn parent_rating_refuses_corrupt_wiring() {
        let Some(dir) = crate::vectors::testdata_dir() else {
            eprintln!("reference vectors not present; skipping parent rating check");
            return;
        };
        let mut engine = Engine::new(
            [0x11u8; 32],
            &dir.join("bpp9000.task"),
            EngineKind::Scalar,
            EngineConfig::default(),
        )
        .unwrap();
        let mut ann = engine.root_ann(&[0x22u8; 32]);
        ann[0] = 0x00;
        ann[1] = 0x04; // wiring[0] = 1024, outside the population.
        assert!(engine.parent_rating(&ann, 0, 168).is_err());
    }
}
