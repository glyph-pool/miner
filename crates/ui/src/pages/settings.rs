//! `Ctrl+K` settings overlay: every resolved setting, its value, its source,
//! and whether the command channel can change it at runtime.
//!
//! Only the accounting mode is mutable from here; the supervisor exposes it as
//! [`mining::MiningCommand::SetMode`]. Everything else is read-only because
//! changing it means editing the config file and restarting, which this overlay
//! says explicitly instead of pretending.

use opentui::prelude::*;

use crate::UiConfig;
use crate::pages::{MiningCommand, UiState};
use crate::theme::Theme;
use crate::widgets::fit;

/// One settings row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingRow {
    pub label: &'static str,
    pub value: String,
    pub source: String,
    pub editable: bool,
}

/// Overlay state owned by the shell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsOverlay {
    pub open: bool,
    pub selected: usize,
}

impl SettingsOverlay {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.selected = 0;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    /// Moves the selection within `len` rows, wrapping.
    pub fn move_selection(&mut self, delta: isize, len: usize) {
        if len == 0 {
            self.selected = 0;
            return;
        }
        let len = len as isize;
        self.selected = ((self.selected as isize + delta).rem_euclid(len)) as usize;
    }

    /// Every setting the miner offers, with provenance.
    pub fn rows(&self, state: &UiState, config: &UiConfig) -> Vec<SettingRow> {
        let mut rows = Vec::with_capacity(14);
        rows.push(row(
            "API URL",
            non_empty(&config.api_url),
            source(config, "api_url"),
            false,
        ));
        let (ws, ws_source) = if !config.ws_url.is_empty() {
            (config.ws_url.clone(), source(config, "ws_url"))
        } else {
            (
                state.endpoint.clone().unwrap_or_else(|| "—".to_owned()),
                "runtime".to_owned(),
            )
        };
        rows.push(row("WS URL", ws, ws_source, false));
        rows.push(row(
            "RIG ID",
            state
                .rig_masked
                .clone()
                .unwrap_or_else(|| "not configured".to_owned()),
            state.rig_source.clone(),
            false,
        ));
        let device = if config.device.is_empty() {
            state.device.clone()
        } else {
            config.device.clone()
        };
        rows.push(row("DEVICE", device, source(config, "device"), false));
        rows.push(row(
            "THREADS",
            config.threads.to_string(),
            source(config, "threads"),
            false,
        ));
        rows.push(row(
            "LANE",
            config
                .lane
                .map(|lane| lane.to_string())
                .unwrap_or_else(|| "all".to_owned()),
            "lane".to_owned(),
            false,
        ));
        rows.push(row(
            "ACCOUNTING MODE",
            state
                .accounting_mode
                .clone()
                .or_else(|| config.accounting_mode.clone())
                .unwrap_or_else(|| "pool default".to_owned()),
            source(config, "accounting_mode"),
            true,
        ));
        rows.push(row(
            "CHANNEL",
            non_empty(&config.channel),
            source(config, "channel"),
            false,
        ));
        rows.push(row(
            "AUTO-UPDATE",
            if config.update_check { "notify" } else { "off" }.to_owned(),
            source(config, "update_check"),
            false,
        ));
        let (scorer, scorer_source) = match config.scorer_path.as_ref() {
            Some(path) => (path.display().to_string(), source(config, "scorer_path")),
            None => match state.scorer.path.clone() {
                Some(path) => (path, "runtime".to_owned()),
                None => (
                    "bundled beside the executable".to_owned(),
                    source(config, "scorer_path"),
                ),
            },
        };
        rows.push(row("SCORER PATH", scorer, scorer_source, false));
        rows.push(row(
            "CONFIG PATH",
            config.config_path.display().to_string(),
            "config".to_owned(),
            false,
        ));
        rows.push(row(
            "CREDENTIALS PATH",
            config
                .rig_storage
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "—".to_owned()),
            source(config, "rig_id"),
            false,
        ));
        rows.push(row(
            "VERSION",
            config.version.clone(),
            "build".to_owned(),
            false,
        ));
        let update = if !config.update_check {
            "disabled".to_owned()
        } else {
            config
                .update_available
                .clone()
                .unwrap_or_else(|| "no update at startup".to_owned())
        };
        rows.push(row("UPDATE CHECK", update, "runtime".to_owned(), false));
        rows
    }

    /// The command `enter` sends for the selected row, if the command channel
    /// supports changing it.
    pub fn activate(&self, state: &UiState, config: &UiConfig) -> Option<MiningCommand> {
        let rows = self.rows(state, config);
        let row = rows.get(self.selected)?;
        if !row.editable {
            return None;
        }
        let current = state
            .accounting_mode
            .as_deref()
            .or(config.accounting_mode.as_deref());
        Some(match current {
            Some("solo") => MiningCommand::SetMode(Some("pplns".to_owned())),
            Some("pplns") => MiningCommand::SetMode(None),
            _ => MiningCommand::SetMode(Some("solo".to_owned())),
        })
    }

    /// Overlay body spans, each row exactly `inner_width` cells wide so the
    /// selection highlight covers the line.
    pub fn content(
        &self,
        theme: &Theme,
        state: &UiState,
        config: &UiConfig,
        inner_width: u16,
    ) -> Vec<Span<'static>> {
        let width = usize::from(inner_width).max(40);
        let label_width = 16;
        let source_width = 10;
        let access_width = 9;
        let gaps = 3;
        let value_width = width
            .saturating_sub(label_width + source_width + access_width + gaps)
            .max(8);
        let mut spans = Vec::with_capacity(64);
        let header = format!(
            "{} {} {} {}",
            fit("setting", label_width),
            fit("value", value_width),
            fit("source", source_width),
            fit("access", access_width),
        );
        spans.push(header.fg(theme.dim));
        spans.push(Span::raw("\n"));

        for (index, row) in self.rows(state, config).iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("\n"));
            }
            let selected = self.open && index == self.selected;
            let line = format!(
                "{} {} {} {}",
                fit(row.label, label_width),
                fit(&row.value, value_width),
                fit(&row.source, source_width),
                fit(
                    if row.editable { "edit" } else { "read-only" },
                    access_width
                ),
            );
            if selected {
                spans.push(line.fg(theme.inverse_fg).bg(theme.inverse_bg));
            } else {
                let mut styled = line.fg(if row.editable { theme.fg } else { theme.muted });
                if row.editable {
                    styled = styled.bold();
                }
                spans.push(styled);
            }
        }
        spans.push(Span::raw("\n"));
        spans.push("↑↓ select · enter toggles mode · esc closes · others read-only".fg(theme.dim));
        spans
    }
}

