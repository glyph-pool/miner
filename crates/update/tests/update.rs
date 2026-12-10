use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use semver::Version;
use serde_json::json;
use update::{
    ApplyBundleOptions, Channel, StdUpdateFs, UpdateArtifact, UpdateResult, apply_bundle_update,
    compare_versions, parse_manifest, perform_update, platform_key, resolve_manifest_url,
    rollback_bundle, select_release, sha256_hex, verify_checksum,
};

const ASSET_URL: &str = "https://releases.example.test/glyph-miner-linux-x64";
const LIBRARY_URL: &str = "https://releases.example.test/libglyph_scorer-linux-x64.so";
const ASSET_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LIBRARY_SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "glyph-miner-update-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).expect("create temp directory");
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn scorer_asset() -> serde_json::Value {
    json!({
        "url": LIBRARY_URL,
        "sha256": LIBRARY_SHA,
        "size": 18,
        "version": "0.1.0",
        "abi": 2,
        "file": "libglyph_scorer.so"
    })
}

fn release(channel: &str, version: &str) -> serde_json::Value {
    json!({
        "version": version,
        "channel": channel,
        "publishedAt": "2026-12-09T00:00:00Z",
        "scorerVersion": "0.1.0",
        "scorerAbi": 2,
        "assets": {
            "linux-x64": {
                "url": ASSET_URL,
                "sha256": ASSET_SHA,
                "size": 10,
                "scorer": scorer_asset()
            }
        }
    })
}

#[test]
fn selects_the_newest_release_that_matches_the_channel_shape() {
    let manifest = parse_manifest(&json!({
        "releases": [
            release("stable", "0.2.0"),
            release("stable", "0.1.9"),
            release("beta", "0.3.0-beta.1"),
            release("beta", "0.3.0-beta.2"),
            release("nightly", "0.4.0-nightly.20261209"),
            release("stable", "9.9.9-beta.1")
        ]
    }))
    .expect("valid manifest");

    assert_eq!(
        select_release(&manifest, Channel::Stable).unwrap().version,
        Version::new(0, 2, 0)
    );
    assert_eq!(
        select_release(&manifest, Channel::Beta).unwrap().version,
        Version::parse("0.3.0-beta.2").unwrap()
    );
    assert_eq!(
        select_release(&manifest, Channel::Nightly).unwrap().version,
        Version::parse("0.4.0-nightly.20261209").unwrap()
    );

    let only_stable = parse_manifest(&release("stable", "0.2.0")).expect("single release");
    let error = select_release(&only_stable, Channel::Beta).expect_err("no beta release");
    assert_eq!(error.code(), "update.no_release");
    assert_eq!(error.to_string(), "manifest has no beta release");
}

#[test]
fn rejects_release_and_channel_shape_mismatches() {
    let beta_with_stable_version = parse_manifest(&release("beta", "0.2.0")).expect("manifest");
    assert_eq!(
        select_release(&beta_with_stable_version, Channel::Beta)
            .expect_err("beta must be a prerelease")
            .code(),
        "update.no_release"
    );
    assert!(select_release(&beta_with_stable_version, Channel::Stable).is_err());

    let nightly_as_beta =
        parse_manifest(&release("beta", "0.3.0-nightly.20261209")).expect("manifest");
    assert!(select_release(&nightly_as_beta, Channel::Beta).is_err());
    assert!(select_release(&nightly_as_beta, Channel::Nightly).is_err());
}

#[test]
fn rejects_checksum_mismatches_without_replacing_either_file() {
    let data = b"new-binary";
    verify_checksum(data, &sha256_hex(data)).expect("matching digest");
    let error = verify_checksum(data, &"0".repeat(64)).expect_err("mismatch");
    assert_eq!(error.code(), "update.checksum_mismatch");
    assert!(error.to_string().contains("SHA-256 mismatch"));

    let directory = TempDir::new("checksum");
    let install_path = directory.join("glyph-miner");
    let library_path = directory.join("libglyph_scorer.so");
    fs::write(&install_path, b"old-binary").unwrap();
    fs::write(&library_path, b"old-scorer-library").unwrap();

    let expected = sha256_hex(b"new-binary");
    let error = apply_bundle_update(ApplyBundleOptions {
        install_path: &install_path,
        library_path: &library_path,
        binary: UpdateArtifact {
            bytes: b"tampered".to_vec(),
            expected_sha256: expected,
        },
        library: UpdateArtifact {
            bytes: b"new-scorer-library".to_vec(),
            expected_sha256: sha256_hex(b"new-scorer-library"),
        },
        fs: &StdUpdateFs,
        binary_temp_path: None,
        library_temp_path: None,
    })
    .expect_err("checksum rejection");
    assert_eq!(error.code(), "update.checksum_mismatch");

    assert_eq!(fs::read(&install_path).unwrap(), b"old-binary");
    assert_eq!(fs::read(&library_path).unwrap(), b"old-scorer-library");
    assert!(!has_staged_files(&directory.path));
}

