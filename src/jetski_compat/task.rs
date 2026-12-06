//! Task binding, seed windows and solution request fields.
//!
//! Recovered from `app.newTaskBinding`, `app.newTaskWindow`,
//! `app.jobKeyForAssignment` and `app.handleSolutionCandidate`
//! (`/home/alez/decomp/jetski/REPORT.md`, sections 4.5 and 4.10):
//!
//! * identity is trimmed and upper-cased;
//! * the task public key is base64 and must decode to 32 bytes;
//! * the task seed is hex and must decode to 32 bytes; all-zero is not a job;
//! * the job key is `"<epoch>|<identity>|<seedHex>"`;
//! * a task stream seed is hex too, and its window stores both hex and
//!   standard-base64 forms;
//! * solution fields are standard-base64 and `LocalCreatedDate` uses Go's
//!   `2006-01-02T15:04:05.0000000Z` layout.

use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::jetski_compat::protocol::{
    AntSolutionReceipt, SolutionSubmitRequest, TaskResponse, TaskStream,
};

/// Length of a public key, seed or solution in bytes.
pub const DIGEST_BYTES: usize = 32;
/// Length of a legacy solution file: public key || seed || solution.
pub const SOLUTION_FILE_BYTES: usize = 96;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    EmptyIdentity,
    EmptyPublicKey,
    DecodePublicKey(String),
    PublicKeyLength(usize),
    EmptySeed,
    DecodeSeed(String),
    SeedLength(usize),
    ZeroSeed,
}

impl fmt::Display for TaskError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyIdentity => formatter.write_str("identity is empty"),
            Self::EmptyPublicKey => formatter.write_str("public key is empty"),
            Self::DecodePublicKey(error) => write!(formatter, "decode public key: {error}"),
            Self::PublicKeyLength(length) => write!(formatter, "public key length {length}"),
            Self::EmptySeed => formatter.write_str("seed is empty"),
            Self::DecodeSeed(error) => write!(formatter, "decode seed hex: {error}"),
            Self::SeedLength(length) => write!(formatter, "seed length {length}"),
            Self::ZeroSeed => formatter.write_str("seed is zero"),
        }
    }
}

impl std::error::Error for TaskError {}

/// One accepted provider assignment, with the decoded bytes needed to build a
/// solution submit.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskBinding {
    pub epoch: i64,
    pub identity: String,
    pub public_key: String,
    pub public_key_bytes: [u8; DIGEST_BYTES],
    pub seed_hex: String,
    pub seed_bytes: [u8; DIGEST_BYTES],
    pub issued_at: Instant,
}

impl TaskBinding {
    pub fn from_task(message: &TaskResponse, issued_at: Instant) -> Result<Self, TaskError> {
        let identity = message.identity.trim().to_ascii_uppercase();
        if identity.is_empty() {
            return Err(TaskError::EmptyIdentity);
        }

        let public_key = message.public_key.trim();
        if public_key.is_empty() {
            return Err(TaskError::EmptyPublicKey);
        }
        let public_key_bytes = base64_decode(public_key)
            .map_err(|error| TaskError::DecodePublicKey(error.to_string()))?;
        let public_key_bytes: [u8; DIGEST_BYTES] = public_key_bytes
            .try_into()
            .map_err(|bytes: Vec<u8>| TaskError::PublicKeyLength(bytes.len()))?;

        let seed_hex = message.random_mining_seed.trim().to_ascii_uppercase();
        if seed_hex.is_empty() {
            return Err(TaskError::EmptySeed);
        }
        let seed_bytes = decode_seed_hex(&seed_hex)?;
        if seed_bytes.iter().all(|byte| *byte == 0) {
            return Err(TaskError::ZeroSeed);
        }

        Ok(Self {
            epoch: message.epoch,
            identity,
            public_key: public_key.to_string(),
            public_key_bytes,
            seed_hex,
            seed_bytes,
            issued_at,
        })
    }

