use std::fmt;

/// Canonical bpp9000 ant-mode nonce constants.
pub const NONCE_ALGORITHM_BPP9000: u8 = 1;
pub const NONCE_MODE_WIRING: u8 = 2;
pub const NONCE_L_MIN: u8 = 1;
pub const NONCE_L_MAX: u8 = 10;
pub const NONCE_K_MIN: u8 = 0;
pub const NONCE_K_MAX: u8 = 255;
pub const NONCE_LEN: usize = 32;

/// One generated nonce: the numeric search index and its 32-byte encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NonceAttempt {
    pub numeric: u64,
    pub numeric_decimal: String,
    pub bytes: [u8; NONCE_LEN],
    pub k: u8,
    pub l: u8,
}

/// Entropy source for nonce generation. Tests supply a deterministic source.
pub trait RandomSource {
    fn fill(&mut self, bytes: &mut [u8; NONCE_LEN]);
    /// Uniform value in `0..max_exclusive`.
    fn below(&mut self, max_exclusive: u32) -> u32;
}

/// Operating-system entropy.
#[derive(Debug, Default)]
pub struct OsRandom;

impl RandomSource for OsRandom {
    fn fill(&mut self, bytes: &mut [u8; NONCE_LEN]) {
        getrandom::fill(bytes).expect("operating-system entropy is unavailable");
    }

    fn below(&mut self, max_exclusive: u32) -> u32 {
        if max_exclusive <= 1 {
            return 0;
        }
        // Rejection sampling keeps the distribution uniform and never divides
        // by a biased limit.
        let limit = (u32::MAX / max_exclusive) * max_exclusive;
        loop {
            let mut bytes = [0u8; 4];
            self.fill4(&mut bytes);
            let value = u32::from_le_bytes(bytes);
            if value < limit {
                return value % max_exclusive;
            }
        }
    }
}

impl OsRandom {
    fn fill4(&mut self, bytes: &mut [u8; 4]) {
        getrandom::fill(bytes).expect("operating-system entropy is unavailable");
    }
}

/// Generate the canonical 32-byte bpp9000 nonce for `numeric`.
///
/// Only the first three bytes are constrained: algorithm 1, wiring mode 2 with
/// `L` changes per step, and mutation count `K`. Bytes 3..32 are free entropy.
/// `K` is drawn from the provider's `kMin..=kMax` rule (`job.nonce.min/max`);
/// a nonce whose `K` exceeds `kMax` is not canonical and the pool rejects it.
pub fn generate_nonce(
    numeric: u64,
    k_min: u8,
    k_max: u8,
    random: &mut impl RandomSource,
) -> NonceAttempt {
    let mut bytes = [0u8; NONCE_LEN];
    random.fill(&mut bytes);
    let (k_min, k_max) = if k_min <= k_max {
        (k_min, k_max)
    } else {
        (NONCE_K_MIN, NONCE_K_MAX)
    };
    let span = u32::from(k_max - k_min) + 1;
    let k = k_min.saturating_add(random.below(span).min(span - 1) as u8);
    let l = random
        .below(NONCE_L_MAX as u32)
        .saturating_add(NONCE_L_MIN as u32)
        .clamp(NONCE_L_MIN as u32, NONCE_L_MAX as u32) as u8;
    bytes[0] = NONCE_ALGORITHM_BPP9000;
    bytes[1] = (NONCE_MODE_WIRING << 4) | l;
    bytes[2] = k;
    NonceAttempt {
        numeric,
        numeric_decimal: numeric.to_string(),
        bytes,
        k,
        l,
    }
}

/// Next inclusive numeric nonce, or `None` when the range is exhausted.
pub fn next_numeric_nonce(current: u64, min: u64, max: u64) -> Option<u64> {
    let next = current.checked_add(1)?;
    if next < min || next > max {
        return None;
    }
    Some(next)
}

/// Parse the decimal nonce bounds carried by a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NonceRangeError {
    pub field: &'static str,
    pub value: String,
}

