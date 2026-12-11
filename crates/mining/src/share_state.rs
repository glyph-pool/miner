//! Durable queue for unresolved share submissions.
//!
//! The store is deliberately tiny and synchronous: a candidate is persisted
//! before it is handed to the network outbox, so a crash cannot silently lose
//! it. Writes are atomic (temp file + rename) and the file is `0600` inside a
//! `0700` directory. A corrupt file is reported, never partially trusted.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const QUEUE_FILE_VERSION: u32 = 1;
// Bumped when the semantics of persisted totals change. Version 1 resets the
// pre-fix totals that were inflated by cross-lane provider verdict fan-out.
const SHARE_TOTALS_VERSION: u32 = 1;
pub const DEFAULT_MAX_ENTRIES: usize = 4096;

/// One unresolved share persisted before its frame is written. The envelope id
/// and timestamp are kept so a retry resends the exact same GPP/1 envelope; the
/// pool deduplicates by `shareId`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingShareRecord {
    pub share_id: String,
    pub message_id: String,
    pub job_id: String,
    pub nonce: String,
    /// Canonical base64 of the 32-byte bpp9000 solution.
    pub solution: String,
    /// Envelope timestamp (unix ms) used for the first send.
    pub ts: u64,
    pub attempts: u64,
    /// Full share body needed to resubmit after a process restart. Older
    /// records omit these fields and are discarded as unrecoverable.
    #[serde(default)]
    pub score: String,
    #[serde(default)]
    pub shift: u8,
    #[serde(default)]
    pub ranking: String,
    #[serde(default)]
    pub parent_error: u32,
    #[serde(default)]
    pub parent_shift: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShareTotals {
    #[serde(default)]
    pub accepted: u64,
    #[serde(default)]
    pub rejected: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingShareLoad {
    pub records: Vec<PendingShareRecord>,
    pub totals: ShareTotals,
    /// True when the state file existed but was not readable as a v1 store.
    pub corrupt: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ShareStateError {
    #[error("the pending share queue is full ({limit} entries)")]
    Full { limit: usize },
    #[error("share state I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("share state is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid pending share record: {0}")]
    Invalid(String),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileDocument {
    v: u32,
    entries: Vec<PendingShareRecord>,
    #[serde(default)]
    totals: ShareTotals,
    #[serde(default)]
    totals_version: u32,
}

/// Default unresolved-share path: `$XDG_STATE_HOME/glyph-pool/pending-shares.json`
/// or `$HOME/.local/state/glyph-pool/pending-shares.json`.
pub fn default_share_state_path() -> PathBuf {
    default_share_state_path_for_lane(0)
}

/// One state file per GPU lane. Lanes are independent leases; sharing one file
/// would let concurrent processes overwrite each other's queue and totals.
pub fn default_share_state_path_for_lane(lane: u32) -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home_dir().join(".local").join("state"));
    base.join("glyph-pool")
        .join(format!("pending-shares-lane-{lane}.json"))
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Small synchronous, content-bounded store for unresolved shares.
#[derive(Clone, Debug)]
pub struct ShareStateStore {
    path: PathBuf,
    max_entries: usize,
}

impl ShareStateStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }

    pub fn with_max_entries(path: impl Into<PathBuf>, max_entries: usize) -> Self {
        Self {
            path: path.into(),
            max_entries: max_entries.max(1),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> PendingShareLoad {
        let raw = match fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return PendingShareLoad::default();
            }
            Err(_) => {
                return PendingShareLoad {
                    records: Vec::new(),
                    totals: ShareTotals::default(),
                    corrupt: true,
                };
            }
        };
        let document: FileDocument = match serde_json::from_str(&raw) {
            Ok(document) => document,
            Err(_) => {
                return PendingShareLoad {
                    records: Vec::new(),
                    totals: ShareTotals::default(),
                    corrupt: true,
                };
            }
        };
        if document.v != QUEUE_FILE_VERSION || document.entries.len() > self.max_entries {
            return PendingShareLoad {
                records: Vec::new(),
                totals: ShareTotals::default(),
                corrupt: true,
            };
        }
        if document
            .entries
            .iter()
            .any(|record| !record_is_valid(record))
        {
            return PendingShareLoad {
                records: Vec::new(),
                totals: ShareTotals::default(),
                corrupt: true,
            };
        }
        PendingShareLoad {
            records: document.entries,
            // Old files counted provider-final verdicts from every lane. Keep
            // their pending queue, but discard the inflated historical totals;
            // new final verdicts are scoped to this worker's own shares.
            totals: if document.totals_version < SHARE_TOTALS_VERSION {
                ShareTotals::default()
            } else {
                document.totals
            },
            corrupt: false,
        }
    }

    /// Insert or replace one record. The queue is bounded.
    pub fn put(&self, record: PendingShareRecord) -> Result<(), ShareStateError> {
        validate_record(&record)?;
        let current = self.load();
        let mut entries: Vec<PendingShareRecord> = current
            .records
            .into_iter()
            .filter(|entry| entry.share_id != record.share_id)
            .collect();
        if entries.len() >= self.max_entries {
            return Err(ShareStateError::Full {
                limit: self.max_entries,
            });
        }
        entries.push(record);
        self.write(&entries, current.totals)
    }

    pub fn remove(&self, share_id: &str) -> Result<(), ShareStateError> {
        let current = self.load();
        if !current
            .records
            .iter()
            .any(|entry| entry.share_id == share_id)
        {
            return Ok(());
        }
        let entries: Vec<PendingShareRecord> = current
            .records
            .into_iter()
            .filter(|entry| entry.share_id != share_id)
            .collect();
        self.write(&entries, current.totals)
    }

    /// Replace the whole queue atomically. Used when reconciling a batch of
    /// records; per-record removes rewrite the file each time and are O(n²).
    pub fn replace(&self, entries: &[PendingShareRecord]) -> Result<(), ShareStateError> {
        let current = self.load();
        self.write(entries, current.totals)
    }

    pub fn update_totals(&self, totals: ShareTotals) -> Result<(), ShareStateError> {
        let current = self.load();
        self.write(&current.records, totals)
    }

    fn write(
        &self,
        entries: &[PendingShareRecord],
        totals: ShareTotals,
    ) -> Result<(), ShareStateError> {
        let directory = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        fs::create_dir_all(&directory)?;
        restrict_directory(&directory);

        let body = serde_json::to_vec(&FileDocument {
            v: QUEUE_FILE_VERSION,
            entries: entries.to_vec(),
            totals,
            totals_version: SHARE_TOTALS_VERSION,
        })?;
        let temporary = temporary_path(&self.path);
        let result = write_private(&temporary, &body)
            .and_then(|()| fs::rename(&temporary, &self.path))
            .and_then(|()| restrict_file(&self.path));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(ShareStateError::from)
    }
}

