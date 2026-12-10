//! Workers page: rig identity, credential guidance, session, mode, and live worker state.
//!
//! The rig credential is never rendered: only the already-masked identifier and the
//! storage *path* are shown. There is no wallet or key material on this device.

use opentui::prelude::*;

use crate::icons;
use crate::pages::{Page, PageCtx, PageId, ScorerState, Tone};
use crate::theme::Theme;
use crate::widgets::{Gauge, StatCard, gauge, page_title, rule, stat_card};

#[derive(Default)]
pub struct WorkersPage;

impl Page for WorkersPage {
    fn id(&self) -> PageId {
        PageId::Workers
    }

    fn render(&mut self, cx: &PageCtx<'_>, body: &View) {
        let app = cx.app;
        let theme = cx.theme;
        let state = cx.state;

        body.add(&page_title(
            app,
            theme,
            cx.width,
            "WORKERS",
            "rig · session · mode",
        ));
        body.add(&rule(app, theme, cx.width));

        // ---- identity -----------------------------------------------------
        let rig = state.rig_masked.as_deref().unwrap_or("not configured");
        body.add(&key_line(
            app,
            theme,
            icons::WORKERS,
            "rig",
            rig,
            if state.rig_masked.is_some() {
                Tone::Normal
            } else {
                Tone::Warning
            },
        ));
        body.add(&line(
            app,
            theme,
            vec![
                format!("  {:<11}", "credential").fg(theme.dim),
                credential_text(cx).fg(theme.muted),
            ],
        ));
        body.add(&line(
            app,
            theme,
            vec![
                format!("  {:<11}", "mode").fg(theme.dim),
                mode_text(cx).fg(theme.fg),
                "  · pool-assigned accounting".fg(theme.dim),
            ],
        ));

        let connection_tone = cx.state.connection.tone();
        let endpoint = state
            .endpoint
            .as_deref()
            .unwrap_or(cx.config.api_url.as_str());
        body.add(&line(
            app,
            theme,
            vec![
                format!("  {:<11}", "session").fg(theme.dim),
                state.connection.label().fg(connection_tone.color(theme)),
                format!("  · {endpoint}").fg(theme.muted),
            ],
        ));
        if cx.height >= 22
            && let Some(session) = state.session_id.as_deref()
        {
            body.add(&line(
                app,
                theme,
                vec![
                    format!("  {:<11}", "session id").fg(theme.dim),
                    short_id(session).fg(theme.fg),
                    if state.connection.is_ready() {
                        "  · attached".fg(theme.dim)
                    } else {
                        "  · reconnecting".fg(theme.dim)
                    },
                ],
            ));
        }
        let latency = match (state.rtt_ms, state.server_offset_ms) {
            (Some(rtt), Some(offset)) => format!("{rtt:.0} ms round trip · clock {offset:+.0} ms"),
            (Some(rtt), None) => format!("{rtt:.0} ms round trip"),
            (None, Some(offset)) => format!("clock {offset:+.0} ms"),
            (None, None) => "—".to_owned(),
        };
        if cx.height >= 22 {
            body.add(&key_line(
                app,
                theme,
                icons::CLOCK,
                "latency",
                &latency,
                Tone::Muted,
            ));
        }

        body.add(&rule(app, theme, cx.width));

        // ---- runtime ------------------------------------------------------
        let hashrate = match state.hashrate.as_ref() {
            Some(h) => format!("{} H/s", h.hashes_per_second),
            None => "—".to_owned(),
        };
        let hashrate_detail = match state.hashrate.as_ref() {
            Some(h) => format!("pool sampled · {} ms", h.window_ms),
            None => "not reported yet".to_owned(),
        };
        let attempts_detail = match state.worker.attempts_per_second {
            Some(rate) => format!("{rate:.1}/s · {} candidates", state.worker.candidates),
            None => format!("{} candidates", state.worker.candidates),
        };
        let acceptance = ratio(state.shares.accepted, state.shares.submitted);
        let shares_detail = match acceptance {
            Some(pct) => format!(
                "{:.0}% accepted · {} submitted",
                pct * 100.0,
                state.shares.submitted
            ),
            None => "no shares submitted yet".to_owned(),
        };
        if cx.height >= 26 {
            body.add(
                &View::new(app)
                    .row()
                    .gap(1)
                    .child(&stat_card(
                        app,
                        theme,
                        &StatCard {
                            icon: icons::SPARK_FULL,
                            label: "HASHRATE".to_owned(),
                            value: hashrate,
                            detail: Some(hashrate_detail),
                            tone: Tone::Accent,
                            spark: None,
                        },
                    ))
                    .child(&stat_card(
                        app,
                        theme,
                        &StatCard {
                            icon: icons::MINING,
                            label: "ATTEMPTS".to_owned(),
                            value: format_count(state.worker.attempts),
                            detail: Some(attempts_detail),
                            tone: Tone::Normal,
                            spark: None,
                        },
                    ))
                    .child(&stat_card(
                        app,
                        theme,
                        &StatCard {
                            icon: icons::CHECK,
                            label: "ACCEPTED".to_owned(),
                            value: format_count(state.shares.accepted),
                            detail: Some(shares_detail),
                            tone: if state.shares.rejected > state.shares.accepted {
                                Tone::Warning
                            } else {
                                Tone::Success
                            },
                            spark: None,
                        },
                    )),
            );
        }
        body.add(&line(
            app,
            theme,
            vec![
                format!("  {:<11}", "worker").fg(theme.dim),
                state
                    .worker
                    .state
                    .label()
                    .fg(state.worker.state.tone().color(theme)),
                format!(
                    "  · {} elapsed · {} attempts · {} candidates",
                    duration(state.worker.elapsed_ms),
                    format_count(state.worker.attempts),
                    format_count(state.worker.candidates)
                )
                .fg(theme.muted),
            ],
        ));
        if cx.height >= 28
            && let Some(best) = state.worker.best.as_ref()
        {
            body.add(&line(
                app,
                theme,
                vec![
                    format!("  {:<11}", "best").fg(theme.dim),
                    format!("score {} · shift {}", best.score, best.shift).fg(theme.fg),
                    format!("  · nonce {}", short_id(&best.nonce)).fg(theme.dim),
                ],
            ));
        }
        body.add(&key_line(
            app,
            theme,
            icons::INFO,
            "scorer",
            &scorer_line(cx),
            state.scorer.state.tone(),
        ));
        if let Some(error) = state.scorer.error.as_deref() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!("  {:<11}", "").fg(theme.dim),
                    format!("{} {error}", icons::WARN).fg(theme.warning),
                ],
            ));
        }

        body.add(&View::new(app).height(1).child(&gauge(
            app,
            theme,
            Gauge::new(
                "share acceptance".to_owned(),
                acceptance,
                if state.shares.rejected > 0 {
                    Tone::Warning
                } else {
                    Tone::Success
                },
            ),
        )));
        body.add(&line(
            app,
            theme,
            vec![
                format!("  {:<11}", "shares").fg(theme.dim),
                format!(
                    "submitted {} · accepted {} · rejected {}",
                    format_count(state.shares.submitted),
                    format_count(state.shares.accepted),
                    format_count(state.shares.rejected),
                )
                .fg(theme.fg),
            ],
        ));
        body.add(&line(
            app,
            theme,
            vec![
                format!("  {:<11}", "").fg(theme.dim),
                format!(
                    "pending {} · queued {} · inflight {}",
                    format_count(state.shares.provider_pending),
                    format_count(state.shares.queued),
                    format_count(state.shares.inflight),
                )
                .fg(theme.muted),
            ],
        ));
        if state.shares.queue_full || state.shares.dropped > 0 {
            body.add(&line(
                app,
                theme,
                vec![
                    format!("  {:<11}", "").fg(theme.dim),
                    format!(
                        "{} {} dropped{}",
                        icons::WARN,
                        format_count(state.shares.dropped),
                        if state.shares.queue_full {
                            " · queue full"
                        } else {
                            ""
                        }
                    )
                    .fg(theme.warning),
                ],
            ));
        }
        if let Some(row) = state.shares.verdicts.last() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!("  {:<11}", "verdict").fg(theme.dim),
                    row.status
                        .clone()
                        .fg(if row.final_ { theme.fg } else { theme.muted }),
                    format!("  · stage {}", row.stage).fg(theme.dim),
                    row.score
                        .as_ref()
                        .map(|score| format!("  · score {score}").fg(theme.muted))
                        .unwrap_or_else(|| "  · score pending".fg(theme.dim)),
                    row.reason
                        .as_ref()
                        .map(|reason| format!("  · {reason}").fg(theme.warning))
                        .unwrap_or_else(|| Span::raw("")),
                ],
            ));
        }

        if let Some(error) = state.errors.last() {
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

        // ---- revocation guidance -----------------------------------------
        body.add(&rule(app, theme, cx.width));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {} rotate  ", icons::PROMPT).fg(theme.accent),
                "new Rig ID at pool.glyphq.org · replace credential · restart".fg(theme.muted),
            ],
        ));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {} revoke  ", icons::PROMPT).fg(theme.accent),
                "remove the rig at pool.glyphq.org · delete the local credential file"
                    .fg(theme.muted),
            ],
        ));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {} ", icons::INFO).fg(theme.dim),
                "the Rig ID is never printed or logged, and this device holds no wallet keys"
                    .fg(theme.dim),
            ],
        ));
    }
}