impl fmt::Display for NonceRangeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} {:?} is not an unsigned decimal",
            self.field, self.value
        )
    }
}

pub fn parse_nonce_bound(field: &'static str, value: &str) -> Result<u64, NonceRangeError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(NonceRangeError {
            field,
            value: value.to_string(),
        });
    }
    value.parse::<u64>().map_err(|_| NonceRangeError {
        field,
        value: value.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedRandom {
        next_byte: u8,
        next_k: u32,
        next_l: u32,
    }

    impl RandomSource for FixedRandom {
        fn fill(&mut self, bytes: &mut [u8; NONCE_LEN]) {
            for (index, byte) in bytes.iter_mut().enumerate() {
                *byte = self.next_byte.wrapping_add(index as u8);
            }
        }

        fn below(&mut self, _max_exclusive: u32) -> u32 {
            std::mem::replace(&mut self.next_k, self.next_l)
        }
    }

    #[test]
    fn nonce_prefix_is_constrained_and_entropy_preserved() {
        let mut random = FixedRandom {
            next_byte: 0x10,
            next_k: 7,
            next_l: 5,
        };
        let attempt = generate_nonce(42, NONCE_K_MIN, NONCE_K_MAX, &mut random);
        assert_eq!(attempt.numeric, 42);
        assert_eq!(attempt.numeric_decimal, "42");
        assert_eq!(attempt.bytes[0], NONCE_ALGORITHM_BPP9000);
        assert_eq!(attempt.bytes[1], (NONCE_MODE_WIRING << 4) | 6);
        assert_eq!(attempt.bytes[2], 7);
        assert_eq!(attempt.bytes[3], 0x13);
        assert_eq!(attempt.k, 7);
        assert_eq!(attempt.l, 6);
    }

    #[test]
    fn nonce_k_and_l_are_clamped() {
        let mut random = FixedRandom {
            next_byte: 0,
            next_k: 999,
            next_l: 250,
        };
        let attempt = generate_nonce(0, NONCE_K_MIN, NONCE_K_MAX, &mut random);
        assert_eq!(attempt.k, NONCE_K_MAX);
        assert_eq!(attempt.l, NONCE_L_MAX);
    }

    #[test]
    fn mutation_budget_stays_inside_the_provider_rule() {
        // The pool only accepts `nonce[2] <= kMax`, so a GPU candidate whose K
        // escaped the job rule is a guaranteed SHARE_INVALID.
        let mut random = FixedRandom {
            next_byte: 0,
            next_k: 999,
            next_l: 0,
        };
        let high = generate_nonce(0, 4, 12, &mut random);
        assert_eq!(high.k, 12);
        assert!(high.bytes[2] <= 12);

        let mut random = FixedRandom {
            next_byte: 0,
            next_k: 0,
            next_l: 0,
        };
        let low = generate_nonce(0, 4, 12, &mut random);
        assert_eq!(low.k, 4);

        let mut random = FixedRandom {
            next_byte: 0,
            next_k: 200,
            next_l: 0,
        };
        let fixed = generate_nonce(0, 9, 9, &mut random);
        assert_eq!(fixed.k, 9);
        assert_eq!(fixed.bytes[2], 9);
    }

    #[test]
    fn numeric_range_is_exhaustive_and_overflow_safe() {
        assert_eq!(next_numeric_nonce(0, 0, 2), Some(1));
        assert_eq!(next_numeric_nonce(2, 0, 2), None);
        assert_eq!(next_numeric_nonce(0, 1, 2), Some(1));
        assert_eq!(next_numeric_nonce(u64::MAX, 0, u64::MAX), None);
    }

    #[test]
    fn nonce_bounds_reject_non_decimal() {
        assert_eq!(parse_nonce_bound("min", "12"), Ok(12));
        assert!(parse_nonce_bound("min", "-1").is_err());
        assert!(parse_nonce_bound("max", "1e5").is_err());
        assert!(parse_nonce_bound("max", "").is_err());
    }
}
