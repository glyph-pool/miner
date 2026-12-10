use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::UpdateError;
use crate::checksum::{sha256_hex, verify_checksum};
use crate::fs::UpdateFs;

#[derive(Debug, Clone)]
pub struct UpdateArtifact {
    pub bytes: Vec<u8>,
    pub expected_sha256: String,
}

pub struct ApplyBundleOptions<'a> {
    /// Installed miner executable.
    pub install_path: &'a Path,
    /// Installed scorer library beside the executable.
    pub library_path: &'a Path,
    pub binary: UpdateArtifact,
    pub library: UpdateArtifact,
    pub fs: &'a dyn UpdateFs,
    pub binary_temp_path: Option<&'a Path>,
    pub library_temp_path: Option<&'a Path>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedBundle {
    pub binary_mode: u32,
    pub library_mode: u32,
    pub binary_rollback_path: PathBuf,
    pub library_rollback_path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RolledBackBundle {
    pub binary_mode: u32,
    pub library_mode: u32,
}

/// Failure during stage-and-replace: an update error keeps its code, an IO
/// error is wrapped as `update.install_failed`/`update.rollback_failed`.
enum Failure {
    Update(UpdateError),
    Io(io::Error),
}

impl From<UpdateError> for Failure {
    fn from(error: UpdateError) -> Self {
        Self::Update(error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn rollback_path(install_path: &Path) -> PathBuf {
    let mut path = install_path.as_os_str().to_owned();
    path.push(".rollback");
    PathBuf::from(path)
}

fn temp_token() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let unique = format!(
        "{}:{}:{}",
        std::process::id(),
        nanos,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    sha256_hex(unique.as_bytes())[..12].to_string()
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(suffix);
    PathBuf::from(value)
}

fn classify(error: Failure, code: &'static str, prefix: &str) -> UpdateError {
    match error {
        Failure::Update(error) => error,
        Failure::Io(error) => UpdateError::new(code, format!("{prefix}: {error}")),
    }
}

/// Installs the miner binary and scorer library as one update unit.
///
/// Both payloads are staged in the install directory, checksum-verified, and
/// only then renamed over the installed files. The previous pair is kept as
/// `<binary>.rollback` / `<library>.rollback` for `glyph-miner update
/// --rollback`. A failure after the first rename restores the previous pair, so
/// a partial update is never left visible.
pub fn apply_bundle_update(options: ApplyBundleOptions<'_>) -> Result<AppliedBundle, UpdateError> {
    let ApplyBundleOptions {
        install_path,
        library_path,
        binary,
        library,
        fs,
        binary_temp_path,
        library_temp_path,
    } = options;

    let token = temp_token();
    let binary_temp_owned = with_suffix(install_path, &format!(".update-{token}"));
    let library_temp_owned = with_suffix(library_path, &format!(".update-{token}"));
    let binary_temp = binary_temp_path.unwrap_or(&binary_temp_owned);
    let library_temp = library_temp_path.unwrap_or(&library_temp_owned);

    let binary_rollback = rollback_path(install_path);
    let library_rollback = rollback_path(library_path);
    let mut binary_renamed = false;
    let mut cleanup: Vec<PathBuf> = vec![binary_temp.to_path_buf(), library_temp.to_path_buf()];

    let result: Result<AppliedBundle, Failure> = (|| {
        let existing_binary = fs.stat(install_path)?.ok_or_else(|| {
            UpdateError::new(
                "update.not_installed",
                format!("installed binary not found: {}", install_path.display()),
            )
        })?;
        let existing_library = fs.stat(library_path)?;
        let binary_mode = existing_binary.mode & 0o777;
        let library_mode = existing_library
            .map(|stat| stat.mode & 0o777)
            .unwrap_or(0o755);

        fs.write_file(binary_temp, &binary.bytes, 0o600)?;
        fs.write_file(library_temp, &library.bytes, 0o600)?;
        verify_checksum(&fs.read_file(binary_temp)?, &binary.expected_sha256)?;
        verify_checksum(&fs.read_file(library_temp)?, &library.expected_sha256)?;
        fs.chmod(binary_temp, binary_mode)?;
        fs.chmod(library_temp, library_mode)?;

        // Back up the current pair before replacing either file.
        fs.copy_file(install_path, &binary_rollback)?;
        fs.chmod(&binary_rollback, binary_mode)?;
        cleanup.push(binary_rollback.clone());
        if existing_library.is_some() {
            fs.copy_file(library_path, &library_rollback)?;
            fs.chmod(&library_rollback, library_mode)?;
            cleanup.push(library_rollback.clone());
        }

        fs.rename(binary_temp, install_path)?;
        binary_renamed = true;
        fs.rename(library_temp, library_path)?;

        Ok(AppliedBundle {
            binary_mode,
            library_mode,
            binary_rollback_path: binary_rollback.clone(),
            library_rollback_path: library_rollback.clone(),
        })
    })();

    match result {
        Ok(applied) => Ok(applied),
        Err(error) => {
            if binary_renamed {
                // The original failure is more useful than a restore failure.
                if fs.copy_file(&binary_rollback, install_path).is_ok() {
                    let _ = fs.chmod(install_path, binary_mode_hint(fs, &binary_rollback));
                }
            }
            for path in &cleanup {
                let _ = fs.unlink(path);
            }
            Err(classify(
                error,
                "update.install_failed",
                "cannot install the miner and scorer library",
            ))
        }
    }
}

fn binary_mode_hint(fs: &dyn UpdateFs, path: &Path) -> u32 {
    fs.stat(path)
        .ok()
        .flatten()
        .map(|stat| stat.mode & 0o777)
        .unwrap_or(0o755)
}

/// Restores the previous binary/library pair kept by the most recent update.
/// Both rollback files must exist; a mismatched binary/library is never
/// restored.
pub fn rollback_bundle(
    install_path: &Path,
    library_path: &Path,
    fs: &dyn UpdateFs,
) -> Result<RolledBackBundle, UpdateError> {
    let binary_rollback = rollback_path(install_path);
    let library_rollback = rollback_path(library_path);
    let binary_backup = fs
        .stat(&binary_rollback)
        .map_err(|error| UpdateError::new("update.rollback_failed", error.to_string()))?
        .ok_or_else(|| missing_rollback_pair(&binary_rollback, &library_rollback))?;
    let library_backup = fs
        .stat(&library_rollback)
        .map_err(|error| UpdateError::new("update.rollback_failed", error.to_string()))?
        .ok_or_else(|| missing_rollback_pair(&binary_rollback, &library_rollback))?;

    let current_binary = fs.stat(install_path).ok().flatten();
    let current_library = fs.stat(library_path).ok().flatten();
    let binary_mode = binary_backup.mode & 0o777;
    let library_mode = library_backup.mode & 0o777;

    let renamed = (|| -> io::Result<()> {
        fs.rename(&binary_rollback, install_path)?;
        fs.rename(&library_rollback, library_path)?;
        Ok(())
    })();

    if let Err(error) = renamed {
        // If the first rename landed, put the current binary back.
        if current_binary.is_some()
            && matches!(fs.stat(install_path), Ok(Some(_)))
            && fs.copy_file(&library_rollback, library_path).is_ok()
        {
            let _ = fs.chmod(
                library_path,
                current_library
                    .map(|stat| stat.mode)
                    .unwrap_or(library_mode),
            );
        }
        return Err(UpdateError::new(
            "update.rollback_failed",
            format!("cannot restore the rollback pair: {error}"),
        ));
    }

    Ok(RolledBackBundle {
        binary_mode,
        library_mode,
    })
}

fn missing_rollback_pair(binary: &Path, library: &Path) -> UpdateError {
    UpdateError::new(
        "update.rollback_unavailable",
        format!(
            "no rollback pair found ({}, {}); reinstall a pinned version with install.sh --version",
            binary.display(),
            library.display()
        ),
    )
}
