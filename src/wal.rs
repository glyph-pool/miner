//! Durable write-ahead log for candidates that have not reached a terminal
//! verdict.
//!
//! A candidate is recorded under the state directory before its POST and is
//! removed only after the gateway accepts it or returns a terminal rejection.
//! The gateway is idempotent on `(lease_id, nonce)`, so replaying an
//! undelivered entry is safe; the gateway answers the repeat with
//! `duplicate_candidate`, which is treated as a terminal success.
//!
//! Each entry lives in its own file (`candidate-<key>.json`). Writes go to a
//! temporary file in the same directory, are flushed, and are renamed into
//! place, so a crash can never expose a half-written entry. Files and the
//! directory are created with `0600`/`0700` permissions; the token is not part
//! of the record.

use crate::api::CandidateRequest;
use crate::config;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::warn;

const WAL_DIR: &str = "pending-candidates";
const FILE_PREFIX: &str = "candidate-";
const FILE_SUFFIX: &str = ".json";
const ENTRY_VERSION: u32 = 1;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// One durable pending-candidate record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCandidate {
    /// Format version, so a future layout can be rejected explicitly.
    pub version: u32,
    /// Unix seconds when the candidate was first recorded.
    pub created_unix: u64,
    /// The exact payload that will be POSTed to the gateway.
    pub candidate: CandidateRequest,
}

/// A pending-candidate directory under the worker state directory.
pub struct PendingCandidates {
    dir: PathBuf,
}

impl PendingCandidates {
    /// Open (creating if needed) the WAL directory under `state_dir`.
    pub fn open(state_dir: &Path) -> Result<Self> {
        let dir = state_dir.join(WAL_DIR);
        config::create_private_dir(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Stable storage key for a candidate. This is not a candidate id: the
    /// gateway allocates ids, and idempotency is by `(lease_id, nonce)`.
    fn key(candidate: &CandidateRequest) -> String {
        let mut hasher = Sha256::new();
        hasher.update(candidate.lease_id.as_bytes());
        hasher.update([0u8]);
        hasher.update(candidate.nonce.to_be_bytes());
        hex::encode(hasher.finalize())
    }

    pub fn path_for(&self, candidate: &CandidateRequest) -> PathBuf {
        self.dir.join(format!(
            "{FILE_PREFIX}{}{FILE_SUFFIX}",
            Self::key(candidate)
        ))
    }

    /// Atomically record `candidate` before it is submitted. Re-recording the
    /// same `(lease_id, nonce)` replaces the previous record.
    pub fn record(&self, candidate: &CandidateRequest) -> Result<PathBuf> {
        let entry = PendingCandidate {
            version: ENTRY_VERSION,
            created_unix: unix_now(),
            candidate: candidate.clone(),
        };
        let mut encoded =
            serde_json::to_vec_pretty(&entry).context("failed to serialize pending candidate")?;
        encoded.push(b'\n');

        let final_path = self.path_for(candidate);
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = self.dir.join(format!(
            ".{FILE_PREFIX}{}.{}.{}.tmp",
            std::process::id(),
            unique,
            Self::key(candidate)
        ));

        let write_result = (|| -> Result<()> {
            let mut file = config::open_private(&temp_path)?;
            file.write_all(&encoded)
                .context("failed to write pending candidate")?;
            file.sync_all()
                .context("failed to flush pending candidate")?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temp_path);
            return Err(error);
        }
        if let Err(error) = fs::rename(&temp_path, &final_path) {
            let _ = fs::remove_file(&temp_path);
            return Err(error).with_context(|| {
                format!(
                    "failed to move pending candidate into place at {}",
                    final_path.display()
                )
            });
        }
        // Best effort: make the rename itself durable across a power loss.
        if let Ok(dir) = File::open(&self.dir) {
            let _ = dir.sync_all();
        }
        Ok(final_path)
    }

    /// Remove the record for `candidate`; a missing record is not an error.
    pub fn clear(&self, candidate: &CandidateRequest) -> Result<()> {
        self.clear_path(&self.path_for(candidate))
    }

    /// Remove a record by path. Used by the startup replay, which already has
    /// the path it read.
    pub fn clear_path(&self, path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).with_context(|| format!("failed to remove {}", path.display())),
        }
    }