    /// `"<epoch>|<identity>|<seedHex>"` as recovered from
    /// `app.jobKeyForAssignment`.
    pub fn job_key(&self) -> String {
        format!("{}|{}|{}", self.epoch, self.identity, self.seed_hex)
    }

    /// A solution file matches when both the public key and seed bytes are
    /// identical to the binding.
    pub fn matches_solution(&self, public_key: &[u8], seed: &[u8]) -> bool {
        public_key == self.public_key_bytes.as_slice() && seed == self.seed_bytes.as_slice()
    }

    /// Build the provider's submit document. `solution` is the raw 32-byte
    /// solution; the three byte fields are standard-base64 on the wire.
    pub fn solution_request(
        &self,
        device_id: impl Into<String>,
        solution: &[u8],
        score: i64,
        ant: Option<AntSolutionReceipt>,
        local_created_date: impl Into<String>,
    ) -> SolutionSubmitRequest {
        SolutionSubmitRequest::new(
            local_created_date,
            device_id,
            self.epoch,
            self.public_key.clone(),
            base64_encode(solution),
            base64_encode(&self.seed_bytes),
            score,
            ant,
        )
    }
}

/// One `TaskStream` window. `Seed` is hex on the wire; the provider keeps a
/// base64 form for matching solution seeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWindow {
    pub is_empty: bool,
    pub seed_hex: String,
    pub seed_base64: String,
    pub seed_bytes: [u8; DIGEST_BYTES],
    pub start_tick: i64,
    pub end_tick: i64,
    pub created: String,
    pub seen_at: Instant,
}

impl TaskWindow {
    pub fn from_stream(message: &TaskStream, seen_at: Instant) -> Result<Self, TaskError> {
        let seed_hex = message.seed.trim().to_ascii_uppercase();
        if message.is_empty || seed_hex.is_empty() {
            return Ok(Self {
                is_empty: true,
                seed_hex: String::new(),
                seed_base64: String::new(),
                seed_bytes: [0; DIGEST_BYTES],
                start_tick: message.start_tick,
                end_tick: message.end_tick,
                created: message.created.clone(),
                seen_at,
            });
        }
        let seed_bytes = decode_seed_hex(&seed_hex)?;
        Ok(Self {
            is_empty: false,
            seed_base64: base64_encode(&seed_bytes),
            seed_hex,
            seed_bytes,
            start_tick: message.start_tick,
            end_tick: message.end_tick,
            created: message.created.clone(),
            seen_at,
        })
    }

    pub fn matches_seed_hex(&self, seed_hex: &str) -> bool {
        !self.is_empty && self.seed_hex == seed_hex.trim().to_ascii_uppercase()
    }

    pub fn matches_seed_bytes(&self, seed: &[u8]) -> bool {
        !self.is_empty && self.seed_bytes.as_slice() == seed
    }
}

fn decode_seed_hex(seed_hex: &str) -> Result<[u8; DIGEST_BYTES], TaskError> {
    let bytes = hex::decode(seed_hex).map_err(|error| TaskError::DecodeSeed(error.to_string()))?;
    bytes
        .try_into()
        .map_err(|bytes: Vec<u8>| TaskError::SeedLength(bytes.len()))
}

/// Go's recovered `LocalCreatedDate` layout:
/// `2006-01-02T15:04:05.0000000Z`.
pub fn format_created_date(time: SystemTime) -> String {
    let duration = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let seconds = duration.as_secs();
    let days = (seconds / 86_400) as i64;
    let day_seconds = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = day_seconds / 3_600;
    let minute = (day_seconds % 3_600) / 60;
    let second = day_seconds % 60;
    let fraction = duration.subsec_nanos() / 100;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:07}Z")
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month as u32, day)
}

