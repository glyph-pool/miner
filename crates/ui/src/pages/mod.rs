//! Routes, the display model pages render, and the seam page modules implement.
//!
//! The shell polls [`mining::MiningHandle`] and maps each snapshot into
//! [`UiState`], a plain display model. Pages never touch the mining channels
//! or protocol structs directly; they read [`PageCtx::state`] and add OpenTUI
//! widgets to the body view they are handed.

use std::path::PathBuf;
use std::sync::mpsc::Sender;

pub use ::mining::MiningCommand;
use opentui::prelude::{App, View};

use crate::UiConfig;
use crate::theme::Theme;

pub mod ann;
pub mod dashboard;
pub mod mining;
pub mod payouts;
pub mod settings;
pub mod workers;

pub use ann::AnnPage;
pub use dashboard::DashboardPage;
pub use mining::MiningPage;
pub use payouts::PayoutsPage;
pub use settings::SettingsPage;
pub use workers::WorkersPage;

pub use crate::theme::Tone;

/// One route in the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PageId {
    Dashboard,
    Mining,
    Workers,
    Ann,
    Payouts,
    Settings,
}

impl PageId {
    /// Every route, in navigation order.
    pub const ALL: [PageId; 6] = [
        PageId::Dashboard,
        PageId::Mining,
        PageId::Workers,
        PageId::Ann,
        PageId::Payouts,
        PageId::Settings,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Dashboard => 0,
            Self::Mining => 1,
            Self::Workers => 2,
            Self::Ann => 3,
            Self::Payouts => 4,
            Self::Settings => 5,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "dashboard",
            Self::Mining => "mining",
            Self::Workers => "workers",
            Self::Ann => "ann",
            Self::Payouts => "payouts",
            Self::Settings => "settings",
        }
    }

    pub const fn icon(self) -> &'static str {
        match self {
            Self::Dashboard => crate::icons::DASHBOARD,
            Self::Mining => crate::icons::MINING,
            Self::Workers => crate::icons::WORKERS,
            Self::Ann => crate::icons::ANN,
            Self::Payouts => crate::icons::PAYOUTS,
            Self::Settings => crate::icons::SETTINGS,
        }
    }

    /// The leader-key letter after `g`.
    pub const fn hotkey(self) -> char {
        match self {
            Self::Dashboard => 'd',
            Self::Mining => 'm',
            Self::Workers => 'w',
            Self::Ann => 'a',
            Self::Payouts => 'p',
            Self::Settings => 's',
        }
    }

    /// A route from a direct number key, `1` through `6`.
    pub fn from_number(key: char) -> Option<Self> {
        let index = key.to_digit(10)?;
        usize::try_from(index)
            .ok()?
            .checked_sub(1)
            .and_then(|index| Self::ALL.get(index))
            .copied()
    }

    /// A route from a leader letter.
    pub fn from_hotkey(key: char) -> Option<Self> {
        Self::ALL.into_iter().find(|page| page.hotkey() == key)
    }

    /// The neighbouring route, wrapping.
    pub fn cycle(self, delta: isize) -> Self {
        let count = Self::ALL.len() as isize;
        let index = (self.index() as isize + delta).rem_euclid(count) as usize;
        Self::ALL[index]
    }
}

/// Connection lifecycle, reduced to what the chrome displays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectionKind {
    #[default]
    Unknown,
    Connecting,
    Handshaking,
    Ready,
    Unassigned,
    Degraded,
    Closed,
}

impl ConnectionKind {
    /// A short label with a state glyph, matching the TypeScript miner.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unknown => "? unknown",
            Self::Connecting => "~ resolving",
            Self::Handshaking => "~ handshake",
            Self::Ready => "* live",
            Self::Unassigned => "~ syncing",
            Self::Degraded => "! degraded",
            Self::Closed => "x offline",
        }
    }

    pub const fn tone(self) -> Tone {
        match self {
            Self::Ready => Tone::Success,
            Self::Connecting | Self::Handshaking | Self::Unassigned => Tone::Accent,
            Self::Degraded => Tone::Warning,
            Self::Closed => Tone::Error,
            Self::Unknown => Tone::Muted,
        }
    }

    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }

    /// Whether a connection attempt or resync is in flight, so the chrome may
    /// animate a progress glyph.
    pub const fn is_pending(self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::Handshaking | Self::Unassigned
        )
    }
}

