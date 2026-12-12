use std::collections::VecDeque;
use std::fmt;

use gpp_core::{Walk, WalkArm};

/// Canonical bpp9000 ant-mode nonce constants.
pub const NONCE_ALGORITHM_BPP9000: u8 = 1;
pub const NONCE_MODE_WIRING: u8 = 2;
pub const NONCE_L_MIN: u8 = 1;
pub const NONCE_L_MAX: u8 = 10;
pub const NONCE_K_MIN: u8 = 0;
pub const NONCE_K_MAX: u8 = 255;
pub const NONCE_LEN: usize = 32;

/// Walk nonces put the 64-bit search counter at bytes 8..16 and the job salt
/// at bytes 16..24, both little-endian.
pub const WALK_COUNTER_OFFSET: usize = 8;
pub const WALK_SALT_OFFSET: usize = 16;

/// After a failed craft search, wait this many sampled nonces before retrying
/// for the same arm. The native search can be expensive on a packed job.
const CRAFT_RETRY_AFTER: u32 = 4_096;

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
    /// Uniform value in `0..max_exclusive`.
    fn below_u64(&mut self, max_exclusive: u64) -> u64 {
        if max_exclusive <= 1 {
            return 0;
        }
        let span = u128::from(u64::MAX) + 1;
        let limit = span - (span % u128::from(max_exclusive));
        loop {
            let mut bytes = [0u8; NONCE_LEN];
            self.fill(&mut bytes);
            let value = u64::from_le_bytes(bytes[..8].try_into().expect("eight bytes"));
            if u128::from(value) < limit {
                return value % max_exclusive;
            }
        }
    }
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

/// Canonical nonce for one walk shape.
///
/// Bytes 3..8 and 24..32 stay zero, exactly as the reference craft search
/// encodes them. The walk's mutation hash covers the whole nonce except bytes
/// 0..3, so the counter and job salt fully determine the walk.
pub fn generate_walk_nonce(hint: u64, counter: u64, salt: u64, arm: WalkArm) -> NonceAttempt {
    let mut bytes = [0u8; NONCE_LEN];
    bytes[0] = NONCE_ALGORITHM_BPP9000;
    bytes[1] = (NONCE_MODE_WIRING << 4) | (arm.l & 0x0f);
    bytes[2] = arm.k;
    bytes[WALK_COUNTER_OFFSET..WALK_COUNTER_OFFSET + 8].copy_from_slice(&counter.to_le_bytes());
    bytes[WALK_SALT_OFFSET..WALK_SALT_OFFSET + 8].copy_from_slice(&salt.to_le_bytes());
    NonceAttempt {
        numeric: hint,
        numeric_decimal: hint.to_string(),
        bytes,
        k: arm.k,
        l: arm.l,
    }
}

/// Default walk recipe when a provider job carries no `walk` hint.
///
/// The legacy numeric-nonce sampler draws a fresh random nonce per attempt and
/// rarely reaches an advanced frame. A walk fixes `L` (10) and samples a
/// bounded mutation budget, which is the search shape Qubic's BPP-9000 walk
/// expects. The salt is per job, so lanes never repeat each other's solutions.
pub fn default_walk(k_min: u8, k_max: u8, salt: u64) -> Walk {
    let mut budgets = vec![k_min];
    for candidate in [4u8, 8, 16] {
        let budget = candidate.clamp(k_min, k_max);
        if !budgets.contains(&budget) {
            budgets.push(budget);
        }
    }
    if !budgets.contains(&k_max) {
        budgets.push(k_max);
    }
    Walk {
        arms: budgets
            .into_iter()
            .map(|k| WalkArm {
                l: 10,
                k,
                weight: 1,
            })
            .collect(),
        salt,
        cut: None,
        cut_steps: None,
    }
}

/// The craft spec the native scorer uses for a root cut walk.
pub fn cut_spec(slots: &[u32], cut_steps: u32) -> String {
    let mut spec = format!("cut:{cut_steps}:");
    for (index, slot) in slots.iter().enumerate() {
        if index > 0 {
            spec.push(',');
        }
        spec.push_str(&slot.to_string());
    }
    spec
}

/// Supplies crafted nonce counters for an arm. The worker implements this
/// with the native scorer; tests inject a deterministic source.
pub trait CounterCraft {
    /// Returns up to `want` counters whose first `cutSteps` changes rewire the
    /// arm's cut slots. An empty result means the search found nothing.
    fn craft(&mut self, arm: WalkArm, want: usize) -> Vec<u64>;
}

/// Samples nonces for a job's optional walk recipe.
///
/// Every sample picks an arm by integer weight. Without a cut the counter is
/// the search-index hint, so threads and the numeric range never collide. A
/// cut walk draws a crafted counter for the selected arm; when the native
/// search has no hit it falls back to fresh entropy and retries later.
pub struct WalkSampler {
    arms: Vec<WalkArm>,
    salt: u64,
    cut_spec: Option<String>,
    queues: Vec<VecDeque<u64>>,
    cooldown: Vec<u32>,
    refill: usize,
}

