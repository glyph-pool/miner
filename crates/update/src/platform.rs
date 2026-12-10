use crate::UpdateError;
use crate::manifest::{Asset, Release};

pub const PLATFORM_KEYS: [PlatformKey; 2] = [PlatformKey::LinuxX64, PlatformKey::WindowsX64];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlatformKey {
    LinuxX64,
    WindowsX64,
}

impl PlatformKey {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LinuxX64 => "linux-x64",
            Self::WindowsX64 => "windows-x64",
        }
    }
}

impl std::fmt::Display for PlatformKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformAsset {
    pub key: PlatformKey,
    pub asset: Asset,
}

fn normalize_arch(arch: &str) -> Option<&'static str> {
    match arch {
        "x64" | "x86_64" | "amd64" => Some("x64"),
        _ => None,
    }
}

/// Maps the host platform and architecture to a supported release asset key.
/// Only Linux and Windows on x86-64 are supported.
pub fn platform_key(platform: &str, arch: &str) -> Result<PlatformKey, UpdateError> {
    let normalized = normalize_arch(arch);
    if normalized == Some("x64") {
        match platform {
            "linux" => return Ok(PlatformKey::LinuxX64),
            "win32" | "windows" => return Ok(PlatformKey::WindowsX64),
            _ => {}
        }
    }
    let supported = PLATFORM_KEYS
        .iter()
        .map(|key| key.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Err(UpdateError::new(
        "update.unsupported_platform",
        format!("unsupported platform: {platform}/{arch} (supported: {supported})"),
    ))
}

pub fn platform_asset(
    release: &Release,
    platform: &str,
    arch: &str,
) -> Result<PlatformAsset, UpdateError> {
    let key = platform_key(platform, arch)?;
    let asset = release.assets.get(key.as_str()).cloned().ok_or_else(|| {
        UpdateError::new(
            "update.asset_missing",
            format!("release {} has no asset for {key}", release.version),
        )
    })?;
    Ok(PlatformAsset { key, asset })
}

/// Platform-local scorer library file name installed beside the miner binary.
pub fn scorer_library_file_name(key: PlatformKey) -> &'static str {
    match key {
        PlatformKey::LinuxX64 => "libglyph_scorer.so",
        PlatformKey::WindowsX64 => "libglyph_scorer.dll",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_supported_platforms_and_rejects_others() {
        assert_eq!(platform_key("linux", "x64").unwrap(), PlatformKey::LinuxX64);
        assert_eq!(
            platform_key("win32", "x64").unwrap(),
            PlatformKey::WindowsX64
        );
        assert_eq!(
            platform_key("windows", "x86_64").unwrap(),
            PlatformKey::WindowsX64
        );
        assert_eq!(
            scorer_library_file_name(PlatformKey::LinuxX64),
            "libglyph_scorer.so"
        );
        assert_eq!(
            scorer_library_file_name(PlatformKey::WindowsX64),
            "libglyph_scorer.dll"
        );
        for (platform, arch) in [("linux", "aarch64"), ("darwin", "arm64")] {
            let error = platform_key(platform, arch).expect_err("unsupported");
            assert_eq!(error.code(), "update.unsupported_platform");
            assert!(error.to_string().contains("unsupported platform"));
        }
    }
}