fn temporary_path(path: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or_default();
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "pending-shares.json".to_string());
    let temporary = format!(".{name}.{}.{stamp}.tmp", std::process::id());
    path.with_file_name(temporary)
}

fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    set_private_mode(&mut options);
    let mut file = options.open(path)?;
    file.write_all(body)?;
    file.flush()?;
    restrict_file(path)?;
    Ok(())
}

#[cfg(unix)]
fn set_private_mode(options: &mut fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

#[cfg(not(unix))]
fn set_private_mode(_options: &mut fs::OpenOptions) {}

#[cfg(unix)]
fn restrict_file(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_file(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn restrict_directory(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    // A pre-existing directory owned by another user keeps its mode; the file
    // itself is still created with 0600.
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_directory(_path: &Path) {}

fn validate_record(record: &PendingShareRecord) -> Result<(), ShareStateError> {
    if !record_is_valid(record) {
        return Err(ShareStateError::Invalid(record.share_id.clone()));
    }
    Ok(())
}

fn record_is_valid(record: &PendingShareRecord) -> bool {
    if !gpp_core::is_uuid_v7(&record.share_id)
        || !gpp_core::is_ulid(&record.message_id)
        || !gpp_core::is_ulid(&record.job_id)
    {
        return false;
    }
    if record.nonce.is_empty() || !record.nonce.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    if record.nonce.len() > 1 && record.nonce.starts_with('0') {
        return false;
    }
    decode_solution(&record.solution).is_some()
}

fn decode_solution(value: &str) -> Option<[u8; 32]> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()?;
    bytes.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(index: u64) -> PendingShareRecord {
        PendingShareRecord {
            share_id: gpp_core::new_uuid_v7(),
            message_id: gpp_core::new_ulid(),
            job_id: gpp_core::new_ulid(),
            nonce: index.to_string(),
            solution: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [7u8; 32]),
            ts: 1_700_000_000_000,
            attempts: 0,
            score: "3".into(),
            shift: 3,
            ranking: "9".into(),
            parent_error: 8,
            parent_shift: 2,
        }
    }

    #[test]
    fn round_trip_and_remove() {
        let directory =
            std::env::temp_dir().join(format!("mining-share-state-{}", std::process::id()));
        let path = directory.join("nested").join("pending-shares.json");
        let store = ShareStateStore::with_max_entries(&path, 8);
        assert_eq!(store.load(), PendingShareLoad::default());

        let first = record(1);
        let second = record(2);
        store.put(first.clone()).unwrap();
        store.put(second.clone()).unwrap();
        let loaded = store.load();
        assert!(!loaded.corrupt);
        assert_eq!(loaded.records, vec![first.clone(), second.clone()]);

        store.remove(&first.share_id).unwrap();
        assert_eq!(store.load().records, vec![second]);

        // Re-put replaces in place instead of duplicating.
        store.put(first.clone()).unwrap();
        store.put(first.clone()).unwrap();
        assert_eq!(store.load().records.len(), 2);
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn totals_survive_queue_rewrites_and_reload() {
        let directory =
            std::env::temp_dir().join(format!("mining-share-totals-{}", std::process::id()));
        let path = directory.join("pending-shares.json");
        let store = ShareStateStore::with_max_entries(&path, 8);
        let first = record(10);
        store.put(first.clone()).unwrap();
        store
            .update_totals(ShareTotals {
                accepted: 41,
                rejected: 7,
            })
            .unwrap();
        store.put(record(11)).unwrap();
        store.remove(&first.share_id).unwrap();

        let reloaded = ShareStateStore::new(&path).load();
        assert!(!reloaded.corrupt);
        assert_eq!(
            reloaded.totals,
            ShareTotals {
                accepted: 41,
                rejected: 7,
            }
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[cfg(unix)]
    #[test]
    fn file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("mining-share-mode-{}", std::process::id()));
        let path = directory.join("pending-shares.json");
        let store = ShareStateStore::new(&path);
        store.put(record(3)).unwrap();
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn corrupt_and_wrong_version_are_reported() {
        let directory =
            std::env::temp_dir().join(format!("mining-share-corrupt-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("pending-shares.json");
        let store = ShareStateStore::new(&path);

        fs::write(&path, "not json").unwrap();
        assert!(store.load().corrupt);

        fs::write(&path, r#"{"v":2,"entries":[]}"#).unwrap();
        assert!(store.load().corrupt);

        let invalid = serde_json::json!({"v":1,"entries":[{"shareId":"nope"}]});
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(store.load().corrupt);

        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn queue_is_bounded() {
        let directory =
            std::env::temp_dir().join(format!("mining-share-full-{}", std::process::id()));
        let path = directory.join("pending-shares.json");
        let store = ShareStateStore::with_max_entries(&path, 1);
        store.put(record(1)).unwrap();
        assert!(matches!(
            store.put(record(2)),
            Err(ShareStateError::Full { limit: 1 })
        ));
        let _ = fs::remove_dir_all(&directory);
    }
}