impl WalkSampler {
    pub fn new(walk: &Walk, refill: usize) -> Self {
        let cut_spec = match (&walk.cut, walk.cut_steps) {
            (Some(slots), Some(steps)) => Some(cut_spec(slots, steps)),
            _ => None,
        };
        let arms = walk.arms.clone();
        let queues = vec![VecDeque::new(); arms.len()];
        let cooldown = vec![0; arms.len()];
        Self {
            arms,
            salt: walk.salt,
            cut_spec,
            queues,
            cooldown,
            refill: refill.max(1),
        }
    }

    pub fn has_cut(&self) -> bool {
        self.cut_spec.is_some()
    }

    pub fn cut_spec(&self) -> Option<&str> {
        self.cut_spec.as_deref()
    }

    pub fn next(
        &mut self,
        hint: u64,
        random: &mut impl RandomSource,
        craft: &mut impl CounterCraft,
    ) -> NonceAttempt {
        let index = select_arm_index(&self.arms, random);
        let arm = self.arms[index];
        let counter = if self.cut_spec.is_some() {
            self.cut_counter(index, arm, random, craft)
        } else {
            // A fresh counter per sample: the per-job salt already fixes the
            // walk family, and rigs sharing a hint must not repeat each
            // other's solutions.
            random_u64(random)
        };
        generate_walk_nonce(hint, counter, self.salt, arm)
    }

    fn cut_counter(
        &mut self,
        index: usize,
        arm: WalkArm,
        random: &mut impl RandomSource,
        craft: &mut impl CounterCraft,
    ) -> u64 {
        if let Some(counter) = self.queues[index].pop_front() {
            return counter;
        }
        if self.cooldown[index] > 0 {
            self.cooldown[index] -= 1;
            return random_u64(random);
        }
        let hits = craft.craft(arm, self.refill);
        let mut hits = hits.into_iter();
        let Some(counter) = hits.next() else {
            self.cooldown[index] = CRAFT_RETRY_AFTER;
            return random_u64(random);
        };
        self.queues[index].extend(hits);
        counter
    }
}

fn select_arm_index(arms: &[WalkArm], random: &mut impl RandomSource) -> usize {
    let total: u64 = arms.iter().map(|arm| u64::from(arm.weight)).sum();
    let mut pick = random.below_u64(total);
    for (index, arm) in arms.iter().enumerate() {
        let weight = u64::from(arm.weight);
        if pick < weight {
            return index;
        }
        pick -= weight;
    }
    arms.len().saturating_sub(1)
}