/// Standard base64 with padding, matching Go's `base64.StdEncoding`.
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        output.push(ALPHABET[(first >> 2) as usize] as char);
        output.push(ALPHABET[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        if chunk.len() > 1 {
            output.push(ALPHABET[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char);
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            output.push(ALPHABET[(third & 0x3f) as usize] as char);
        } else {
            output.push('=');
        }
    }
    output
}

/// Strict standard-base64 decode with padding.
pub fn base64_decode(text: &str) -> Result<Vec<u8>, Base64Error> {
    let bytes = text.as_bytes();
    if bytes.len() & 3 != 0 {
        return Err(Base64Error::Length(bytes.len()));
    }
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let first = value(chunk[0])?;
        let second = value(chunk[1])?;
        let third = if chunk[2] == b'=' {
            if !last || chunk[3] != b'=' {
                return Err(Base64Error::Padding);
            }
            0
        } else {
            value(chunk[2])?
        };
        let fourth = if chunk[3] == b'=' {
            if !last {
                return Err(Base64Error::Padding);
            }
            0
        } else {
            value(chunk[3])?
        };
        output.push((first << 2) | (second >> 4));
        if chunk[2] != b'=' {
            output.push((second << 4) | (third >> 2));
        }
        if chunk[3] != b'=' {
            output.push((third << 6) | fourth);
        }
    }
    Ok(output)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base64Error {
    Length(usize),
    Padding,
    Character(u8),
}

impl fmt::Display for Base64Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(length) => write!(formatter, "invalid base64 length {length}"),
            Self::Padding => formatter.write_str("invalid base64 padding"),
            Self::Character(byte) => write!(formatter, "invalid base64 byte {byte:#x}"),
        }
    }
}

impl std::error::Error for Base64Error {}

