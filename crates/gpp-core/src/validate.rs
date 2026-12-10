//! Field validators shared by the typed payload structs. They run during
//! deserialization, so `decode_payload` rejects an out-of-profile wire value
//! even when the Rust type would accept it.

use serde::de::{self, Deserialize, Deserializer};

use crate::ids;

fn fail<'de, D>(message: &str) -> D::Error
where
    D: Deserializer<'de>,
{
    <D::Error as de::Error>::custom(message.to_owned())
}

fn invalid<'de, D>(value: String, kind: &str) -> D::Error
where
    D: Deserializer<'de>,
{
    de::Error::custom(format!("{kind} is not canonical: {value}"))
}

pub fn decimal<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if ids::is_decimal(&value) {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "unsigned decimal string"))
    }
}

pub fn positive_decimal<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if ids::is_positive_decimal(&value) {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "positive decimal string"))
    }
}

pub fn decimal_fraction<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if ids::is_decimal_fraction(&value) {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "decimal-fraction string"))
    }
}

pub fn ulid<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if ids::is_ulid(&value) {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "ULID"))
    }
}

pub fn option_ulid<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<String>::deserialize(deserializer)? {
        Some(value) if ids::is_ulid(&value) => Ok(Some(value)),
        Some(value) => Err(invalid::<D>(value, "ULID")),
        None => Ok(None),
    }
}

pub fn uuid_v7<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if ids::is_uuid_v7(&value) {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "UUIDv7"))
    }
}

pub fn capabilities<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let values = Vec::<String>::deserialize(deserializer)?;
    if values.len() > 32 {
        return Err(fail::<D>("capabilities exceed the 32-entry cap"));
    }
    for value in &values {
        if !ids::is_capability(value) {
            return Err(fail::<D>(&format!("capability is not canonical: {value}")));
        }
    }
    Ok(values)
}

pub fn semver<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if ids::is_semver(&value) {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "semver"))
    }
}

pub fn https_url<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if ids::is_https_url(&value) {
        Ok(value)
    } else {
        Err(fail::<D>(
            "artifactUrl must be an https URL without credentials or a fragment",
        ))
    }
}

/// Shift values are bounded by the bpp9000 scoring cap.
pub fn shift<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: Deserializer<'de>,
{
    let value = u64::deserialize(deserializer)?;
    u8::try_from(value)
        .ok()
        .filter(|shift| *shift <= MAX_SHIFT_LIMIT)
        .ok_or_else(|| fail::<D>("shift exceeds the scoring cap"))
}

pub fn option_shift<'de, D>(deserializer: D) -> Result<Option<u8>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<u64>::deserialize(deserializer)?
        .map(|value| {
            u8::try_from(value)
                .ok()
                .filter(|shift| *shift <= MAX_SHIFT_LIMIT)
                .ok_or_else(|| fail::<D>("shift exceeds the scoring cap"))
        })
        .transpose()
}

pub const MAX_SHIFT_LIMIT: u8 = 168;

/// Non-zero unsigned integer.
pub fn positive_u64<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = u64::deserialize(deserializer)?;
    if value > 0 {
        Ok(value)
    } else {
        Err(fail::<D>("must be positive"))
    }
}

/// The only baseline algorithm id.
pub fn algorithm_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if value == "bpp9000" {
        Ok(value)
    } else {
        Err(fail::<D>("algorithm id must be bpp9000"))
    }
}

/// Algorithm version: 1–32 identifier bytes.
pub fn algorithm_version<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    let bytes = value.as_bytes();
    if (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-'))
    {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "algorithm version"))
    }
}

/// One of the four `job_cancel` reasons.
pub fn cancel_reason<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if matches!(
        value.as_str(),
        "replaced" | "expired" | "epoch_closed" | "draining"
    ) {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "job cancel reason"))
    }
}

/// Platform id accepted by the `hello` schema.
pub fn platform<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if matches!(value.as_str(), "linux" | "macos" | "windows" | "other") {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "platform"))
    }
}