fn credential_text(cx: &PageCtx<'_>) -> String {
    match cx.state.rig_source.as_str() {
        "file" => match cx.config.rig_storage.as_deref() {
            Some(path) => format!("{} · mode 0600", path.display()),
            None => "stored credential file · mode 0600".to_owned(),
        },
        "env" => "provided by the environment · not stored".to_owned(),
        "cli" => "provided on the command line · not stored".to_owned(),
        "memory" => "memory only · lost when the miner exits".to_owned(),
        "none" | "" => "not configured · paste a Rig ID from the pool dashboard".to_owned(),
        other => other.to_owned(),
    }
}

fn mode_text(cx: &PageCtx<'_>) -> String {
    match cx.config.accounting_mode.as_deref() {
        Some("solo") => "solo".to_owned(),
        Some("pplns") => "pplns".to_owned(),
        Some(other) => other.to_owned(),
        None => "pool default".to_owned(),
    }
}

fn scorer_line(cx: &PageCtx<'_>) -> String {
    let scorer = &cx.state.scorer;
    let state = match scorer.state {
        ScorerState::Idle => "idle",
        ScorerState::Loading => "loading",
        ScorerState::Ready => "ready",
        ScorerState::Unavailable => "unavailable",
    };
    let mut text = format!(
        "{state} · {} · {}",
        scorer.device,
        scorer.backend.as_deref().unwrap_or("no backend")
    );
    if let Some(version) = scorer.version.as_deref() {
        text.push_str(&format!(" · v{version}"));
    }
    if let Some(abi) = scorer.abi {
        text.push_str(&format!(" · abi {abi}"));
    }
    text
}

