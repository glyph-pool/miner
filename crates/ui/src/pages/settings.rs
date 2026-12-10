//! Settings page: where configuration came from, the scorer in use, the update
//! channel, and the key map. Values are reported verbatim from the resolved
//! config and the live snapshot; nothing is probed or invented here.

use opentui::prelude::*;

use crate::icons;
use crate::pages::{Page, PageCtx, PageId, ScorerState, Tone};
use crate::theme::Theme;
use crate::widgets::{page_title, rule};

#[derive(Default)]
pub struct SettingsPage;

impl Page for SettingsPage {
    fn id(&self) -> PageId {
        PageId::Settings
    }

    fn render(&mut self, cx: &PageCtx<'_>, body: &View) {
        let app = cx.app;
        let theme = cx.theme;
        let config = cx.config;

        body.add(&page_title(
            app,
            theme,
            cx.width,
            "SETTINGS",
            "runtime · release",
        ));
        body.add(&rule(app, theme, cx.width));

        // ---- release ------------------------------------------------------
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {} ", icons::SETTINGS).fg(theme.accent),
                "release    ".fg(theme.dim),
                config.version.clone().fg(theme.fg),
                "  · channel ".to_string().fg(theme.dim),
                config.channel.clone().fg(theme.fg),
                format!(" [{}]", source(cx, "channel")).fg(theme.muted),
                "  · threads ".to_string().fg(theme.dim),
                config.threads.to_string().fg(theme.fg),
                " [threads]".to_string().fg(theme.muted),
                "  · update check ".to_string().fg(theme.dim),
                if config.update_check {
                    "on".fg(theme.success)
                } else {
                    "off".fg(theme.muted)
                },
                format!(" [{}]", source(cx, "update_check")).fg(theme.muted),
            ],
        ));
        if let Some(update) = config.update_available.as_deref() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {:<10}", "").fg(theme.dim),
                    "update available ".to_string().fg(theme.warning),
                    update.to_string().fg(theme.fg),
                ],
            ));
        }
        if cx.height >= 24 {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {:<10}", "").fg(theme.dim),
                    "glyph-miner update installs the selected channel · no release check runs while disabled"
                        .fg(theme.dim),
                ],
            ));
        }

        // ---- resolved config ---------------------------------------------
        body.add(&rule(app, theme, cx.width));
        body.add(&config_row(
            app,
            theme,
            "api",
            &config.api_url,
            source(cx, "api_url"),
        ));
        if cx.height >= 22
            && let Some(endpoint) = cx.state.endpoint.as_deref()
        {
            body.add(&config_row(app, theme, "session", endpoint, "runtime"));
        }
        body.add(&config_row(
            app,
            theme,
            "device",
            &cx.state.scorer.device,
            source(cx, "device"),
        ));
        let scorer_path = cx
            .state
            .scorer
            .path
            .clone()
            .unwrap_or_else(|| "bundled beside the executable".to_owned());
        body.add(&config_row(
            app,
            theme,
            "scorer",
            &scorer_path,
            source(cx, "scorer_path"),
        ));
        if let Some(backend) = cx.state.scorer.backend.as_deref() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {:<10}", "").fg(theme.dim),
                    format!("backend {backend}").fg(theme.fg),
                    cx.state
                        .scorer
                        .abi
                        .map(|abi| format!("  · abi {abi}").fg(theme.muted))
                        .unwrap_or_else(|| Span::raw("")),
                    cx.state
                        .scorer
                        .version
                        .as_ref()
                        .map(|version| format!("  · v{version}").fg(theme.muted))
                        .unwrap_or_else(|| Span::raw("")),
                ],
            ));
        }
        body.add(&config_row(
            app,
            theme,
            "mode",
            cx.config
                .accounting_mode
                .as_deref()
                .unwrap_or("pool default"),
            source(cx, "accounting_mode"),
        ));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {:<10}", "config").fg(theme.dim),
                config.config_path.display().to_string().fg(theme.fg),
                match config
                    .sources
                    .iter()
                    .filter(|(_, value)| value == "file")
                    .count()
                {
                    0 => "  · no file values".fg(theme.dim),
                    count => format!("  · {count} file value(s)").fg(theme.muted),
                },
            ],
        ));
        if cx.state.scorer.device != "cpu" {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {} ", icons::WARN).fg(theme.warning),
                    "GPU scoring is not implemented; gpu/auto mining fails closed"
                        .fg(theme.warning),
                ],
            ));
        }

        // ---- identity -----------------------------------------------------
        body.add(&rule(app, theme, cx.width));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {:<10}", "rig").fg(theme.dim),
                cx.state
                    .rig_masked
                    .clone()
                    .unwrap_or_else(|| "not configured".to_owned())
                    .fg(if cx.state.rig_masked.is_some() {
                        theme.fg
                    } else {
                        theme.warning
                    }),
                format!("  [{}]", cx.state.rig_source).fg(theme.muted),
            ],
        ));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {:<10}", "storage").fg(theme.dim),
                cx.config
                    .rig_storage
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "—".to_owned())
                    .fg(theme.muted),
                "  · mode 0600".fg(theme.dim),
            ],
        ));
        if cx.height >= 28 {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {:<10}", "").fg(theme.dim),
                    "the Rig ID is masked here and never written to logs or terminal output"
                        .fg(theme.dim),
                ],
            ));
        }

        // ---- scorer runtime ----------------------------------------------
        body.add(&rule(app, theme, cx.width));
        let (label, tone) = match cx.state.scorer.state {
            ScorerState::Idle => ("idle", Tone::Muted),
            ScorerState::Loading => ("loading", Tone::Accent),
            ScorerState::Ready => ("ready", Tone::Success),
            ScorerState::Unavailable => ("unavailable", Tone::Warning),
        };
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {:<10}", "scorer").fg(theme.dim),
                format!("{} {label}", icons::DOT).fg(tone.color(theme)),
                if cx.state.scorer.state == ScorerState::Unavailable {
                    "  · jobs cannot be scored until a library loads".fg(theme.warning)
                } else {
                    Span::raw("")
                },
            ],
        ));
        if let Some(error) = cx.state.scorer.error.as_deref() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {:<10}", "").fg(theme.dim),
                    format!("{} {error}", icons::WARN).fg(theme.error),
                ],
            ));
        }

        // ---- key map ------------------------------------------------------
        body.add(&rule(app, theme, cx.width));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {} ", icons::PROMPT).fg(theme.dim),
                "keymap".fg(theme.muted),
            ],
        ));
        if crate::shell::KEY_HINTS.is_empty() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {:<10}", "").fg(theme.dim),
                    "no key hints are registered".fg(theme.dim),
                ],
            ));
        } else {
            let rows = keymap_rows(cx.width, crate::shell::KEY_HINTS);
            let budget = (cx.height as usize)
                .saturating_sub(18)
                .max(1)
                .min(rows.len().max(1));
            for row in rows.iter().take(budget) {
                body.add(&line(app, theme, vec![format!("  {row}").fg(theme.fg)]));
            }
            if rows.len() > budget {
                body.add(&line(
                    app,
                    theme,
                    vec![
                        format!("  {} ", icons::ELLIPSIS).fg(theme.dim),
                        format!(
                            "{} more · press ? for the full key map",
                            rows.len() - budget
                        )
                        .fg(theme.dim),
                    ],
                ));
            }
        }

        if let Some(error) = cx.state.errors.last() {
            body.add(&rule(app, theme, cx.width));
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {} ", icons::WARN).fg(theme.error),
                    format!("{} · {}", error.code, error.message).fg(theme.error),
                ],
            ));
        }
    }
}

