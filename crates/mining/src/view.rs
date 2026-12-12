//! Immutable, display-ready views published to the UI.
//!
//! Everything in this module is a plain value: no channels, no locks, no
//! secrets. Large payloads (the ANN tree) are shared behind `Arc` so cloning a
//! [`MiningSnapshot`] stays cheap.

use std::collections::BTreeMap;
use std::fs::{OpenOptions, create_dir_all};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use glyph_scorer::Device;

pub use gpp_client::ConnectionState;

/// Artifact lifecycle for the active job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactState {
    None,
    Fetching,
    Verified,
    Error,
}

/// Scorer library lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScorerState {
    Idle,
    Loading,
    Ready,
    Unavailable,
}

/// Local scoring loop lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiningRunState {
    Idle,
    Starting,
    Running,
    Stopped,
    Error,
}

/// ANN tree availability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnState {
    None,
    Ready,
}

/// One bounded, non-secret diagnostic entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorView {
    pub at: u64,
    pub code: String,
    pub message: String,
    /// Bounded, non-secret diagnostic fields such as artifact short hashes.
    pub detail: Option<BTreeMap<String, String>>,
}

impl ErrorView {
    pub fn new(at: u64, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            at,
            code: code.into(),
            message: message.into(),
            detail: None,
        }
    }
}

/// A provisional or final pool verdict for a submitted share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerdictView {
    pub at: u64,
    pub share_id: String,
    pub status: String,
    pub stage: String,
    pub final_: bool,
    pub reason_code: Option<String>,
    pub score: Option<String>,
    pub credit: Option<String>,
}

/// Provider credit for the current epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreditView {
    pub epoch: u64,
    pub accepted_shares: u64,
    pub credited_score: String,
    pub pending_score: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpochView {
    pub epoch: u64,
    pub phase: String,
    pub starts_at: u64,
    pub ends_at: u64,
}

