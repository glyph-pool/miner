//! Scorer ABI and protocol constants shared by the loader and the mining crate.

/// ABI assumed by the miner. Pinned with the shared library.
pub const SCORER_ABI_VERSION: u32 = 2;

/// Provider bpp9000 solution threshold (`score <= 4350`).
pub const SCORER_SOLUTION_THRESHOLD: u32 = 4350;

/// Size of an error buffer passed across the C ABI.
pub(crate) const ERROR_CAPACITY: usize = 512;