fn row(
    label: &'static str,
    value: impl Into<String>,
    source: impl Into<String>,
    editable: bool,
) -> SettingRow {
    SettingRow {
        label,
        value: value.into(),
        source: source.into(),
        editable,
    }
}

fn non_empty(value: &str) -> String {
    if value.is_empty() {
        "—".to_owned()
    } else {
        value.to_owned()
    }
}

/// Source attribution for a config key, case- and separator-insensitive.
fn source(config: &UiConfig, key: &str) -> String {
    config
        .sources
        .iter()
        .find(|(name, _)| names_match(name, key))
        .map(|(_, source)| source.clone())
        .unwrap_or_else(|| {
            if key == "config" {
                "runtime".to_owned()
            } else {
                "default".to_owned()
            }
        })
}

fn names_match(candidate: &str, key: &str) -> bool {
    let normalize = |value: &str| {
        value
            .chars()
            .filter(|ch| !matches!(ch, '_' | '-' | ' '))
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    normalize(candidate) == normalize(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> UiConfig {
        UiConfig {
            api_url: "https://api.test".to_owned(),
            ws_url: "wss://ws.test/gpp".to_owned(),
            config_path: std::path::PathBuf::from("/tmp/config.toml"),
            rig_storage: Some(std::path::PathBuf::from("/tmp/credentials")),
            accounting_mode: Some("solo".to_owned()),
            threads: 4,
            device: "cpu".to_owned(),
            lane: Some(1),
            channel: "beta".to_owned(),
            update_check: true,
            ..UiConfig::default()
        }
    }

    #[test]
    fn every_setting_is_listed_with_a_value_and_source() {
        let overlay = SettingsOverlay::new();
        let state = UiState {
            rig_masked: Some("abcd…wxyz".to_owned()),
            rig_source: "file".to_owned(),
            ..UiState::default()
        };
        let rows = overlay.rows(&state, &config());
        let labels: Vec<&str> = rows.iter().map(|row| row.label).collect();
        for expected in [
            "API URL",
            "WS URL",
            "RIG ID",
            "DEVICE",
            "THREADS",
            "LANE",
            "ACCOUNTING MODE",
            "CHANNEL",
            "AUTO-UPDATE",
            "SCORER PATH",
            "CONFIG PATH",
            "CREDENTIALS PATH",
            "VERSION",
            "UPDATE CHECK",
        ] {
            assert!(labels.contains(&expected), "missing {expected}: {labels:?}");
        }
        assert!(rows.iter().all(|row| !row.value.is_empty()));
        assert!(rows.iter().all(|row| !row.source.is_empty()));
        assert_eq!(rows.iter().filter(|row| row.editable).count(), 1);
        assert_eq!(
            rows.iter()
                .find(|row| row.label == "ACCOUNTING MODE")
                .map(|row| row.value.as_str()),
            Some("solo")
        );
    }

    #[test]
    fn activate_only_changes_the_accounting_mode() {
        let overlay = SettingsOverlay {
            open: true,
            selected: 0,
        };
        assert_eq!(overlay.activate(&UiState::default(), &config()), None);
        let rows = overlay.rows(&UiState::default(), &config());
        let index = rows
            .iter()
            .position(|row| row.label == "ACCOUNTING MODE")
            .unwrap();
        let overlay = SettingsOverlay {
            open: true,
            selected: index,
        };
        assert_eq!(
            overlay.activate(&UiState::default(), &config()),
            Some(MiningCommand::SetMode(Some("pplns".to_owned())))
        );
    }

    #[test]
    fn selection_wraps() {
        let mut overlay = SettingsOverlay::new();
        overlay.move_selection(-1, 14);
        assert_eq!(overlay.selected, 13);
        overlay.move_selection(1, 14);
        assert_eq!(overlay.selected, 0);
    }

    #[test]
    fn source_names_accept_both_styles() {
        assert!(names_match("update_check", "updateCheck"));
        assert!(names_match("api_url", "API_URL"));
        assert!(!names_match("api_url", "ws_url"));
    }
}
