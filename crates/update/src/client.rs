use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Client;
use reqwest::header::ACCEPT;

use crate::channels::Channel;
use crate::checksum::verify_checksum;
use crate::fs::{StdUpdateFs, UpdateFs};
use crate::install::{ApplyBundleOptions, UpdateArtifact, apply_bundle_update, rollback_bundle};
use crate::manifest::{
    Manifest, Release, parse_manifest_json, select_release, validate_remote_url,
};
use crate::platform::{PlatformAsset, platform_asset, platform_key, scorer_library_file_name};
use crate::semver::{compare_semver, parse_semver};
use crate::{SCORER_ABI_VERSION, UpdateError};

pub const DEFAULT_RELEASES_BASE: &str = "https://miner.pool.glyphq.org";
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);

fn secure_url(raw: &str, code: &str, label: &str) -> Result<String, UpdateError> {
    validate_remote_url(raw, code, label)
}

fn current_platform() -> String {
    std::env::consts::OS.to_owned()
}

fn current_arch() -> String {
    std::env::consts::ARCH.to_owned()
}

/// Resolves the channel manifest URL, honoring `GLYPH_MINER_MANIFEST_URL` and
/// `GLYPH_MINER_RELEASES_BASE_URL`. The default base points at GitHub Releases,
/// which is also the fallback when no hosted manifest is configured. The default host is the branded miner.pool.glyphq.org proxy.
pub fn resolve_manifest_url(
    env: &HashMap<String, String>,
    channel: Channel,
) -> Result<String, UpdateError> {
    if let Some(override_url) = env.get("GLYPH_MINER_MANIFEST_URL") {
        let trimmed = override_url.trim();
        if !trimmed.is_empty() {
            return secure_url(trimmed, "update.manifest_url_insecure", "manifest");
        }
    }

    let base = env
        .get("GLYPH_MINER_RELEASES_BASE_URL")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_RELEASES_BASE)
        .trim_end_matches('/');
    let url = if channel == Channel::Stable {
        format!("{base}/latest/download/manifest.json")
    } else {
        format!("{base}/download/{channel}/manifest.json")
    };
    secure_url(&url, "update.manifest_url_insecure", "manifest")
}

/// Fetches and parses a hosted release manifest.
pub async fn fetch_manifest(url: &str) -> Result<Manifest, UpdateError> {
    secure_url(url, "update.manifest_url_insecure", "manifest")?;
    let response = Client::new()
        .get(url)
        .timeout(MANIFEST_TIMEOUT)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| {
            UpdateError::new(
                "update.manifest_unreachable",
                format!("cannot fetch manifest: {error}"),
            )
        })?;
    if !response.status().is_success() {
        return Err(UpdateError::new(
            "update.manifest_unreachable",
            format!(
                "manifest request failed: HTTP {}",
                response.status().as_u16()
            ),
        ));
    }
    let text = response.text().await.map_err(|error| {
        UpdateError::new(
            "update.manifest_unreachable",
            format!("cannot read manifest: {error}"),
        )
    })?;
    parse_manifest_json(&text)
}

#[derive(Debug, Clone)]
pub struct CheckOptions {
    pub manifest_url: String,
    pub channel: Channel,
    pub current_version: String,
    pub platform: String,
    pub arch: String,
}