/// Artifact fetch lifecycle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArtifactState {
    #[default]
    None,
    Fetching,
    Verified,
    Error,
}

impl ArtifactState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Fetching => "fetching",
            Self::Verified => "verified",
            Self::Error => "error",
        }
    }

    pub const fn tone(self) -> Tone {
        match self {
            Self::Verified => Tone::Success,
            Self::Fetching => Tone::Accent,
            Self::Error => Tone::Error,
            Self::None => Tone::Muted,
        }
    }
}

/// Scorer library lifecycle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScorerState {
    #[default]
    Idle,
    Loading,
    Ready,
    Unavailable,
}

impl ScorerState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Unavailable => "unavailable",
        }
    }

    pub const fn tone(self) -> Tone {
        match self {
            Self::Ready => Tone::Success,
            Self::Loading => Tone::Accent,
            Self::Unavailable => Tone::Error,
            Self::Idle => Tone::Muted,
        }
    }
}

/// Local scoring loop lifecycle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunState {
    #[default]
    Idle,
    Starting,
    Running,
    Paused,
    Stopped,
    Error,
}

impl RunState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
            Self::Error => "error",
        }
    }

    pub const fn tone(self) -> Tone {
        match self {
            Self::Running => Tone::Success,
            Self::Starting | Self::Paused => Tone::Accent,
            Self::Error => Tone::Error,
            Self::Idle | Self::Stopped => Tone::Muted,
        }
    }
}

