//! Worker statistics, the pool `ReportRequest` shape and QLI capability fields.
//!
//! `WorkerStats` is the `rqstat` reply (snake_case, `ClientJsonContext`).
//! `ReportRequest` is the 60 s pool report (PascalCase, base64 byte arrays,
//! dictionary keys as trainer-type names). `ClientCaps` is the capability part
//! of `AuthenticateRequest`, recovered from `QubicLiveConnection.cs`.

use crate::qli_compat::{TrainerType, caps};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Reply to `rqstat` (`li.qubic.client.Helper.WorkerStats`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerStats {
    #[serde(default)]
    pub hashrate: Vec<i32>,
    #[serde(default)]
    pub n_solution: i32,
    #[serde(default)]
    pub total_hashrate: i32,
    pub current_id: Option<String>,
    pub current_seed: Option<String>,
    #[serde(default)]
    pub device_names: Vec<String>,
}

impl WorkerStats {
    /// True when the replied seed matches `expected`, case-insensitively.
    ///
    /// This is the reseed verification the client performs after its 500 ms
    /// settle delay.
    pub fn seed_matches(&self, expected: &str) -> bool {
        self.current_seed
            .as_deref()
            .is_some_and(|seed| seed.eq_ignore_ascii_case(expected))
    }
}

/// Message number of `ReportRequest` in the pool protocol.
pub const REPORT_REQUEST_MESSAGE_TYPE: i32 = 5;

/// The periodic pool report (`li.qubic.lib.Training.ReportRequest`).
///
/// Pool JSON is PascalCase; `public_key` is a base64 `byte[]`; the trainer map
/// keys are enum names (`"AVX512"`), not numbers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ReportRequest {
    #[serde(default)]
    pub message_version: i32,
    #[serde(default = "report_message_type")]
    pub message_type: i32,
    pub device_id: String,
    pub current_identity: Option<String>,
    #[serde(default, with = "option_base64")]
    pub public_key: Option<Vec<u8>>,
    pub current_its: Option<i32>,
    pub epoch: Option<i32>,
    pub shares: Option<i64>,
    pub shares_submitted: Option<i64>,
    pub solutions: Option<i64>,
    pub solutions_submitted: Option<i64>,
    pub shares_invalid: Option<i64>,
    pub solutions_invalid: Option<i64>,
    pub trainer_version: Option<String>,
    #[serde(default, with = "optional_trainer_version_map")]
    pub trainer_versions: Option<BTreeMap<TrainerType, String>>,
    #[serde(default, with = "trainer_hashrate_map")]
    pub hashrates: BTreeMap<TrainerType, f64>,
}

fn report_message_type() -> i32 {
    REPORT_REQUEST_MESSAGE_TYPE
}

impl ReportRequest {
    pub fn new(device_id: impl Into<String>) -> Self {
        Self {
            message_type: REPORT_REQUEST_MESSAGE_TYPE,
            device_id: device_id.into(),
            ..Self::default()
        }
    }
}

/// Capability fields sent in `AuthenticateRequest` (`Caps`), plus the identity
/// fields that travel with them.
///
/// `caps` order is recovered: `tree-extend`, `gateway`, `tunnel-deflate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientCaps {
    pub trainer_type: TrainerType,
    pub version: String,
    pub os: &'static str,
    pub pps: bool,
    pub tree_extend: bool,
    pub gateway: bool,
}

impl ClientCaps {
    pub fn strings(&self) -> Vec<&'static str> {
        caps(self.tree_extend, self.gateway)
    }
}

impl fmt::Display for ClientCaps {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.strings().join(","))
    }
}

