//! Nonce stamping recovered from `QliNonceIdentifierHelper`.
//!
//! The QLI client inspects trainer-produced nonces and relaunches a runner whose
//! dev mark is not in `Trainer.AllowedVendorStamps` (default `qli`, `zox`).
//! PPS shares are classified by the mode byte (`'+'`). Both live at fixed
//! offsets that shift by two bytes from epoch 224 on.
//!
//! The client only reads the dev mark and the mode byte. The miner-type and
//! version byte offsets are recovered too, but their encoding is worker-side
//! and is `UNRESOLVED` in the decompilation report; this module therefore only
//! stamps the two fields the client validates and exposes the rest as
//! constants for callers that know the encoding.

use std::fmt;

/// Length of the vendor dev mark read by the client.
pub const DEV_MARK_LEN: usize = 3;
/// ASCII `'+'`: PPS mode byte.
pub const PPS_MODE_BYTE: u8 = b'+';
/// ASCII `'-'`: non-PPS mode byte.
pub const SOL_MODE_BYTE: u8 = b'-';

/// Byte offsets inside a 32-byte nonce for one epoch band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StampOffsets {
    pub dev_mark_start: usize,
    pub mode_byte: usize,
    pub miner_type_start: usize,
    pub version_major: usize,
    pub version_minor: usize,
    pub min_length: usize,
}

/// Offsets for `epoch`: every field moves by two bytes from epoch 224 on.
///
/// Matches `QliNonceIdentifierHelper.OffsetsFor` exactly.
pub fn offsets_for(epoch: i32) -> StampOffsets {
    let shift = if epoch >= 224 { 2 } else { 0 };
    StampOffsets {
        dev_mark_start: 1 + shift,
        mode_byte: 4 + shift,
        miner_type_start: 5 + shift,
        version_major: 9 + shift,
        version_minor: 10 + shift,
        min_length: 11 + shift,
    }
}

/// Read the three ASCII dev-mark bytes, or `None` when the nonce is too short.
///
/// The client requires all offsets within the nonce; extra bytes are ignored.
pub fn dev_mark(nonce: &[u8], epoch: i32) -> Option<&[u8]> {
    let offsets = offsets_for(epoch);
    nonce.get(offsets.dev_mark_start..offsets.dev_mark_start + DEV_MARK_LEN)
}

/// Read the dev mark as a string when it is printable ASCII.
pub fn dev_mark_str(nonce: &[u8], epoch: i32) -> Option<String> {
    let bytes = dev_mark(nonce, epoch)?;
    if bytes.iter().all(u8::is_ascii) {
        Some(String::from_utf8_lossy(bytes).into_owned())
    } else {
        None
    }
}

/// True when the nonce mode byte is `'+'` (`QliNonceIdentifierHelper.IsPps`).
pub fn is_pps(nonce: &[u8], epoch: i32) -> bool {
    nonce
        .get(offsets_for(epoch).mode_byte)
        .is_some_and(|byte| *byte == PPS_MODE_BYTE)
}

/// True when `stamp` is one of the configured vendor stamps, case-insensitively.
///
/// An empty configured list falls back to the client defaults `qli`, `zox`.
pub fn vendor_stamp_allowed(stamp: &str, allowed: &[String]) -> bool {
    const DEFAULT_STAMPS: [&str; 2] = ["qli", "zox"];
    if allowed.is_empty() {
        return DEFAULT_STAMPS
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(stamp));
    }
    allowed
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(stamp))
}

/// Values a trainer writes into the two client-validated nonce fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonceStamp {
    /// Exactly three ASCII bytes; must be an allowed vendor stamp.
    pub dev_mark: [u8; DEV_MARK_LEN],
    /// `true` writes `'+'`, `false` writes `'-'`.
    pub pps: bool,
}

