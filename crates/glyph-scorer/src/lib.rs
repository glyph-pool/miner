//! Native scorer binding for the Glyph miner.
//!
//! This crate owns the C ABI loader, device/backend selection, candidate
//! acceptance rules and nonce derivation. It replaces the Bun worker in
//! `src/lib/scorer`: scoring runs on a Rust thread that owns one [`Scorer`]
//! handle, with no JavaScript runtime and no child process.

pub mod abi;
pub mod constants;
pub mod device;
pub mod nonce;
pub mod rating;
pub mod search;

pub use abi::{
    CraftHit, CraftRequest, CraftResult, Score, ScoreInput, Scorer, ScorerConfig, ScorerMetadata,
};
pub use constants::{SCORER_ABI_VERSION, SCORER_SOLUTION_THRESHOLD};
pub use device::{Device, SCORER_BACKEND_ALL, SCORER_BACKEND_CPU, SCORER_BACKEND_GPU};
pub use nonce::{
    FixedEntropy, NONCE_ALGORITHM_BPP9000, NONCE_BYTES, NONCE_K_MAX, NONCE_K_MIN, NONCE_L_MAX,
    NONCE_L_MIN, NONCE_MODE_WIRING, NonceAttempt, NonceEntropy, SystemEntropy, generate_nonce,
    next_numeric_nonce,
};
pub use rating::{
    CandidateGateInput, CandidateRating, CandidateRejection, PARENT_RATING_UNAVAILABLE,
    candidate_beats_best, evaluate_candidate,
};
pub use search::{
    ScorerLibrarySearch, scorer_cache_library_path, scorer_library_candidates,
    scorer_library_file_name,
};