#[test]
fn installs_then_rolls_back_the_binary_and_library_pair() {
    let directory = TempDir::new("rollback");
    let install_path = directory.join("glyph-miner");
    let library_path = directory.join("libglyph_scorer.so");
    let binary_bytes = b"new-binary";
    let library_bytes = b"new-scorer-library";
    fs::write(&install_path, b"old-binary").unwrap();
    fs::write(&library_path, b"old-scorer-library").unwrap();
    set_mode(&install_path, 0o751);
    set_mode(&library_path, 0o750);

    let applied = apply_bundle_update(ApplyBundleOptions {
        install_path: &install_path,
        library_path: &library_path,
        binary: UpdateArtifact {
            bytes: binary_bytes.to_vec(),
            expected_sha256: sha256_hex(binary_bytes),
        },
        library: UpdateArtifact {
            bytes: library_bytes.to_vec(),
            expected_sha256: sha256_hex(library_bytes),
        },
        fs: &StdUpdateFs,
        binary_temp_path: None,
        library_temp_path: None,
    })
    .expect("apply bundle");

    assert_eq!(fs::read(&install_path).unwrap(), binary_bytes);
    assert_eq!(fs::read(&library_path).unwrap(), library_bytes);
    #[cfg(unix)]
    {
        assert_eq!(applied.binary_mode, 0o751);
        assert_eq!(applied.library_mode, 0o750);
    }
    assert_eq!(
        fs::read(&applied.binary_rollback_path).unwrap(),
        b"old-binary"
    );
    assert_eq!(
        fs::read(&applied.library_rollback_path).unwrap(),
        b"old-scorer-library"
    );
    assert!(!has_staged_files(&directory.path));

    let restored =
        rollback_bundle(&install_path, &library_path, &StdUpdateFs).expect("rollback bundle");
    assert_eq!(fs::read(&install_path).unwrap(), b"old-binary");
    assert_eq!(fs::read(&library_path).unwrap(), b"old-scorer-library");
    #[cfg(unix)]
    {
        assert_eq!(restored.binary_mode, 0o751);
        assert_eq!(restored.library_mode, 0o750);
        assert_eq!(mode_of(&install_path), 0o751);
        assert_eq!(mode_of(&library_path), 0o750);
    }

    let error = rollback_bundle(&install_path, &library_path, &StdUpdateFs)
        .expect_err("rollback pair consumed");
    assert_eq!(error.code(), "update.rollback_unavailable");
    assert!(error.to_string().contains("no rollback pair"));
}

#[test]
fn refuses_rollback_when_only_one_backup_exists() {
    let directory = TempDir::new("partial-rollback");
    let install_path = directory.join("glyph-miner");
    let library_path = directory.join("libglyph_scorer.so");
    fs::write(&install_path, b"old-binary").unwrap();
    fs::write(&library_path, b"old-scorer-library").unwrap();
    let mut backup = install_path.as_os_str().to_owned();
    backup.push(".rollback");
    fs::write(PathBuf::from(backup), b"previous-binary").unwrap();

    let error = rollback_bundle(&install_path, &library_path, &StdUpdateFs)
        .expect_err("missing library backup");
    assert_eq!(error.code(), "update.rollback_unavailable");
    assert_eq!(fs::read(&install_path).unwrap(), b"old-binary");
    assert_eq!(fs::read(&library_path).unwrap(), b"old-scorer-library");
}

#[test]
fn resolves_secure_manifest_urls_and_rejects_insecure_overrides() {
    assert_eq!(
        resolve_manifest_url(&HashMap::new(), Channel::Stable).unwrap(),
        "https://github.com/glyph-pool/miner/releases/latest/download/manifest.json"
    );
    assert_eq!(
        resolve_manifest_url(
            &env(&[(
                "GLYPH_MINER_RELEASES_BASE_URL",
                "https://releases.example.test/glyph/"
            )]),
            Channel::Beta
        )
        .unwrap(),
        "https://releases.example.test/glyph/download/beta/manifest.json"
    );
    assert_eq!(
        resolve_manifest_url(
            &env(&[(
                "GLYPH_MINER_MANIFEST_URL",
                "https://releases.example.test/manifest.json"
            )]),
            Channel::Nightly
        )
        .unwrap(),
        "https://releases.example.test/manifest.json"
    );
    assert_eq!(
        resolve_manifest_url(
            &env(&[("GLYPH_MINER_MANIFEST_URL", "http://127.0.0.1:8080/m.json")]),
            Channel::Stable
        )
        .unwrap(),
        "http://127.0.0.1:8080/m.json"
    );

    let insecure = resolve_manifest_url(
        &env(&[(
            "GLYPH_MINER_MANIFEST_URL",
            "http://example.test/manifest.json",
        )]),
        Channel::Stable,
    )
    .expect_err("http");
    assert_eq!(insecure.code(), "update.manifest_url_insecure");
    assert!(insecure.to_string().contains("https"));

    let credentials = resolve_manifest_url(
        &env(&[(
            "GLYPH_MINER_MANIFEST_URL",
            "https://user:pass@example.test/manifest.json",
        )]),
        Channel::Stable,
    )
    .expect_err("credentials");
    assert!(credentials.to_string().contains("credentials"));
}

