use std::cmp::Ordering;
use std::collections::HashMap;

use semver::Version;
use serde_json::{Map, Value};
use url::{Host, Url};

use crate::UpdateError;
use crate::channels::{Channel, channel_accepts_version};
use crate::semver::{compare_semver, parse_semver};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScorerAsset {
    pub url: String,
    pub sha256: String,
    pub size: Option<u64>,
    pub version: Version,
    pub abi: u32,
    pub file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub url: String,
    pub sha256: String,
    pub size: Option<u64>,
    pub scorer: Option<ScorerAsset>,
}

pub type ReleaseAsset = Asset;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub channel: Channel,
    pub published_at: Option<String>,
    pub scorer_version: Option<Version>,
    pub scorer_abi: Option<u32>,
    pub assets: HashMap<String, Asset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub releases: Vec<Release>,
}

const RELEASE_KEYS: [&str; 6] = [
    "version",
    "channel",
    "publishedAt",
    "scorerVersion",
    "scorerAbi",
    "assets",
];
const ASSET_KEYS: [&str; 4] = ["url", "sha256", "size", "scorer"];
const SCORER_KEYS: [&str; 6] = ["url", "sha256", "size", "version", "abi", "file"];

fn manifest_invalid(message: impl Into<String>) -> UpdateError {
    UpdateError::new("update.manifest_invalid", message.into())
}

/// Accepts only HTTPS URLs; plain HTTP is tolerated for loopback test hosts.
/// Credentials embedded in the URL are rejected.
pub fn validate_remote_url(raw: &str, code: &str, label: &str) -> Result<String, UpdateError> {
    let url = Url::parse(raw)
        .map_err(|_| UpdateError::new(code, format!("{label} URL is invalid: {raw}")))?;

    let loopback = match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(address)) => address.octets() == [127, 0, 0, 1],
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    let scheme = url.scheme();
    if scheme != "https" && !(scheme == "http" && loopback) {
        return Err(UpdateError::new(
            code,
            format!("{label} URL must use https (http is allowed only for loopback): {raw}"),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UpdateError::new(
            code,
            format!("{label} URL must not contain credentials"),
        ));
    }
    Ok(url.to_string())
}

fn as_object<'a>(value: &'a Value, path: &str) -> Result<&'a Map<String, Value>, UpdateError> {
    value
        .as_object()
        .ok_or_else(|| manifest_invalid(format!("{path}: expected an object")))
}

fn ensure_known_keys(
    object: &Map<String, Value>,
    allowed: &[&str],
    path: &str,
) -> Result<(), UpdateError> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(manifest_invalid(format!(
                "{path}: unrecognized key `{key}`"
            )));
        }
    }
    Ok(())
}

fn required_string(
    object: &Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<String, UpdateError> {
    let value = object
        .get(key)
        .ok_or_else(|| manifest_invalid(format!("{path}.{key}: required")))?;
    let text = value
        .as_str()
        .ok_or_else(|| manifest_invalid(format!("{path}.{key}: expected a string")))?;
    if text.is_empty() {
        return Err(manifest_invalid(format!("{path}.{key}: must not be empty")));
    }
    Ok(text.to_owned())
}

fn optional_string(
    object: &Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<Option<String>, UpdateError> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => {
            let text = value
                .as_str()
                .ok_or_else(|| manifest_invalid(format!("{path}.{key}: expected a string")))?;
            if text.is_empty() {
                return Err(manifest_invalid(format!("{path}.{key}: must not be empty")));
            }
            Ok(Some(text.to_owned()))
        }
    }
}

fn optional_positive_u64(
    object: &Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<Option<u64>, UpdateError> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => {
            let number = value.as_u64().filter(|number| *number > 0).ok_or_else(|| {
                manifest_invalid(format!("{path}.{key}: expected a positive integer"))
            })?;
            Ok(Some(number))
        }
    }
}

