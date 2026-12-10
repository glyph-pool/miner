//! Release manifest, channel selection, checksum verification, and atomic
//! install/rollback for the miner binary and its scorer library.

mod channels;
mod checksum;
mod client;
mod error;
mod fs;
mod install;
mod install_path;
mod manifest;
mod platform;
mod semver;

pub use channels::{
    AUTO_UPDATE_MODES, AutoUpdateMode, CHANNELS, Channel, channel_accepts_version,
    is_auto_update_mode, is_channel,
};
pub use checksum::{checksum_matches, sha256_hex, verify_checksum};
pub use client::{
    CheckOptions, DEFAULT_RELEASES_BASE, PerformOptions, UpdateCheck, UpdateResult,
    check_for_update, fetch_manifest, perform_update, resolve_manifest_url,
};
pub use error::UpdateError;
pub use fs::{FileStat, StdUpdateFs, UpdateFs};
pub use install::{
    AppliedBundle, ApplyBundleOptions, RolledBackBundle, UpdateArtifact, apply_bundle_update,
    rollback_bundle,
};
pub use install_path::resolve_install_path;
pub use manifest::{
    Asset, Manifest, Release, ReleaseAsset, ScorerAsset, parse_manifest, parse_manifest_json,
    release_matches_channel, select_release, validate_remote_url,
};
pub use platform::{
    PLATFORM_KEYS, PlatformAsset, PlatformKey, platform_asset, platform_key,
    scorer_library_file_name,
};
pub use semver::{compare_semver, compare_versions, is_prerelease, parse_semver};

/// Scorer C ABI required by this miner and recorded in release manifests.
pub const SCORER_ABI_VERSION: u32 = 2;
