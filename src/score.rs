use sha2::{Digest, Sha256};

/// Largest `demo_score` value, inclusive.
pub const DEMO_SCORE_MAX: u64 = 1_000_000;

/// Placeholder score used by this scaffold.
///
/// **This is not the bpp9000 scorer.** It hashes `lease_id|nonce|task_hash` with
/// SHA-256 and maps the first 8 digest bytes into the integer range
/// `1..=DEMO_SCORE_MAX` (`1..=1_000_000`). It exists only to exercise the
/// lease/submit loop against a development gateway; it makes no attempt at the
/// Qubic scoring algorithm and must never be used for rewards.
///
/// The result is deterministic: the same `(lease_id, nonce, task_hash)` always
/// yields the same score.
pub fn demo_score(lease_id: &str, nonce: u64, task_hash: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(lease_id.as_bytes());
    hasher.update(b"|");
    hasher.update(nonce.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(task_hash.as_bytes());
    let digest = hasher.finalize();

    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    // `% DEMO_SCORE_MAX` is 0..=999_999, so +1 yields 1..=1_000_000.
    u64::from_be_bytes(bytes) % DEMO_SCORE_MAX + 1
}

/// Demo payload hash submitted alongside a candidate.
///
/// `hex(sha256("lease_id|nonce"))`. This is placeholder data for the demo
/// protocol, not a bpp9000 payload hash.
pub fn demo_payload_hash(lease_id: &str, nonce: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(lease_id.as_bytes());
    hasher.update(b"|");
    hasher.update(nonce.to_string().as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::{DEMO_SCORE_MAX, demo_payload_hash, demo_score};

    #[test]
    fn deterministic_for_same_inputs() {
        let a = demo_score("lease-1", 42, "deadbeef");
        let b = demo_score("lease-1", 42, "deadbeef");
        assert_eq!(a, b);
    }

    #[test]
    fn bounded_nonzero_demo_range() {
        for nonce in 0..4096 {
            let score = demo_score("lease-1", nonce, "deadbeef");
            assert!(
                (1..=DEMO_SCORE_MAX).contains(&score),
                "score {score} out of range"
            );
        }
    }

    #[test]
    fn changes_with_nonce_and_lease() {
        let base = demo_score("lease-1", 1, "deadbeef");
        assert_ne!(base, demo_score("lease-1", 2, "deadbeef"));
        assert_ne!(base, demo_score("lease-2", 1, "deadbeef"));
        assert_ne!(base, demo_score("lease-1", 1, "cafebabe"));
    }

    #[test]
    fn payload_hash_is_deterministic_lowercase_hex() {
        let hash = demo_payload_hash("lease-1", 7);
        assert_eq!(hash, demo_payload_hash("lease-1", 7));
        assert_eq!(hash.len(), 64);
        assert!(
            hash.chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
        );
        assert_ne!(hash, demo_payload_hash("lease-1", 8));
        assert_ne!(hash, demo_payload_hash("lease-2", 7));
    }
}