    /// Read every pending entry, oldest first. A corrupt file is quarantined
    /// instead of retried on every startup.
    pub fn pending(&self) -> Result<Vec<(PathBuf, PendingCandidate)>> {
        let mut paths = Vec::new();
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to read pending candidates in {}",
                        self.dir.display()
                    )
                });
            }
        };
        for entry in entries {
            let entry =
                entry.with_context(|| format!("failed to enumerate {}", self.dir.display()))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with(FILE_PREFIX) && name.ends_with(FILE_SUFFIX) {
                paths.push(entry.path());
            }
        }
        paths.sort();

        let mut pending = Vec::with_capacity(paths.len());
        for path in paths {
            let contents = match fs::read_to_string(&path) {
                Ok(contents) => contents,
                Err(err) => {
                    warn!(path = %path.display(), error = %err, "failed to read pending candidate");
                    continue;
                }
            };
            match serde_json::from_str::<PendingCandidate>(&contents) {
                Ok(entry) if entry.version == ENTRY_VERSION => pending.push((path, entry)),
                Ok(entry) => {
                    warn!(
                        path = %path.display(),
                        version = entry.version,
                        "quarantining unsupported pending candidate version"
                    );
                    quarantine(&path);
                }
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "quarantining corrupt pending candidate"
                    );
                    quarantine(&path);
                }
            }
        }
        pending.sort_by_key(|(_, entry)| entry.created_unix);
        Ok(pending)
    }
}

fn quarantine(path: &Path) {
    let mut quarantined = path.as_os_str().to_owned();
    quarantined.push(".corrupt");
    let _ = fs::rename(path, PathBuf::from(quarantined));
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{PendingCandidate, PendingCandidates, WAL_DIR};
    use crate::api::CandidateRequest;
    use std::fs;

    fn candidate(nonce: u64) -> CandidateRequest {
        CandidateRequest {
            lease_id: "lease-1".to_string(),
            worker_id: "w_1".to_string(),
            nonce,
            score: 42,
            payload_hash: "ab".repeat(32),
            nonce_hex: Some("00".repeat(32)),
            child_ann_hash: Some("deadbeef".to_string()),
        }
    }

    #[test]
    fn round_trips_a_pending_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let wal = PendingCandidates::open(dir.path()).unwrap();
        let candidate = candidate(7);

        let path = wal.record(&candidate).unwrap();
        assert_eq!(path, wal.path_for(&candidate));
        assert!(path.exists());

        let pending = wal.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, path);
        assert_eq!(pending[0].1.version, 1);
        assert!(pending[0].1.created_unix > 0);
        assert_eq!(pending[0].1.candidate, candidate);

        wal.clear(&candidate).unwrap();
        assert!(wal.pending().unwrap().is_empty());
        // Clearing twice is harmless.
        wal.clear(&candidate).unwrap();
    }

    #[test]
    fn distinct_nonces_get_distinct_records() {
        let dir = tempfile::tempdir().unwrap();
        let wal = PendingCandidates::open(dir.path()).unwrap();
        wal.record(&candidate(1)).unwrap();
        wal.record(&candidate(2)).unwrap();
        assert_eq!(wal.pending().unwrap().len(), 2);
        assert_ne!(wal.path_for(&candidate(1)), wal.path_for(&candidate(2)));
    }

    #[cfg(unix)]
    #[test]
    fn records_private_files_and_directory() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let wal = PendingCandidates::open(dir.path()).unwrap();
        let path = wal.record(&candidate(3)).unwrap();

        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let dir_mode = fs::metadata(wal.dir()).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
        assert_eq!(
            wal.dir(),
            dir.path().join(WAL_DIR),
            "WAL lives under the state directory"
        );

        let text = fs::read_to_string(&path).unwrap();
        let parsed: PendingCandidate = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.candidate, candidate(3));
        assert!(
            !text.contains("token"),
            "the WAL never contains credentials"
        );
    }

    #[test]
    fn corrupt_entries_are_quarantined_not_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let wal = PendingCandidates::open(dir.path()).unwrap();
        let path = wal.dir().join("candidate-corrupt.json");
        fs::write(&path, "{not json").unwrap();

        assert!(wal.pending().unwrap().is_empty());
        assert!(!path.exists());
        assert!(wal.dir().join("candidate-corrupt.json.corrupt").exists());
    }
}