impl CheckOptions {
    pub fn new(
        manifest_url: impl Into<String>,
        channel: Channel,
        current_version: impl Into<String>,
    ) -> Self {
        Self {
            manifest_url: manifest_url.into(),
            channel,
            current_version: current_version.into(),
            platform: current_platform(),
            arch: current_arch(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UpdateCheck {
    pub current_version: String,
    pub channel: Channel,
    pub manifest_url: String,
    pub release: Release,
    pub platform: PlatformAsset,
    pub comparison: Ordering,
    pub update_available: bool,
    pub downgrade: bool,
}

async fn download_asset(client: &Client, url: &str) -> Result<Vec<u8>, UpdateError> {
    let url = secure_url(url, "update.asset_insecure", "asset")?;
    let response = client
        .get(url)
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            UpdateError::new(
                "update.download_failed",
                format!("cannot download release: {error}"),
            )
        })?;
    if !response.status().is_success() {
        return Err(UpdateError::new(
            "update.download_failed",
            format!(
                "release download failed: HTTP {}",
                response.status().as_u16()
            ),
        ));
    }
    let bytes = response.bytes().await.map_err(|error| {
        UpdateError::new(
            "update.download_failed",
            format!("cannot read release: {error}"),
        )
    })?;
    Ok(bytes.to_vec())
}

pub async fn check_for_update(options: &CheckOptions) -> Result<UpdateCheck, UpdateError> {
    let current_version = parse_semver(&options.current_version)?;
    let manifest = fetch_manifest(&options.manifest_url).await?;
    let release = select_release(&manifest, options.channel)?.clone();
    let platform = platform_asset(&release, &options.platform, &options.arch)?;
    let comparison = compare_semver(&release.version, &current_version);
    Ok(UpdateCheck {
        current_version: options.current_version.clone(),
        channel: options.channel,
        manifest_url: options.manifest_url.clone(),
        release,
        platform,
        comparison,
        update_available: comparison == Ordering::Greater,
        downgrade: comparison == Ordering::Less,
    })
}

#[derive(Debug, Clone)]
pub struct PerformOptions {
    pub manifest_url: String,
    pub channel: Channel,
    pub current_version: String,
    pub platform: String,
    pub arch: String,
    pub install_path: PathBuf,
    pub allow_downgrade: bool,
    pub dry_run: bool,
    pub rollback: bool,
}

impl PerformOptions {
    pub fn new(
        manifest_url: impl Into<String>,
        channel: Channel,
        current_version: impl Into<String>,
        install_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            manifest_url: manifest_url.into(),
            channel,
            current_version: current_version.into(),
            platform: current_platform(),
            arch: current_arch(),
            install_path: install_path.into(),
            allow_downgrade: false,
            dry_run: false,
            rollback: false,
        }
    }
}

#[derive(Debug, Clone)]
pub enum UpdateResult {
    UpToDate {
        check: UpdateCheck,
    },
    WouldUpdate {
        check: UpdateCheck,
        install_path: PathBuf,
    },
    Updated {
        check: UpdateCheck,
        install_path: PathBuf,
        library_path: PathBuf,
        previous_version: String,
        binary_mode: u32,
        library_mode: u32,
    },
    RolledBack {
        install_path: PathBuf,
        library_path: PathBuf,
        binary_mode: u32,
        library_mode: u32,
    },
}

fn library_path_for(
    install_path: &Path,
    platform: &str,
    arch: &str,
) -> Result<PathBuf, UpdateError> {
    let key = platform_key(platform, arch)?;
    let directory = install_path.parent().unwrap_or_else(|| Path::new("."));
    Ok(directory.join(scorer_library_file_name(key)))
}

pub async fn perform_update(options: PerformOptions) -> Result<UpdateResult, UpdateError> {
    let library_path = library_path_for(&options.install_path, &options.platform, &options.arch)?;

    if options.rollback {
        let fs = StdUpdateFs;
        let restored = rollback_bundle(&options.install_path, &library_path, &fs)?;
        return Ok(UpdateResult::RolledBack {
            install_path: options.install_path,
            library_path,
            binary_mode: restored.binary_mode,
            library_mode: restored.library_mode,
        });
    }

    let check_options = CheckOptions {
        manifest_url: options.manifest_url.clone(),
        channel: options.channel,
        current_version: options.current_version.clone(),
        platform: options.platform.clone(),
        arch: options.arch.clone(),
    };
    let check = check_for_update(&check_options).await?;

    match check.comparison {
        Ordering::Equal => return Ok(UpdateResult::UpToDate { check }),
        Ordering::Less if !options.allow_downgrade => {
            return Err(UpdateError::new(
                "update.downgrade_refused",
                format!(
                    "installed {} is newer than {} {}; use --allow-downgrade to install it",
                    check.current_version, check.channel, check.release.version
                ),
            ));
        }
        _ => {}
    }

    if options.dry_run {
        return Ok(UpdateResult::WouldUpdate {
            check,
            install_path: options.install_path,
        });
    }

    let fs = StdUpdateFs;
    if fs.stat(&options.install_path).ok().flatten().is_none() {
        return Err(UpdateError::new(
            "update.not_installed",
            format!(
                "installed binary not found: {}",
                options.install_path.display()
            ),
        ));
    }

    let scorer_asset = check.platform.asset.scorer.as_ref().ok_or_else(|| {
        UpdateError::new(
            "update.scorer_missing",
            format!(
                "release {} has no scorer library asset for {}; refusing to install a binary without its scorer",
                check.release.version, check.platform.key
            ),
        )
    })?;
    if scorer_asset.abi != SCORER_ABI_VERSION {
        return Err(UpdateError::new(
            "update.scorer_abi_mismatch",
            format!(
                "scorer {} has ABI {}; this miner requires ABI {SCORER_ABI_VERSION}",
                scorer_asset.version, scorer_asset.abi
            ),
        ));
    }

    let binary_url = check.platform.asset.url.clone();
    let binary_sha256 = check.platform.asset.sha256.clone();
    let scorer_url = scorer_asset.url.clone();
    let scorer_sha256 = scorer_asset.sha256.clone();

    let client = Client::new();
    let (binary_bytes, library_bytes) = tokio::join!(
        download_asset(&client, &binary_url),
        download_asset(&client, &scorer_url)
    );
    let binary_bytes = binary_bytes?;
    let library_bytes = library_bytes?;
    verify_checksum(&binary_bytes, &binary_sha256)?;
    verify_checksum(&library_bytes, &scorer_sha256)?;

    let applied = apply_bundle_update(ApplyBundleOptions {
        install_path: &options.install_path,
        library_path: &library_path,
        binary: UpdateArtifact {
            bytes: binary_bytes,
            expected_sha256: binary_sha256,
        },
        library: UpdateArtifact {
            bytes: library_bytes,
            expected_sha256: scorer_sha256,
        },
        fs: &fs,
        binary_temp_path: None,
        library_temp_path: None,
    })?;

    Ok(UpdateResult::Updated {
        check,
        install_path: options.install_path,
        library_path,
        previous_version: options.current_version,
        binary_mode: applied.binary_mode,
        library_mode: applied.library_mode,
    })
}
