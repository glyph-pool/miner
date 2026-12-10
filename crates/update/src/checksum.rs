use sha2::{Digest, Sha256};

use crate::UpdateError;

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

pub fn checksum_matches(data: &[u8], expected: &str) -> bool {
    sha256_hex(data) == expected.to_ascii_lowercase()
}

pub fn verify_checksum(data: &[u8], expected: &str) -> Result<(), UpdateError> {
    let expected = expected.to_ascii_lowercase();
    let actual = sha256_hex(data);
    if actual != expected {
        return Err(UpdateError::new(
            "update.checksum_mismatch",
            format!("SHA-256 mismatch: expected {expected}, got {actual}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_expected_digest_and_rejects_a_mismatch() {
        let data = b"new-binary";
        let digest = sha256_hex(data);
        assert_eq!(digest.len(), 64);
        assert!(checksum_matches(data, &digest));
        assert!(verify_checksum(data, &digest).is_ok());
        let error = verify_checksum(data, &"0".repeat(64)).expect_err("mismatch");
        assert_eq!(error.code(), "update.checksum_mismatch");
        assert!(error.to_string().contains("SHA-256 mismatch"));
    }
}