mod option_base64 {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(
        value: &Option<Vec<u8>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(bytes) => serializer.serialize_str(&super::base64_encode(bytes)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<u8>>, D::Error> {
        let value = Option::<String>::deserialize(deserializer)?;
        match value {
            Some(text) => super::base64_decode(&text)
                .map(Some)
                .map_err(|error| de::Error::custom(error.to_string())),
            None => Ok(None),
        }
    }
}

mod trainer_hashrate_map {
    use super::{BTreeMap, TrainerType};
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

    pub fn serialize<S: Serializer>(
        value: &BTreeMap<TrainerType, f64>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let named: BTreeMap<&'static str, f64> = value
            .iter()
            .map(|(kind, rate)| (kind.name(), *rate))
            .collect();
        named.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<TrainerType, f64>, D::Error> {
        let named = BTreeMap::<String, f64>::deserialize(deserializer)?;
        named
            .into_iter()
            .map(|(name, rate)| {
                TrainerType::from_name(&name)
                    .map(|kind| (kind, rate))
                    .ok_or_else(|| de::Error::custom(format!("unknown trainer type {name}")))
            })
            .collect()
    }
}

mod optional_trainer_version_map {
    use super::{BTreeMap, TrainerType};
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

    pub fn serialize<S: Serializer>(
        value: &Option<BTreeMap<TrainerType, String>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(map) => {
                let named: BTreeMap<&'static str, &str> = map
                    .iter()
                    .map(|(kind, version)| (kind.name(), version.as_str()))
                    .collect();
                named.serialize(serializer)
            }
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<BTreeMap<TrainerType, String>>, D::Error> {
        let named = Option::<BTreeMap<String, String>>::deserialize(deserializer)?;
        match named {
            Some(named) => named
                .into_iter()
                .map(|(name, version)| {
                    TrainerType::from_name(&name)
                        .map(|kind| (kind, version))
                        .ok_or_else(|| de::Error::custom(format!("unknown trainer type {name}")))
                })
                .collect::<Result<BTreeMap<_, _>, _>>()
                .map(Some),
            None => Ok(None),
        }
    }
}

/// Standard (padded) base64, matching `System.Text.Json` `byte[]`.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(triple >> 18) as usize & 0x3f] as char);
        out.push(ALPHABET[(triple >> 12) as usize & 0x3f] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(triple >> 6) as usize & 0x3f] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[triple as usize & 0x3f] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(text: &str) -> Result<Vec<u8>, Base64Error> {
    fn value(byte: u8) -> Option<u8> {
        Some(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }

    let bytes = text.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err(Base64Error);
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let padding = chunk.iter().rev().take_while(|byte| **byte == b'=').count();
        if padding > 2 {
            return Err(Base64Error);
        }
        let mut triple = 0u32;
        for (index, byte) in chunk.iter().enumerate() {
            let sextet = if *byte == b'=' {
                if index < 4 - padding {
                    return Err(Base64Error);
                }
                0
            } else {
                value(*byte).ok_or(Base64Error)?
            };
            triple = (triple << 6) | sextet as u32;
        }
        out.push((triple >> 16) as u8);
        if padding < 2 {
            out.push((triple >> 8) as u8);
        }
        if padding < 1 {
            out.push(triple as u8);
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy)]
struct Base64Error;

impl fmt::Display for Base64Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid base64")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn worker_stats_parses_the_rqstat_shape() {
        let stats: WorkerStats = serde_json::from_str(
            r#"{"hashrate":[1,2],"n_solution":3,"total_hashrate":4,
                "current_id":"abc","current_seed":"FF","device_names":["gpu0"]}"#,
        )
        .unwrap();
        assert_eq!(stats.hashrate, vec![1, 2]);
        assert_eq!(stats.n_solution, 3);
        assert_eq!(stats.total_hashrate, 4);
        assert_eq!(stats.current_id.as_deref(), Some("abc"));
        assert!(stats.seed_matches("ff"));
        assert!(!stats.seed_matches("00"));

        let minimal: WorkerStats = serde_json::from_str("{}").unwrap();
        assert!(minimal.hashrate.is_empty());
        assert_eq!(minimal.current_id, None);
    }

    #[test]
    fn report_request_uses_pascal_case_and_base64() {
        let mut reports = BTreeMap::new();
        reports.insert(TrainerType::Avx512, 12.5);
        let mut versions = BTreeMap::new();
        versions.insert(TrainerType::Cuda, "1.2.3".to_string());
        let request = ReportRequest {
            device_id: "dev".into(),
            public_key: Some(vec![0xde, 0xad, 0xbe, 0xef]),
            current_its: Some(9),
            trainer_versions: Some(versions),
            hashrates: reports,
            ..ReportRequest::new("ignored")
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["DeviceId"], json!("dev"));
        assert_eq!(value["MessageType"], json!(5));
        assert_eq!(value["PublicKey"], json!("3q2+7w=="));
        assert_eq!(value["TrainerVersions"]["CUDA"], json!("1.2.3"));
        assert_eq!(value["Hashrates"]["AVX512"], json!(12.5));
        assert_eq!(value["CurrentIdentity"], Value::Null);

        let round: ReportRequest = serde_json::from_value(value).unwrap();
        assert_eq!(round.public_key, Some(vec![0xde, 0xad, 0xbe, 0xef]));
        assert_eq!(round.hashrates.get(&TrainerType::Avx512), Some(&12.5));
    }

    #[test]
    fn base64_matches_known_vectors() {
        for (raw, encoded) in [
            (&b""[..], ""),
            (&b"f"[..], "Zg=="),
            (&b"fo"[..], "Zm8="),
            (&b"foo"[..], "Zm9v"),
            (&b"foobar"[..], "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(raw), encoded);
            assert_eq!(base64_decode(encoded).unwrap(), raw);
        }
        assert!(base64_decode("not!").is_err());
    }

    #[test]
    fn client_caps_order_is_recovered() {
        let caps = ClientCaps {
            trainer_type: TrainerType::Avx512,
            version: "3.14.1.0".into(),
            os: "linux",
            pps: true,
            tree_extend: true,
            gateway: false,
        };
        assert_eq!(caps.strings(), vec!["tree-extend", "tunnel-deflate"]);
        assert_eq!(caps.to_string(), "tree-extend,tunnel-deflate");
    }
}