/// ANN tree availability.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnnState {
    #[default]
    None,
    Ready,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EpochInfo {
    pub epoch: u64,
    pub phase: String,
    pub starts_at: u64,
    pub ends_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobInfo {
    pub job_id: String,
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
    pub pool_threshold: String,
    pub network_threshold: String,
    pub nonce_min: String,
    pub nonce_max: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArtifactInfo {
    pub state: ArtifactState,
    pub from_cache: bool,
    pub targets: Option<usize>,
    pub shift_limit: Option<u8>,
    pub public_key_available: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScorerInfo {
    pub state: ScorerState,
    pub version: Option<String>,
    pub backend: Option<String>,
    pub device: String,
    pub abi: Option<u32>,
    pub path: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BestInfo {
    pub score: u32,
    pub shift: u8,
    pub nonce: String,
    pub parent_error: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkerInfo {
    pub state: RunState,
    pub attempts: u64,
    pub elapsed_ms: u64,
    pub attempts_per_second: Option<f64>,
    pub candidates: u64,
    pub best: Option<BestInfo>,
    pub stop_reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VerdictRow {
    pub at: u64,
    pub share_id: String,
    pub status: String,
    pub stage: String,
    pub final_: bool,
    pub reason: Option<String>,
    pub score: Option<String>,
    pub credit: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharesInfo {
    pub submitted: u64,
    pub inflight: u64,
    pub queued: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub stale: u64,
    pub duplicates: u64,
    pub dropped: u64,
    pub provider_pending: u64,
    pub queue_full: bool,
    pub verdicts: Vec<VerdictRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreditInfo {
    pub epoch: u64,
    pub accepted_shares: u64,
    pub credited_score: String,
    pub pending_score: String,
    pub unit: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnnNodeInfo {
    pub id: String,
    pub parent_id: Option<String>,
    pub depth: u16,
    pub score: Option<String>,
    pub shift: Option<u8>,
    pub ranking_key: Option<u64>,
    pub state: Option<String>,
    pub child_count: Option<u64>,
    pub source: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnnTreeInfo {
    pub nodes: Vec<AnnNodeInfo>,
    pub current_id: Option<String>,
    pub visited: Option<u64>,
    pub total: Option<u64>,
    pub partial: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogKind {
    #[default]
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogInfo {
    pub at: u64,
    pub kind: LogKind,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnnInfo {
    pub state: AnnState,
    pub ann_bytes: usize,
    pub root_score: Option<String>,
    pub root_shift: Option<u8>,
    pub root_id: Option<String>,
    pub tree: Option<AnnTreeInfo>,
    pub preview: Option<std::sync::Arc<Vec<u8>>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HashrateInfo {
    pub hashes_per_second: String,
    pub window_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorInfo {
    pub at: u64,
    pub code: String,
    pub message: String,
}

/// Everything the shell and pages display, built from a mining snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiState {
    pub connection: ConnectionKind,
    pub rig_configured: bool,
    /// Already masked by mining; never a credential.
    pub rig_masked: Option<String>,
    pub rig_source: String,
    pub rig_storage: Option<PathBuf>,
    pub endpoint: Option<String>,
    pub device: String,
    pub session_id: Option<String>,
    pub capabilities: Vec<String>,
    pub server_offset_ms: Option<f64>,
    pub rtt_ms: Option<f64>,
    pub reconnecting: bool,
    pub paused: bool,
    pub connected_since: Option<u64>,
    pub hashrate: Option<HashrateInfo>,
    pub epoch: Option<EpochInfo>,
    pub job: Option<JobInfo>,
    pub artifact: ArtifactInfo,
    pub scorer: ScorerInfo,
    pub worker: WorkerInfo,
    pub shares: SharesInfo,
    pub credit: Option<CreditInfo>,
    pub ann: AnnInfo,
    pub errors: Vec<ErrorInfo>,
    /// Local time of the newest snapshot, Unix milliseconds.
    pub updated_at: u64,
    pub logs: Vec<LogInfo>,
}

impl UiState {
    /// Unresolved counts that keep the miner from quitting silently.
    pub fn pending_shares(&self) -> u64 {
        self.shares.inflight.saturating_add(self.shares.queued)
    }

    /// Whether the session is still resolving.
    pub fn pending_connection(&self) -> bool {
        self.connection.is_pending() || self.reconnecting
    }
}

/// Where a page renders.
///
/// The shell owns the app, theme, and state; a page only paints into `body`.
/// The body is empty and sized before [`Page::render`] runs.
pub struct PageCtx<'a> {
    pub app: &'a App,
    pub theme: &'a Theme,
    /// Content width in cells, excluding the sidebar and padding.
    pub width: u16,
    /// Content height in cells, excluding header and footer.
    pub height: u16,
    pub page: PageId,
    pub state: &'a UiState,
    pub config: &'a UiConfig,
    /// Commands accepted by the mining supervisor, when it is attached.
    pub commands: Option<&'a Sender<MiningCommand>>,
}

impl PageCtx<'_> {
    /// Sends a control command; a closed mining channel is ignored because the
    /// next snapshot (or its absence) already reports the session state.
    pub fn send(&self, command: MiningCommand) {
        if let Some(commands) = self.commands {
            let _ = commands.send(command);
        }
    }
}

/// A route module.
///
/// Pages are constructed once, so a page may keep render-scoped state (such as
/// rolling sparkline samples) in `self`. [`Page::render`] rebuilds its widgets
/// into the body whenever the shell marks the frame dirty.
pub trait Page {
    fn id(&self) -> PageId;
    fn render(&mut self, cx: &PageCtx<'_>, body: &View);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_cycle_and_keep_their_number_keys() {
        assert_eq!(PageId::Dashboard.cycle(-1), PageId::Settings);
        assert_eq!(PageId::Settings.cycle(1), PageId::Dashboard);
        assert_eq!(PageId::from_number('3'), Some(PageId::Workers));
        assert_eq!(PageId::from_number('7'), None);
    }

    #[test]
    fn leader_letters_round_trip() {
        for page in PageId::ALL {
            assert_eq!(PageId::from_hotkey(page.hotkey()), Some(page));
        }
    }

    #[test]
    fn labels_carry_a_glyph_in_the_chrome() {
        assert!(ConnectionKind::Ready.label().starts_with('*'));
        assert_eq!(ScorerState::Unavailable.tone(), Tone::Error);
        assert_eq!(ArtifactState::Verified.tone(), Tone::Success);
    }
}