#[tokio::test]
async fn rollback_through_perform_update_uses_no_network() {
    let directory = TempDir::new("perform-rollback");
    let install_path = directory.join("glyph-miner");
    let library_path = directory.join("libglyph_scorer.so");
    fs::write(&install_path, b"current-binary").unwrap();
    fs::write(&library_path, b"current-library").unwrap();
    let mut binary_backup = install_path.as_os_str().to_owned();
    binary_backup.push(".rollback");
    let mut library_backup = library_path.as_os_str().to_owned();
    library_backup.push(".rollback");
    fs::write(PathBuf::from(binary_backup), b"previous-binary").unwrap();
    fs::write(PathBuf::from(library_backup), b"previous-library").unwrap();

    platform_key(std::env::consts::OS, std::env::consts::ARCH).expect("supported host");

    let mut options = update::PerformOptions::new(
        "http://127.0.0.1:9/never-fetched",
        Channel::Stable,
        "0.1.0",
        &install_path,
    );
    options.rollback = true;
    let result = perform_update(options).await.expect("rollback");
    match result {
        UpdateResult::RolledBack { .. } => {}
        other => panic!("expected rolled back, got {other:?}"),
    }
    assert_eq!(fs::read(&install_path).unwrap(), b"previous-binary");
    assert_eq!(fs::read(&library_path).unwrap(), b"previous-library");
}

#[test]
fn compares_versions_with_prerelease_precedence() {
    assert_eq!(
        compare_versions("0.2.0", "0.1.9").unwrap(),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        compare_versions("0.2.0", "0.2.0-beta.1").unwrap(),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        compare_versions("0.2.0-beta.1", "0.2.0-beta.2").unwrap(),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_versions("0.2.0-beta.10", "0.2.0-beta.9").unwrap(),
        std::cmp::Ordering::Greater
    );
    assert_eq!(
        compare_versions("0.2.0+build.1", "0.2.0+build.2").unwrap(),
        std::cmp::Ordering::Equal
    );
    assert_eq!(
        compare_versions("v1.0.0", "1.0.0").unwrap(),
        std::cmp::Ordering::Equal
    );
}

fn has_staged_files(directory: &Path) -> bool {
    fs::read_dir(directory)
        .expect("read directory")
        .filter_map(Result::ok)
        .any(|entry| entry.file_name().to_string_lossy().contains(".update-"))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set mode");
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

#[test]
fn validates_manifest_fields_and_remote_urls() {
    assert!(parse_manifest(&release("stable", "0.2.0")).is_ok());
    assert_eq!(
        parse_manifest(&json!({
            "releases": [release("stable", "0.2.0")]
        }))
        .expect("aggregated")
        .releases
        .len(),
        1
    );

    let empty_assets = json!({
        "version": "0.2.0",
        "channel": "stable",
        "assets": {}
    });
    assert!(
        parse_manifest(&empty_assets)
            .expect_err("empty assets")
            .to_string()
            .contains("at least one asset")
    );

    let mut insecure = release("stable", "0.2.0");
    insecure["assets"]["linux-x64"]["url"] = json!("http://example.test/x");
    assert!(
        parse_manifest(&insecure)
            .expect_err("insecure asset")
            .to_string()
            .contains("https")
    );

    let mut bad_digest = release("stable", "0.2.0");
    bad_digest["assets"]["linux-x64"]["sha256"] = json!("not-a-hash");
    assert!(
        parse_manifest(&bad_digest)
            .expect_err("bad digest")
            .to_string()
            .contains("sha256")
    );

    let mut bad_date = release("stable", "0.2.0");
    bad_date["publishedAt"] = json!("not a date");
    assert!(
        parse_manifest(&bad_date)
            .expect_err("bad date")
            .to_string()
            .contains("not a valid date")
    );

    let mut unknown = release("stable", "0.2.0");
    unknown["surprise"] = json!(true);
    assert!(
        parse_manifest(&unknown)
            .expect_err("unknown key")
            .to_string()
            .contains("unrecognized key")
    );
}
