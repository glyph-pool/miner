use std::cmp::Ordering;

use semver::Version;

use crate::UpdateError;

/// Largest integer JavaScript represents exactly; the TypeScript updater
/// rejects numeric version components beyond it.
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

fn invalid(input: &str, reason: impl std::fmt::Display) -> UpdateError {
    UpdateError::new("update.invalid_version", format!("{input}: {reason}"))
}

/// Parses a semantic version, accepting the optional `v`/`V` prefix used by
/// release tags. Leading zeros, empty identifiers, and out-of-range numeric
/// components are rejected.
pub fn parse_semver(input: &str) -> Result<Version, UpdateError> {
    let trimmed = input.trim();
    let candidate = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let version = Version::parse(candidate)
        .map_err(|error| invalid(input, format!("not a semantic version ({error})")))?;
    if version.major > MAX_SAFE_INTEGER
        || version.minor > MAX_SAFE_INTEGER
        || version.patch > MAX_SAFE_INTEGER
    {
        return Err(invalid(input, "version component is out of range"));
    }
    Ok(version)
}

pub fn is_prerelease(version: &Version) -> bool {
    !version.pre.is_empty()
}

pub fn compare_semver(a: &Version, b: &Version) -> Ordering {
    a.cmp_precedence(b)
}

pub fn compare_versions(a: &str, b: &str) -> Result<Ordering, UpdateError> {
    Ok(compare_semver(&parse_semver(a)?, &parse_semver(b)?))
}