/// Client name: lowercase identifier, 1–64 bytes.
pub fn client_name<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    let bytes = value.as_bytes();
    if (1..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
    {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "client name"))
    }
}

/// Client version: 1–32 identifier bytes.
pub fn client_version<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    let bytes = value.as_bytes();
    if (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-'))
    {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "client version"))
    }
}

/// `score` unit tag on the credit payload.
pub fn credit_unit<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if value == "score" {
        Ok(value)
    } else {
        Err(invalid::<D>(value, "credit unit"))
    }
}

/// Bounded opaque token, 1–512 bytes.
pub fn resume_token<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if (1..=512).contains(&value.len()) {
        Ok(value)
    } else {
        Err(fail::<D>("resume token must be 1..=512 bytes"))
    }
}

/// Bounded opaque rig token, 1–4096 bytes.
pub fn rig_token<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if (1..=4096).contains(&value.len()) {
        Ok(value)
    } else {
        Err(fail::<D>("rig token must be 1..=4096 bytes"))
    }
}

/// Aggregate hashrate window bounds, in milliseconds.
pub fn hashrate_window<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = u64::deserialize(deserializer)?;
    if (1_000..=3_600_000).contains(&value) {
        Ok(value)
    } else {
        Err(fail::<D>("windowMs is outside 1000..=3600000"))
    }
}

/// 32-byte binary fields (`bin` on the wire).
pub mod bytes32 {
    use serde::de::{Deserialize, Deserializer, Error as _};
    use serde::{Serialize, Serializer};

    pub fn serialize<S>(value: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serde_bytes::Bytes::new(&value[..]).serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<[u8; 32], D::Error>
    where
        D: Deserializer<'de>,
    {
        let bytes: serde_bytes::ByteBuf = Deserialize::deserialize(deserializer)?;
        let bytes = bytes.into_vec();
        let len = bytes.len();
        bytes
            .try_into()
            .map_err(|_| D::Error::custom(format!("must be exactly 32 bytes, got {len}")))
    }
}

/// The 34,816-byte parent ANN field.
pub mod ann_bytes {
    use serde::de::{Deserialize, Deserializer, Error as _};
    use serde::{Serialize, Serializer};

    use crate::message::PARENT_ANN_BYTES;

    pub fn serialize<S>(value: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serde_bytes::Bytes::new(value).serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let bytes: serde_bytes::ByteBuf = Deserialize::deserialize(deserializer)?;
        let bytes = bytes.into_vec();
        if bytes.len() == PARENT_ANN_BYTES {
            Ok(bytes)
        } else {
            Err(D::Error::custom(format!(
                "parent ANN must be exactly {PARENT_ANN_BYTES} bytes, got {}",
                bytes.len()
            )))
        }
    }
}

/// Bounded opaque string, 1–512 bytes.
pub fn option_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<String>::deserialize(deserializer)? {
        Some(value) if (1..=512).contains(&value.len()) => Ok(Some(value)),
        Some(_) => Err(fail::<D>("string must be 1..=512 bytes")),
        None => Ok(None),
    }
}

pub fn option_decimal<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<String>::deserialize(deserializer)? {
        Some(value) if ids::is_decimal(&value) => Ok(Some(value)),
        Some(_) => Err(fail::<D>("unsigned decimal string is not canonical")),
        None => Ok(None),
    }
}

pub fn option_reason_code<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    match value {
        Some(value) => reason_code_value(value)
            .map(Some)
            .map_err(|error| fail::<D>(&error)),
        None => Ok(None),
    }
}

fn reason_code_value(value: String) -> Result<String, String> {
    let bytes = value.as_bytes();
    if (3..=64).contains(&bytes.len())
        && bytes[0].is_ascii_uppercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
    {
        Ok(value)
    } else {
        Err(format!("reason code is not canonical: {value}"))
    }
}

/// A `close` reason: 1–256 bytes.
pub fn close_reason<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if (1..=256).contains(&value.len()) {
        Ok(value)
    } else {
        Err(fail::<D>("close reason must be 1..=256 bytes"))
    }
}