fn key_line(
    app: &opentui::App,
    theme: &Theme,
    icon: &'static str,
    label: &str,
    value: &str,
    tone: Tone,
) -> Text {
    line(
        app,
        theme,
        vec![
            format!(" {icon} ").fg(tone.color(theme)),
            format!("{label:<10}").fg(theme.dim),
            value.to_owned().fg(tone.color(theme)),
        ],
    )
}

fn line(app: &opentui::App, _theme: &Theme, spans: Vec<Span<'static>>) -> Text {
    Text::new(app, spans)
        .truncate(true)
        .wrap(WrapMode::None)
        .height(1)
}

fn ratio(part: u64, total: u64) -> Option<f64> {
    (total > 0).then(|| (part as f64 / total as f64).clamp(0.0, 1.0))
}

fn short_id(value: &str) -> String {
    let mut chars = value.chars();
    let prefix: String = chars.by_ref().take(8).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push('\u{2009}');
        }
        out.push(ch);
    }
    out
}

fn duration(ms: u64) -> String {
    let total_seconds = ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratios_clamp_and_handle_zero() {
        assert_eq!(ratio(0, 0), None);
        assert_eq!(ratio(5, 10), Some(0.5));
        assert_eq!(ratio(15, 10), Some(1.0));
    }

    #[test]
    fn short_ids_are_bounded() {
        assert_eq!(short_id("abcd"), "abcd");
        assert_eq!(short_id("abcdefghijkl"), "abcdefgh…");
    }

    #[test]
    fn durations_are_compact() {
        assert_eq!(duration(4_500), "4s");
        assert_eq!(duration(65_000), "1m 05s");
        assert_eq!(duration(3_725_000), "1h 02m");
    }
}
