//! The miner's OpenTUI shell.
//!
//! [`run`] owns the terminal app and all widgets. It polls an already-spawned
//! [`mining::MiningHandle`] on a timer; the UI thread never blocks on the
//! network or the scorer.

use std::path::PathBuf;

pub mod app;
pub mod icons;
pub mod pages;
pub mod setup;
pub mod shell;
pub mod theme;
pub mod widgets;

use crate::app::MiningFeed;

/// Static configuration the shell displays. Everything here is display-only:
/// no tokens, no scorer handles, no runtime channels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiConfig {
    pub api_url: String,
    /// Configured GPP WebSocket origin; the session endpoint is the resolved one.
    pub ws_url: String,
    pub config_path: PathBuf,
    pub version: String,
    pub channel: String,
    /// Already-masked rig id, such as `abcd…wxyz`.
    pub rig_masked: Option<String>,
    /// Where the rig id came from: `cli`, `env`, `file`, `memory`, or `none`.
    pub rig_source: String,
    /// Credential file path only; never the credential.
    pub rig_storage: Option<PathBuf>,
    pub accounting_mode: Option<String>,
    pub update_check: bool,
    pub threads: usize,
    /// Configured device mode: `cpu`, `gpu`, or `auto`.
    pub device: String,
    /// Physical GPU index when this process is pinned to one lane.
    pub lane: Option<u32>,
    /// Explicit scorer shared-library path; `None` uses the bundled/search path.
    pub scorer_path: Option<PathBuf>,
    /// A newer release discovered at startup, e.g. `v0.2.3 available`.
    pub update_available: Option<String>,
    /// `(key, source)` for each resolved config key, where source is `cli`,
    /// `env`, `file`, or `default`.
    pub sources: Vec<(String, String)>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            api_url: String::new(),
            ws_url: String::new(),
            config_path: PathBuf::new(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            channel: "stable".to_owned(),
            rig_masked: None,
            rig_source: "none".to_owned(),
            rig_storage: None,
            accounting_mode: None,
            update_check: false,
            threads: 1,
            device: "cpu".to_owned(),
            lane: None,
            scorer_path: None,
            update_available: None,
            sources: Vec::new(),
        }
    }
}

impl UiConfig {
    /// The contract's four core fields; provenance defaults until the binary
    /// fills it in.
    pub fn new(
        api_url: impl Into<String>,
        config_path: impl Into<PathBuf>,
        version: impl Into<String>,
        channel: impl Into<String>,
    ) -> Self {
        Self {
            api_url: api_url.into(),
            config_path: config_path.into(),
            version: version.into(),
            channel: channel.into(),
            ..Self::default()
        }
    }
}

/// Runs the terminal UI until the operator quits.
///
/// The caller spawns mining first; this function only drains snapshots and
/// sends control commands. It runs on the calling (main) thread and does not
/// create a runtime.
pub fn run(config: UiConfig, mining: mining::MiningHandle) -> anyhow::Result<()> {
    shell::run(config, MiningFeed::new(mining))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_constructor_keeps_the_contract_fields() {
        let config = UiConfig::new(
            "https://api.test",
            PathBuf::from("/tmp/c.toml"),
            "0.2.1",
            "beta",
        );
        assert_eq!(config.api_url, "https://api.test");
        assert_eq!(config.config_path, PathBuf::from("/tmp/c.toml"));
        assert_eq!(config.version, "0.2.1");
        assert_eq!(config.channel, "beta");
        assert_eq!(config.rig_source, "none");
        assert!(config.sources.is_empty());
    }
}