fn optional_positive_u32(
    object: &Map<String, Value>,
    key: &str,
    path: &str,
) -> Result<Option<u32>, UpdateError> {
    let number = optional_positive_u64(object, key, path)?;
    match number {
        None => Ok(None),
        Some(number) => u32::try_from(number)
            .map(Some)
            .map_err(|_| manifest_invalid(format!("{path}.{key}: integer is out of range"))),
    }
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn required_sha256(object: &Map<String, Value>, path: &str) -> Result<String, UpdateError> {
    let value = required_string(object, "sha256", path)?;
    if !is_sha256(&value) {
        return Err(manifest_invalid(format!(
            "{path}.sha256: expected a 64-character hex digest"
        )));
    }
    Ok(value.to_ascii_lowercase())
}

fn parse_two_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.len() != 2 || !bytes[0].is_ascii_digit() || !bytes[1].is_ascii_digit() {
        return None;
    }
    Some(u32::from(bytes[0] - b'0') * 10 + u32::from(bytes[1] - b'0'))
}

/// Validates the ISO-8601 shapes accepted by `Date.parse` for `publishedAt`.
fn is_valid_date(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() < 10 {
        return false;
    }
    if !bytes[..4].iter().all(u8::is_ascii_digit) || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Some(month) = parse_two_digits(&bytes[5..7]) else {
        return false;
    };
    let Some(day) = parse_two_digits(&bytes[8..10]) else {
        return false;
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return false;
    }
    if bytes.len() == 10 {
        return true;
    }

    let mut rest = &bytes[10..];
    if rest.first() != Some(&b'T') && rest.first() != Some(&b' ') {
        return false;
    }
    rest = &rest[1..];
    if rest.len() < 8 {
        return false;
    }
    let Some(hour) = parse_two_digits(&rest[0..2]) else {
        return false;
    };
    if rest[2] != b':' {
        return false;
    }
    let Some(minute) = parse_two_digits(&rest[3..5]) else {
        return false;
    };
    if rest[5] != b':' {
        return false;
    }
    let Some(second) = parse_two_digits(&rest[6..8]) else {
        return false;
    };
    if hour > 23 || minute > 59 || second > 59 {
        return false;
    }
    rest = &rest[8..];

    if rest.first() == Some(&b'.') {
        rest = &rest[1..];
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if digits == 0 {
            return false;
        }
        rest = &rest[digits..];
    }

    match rest.first() {
        None => true,
        Some(b'Z') => rest.len() == 1,
        Some(b'+') | Some(b'-') => {
            if rest.len() != 6 || rest[3] != b':' {
                return false;
            }
            matches!(
                (parse_two_digits(&rest[1..3]), parse_two_digits(&rest[4..6])),
                (Some(hour), Some(minute)) if hour <= 23 && minute <= 59
            )
        }
        Some(_) => false,
    }
}

fn parse_scorer(value: &Value, key: &str) -> Result<ScorerAsset, UpdateError> {
    let path = format!("asset {key}.scorer");
    let object = as_object(value, &path)?;
    ensure_known_keys(object, &SCORER_KEYS, &path)?;

    let raw_url = required_string(object, "url", &path)?;
    let url = validate_remote_url(&raw_url, "update.manifest_invalid", &path)?;
    let sha256 = required_sha256(object, &path)?;
    let size = optional_positive_u64(object, "size", &path)?;
    let raw_version = required_string(object, "version", &path)?;
    let version = parse_semver(&raw_version)
        .map_err(|error| manifest_invalid(format!("{path}.version: {error}")))?;
    let abi = optional_positive_u32(object, "abi", &path)?
        .ok_or_else(|| manifest_invalid(format!("{path}.abi: required")))?;
    let file = optional_string(object, "file", &path)?;

    Ok(ScorerAsset {
        url,
        sha256,
        size,
        version,
        abi,
        file,
    })
}

fn parse_asset(value: &Value, key: &str) -> Result<Asset, UpdateError> {
    let path = format!("asset {key}");
    let object = as_object(value, &path)?;
    ensure_known_keys(object, &ASSET_KEYS, &path)?;

    let raw_url = required_string(object, "url", &path)?;
    let url = validate_remote_url(&raw_url, "update.manifest_invalid", &path)?;
    let sha256 = required_sha256(object, &path)?;
    let size = optional_positive_u64(object, "size", &path)?;
    let scorer = match object.get("scorer") {
        None => None,
        Some(scorer) => Some(parse_scorer(scorer, key)?),
    };

    Ok(Asset {
        url,
        sha256,
        size,
        scorer,
    })
}