fn random_u64(random: &mut impl RandomSource) -> u64 {
    let mut bytes = [0u8; NONCE_LEN];
    random.fill(&mut bytes);
    u64::from_le_bytes(bytes[..8].try_into().expect("eight bytes"))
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

    /// Deterministic source with an explicit weighted pick and counter.
    struct WalkRandom {
        pick: u64,
        counter: u64,
        next_byte: u8,
    }

    impl RandomSource for WalkRandom {
        fn fill(&mut self, bytes: &mut [u8; NONCE_LEN]) {
            let value = self.counter.to_le_bytes();
            for (index, byte) in bytes.iter_mut().enumerate() {
                *byte = if index < value.len() {
                    value[index]
                } else {
                    self.next_byte
                };
            }
        }

        fn below(&mut self, _max_exclusive: u32) -> u32 {
            0
        }

        fn below_u64(&mut self, _max_exclusive: u64) -> u64 {
            self.pick
        }
    }

    struct FakeCraft {
        hits: Vec<u64>,
        calls: Vec<(WalkArm, usize)>,
    }

    impl FakeCraft {
        fn new(hits: Vec<u64>) -> Self {
            Self {
                hits,
                calls: Vec::new(),
            }
        }
    }

    impl CounterCraft for FakeCraft {
        fn craft(&mut self, arm: WalkArm, want: usize) -> Vec<u64> {
            self.calls.push((arm, want));
            std::mem::take(&mut self.hits)
        }
    }

    fn walk(arms: Vec<WalkArm>, cut: Option<Vec<u32>>, cut_steps: Option<u32>) -> Walk {
        Walk {
            arms,
            salt: 0x1122_3344_5566_7788,
            cut,
            cut_steps,
        }
    }

    #[test]
    fn default_walk_stays_inside_the_provider_budget() {
        let walk = default_walk(4, 12, 7);
        assert_eq!(walk.salt, 7);
        assert!(walk.cut.is_none());
        assert!(!walk.arms.is_empty());
        for arm in &walk.arms {
            assert_eq!(arm.l, 10);
            assert!((4..=12).contains(&arm.k));
            assert!(arm.weight > 0);
        }
        assert!(walk.arms.iter().any(|arm| arm.k == 12));
    }

    #[test]
    fn walk_nonce_packs_arm_counter_and_salt() {
        let attempt = generate_walk_nonce(
            7,
            0x0102_0304_0506_0708,
            0x1122_3344_5566_7788,
            WalkArm {
                l: 10,
                k: 36,
                weight: 50,
            },
        );
        assert_eq!(attempt.numeric_decimal, "7");
        assert_eq!(attempt.bytes[0], NONCE_ALGORITHM_BPP9000);
        assert_eq!(attempt.bytes[1], (NONCE_MODE_WIRING << 4) | 10);
        assert_eq!(attempt.bytes[2], 36);
        assert_eq!(&attempt.bytes[3..8], &[0, 0, 0, 0, 0]);
        assert_eq!(
            &attempt.bytes[WALK_COUNTER_OFFSET..WALK_COUNTER_OFFSET + 8],
            &0x0102_0304_0506_0708u64.to_le_bytes()
        );
        assert_eq!(
            &attempt.bytes[WALK_SALT_OFFSET..WALK_SALT_OFFSET + 8],
            &0x1122_3344_5566_7788u64.to_le_bytes()
        );
        assert_eq!(&attempt.bytes[24..32], &[0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn walk_sampler_selects_arms_by_integer_weight() {
        let arms = vec![
            WalkArm {
                l: 1,
                k: 0,
                weight: 1,
            },
            WalkArm {
                l: 10,
                k: 36,
                weight: 3,
            },
        ];
        let mut sampler = WalkSampler::new(&walk(arms, None, None), 16);
        let mut craft = FakeCraft::new(Vec::new());
        for (pick, expected_l) in [(0, 1), (1, 10), (2, 10), (3, 10)] {
            let mut random = WalkRandom {
                pick,
                counter: 0x0102_0304_0506_0708,
                next_byte: 0,
            };
            let attempt = sampler.next(99, &mut random, &mut craft);
            assert_eq!(attempt.l, expected_l);
            assert_eq!(attempt.numeric_decimal, "99");
            assert_eq!(
                &attempt.bytes[WALK_COUNTER_OFFSET..WALK_COUNTER_OFFSET + 8],
                &0x0102_0304_0506_0708u64.to_le_bytes(),
                "a plain walk uses a fresh counter, not the share hint"
            );
        }
        assert!(craft.calls.is_empty(), "a plain walk never crafts");
    }

    #[test]
    fn cut_walk_draws_crafted_counters_in_the_first_steps() {
        let arm = WalkArm {
            l: 10,
            k: 36,
            weight: 1,
        };
        let arms = vec![arm];
        let mut sampler = WalkSampler::new(&walk(arms, Some(vec![1, 9]), Some(4)), 2);
        assert_eq!(sampler.cut_spec(), Some("cut:4:1,9"));
        let mut craft = FakeCraft::new(vec![42, 43]);
        let mut random = WalkRandom {
            pick: 0,
            counter: 0,
            next_byte: 0,
        };

        let first = sampler.next(7, &mut random, &mut craft);
        let second = sampler.next(8, &mut random, &mut craft);
        assert_eq!(
            &first.bytes[WALK_COUNTER_OFFSET..WALK_COUNTER_OFFSET + 8],
            &42u64.to_le_bytes()
        );
        assert_eq!(
            &second.bytes[WALK_COUNTER_OFFSET..WALK_COUNTER_OFFSET + 8],
            &43u64.to_le_bytes()
        );
        assert_eq!(first.numeric_decimal, "7");
        assert_eq!(second.numeric_decimal, "8");
        assert_eq!(craft.calls, vec![(arm, 2)]);
    }

    #[test]
    fn cut_walk_falls_back_and_retries_later_when_craft_is_empty() {
        let arms = vec![WalkArm {
            l: 1,
            k: 0,
            weight: 1,
        }];
        let mut sampler = WalkSampler::new(&walk(arms, Some(vec![0]), Some(1)), 4);
        let mut craft = FakeCraft::new(Vec::new());
        let mut random = WalkRandom {
            pick: 0,
            counter: 0xAA,
            next_byte: 0,
        };
        let first = sampler.next(1, &mut random, &mut craft);
        assert_eq!(
            &first.bytes[WALK_COUNTER_OFFSET..WALK_COUNTER_OFFSET + 8],
            &0xAAu64.to_le_bytes()
        );
        assert_eq!(craft.calls.len(), 1);

        // The cooldown keeps a failing search from running on every nonce.
        let _ = sampler.next(2, &mut random, &mut craft);
        assert_eq!(craft.calls.len(), 1);
    }

    #[test]
    fn cut_spec_matches_the_native_grammar() {
        assert_eq!(cut_spec(&[1, 9, 3071], 4), "cut:4:1,9,3071");
    }
}