impl NonceStamp {
    pub fn new(dev_mark: &str, pps: bool) -> Result<Self, StampError> {
        let bytes = dev_mark.as_bytes();
        if bytes.len() != DEV_MARK_LEN || !bytes.iter().all(u8::is_ascii_graphic) {
            return Err(StampError::BadDevMark);
        }
        let mut mark = [0u8; DEV_MARK_LEN];
        mark.copy_from_slice(bytes);
        Ok(Self {
            dev_mark: mark,
            pps,
        })
    }
}

/// Errors from stamping a nonce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampError {
    /// The nonce is shorter than the epoch's `min_length`.
    TooShort,
    /// The dev mark must be three printable ASCII bytes.
    BadDevMark,
}

impl fmt::Display for StampError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => formatter.write_str("nonce is shorter than the epoch stamp layout"),
            Self::BadDevMark => formatter.write_str("dev mark must be three printable ASCII bytes"),
        }
    }
}

impl std::error::Error for StampError {}

/// Write the dev mark and mode byte a QLI client validates.
///
/// The nonce must be at least `offsets_for(epoch).min_length` bytes; the
/// trainers the decompilation covers use 32-byte nonces.
pub fn stamp(nonce: &mut [u8], epoch: i32, stamp: NonceStamp) -> Result<(), StampError> {
    let offsets = offsets_for(epoch);
    if nonce.len() < offsets.min_length {
        return Err(StampError::TooShort);
    }
    nonce[offsets.dev_mark_start..offsets.dev_mark_start + DEV_MARK_LEN]
        .copy_from_slice(&stamp.dev_mark);
    nonce[offsets.mode_byte] = if stamp.pps {
        PPS_MODE_BYTE
    } else {
        SOL_MODE_BYTE
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_shift_at_epoch_224() {
        let old = offsets_for(223);
        assert_eq!(old.dev_mark_start, 1);
        assert_eq!(old.mode_byte, 4);
        assert_eq!(old.miner_type_start, 5);
        assert_eq!(old.version_major, 9);
        assert_eq!(old.version_minor, 10);
        assert_eq!(old.min_length, 11);

        let new = offsets_for(224);
        assert_eq!(new.dev_mark_start, 3);
        assert_eq!(new.mode_byte, 6);
        assert_eq!(new.miner_type_start, 7);
        assert_eq!(new.version_major, 11);
        assert_eq!(new.version_minor, 12);
        assert_eq!(new.min_length, 13);
    }

    #[test]
    fn stamp_round_trips_for_both_bands() {
        for epoch in [200, 224, 260] {
            let mut nonce = [0u8; 32];
            let stamp_value = NonceStamp::new("qli", epoch >= 224).unwrap();
            stamp(&mut nonce, epoch, stamp_value).unwrap();
            assert_eq!(dev_mark_str(&nonce, epoch).as_deref(), Some("qli"));
            assert_eq!(is_pps(&nonce, epoch), epoch >= 224);
            // Untouched bytes around the stamp stay zero.
            assert_eq!(nonce[0], 0);
        }
    }

    #[test]
    fn sol_mode_and_vendor_allow_list() {
        let mut nonce = [0u8; 32];
        stamp(&mut nonce, 223, NonceStamp::new("ZOX", false).unwrap()).unwrap();
        assert!(!is_pps(&nonce, 223));
        let allowed = vec!["qli".to_string(), "zox".to_string()];
        assert!(vendor_stamp_allowed("Zox", &allowed));
        assert!(vendor_stamp_allowed("qli", &[]));
        assert!(!vendor_stamp_allowed("abc", &[]));
        assert!(!vendor_stamp_allowed("abc", &allowed));
    }

    #[test]
    fn short_nonce_and_bad_mark_are_rejected() {
        let mut short = [0u8; 8];
        assert_eq!(
            stamp(&mut short, 224, NonceStamp::new("qli", true).unwrap()),
            Err(StampError::TooShort)
        );
        assert_eq!(NonceStamp::new("ql", true), Err(StampError::BadDevMark));
        assert_eq!(NonceStamp::new("q i", true), Err(StampError::BadDevMark));
        assert_eq!(dev_mark(&[0u8; 1], 223), None);
    }
}
