use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Persisted worker credentials.
///
/// The token is a pool credential: it is written with mode `0600` inside a
/// `0700` directory and is never logged.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredConfig {
    pub worker_id: String,
    pub token: String,
    pub gateway: String,
}

impl std::fmt::Debug for StoredConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredConfig")
            .field("worker_id", &self.worker_id)
            .field("token", &"<redacted>")
            .field("gateway", &self.gateway)
            .finish()
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Resolve the directory holding `miner.json`.
///
/// Precedence: `GLYPH_POOL_STATE_DIR`, `$XDG_CONFIG_HOME/glyph-pool`,
/// `$HOME/.config/glyph-pool`.
pub fn state_dir() -> Result<PathBuf> {
    if let Some(dir) = env_nonempty("GLYPH_POOL_STATE_DIR") {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = env_nonempty("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(dir).join("glyph-pool"));
    }
    let home = env_nonempty("HOME")
        .context("HOME is unset and neither XDG_CONFIG_HOME nor GLYPH_POOL_STATE_DIR is set")?;
    Ok(PathBuf::from(home).join(".config").join("glyph-pool"))
}

pub fn default_config_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("miner.json"))
}

pub fn load(path: &Path) -> Result<Option<StoredConfig>> {
    match fs::read_to_string(path) {
        Ok(contents) => serde_json::from_str(&contents)
            .with_context(|| format!("invalid worker config at {}", path.display()))
            .map(Some),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Persist the worker credentials atomically with restrictive permissions.
pub fn save(path: &Path, config: &StoredConfig) -> Result<()> {
    let parent = path
        .parent()
        .context("worker config path has no parent directory")?;
    create_private_dir(parent)?;

    let mut encoded = serde_json::to_vec_pretty(config).context("failed to serialize config")?;
    encoded.push(b'\n');

    let temp_path = parent.join(format!(".miner.json.{}.tmp", std::process::id()));
    {
        let mut file = open_private(&temp_path)?;
        file.write_all(&encoded)
            .context("failed to write worker config")?;
        file.sync_all().context("failed to flush worker config")?;
    }
    fs::rename(&temp_path, path).with_context(|| {
        format!(
            "failed to move worker config into place at {}",
            path.display()
        )
    })?;
    Ok(())
}

pub(crate) fn create_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to restrict permissions on {}", dir.display()))?;
    }
    Ok(())
}

pub(crate) fn open_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::{StoredConfig, load, save};

    fn sample() -> StoredConfig {
        StoredConfig {
            worker_id: "worker-1".to_string(),
            token: "wt_secret".to_string(),
            gateway: "http://127.0.0.1:8080".to_string(),
        }
    }

    #[test]
    fn round_trips_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("glyph-pool").join("miner.json");
        save(&path, &sample()).unwrap();
        let loaded = load(&path).unwrap().unwrap();
        assert_eq!(loaded, sample());
    }

    #[test]
    fn missing_config_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(&dir.path().join("miner.json")).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn writes_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("glyph-pool");
        let path = state_dir.join("miner.json");
        save(&path, &sample()).unwrap();

        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let dir_mode = std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
    }
}