fn config_row(app: &opentui::App, theme: &Theme, label: &str, value: &str, source: &str) -> Text {
    line(
        app,
        theme,
        vec![
            format!(" {label:<10}").fg(theme.dim),
            value.to_owned().fg(theme.fg),
            format!("  [{source}]").fg(theme.muted),
        ],
    )
}

/// Looks up a source label case-insensitively, accepting snake_case or camelCase.
fn source<'a>(cx: &'a PageCtx<'_>, key: &str) -> &'a str {
    cx.config
        .sources
        .iter()
        .find(|(name, _)| names_match(name, key))
        .map(|(_, value)| value.as_str())
        .unwrap_or("runtime")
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

/// Packs key hints into at most two columns so the map stays inside 80 columns.
fn keymap_rows(width: u16, hints: &[(&str, &str)]) -> Vec<String> {
    let columns = if width >= 140 { 3 } else { 2 };
    let column_width = (width as usize / columns).max(20);
    hints
        .chunks(columns)
        .map(|chunk| {
            chunk
                .iter()
                .map(|(key, action)| {
                    let entry = format!("{key:<7}{action}");
                    truncate(&entry, column_width.saturating_sub(3))
                })
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .collect()
}

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_owned();
    }
    let mut out: String = value.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn line(app: &opentui::App, _theme: &Theme, spans: Vec<Span<'static>>) -> Text {
    Text::new(app, spans)
        .truncate(true)
        .wrap(WrapMode::None)
        .height(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keymap_packs_two_columns() {
        let rows = keymap_rows(80, &[("q", "quit"), ("r", "refresh"), ("?", "keys")]);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains("quit"));
        assert!(rows[0].contains("refresh"));
        assert!(rows[1].contains("keys"));
    }

    #[test]
    fn source_names_accept_both_styles() {
        assert!(names_match("update_check", "updateCheck"));
        assert!(names_match("api_url", "API_URL"));
        assert!(names_match("accounting-mode", "accountingMode"));
        assert!(!names_match("api_url", "ws_url"));
    }
}
