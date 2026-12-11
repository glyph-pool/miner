//! Mining runtime for the Glyph miner.
//!
//! The public surface is a pair of channels: commands in, immutable snapshots
//! out. All network, artifact, scoring, deadline and persistence work runs on
//! dedicated threads behind them; the UI never blocks on scoring or HTTP.

use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;

use glyph_scorer::Device;

mod artifact;
mod engine;
mod hardware;
mod scorer;

pub mod nonce;
pub mod share_state;
pub mod view;

pub use share_state::{
    DEFAULT_MAX_ENTRIES, PendingShareLoad, PendingShareRecord, ShareStateError, ShareStateStore,
    ShareTotals, default_share_state_path, default_share_state_path_for_lane,
};
pub use view::*;

/// Everything the mining supervisor needs to start.
#[derive(Clone, Debug)]
pub struct MiningConfig {
    pub rig_id: String,
    pub lane: Option<u32>,
    pub ws_url: String,
    /// Ordered shared-library candidates: explicit config, executable
    /// directory, then the XDG cache.
    pub scorer_paths: Vec<PathBuf>,
    pub device: Device,
    /// Scoring worker threads; clamped by the scorer coordinator.
    pub threads: usize,
    /// Requested accounting mode; `None` leaves the pool's setting untouched.
    pub accounting_mode: Option<String>,
    pub client_version: String,
    /// Artifact cache directory; `None` disables caching.
    pub cache_dir: Option<PathBuf>,
    /// Pending-share store path; `None` disables durability.
    pub share_state_path: Option<PathBuf>,
    /// Append-only miner log; `None` disables the file sink.
    pub log_path: Option<PathBuf>,
}

/// Commands accepted by the mining supervisor. They are low-rate and cheap to
/// clone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MiningCommand {
    Start,
    Pause,
    Resume,
    Stop,
    Reconnect,
    Refresh,
    /// Adopt a new accounting mode (reconnects the GPP session).
    SetMode(Option<String>),
}

/// Handle to a running mining supervisor. The UI drains `snapshots` on a timer
/// and sends `commands` without blocking.
pub struct MiningHandle {
    pub snapshots: std_mpsc::Receiver<MiningSnapshot>,
    pub commands: std_mpsc::Sender<MiningCommand>,
}

/// Start the mining supervisor on a dedicated runtime thread.
///
/// The returned handle publishes an initial snapshot immediately; draining
/// `snapshots` always yields the latest state, never a backlog.
pub fn spawn(config: MiningConfig) -> MiningHandle {
    let (commands, command_rx) = std_mpsc::channel();
    let (snapshot_tx, snapshots) = std_mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("mining-runtime".into())
        .spawn(move || engine::run(config, command_rx, snapshot_tx))
        .expect("cannot spawn the mining runtime thread");
    MiningHandle {
        snapshots,
        commands,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn config() -> MiningConfig {
        MiningConfig {
            rig_id: String::new(),
            lane: None,
            ws_url: "wss://pool.test".into(),
            scorer_paths: Vec::new(),
            device: Device::Cpu,
            threads: 1,
            accounting_mode: None,
            client_version: "test".into(),
            cache_dir: None,
            share_state_path: None,
            log_path: None,
        }
    }

    #[test]
    fn spawn_without_a_rig_publishes_a_typed_closed_snapshot() {
        let handle = spawn(config());
        let first = handle
            .snapshots
            .recv_timeout(Duration::from_secs(2))
            .expect("initial snapshot");
        assert_eq!(first.connection, ConnectionState::Closed);
        assert!(!first.rig_configured);
        assert_eq!(first.endpoint, "wss://pool.test/gpp/v1");
        assert!(
            first
                .errors
                .iter()
                .any(|error| error.code == "auth.rig_token_missing")
        );

        handle.commands.send(MiningCommand::Start).unwrap();
        let second = handle
            .snapshots
            .recv_timeout(Duration::from_secs(2))
            .expect("start snapshot");
        assert_eq!(second.connection, ConnectionState::Closed);
        assert!(second.updated_at >= first.updated_at);

        handle.commands.send(MiningCommand::Stop).unwrap();
    }
}
