use sha2::{Digest, Sha256};

/// Placeholder score used by this scaffold.
///
/// **This is not the bpp9000 scorer.** It hashes `lease_id|nonce|task_hash` with
/// SHA-256 and maps the top 53 bits of the digest into `[0, 1)`. It exists only
/// to exercise the lease/submit loop against a development gateway; it makes no
/// attempt at the Qubic scoring algorithm and must never be used for rewards.
///
/// The result is deterministic: the same `(lease_id, nonce, task_hash)` always
/// yields the same score.
pub fn demo_score(lease_id: &str, nonce: u64, task_hash: &str) -> f64 {
    let mut hasher = Sha256::new();
    hasher.update(lease_id.as_bytes());
    hasher.update(b"|");
    hasher.update(nonce.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(task_hash.as_bytes());
    let digest = hasher.finalize();

    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    // 53 bits is exactly the f64 mantissa width, so the division is exact and
    // the result is guaranteed to be in [0, 1).
    let value = u64::from_be_bytes(bytes) >> 11;
    value as f64 / (1u64 << 53) as f64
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
    use super::{demo_payload_hash, demo_score};

    #[test]
    fn deterministic_for_same_inputs() {
        let a = demo_score("lease-1", 42, "deadbeef");
        let b = demo_score("lease-1", 42, "deadbeef");
        assert_eq!(a.to_bits(), b.to_bits());
    }

    #[test]
    fn bounded_in_unit_interval() {
        for nonce in 0..4096 {
            let score = demo_score("lease-1", nonce, "deadbeef");
            assert!(score.is_finite());
            assert!((0.0..1.0).contains(&score), "score {score} out of range");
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