fn value(byte: u8) -> Result<u8, Base64Error> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        other => Err(Base64Error::Character(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding() -> TaskBinding {
        let public_key = base64_encode(&[0x22; 32]);
        let seed = "11".repeat(32);
        TaskBinding::from_task(
            &TaskResponse {
                epoch: 242,
                public_key,
                identity: "  ab12  ".into(),
                miner_hash: "mh".into(),
                amount_of_threads: Some(8),
                max_keep_duration: 60,
                random_mining_seed: format!("  {}  ", seed.to_ascii_lowercase()),
                message_version: 0,
                message_type: 10,
            },
            Instant::now(),
        )
        .unwrap()
    }

    #[test]
    fn binding_normalizes_and_builds_the_recovered_job_key() {
        let binding = binding();
        assert_eq!(binding.identity, "AB12");
        assert_eq!(binding.public_key_bytes, [0x22; 32]);
        assert_eq!(binding.seed_hex, "11".repeat(32));
        assert_eq!(binding.seed_bytes, [0x11; 32]);
        assert_eq!(binding.job_key(), format!("242|AB12|{}", "11".repeat(32)));
        assert!(binding.matches_solution(&[0x22; 32], &[0x11; 32]));
        assert!(!binding.matches_solution(&[0x22; 32], &[0x12; 32]));
    }

    #[test]
    fn binding_rejects_the_provider_failure_modes() {
        let valid_public_key = base64_encode(&[0x22; 32]);
        let valid_seed = "11".repeat(32);
        let base = TaskResponse {
            epoch: 242,
            public_key: valid_public_key.clone(),
            identity: "AB".into(),
            miner_hash: String::new(),
            amount_of_threads: None,
            max_keep_duration: 0,
            random_mining_seed: valid_seed.clone(),
            message_version: 0,
            message_type: 10,
        };
        let at = Instant::now();
        assert_eq!(
            TaskBinding::from_task(
                &TaskResponse {
                    identity: "   ".into(),
                    ..base.clone()
                },
                at
            ),
            Err(TaskError::EmptyIdentity)
        );
        assert_eq!(
            TaskBinding::from_task(
                &TaskResponse {
                    public_key: "  ".into(),
                    ..base.clone()
                },
                at
            ),
            Err(TaskError::EmptyPublicKey)
        );
        assert_eq!(
            TaskBinding::from_task(
                &TaskResponse {
                    public_key: base64_encode(&[1; 31]),
                    ..base.clone()
                },
                at
            ),
            Err(TaskError::PublicKeyLength(31))
        );
        assert_eq!(
            TaskBinding::from_task(
                &TaskResponse {
                    random_mining_seed: "00".repeat(32),
                    ..base.clone()
                },
                at
            ),
            Err(TaskError::ZeroSeed)
        );
        assert_eq!(
            TaskBinding::from_task(
                &TaskResponse {
                    random_mining_seed: "11".repeat(31),
                    ..base.clone()
                },
                at
            ),
            Err(TaskError::SeedLength(31))
        );
        assert!(
            TaskBinding::from_task(
                &TaskResponse {
                    random_mining_seed: "zz".repeat(32),
                    ..base.clone()
                },
                at
            )
            .unwrap_err()
            .to_string()
            .contains("decode seed hex")
        );
        assert!(TaskBinding::from_task(&base, at).is_ok());
    }

    #[test]
    fn task_window_keeps_hex_and_base64_forms() {
        let stream = TaskStream {
            is_empty: false,
            seed: format!("  {}  ", "AB".repeat(32).to_ascii_lowercase()),
            start_tick: 10,
            end_tick: 20,
            created: "2026-12-06T00:00:00.0000000Z".into(),
            message_version: 0,
            message_type: 7,
        };
        let window = TaskWindow::from_stream(&stream, Instant::now()).unwrap();
        assert!(!window.is_empty);
        assert_eq!(window.seed_hex, "AB".repeat(32));
        assert_eq!(window.seed_base64, base64_encode(&[0xab; 32]));
        assert!(window.matches_seed_hex(&"ab".repeat(32)));
        assert!(window.matches_seed_bytes(&[0xab; 32]));
        assert!(!window.matches_seed_hex(&"11".repeat(32)));
    }

    #[test]
    fn empty_task_stream_is_a_window_without_a_seed() {
        let window = TaskWindow::from_stream(
            &TaskStream {
                is_empty: true,
                seed: String::new(),
                start_tick: 5,
                end_tick: 6,
                created: "x".into(),
                message_version: 0,
                message_type: 7,
            },
            Instant::now(),
        )
        .unwrap();
        assert!(window.is_empty);
        assert_eq!(window.start_tick, 5);
        assert!(!window.matches_seed_hex(&"11".repeat(32)));
    }

    #[test]
    fn solution_request_uses_standard_base64_and_binding_values() {
        let binding = binding();
        let request = binding.solution_request(
            "dev",
            &[0x33; 32],
            99,
            Some(AntSolutionReceipt {
                submission_id: "sub".into(),
            }),
            "2026-12-06T00:00:00.1234567Z",
        );
        assert_eq!(request.public_key, base64_encode(&[0x22; 32]));
        assert_eq!(request.solution, base64_encode(&[0x33; 32]));
        assert_eq!(request.random_mining_seed, base64_encode(&[0x11; 32]));
        assert_eq!(request.epoch, 242);
        assert_eq!(request.score, 99);
        assert_eq!(request.ant.unwrap().submission_id, "sub");
    }

    #[test]
    fn created_date_matches_the_recovered_layout() {
        assert_eq!(
            format_created_date(UNIX_EPOCH),
            "1970-01-01T00:00:00.0000000Z"
        );
        assert_eq!(
            format_created_date(UNIX_EPOCH + Duration::new(1_796_515_200, 123_456_700)),
            "2026-12-06T00:00:00.1234567Z"
        );
        assert_eq!(
            format_created_date(UNIX_EPOCH + Duration::new(1_709_251_199, 999_999_900)),
            "2024-02-29T23:59:59.9999999Z"
        );
    }

    #[test]
    fn base64_round_trips_and_rejects_malformed_input() {
        for bytes in [
            &b""[..],
            &b"f"[..],
            &b"fo"[..],
            &b"foo"[..],
            &[0xff; 32][..],
        ] {
            assert_eq!(base64_decode(&base64_encode(bytes)).unwrap(), bytes);
        }
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_decode("Zm9vYmFy").unwrap(), b"foobar");
        assert!(base64_decode("abc").is_err());
        assert!(base64_decode("ab=c").is_err());
        assert!(base64_decode("!!!!").is_err());
    }
}