fn parse_release(value: &Value) -> Result<Release, UpdateError> {
    let object = as_object(value, "release")?;
    ensure_known_keys(object, &RELEASE_KEYS, "release")?;

    let raw_version = required_string(object, "version", "release")?;
    let version = parse_semver(&raw_version)
        .map_err(|error| manifest_invalid(format!("version: {error}")))?;

    let raw_channel = required_string(object, "channel", "release")?;
    let channel = Channel::parse(&raw_channel).ok_or_else(|| {
        manifest_invalid(format!(
            "release.channel: unknown channel `{raw_channel}` (use stable, beta, or nightly)"
        ))
    })?;

    let published_at = optional_string(object, "publishedAt", "release")?;
    if let Some(published_at) = &published_at
        && !is_valid_date(published_at)
    {
        return Err(manifest_invalid(format!(
            "publishedAt: not a valid date: {published_at}"
        )));
    }

    let scorer_version = match optional_string(object, "scorerVersion", "release")? {
        None => None,
        Some(raw) => Some(
            parse_semver(&raw)
                .map_err(|error| manifest_invalid(format!("scorerVersion: {error}")))?,
        ),
    };
    let scorer_abi = optional_positive_u32(object, "scorerAbi", "release")?;

    let assets_value = object
        .get("assets")
        .ok_or_else(|| manifest_invalid("release.assets: required"))?;
    let assets_object = as_object(assets_value, "assets")?;
    if assets_object.is_empty() {
        return Err(manifest_invalid("assets: at least one asset is required"));
    }
    let mut assets = HashMap::with_capacity(assets_object.len());
    for (key, value) in assets_object {
        if key.is_empty() {
            return Err(manifest_invalid("assets: asset key must not be empty"));
        }
        assets.insert(key.clone(), parse_asset(value, key)?);
    }

    Ok(Release {
        version,
        channel,
        published_at,
        scorer_version,
        scorer_abi,
        assets,
    })
}

pub fn parse_manifest(raw: &Value) -> Result<Manifest, UpdateError> {
    let object = as_object(raw, "manifest")?;
    if object.contains_key("releases") {
        ensure_known_keys(object, &["releases"], "manifest")?;
        let releases_value = &object["releases"];
        let releases_array = releases_value
            .as_array()
            .ok_or_else(|| manifest_invalid("releases: expected an array"))?;
        if releases_array.is_empty() {
            return Err(manifest_invalid(
                "releases: at least one release is required",
            ));
        }
        let mut releases = Vec::with_capacity(releases_array.len());
        for release in releases_array {
            releases.push(parse_release(release)?);
        }
        return Ok(Manifest { releases });
    }
    Ok(Manifest {
        releases: vec![parse_release(raw)?],
    })
}

pub fn parse_manifest_json(text: &str) -> Result<Manifest, UpdateError> {
    let document: Value =
        serde_json::from_str(text).map_err(|_| manifest_invalid("response is not valid JSON"))?;
    parse_manifest(&document)
}

pub fn release_matches_channel(release: &Release, channel: Channel) -> bool {
    release.channel == channel && channel_accepts_version(channel, &release.version)
}

pub fn select_release(manifest: &Manifest, channel: Channel) -> Result<&Release, UpdateError> {
    let mut selected: Option<&Release> = None;
    for release in &manifest.releases {
        if !release_matches_channel(release, channel) {
            continue;
        }
        if selected.is_none_or(|current| {
            compare_semver(&release.version, &current.version) == Ordering::Greater
        }) {
            selected = Some(release);
        }
    }
    selected.ok_or_else(|| {
        UpdateError::new(
            "update.no_release",
            format!("manifest has no {channel} release"),
        )
    })
}
