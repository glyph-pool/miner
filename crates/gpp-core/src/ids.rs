//! ULID and UUIDv7 identifiers and the canonical wire patterns.

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Encodes 16 bytes as 26 Crockford base32 characters, most significant first.
#[cfg(test)]
fn encode_crockford(bytes: &[u8; 16], characters: usize) -> String {
    let mut value = u128::from_be_bytes(*bytes);
    let mut out = [b'0'; 26];
    for index in (0..characters).rev() {
        out[index] = CROCKFORD[(value & 31) as usize];
        value >>= 5;
    }
    String::from_utf8(out[..characters].to_vec()).expect("crockford alphabet is ASCII")
}

/// Builds a 26-character Crockford base32 ULID from a millisecond timestamp and
/// ten random bytes.
#[cfg(test)]
pub fn ulid_at(now_ms: u64, random: &[u8; 10]) -> String {
    let mut bytes = [0u8; 16];
    bytes[..6].copy_from_slice(&now_ms.to_be_bytes()[2..]);
    bytes[6..].copy_from_slice(random);
    encode_crockford(&bytes, 26)
}

/// Generates a canonical uppercase ULID using the current time and OS
/// randomness.
pub fn new_ulid() -> String {
    ulid::Ulid::new().to_string()
}

/// Builds a canonical lowercase UUIDv7 from a millisecond timestamp and ten
/// random bytes.
#[cfg(test)]
pub fn uuid_v7_at(now_ms: u64, random: &[u8; 10]) -> String {
    let mut bytes = [0u8; 16];
    bytes[..6].copy_from_slice(&now_ms.to_be_bytes()[2..]);
    bytes[6] = 0x70 | (random[0] & 0x0f);
    bytes[7] = random[1];
    bytes[8] = 0x80 | (random[2] & 0x3f);
    bytes[9..].copy_from_slice(&random[3..10]);
    let mut out = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if index == 4 || index == 6 || index == 8 || index == 10 {
            out.push('-');
        }
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Generates a canonical lowercase UUIDv7 using the current time and OS
/// randomness.
pub fn new_uuid_v7() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// True for the canonical 26-character Crockford base32 ULID alphabet.
pub fn is_ulid(value: &str) -> bool {
    value.len() == 26
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || CROCKFORD.contains(&byte))
}

/// True for a canonical lowercase RFC 9562 UUIDv7 string.
pub fn is_uuid_v7(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        match index {
            8 | 13 | 18 | 23 => {
                if *byte != b'-' {
                    return false;
                }
            }
            14 => {
                if *byte != b'7' {
                    return false;
                }
            }
            19 => {
                if !matches!(*byte, b'8' | b'9' | b'a' | b'b') {
                    return false;
                }
            }
            _ => {
                if !byte.is_ascii_hexdigit() || byte.is_ascii_uppercase() {
                    return false;
                }
            }
        }
    }
    true
}

/// Unsigned decimal string: `0` or a non-zero digit followed by up to 77 more.
pub fn is_decimal(value: &str) -> bool {
    let bytes = value.as_bytes();
    match bytes {
        [b'0'] => true,
        [first, rest @ ..] if first.is_ascii_digit() && *first != b'0' => {
            rest.len() <= 77 && rest.iter().all(u8::is_ascii_digit)
        }
        _ => false,
    }
}

/// Unsigned decimal with an optional 1–6 digit fraction.
pub fn is_decimal_fraction(value: &str) -> bool {
    let (integer, fraction) = match value.split_once('.') {
        Some((integer, fraction)) => (integer, Some(fraction)),
        None => (value, None),
    };
    if !is_decimal(integer) {
        return false;
    }
    match fraction {
        None => true,
        Some(fraction) => {
            (1..=6).contains(&fraction.len()) && fraction.bytes().all(|b| b.is_ascii_digit())
        }
    }
}

/// Decimal string that is greater than zero.
pub fn is_positive_decimal(value: &str) -> bool {
    is_decimal(value) && value.bytes().any(|byte| byte != b'0')
}