/// Thresholds from the job, as decimal strings (u64 does not fit every pool
/// value once the provider derives it from a wider type).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThresholdsView {
    pub pool: String,
    pub network: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NonceRangeView {
    pub min: String,
    pub max: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobView {
    pub job_id: String,
    pub algorithm_id: String,
    pub algorithm_version: String,
    pub epoch: u64,
    pub issued_at: u64,
    pub deadline: u64,
    pub parent_tick: u64,
    pub parent_index: u32,
    pub parent_score: String,
    pub parent_ann_bytes: usize,
    pub parent_shift: Option<u8>,
    pub anchor_tick: u64,
    pub artifact_url: String,
    pub artifact_size: u64,
    pub thresholds: ThresholdsView,
    pub nonce_range: NonceRangeView,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactView {
    pub state: ArtifactState,
    pub from_cache: bool,
    pub targets_length: Option<usize>,
    pub shift_limit: Option<u8>,
    pub public_key_available: bool,
    pub error: Option<ErrorView>,
}

impl ArtifactView {
    pub fn empty() -> Self {
        Self {
            state: ArtifactState::None,
            from_cache: false,
            targets_length: None,
            shift_limit: None,
            public_key_available: false,
            error: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScorerView {
    pub state: ScorerState,
    pub version: Option<String>,
    pub library_path: Option<String>,
    pub abi_version: Option<u32>,
    pub backend: Option<String>,
    pub feature_mask: Option<u32>,
    /// Configured device mode: cpu, gpu, or auto.
    pub device: Device,
    /// Device mask advertised by the loaded scorer; `None` until reported.
    pub capabilities: Option<u32>,
    pub error: Option<ErrorView>,
}

impl ScorerView {
    pub fn empty(device: Device) -> Self {
        Self {
            state: ScorerState::Idle,
            version: None,
            library_path: None,
            abi_version: None,
            backend: None,
            feature_mask: None,
            device,
            capabilities: None,
            error: None,
        }
    }
}

/// Best local candidate; `score` is the wrong-output count (lower is better).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BestView {
    pub score: u32,
    pub shift: u8,
    pub ranking: String,
    pub nonce: String,
    pub parent_error: Option<u32>,
    pub parent_shift: Option<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkerView {
    pub state: MiningRunState,
    pub attempts: u64,
    pub elapsed_ms: u64,
    pub attempts_per_second: Option<f64>,
    pub candidates: u64,
    /// Candidates the local depth gate refused, and the newest reason.
    pub rejected: u64,
    pub last_rejection: Option<String>,
    pub best: Option<BestView>,
    pub error: Option<ErrorView>,
    pub stop_reason: Option<String>,
}

impl WorkerView {
    pub fn empty() -> Self {
        Self {
            state: MiningRunState::Idle,
            attempts: 0,
            elapsed_ms: 0,
            attempts_per_second: None,
            candidates: 0,
            rejected: 0,
            last_rejection: None,
            best: None,
            error: None,
            stop_reason: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharesView {
    pub submitted: u64,
    pub inflight: u64,
    pub queued: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub stale: u64,
    pub provider_pending: u64,
    pub duplicates: u64,
    pub dropped: u64,
    pub last_drop_reason: Option<String>,
    pub queue_full: bool,
    /// Newest first, capped at [`MAX_VERDICTS`].
    pub verdicts: Vec<VerdictView>,
    pub last_verdict: Option<VerdictView>,
}

impl SharesView {
    pub fn empty() -> Self {
        Self {
            submitted: 0,
            inflight: 0,
            queued: 0,
            accepted: 0,
            rejected: 0,
            stale: 0,
            provider_pending: 0,
            duplicates: 0,
            dropped: 0,
            last_drop_reason: None,
            queue_full: false,
            verdicts: Vec::new(),
            last_verdict: None,
        }
    }
}

pub const MAX_VERDICTS: usize = 50;

/// One ANN node projected for the terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnNodeView {
    pub id: String,
    pub parent_id: Option<String>,
    pub depth: u8,
    pub score: Option<String>,
    pub shift: Option<u8>,
    pub ranking_key: Option<u64>,
    pub child_count: Option<u64>,
    pub state: Option<String>,
    pub source: Option<String>,
}

/// ANN tree extension carried by a job, when the pool sent one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnTreeView {
    pub root_id: Option<String>,
    pub current_id: Option<String>,
    pub visited: Option<u64>,
    pub total: Option<u64>,
    pub partial: Option<bool>,
    pub nodes: Vec<AnnNodeView>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnRootView {
    pub id: String,
    pub parent_id: Option<String>,
    pub depth: u8,
    pub score: String,
    pub shift: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnView {
    pub state: AnnState,
    pub tree: Option<Arc<AnnTreeView>>,
    pub root: Option<AnnRootView>,
    pub ann_bytes: usize,
    /// Exact parent ANN bytes, shared by Arc so snapshots stay cheap. The UI
    /// projects these into a heatmap; it never resizes the production buffer.
    pub preview: Option<Arc<Vec<u8>>>,
}

impl AnnView {
    pub fn empty() -> Self {
        Self {
            state: AnnState::None,
            tree: None,
            root: None,
            ann_bytes: 0,
            preview: None,
        }
    }
}

/// One hardware device exactly as sampled for the hashrate report. Missing
/// metrics stay `None`; they are never zero-filled.
#[derive(Clone, Debug, PartialEq)]
pub struct HashrateDeviceView {
    pub id: String,
    pub hashes_per_second: String,
    /// `cpu` or `gpu` when the sampler knows the kind.
    pub kind: Option<String>,
    pub model: Option<String>,
    pub utilization_percent: Option<f64>,
    pub temperature_c: Option<f64>,
    pub power_w: Option<f64>,
    pub fan_percent: Option<f64>,
    pub fan_rpm: Option<u32>,
    pub core_clock_mhz: Option<u32>,
    pub memory_clock_mhz: Option<u32>,
    pub memory_used_mb: Option<u32>,
    pub memory_total_mb: Option<u32>,
    pub threads: Option<u32>,
}

impl From<&gpp_core::HashrateDevice> for HashrateDeviceView {
    fn from(device: &gpp_core::HashrateDevice) -> Self {
        Self {
            id: device.id.clone(),
            hashes_per_second: device.hashes_per_second.clone(),
            kind: device.kind.clone(),
            model: device.model.clone(),
            utilization_percent: device.utilization_percent,
            temperature_c: device.temperature_c,
            power_w: device.power_w,
            fan_percent: device.fan_percent,
            fan_rpm: device.fan_rpm,
            core_clock_mhz: device.core_clock_mhz,
            memory_clock_mhz: device.memory_clock_mhz,
            memory_used_mb: device.memory_used_mb,
            memory_total_mb: device.memory_total_mb,
            threads: device.threads,
        }
    }
}

/// Last hashrate actually reported to the pool; never estimated for display.
#[derive(Clone, Debug, PartialEq)]
pub struct HashrateView {
    pub sampled_at: u64,
    pub window_ms: u64,
    pub hashes_per_second: String,
    pub devices: Vec<HashrateDeviceView>,
}

/// One bounded, user-facing event. Never contains a credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub at: u64,
    pub level: LogLevel,
    pub message: String,
}

/// Immutable snapshot published to the UI.
#[derive(Clone, Debug, PartialEq)]
pub struct MiningSnapshot {
    pub connection: ConnectionState,
    pub rig_configured: bool,
    /// Masked rig id (`abcd…wxyz`); never the credential itself.
    pub rig_label: String,
    pub endpoint: String,
    pub device: Device,
    /// Requested accounting mode, if the rig set one.
    pub accounting_mode: Option<String>,
    pub session_id: Option<String>,
    pub capabilities: Vec<String>,
    pub server_offset_ms: Option<i64>,
    pub rtt_ms: Option<f64>,
    pub reconnecting: bool,
    pub paused: bool,
    pub connected_since: Option<u64>,
    pub hashrate: Option<HashrateView>,
    pub epoch: Option<EpochView>,
    pub job: Option<JobView>,
    pub artifact: ArtifactView,
    pub scorer: ScorerView,
    pub worker: WorkerView,
    pub shares: SharesView,
    pub credit: Option<CreditView>,
    pub ann: AnnView,
    pub errors: Vec<ErrorView>,
    pub logs: Vec<LogEntry>,
    pub updated_at: u64,
}

pub const MAX_ERRORS: usize = 20;
pub const MAX_LOGS: usize = 100;

static LOG_SINK: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();

/// Route bounded miner logs to a file in addition to the line-oriented view.
/// The path is process-wide and set once by the mining runtime.
pub fn set_log_path(path: Option<PathBuf>) {
    let sink = path.and_then(|path| {
        if let Some(parent) = path.parent() {
            let _ = create_dir_all(parent);
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()
            .map(Mutex::new)
    });
    let _ = LOG_SINK.set(sink);
}

fn write_log(at: u64, level: LogLevel, message: &str) {
    let Some(Some(sink)) = LOG_SINK.get() else {
        return;
    };
    if let Ok(mut file) = sink.lock() {
        let _ = writeln!(file, "{at} {level:?} {message}");
    }
}

impl MiningSnapshot {
    pub fn initial(
        rig_configured: bool,
        rig_label: String,
        endpoint: String,
        device: Device,
    ) -> Self {
        Self {
            connection: ConnectionState::Connecting,
            rig_configured,
            rig_label,
            endpoint,
            device,
            accounting_mode: None,
            session_id: None,
            capabilities: Vec::new(),
            server_offset_ms: None,
            rtt_ms: None,
            reconnecting: false,
            paused: false,
            connected_since: None,
            hashrate: None,
            epoch: None,
            job: None,
            artifact: ArtifactView::empty(),
            scorer: ScorerView::empty(device),
            worker: WorkerView::empty(),
            shares: SharesView::empty(),
            credit: None,
            ann: AnnView::empty(),
            errors: Vec::new(),
            logs: Vec::new(),
            updated_at: 0,
        }
    }

    /// Push an error onto the bounded error ring, newest first, and mirror it
    /// into the operator log.
    pub fn push_error(&mut self, error: ErrorView) {
        // A failing submission retries the same condition; keep the first
        // occurrence rather than flooding the headless log with duplicates.
        if self
            .errors
            .first()
            .is_some_and(|last| last.code == error.code && last.message == error.message)
        {
            return;
        }
        self.logs.insert(
            0,
            LogEntry {
                at: error.at,
                level: LogLevel::Error,
                message: format!("{} {}", error.code, error.message),
            },
        );
        self.logs.truncate(MAX_LOGS);
        self.errors.insert(0, error);
        self.errors.truncate(MAX_ERRORS);
    }

    /// Add one operator-facing event, newest first.
    pub fn push_log(&mut self, at: u64, level: LogLevel, message: impl Into<String>) {
        let message = message.into();
        write_log(at, level, &message);
        self.logs.insert(0, LogEntry { at, level, message });
        self.logs.truncate(MAX_LOGS);
    }
}

/// Mask a rig id for display: empty becomes an em dash, short ids are dotted
/// out, and long ids keep their first and last four characters.
pub fn mask_rig_id(rig_id: &str) -> String {
    let trimmed = rig_id.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.is_empty() {
        return "—".to_string();
    }
    if chars.len() <= 8 {
        return "•".repeat(chars.len());
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// Human label for a connection state, matching the TypeScript miner.
pub fn connection_label(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Ready => "* live",
        ConnectionState::Degraded => "! degraded",
        ConnectionState::Closed => "x offline",
        ConnectionState::Connecting => "~ resolving",
        ConnectionState::Handshaking => "~ handshake",
        ConnectionState::Unassigned => "~ syncing",
    }
}

/// `cpu`, `gpu`, or `auto` for display and logs.
pub fn device_label(device: Device) -> &'static str {
    match device {
        Device::Cpu => "cpu",
        Device::Gpu => "gpu",
        Device::Auto => "auto",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_rig_id_matches_reference() {
        assert_eq!(mask_rig_id(""), "—");
        assert_eq!(mask_rig_id("abc"), "•••");
        assert_eq!(mask_rig_id("abcdefgh"), "••••••••");
        assert_eq!(mask_rig_id("abcdefghij"), "abcd…ghij");
    }

    #[test]
    fn errors_are_bounded_newest_first() {
        let mut snapshot = MiningSnapshot::initial(
            true,
            "abcd…wxyz".into(),
            "wss://x/gpp/v1".into(),
            Device::Cpu,
        );
        for index in 0..(MAX_ERRORS + 5) {
            snapshot.push_error(ErrorView::new(index as u64, format!("e{index}"), "m"));
        }
        assert_eq!(snapshot.errors.len(), MAX_ERRORS);
        assert_eq!(snapshot.errors[0].code, format!("e{}", MAX_ERRORS + 4));
    }
}
