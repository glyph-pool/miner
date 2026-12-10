//! Canonical bpp9000 ant-mode nonce construction and search arithmetic.

/// Nonce algorithm identifier for bpp9000.
pub const NONCE_ALGORITHM_BPP9000: u8 = 1;
/// Wiring mutation mode.
pub const NONCE_MODE_WIRING: u8 = 2;
pub const NONCE_L_MIN: u8 = 1;
pub const NONCE_L_MAX: u8 = 10;
pub const NONCE_K_MIN: u8 = 0;
pub const NONCE_K_MAX: u8 = 255;
/// Every nonce is 32 bytes.
pub const NONCE_BYTES: usize = 32;

/// A 32-byte nonce plus the search index that produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonceAttempt {
    pub numeric: u64,
    pub bytes: [u8; NONCE_BYTES],
    pub k: u8,
    pub l: u8,
}

/// Source of entropy used by [`generate_nonce`].
pub trait NonceEntropy {
    /// Fills `bytes` with random entropy.
    fn random_bytes(&mut self, bytes: &mut [u8; NONCE_BYTES]);
    /// Returns a value in `0..max_exclusive`; `max_exclusive` is always > 0.
    fn random_below(&mut self, max_exclusive: u32) -> u32;
}

/// Deterministic entropy adapter for tests.
#[derive(Debug, Default, Clone)]
pub struct FixedEntropy {
    pub bytes: Option<[u8; NONCE_BYTES]>,
    pub value: u32,
}

impl NonceEntropy for FixedEntropy {
    fn random_bytes(&mut self, bytes: &mut [u8; NONCE_BYTES]) {
        if let Some(value) = self.bytes {
            *bytes = value;
        }
    }

    fn random_below(&mut self, max_exclusive: u32) -> u32 {
        if max_exclusive == 0 {
            0
        } else {
            self.value % max_exclusive
        }
    }
}

/// Operating-system entropy.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemEntropy;

impl NonceEntropy for SystemEntropy {
    fn random_bytes(&mut self, bytes: &mut [u8; NONCE_BYTES]) {
        getrandom::fill(bytes).expect("operating-system random source failed");
    }

    fn random_below(&mut self, max_exclusive: u32) -> u32 {
        if max_exclusive == 0 {
            return 0;
        }
        // Rejection sampling keeps the distribution uniform; the TS
        // implementation uses the same 2^32-bounded technique.
        let limit = (u64::from(u32::MAX) + 1) / u64::from(max_exclusive) * u64::from(max_exclusive);
        loop {
            let mut raw = [0u8; 4];
            getrandom::fill(&mut raw).expect("operating-system random source failed");
            let value = u64::from(u32::from_le_bytes(raw));
            if value < limit {
                return (value % u64::from(max_exclusive)) as u32;
            }
        }
    }
}

/// Builds the canonical nonce for a search index.
///
/// Only the first three bytes are constrained: algorithm 1, wiring mode 2 with
/// `l` changes per step, and mutation count `k`. Bytes 3..31 are free entropy.
/// `k` is 0..255 and `l` is 1..10.
pub fn generate_nonce(numeric: u64, entropy: &mut impl NonceEntropy) -> NonceAttempt {
    let mut bytes = [0u8; NONCE_BYTES];
    entropy.random_bytes(&mut bytes);
    let k =
        (entropy.random_below(u32::from(NONCE_K_MAX) + 1) as u8).clamp(NONCE_K_MIN, NONCE_K_MAX);
    let l = ((entropy.random_below(u32::from(NONCE_L_MAX)) as u8) + NONCE_L_MIN)
        .clamp(NONCE_L_MIN, NONCE_L_MAX);
    bytes[0] = NONCE_ALGORITHM_BPP9000;
    bytes[1] = (NONCE_MODE_WIRING << 4) | l;
    bytes[2] = k;
    NonceAttempt {
        numeric,
        bytes,
        k,
        l,
    }
}

/// Returns `None` when the inclusive numeric range is exhausted.
pub fn next_numeric_nonce(current: u64, min: u64, max: u64) -> Option<u64> {
    let next = current.checked_add(1)?;
    if next < min || next > max {
        return None;
    }
    Some(next)
}