/// `gpp/<name>-<version>` capability token.
pub fn is_capability(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("gpp/") else {
        return false;
    };
    if rest.is_empty() || rest.ends_with('-') || rest.starts_with('-') {
        return false;
    }
    rest.split('-').all(|segment| {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

/// Semver-shaped protocol/client version, matching the GPP/1 pattern.
pub fn is_semver(value: &str) -> bool {
    let (core, suffix) = match value.find(['-', '+']) {
        Some(index) => (&value[..index], Some(&value[index..])),
        None => (value, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    for part in parts {
        let bytes = part.as_bytes();
        if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
            return false;
        }
        if bytes.len() > 1 && bytes[0] == b'0' {
            return false;
        }
    }
    let Some(suffix) = suffix else {
        return true;
    };
    if let Some(rest) = suffix.strip_prefix('-') {
        let (pre, build) = match rest.split_once('+') {
            Some((pre, build)) => (pre, Some(build)),
            None => (rest, None),
        };
        if pre.is_empty() || !pre.bytes().all(is_identifier_byte) {
            return false;
        }
        if let Some(build) = build
            && (build.is_empty() || !build.bytes().all(is_identifier_byte))
        {
            return false;
        }
        true
    } else if let Some(build) = suffix.strip_prefix('+') {
        !build.is_empty() && build.bytes().all(is_identifier_byte)
    } else {
        false
    }
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.'
}

/// Validates a credential-free HTTPS URL without a fragment.
pub fn is_https_url(value: &str) -> bool {
    match url::Url::parse(value) {
        Ok(parsed) => {
            parsed.scheme() == "https"
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.fragment().is_none()
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulid_is_26_crockford_characters() {
        let value = ulid_at(1_765_278_000_000, &[0xab; 10]);
        assert_eq!(value.len(), 26);
        assert!(is_ulid(&value));
        assert!(!is_ulid("01kc1c98w00000000000000001"));
        assert!(!is_ulid("01KC1C98W0000000000000000I"));
    }

    #[test]
    fn uuid_v7_is_canonical_lowercase() {
        let value = uuid_v7_at(1_765_278_000_000, &[0x11; 10]);
        assert!(is_uuid_v7(&value));
        assert_eq!(value.len(), 36);
        assert_eq!(&value[14..15], "7");
        assert!(!is_uuid_v7(&value.to_uppercase()));
        assert!(!is_uuid_v7("0192f3a4-5b6c-6d8e-9f01-23456789abcd"));
    }

    #[test]
    fn decimals() {
        assert!(is_decimal("0"));
        assert!(is_decimal("123456789012345678901234567890"));
        assert!(!is_decimal("01"));
        assert!(!is_decimal("-1"));
        assert!(is_decimal_fraction("12345678.9"));
        assert!(is_decimal_fraction("0"));
        assert!(!is_decimal_fraction("1."));
        assert!(!is_decimal_fraction("1.1234567"));
        assert!(is_positive_decimal("1"));
        assert!(!is_positive_decimal("0"));
    }

    #[test]
    fn capabilities_and_versions() {
        assert!(is_capability("gpp/resume-1"));
        assert!(is_capability("gpp/two-stage-verdict-1"));
        assert!(!is_capability("gpp/Resume-1"));
        assert!(!is_capability("gpp/-1"));
        assert!(is_semver("1.0.0"));
        assert!(is_semver("1.0.0-draft.1"));
        assert!(is_semver("0.1.0+build.5"));
        assert!(!is_semver("01.0.0"));
        assert!(!is_semver("1.0"));
    }

    #[test]
    fn https_urls() {
        assert!(is_https_url("https://artifacts.example/gpp/v1/task.bin"));
        assert!(!is_https_url("http://artifacts.example/task.bin"));
        assert!(!is_https_url("https://user@artifacts.example/task.bin"));
        assert!(!is_https_url("https://artifacts.example/task.bin#frag"));
    }
}
