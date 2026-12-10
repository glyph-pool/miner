//! Payouts page: the pool-issued epoch credit and the ledger's freshness.
//!
//! Read-only by construction: the miner renders credit the pool sends and never
//! constructs payouts, holds a wallet balance, or touches key material.

use opentui::prelude::*;

use crate::icons;
use crate::pages::{ConnectionKind, Page, PageCtx, PageId, Tone};
use crate::theme::Theme;
use crate::widgets::{Gauge, StatCard, gauge, page_title, rule, stat_card};

#[derive(Default)]
pub struct PayoutsPage;

impl Page for PayoutsPage {
    fn id(&self) -> PageId {
        PageId::Payouts
    }

    fn render(&mut self, cx: &PageCtx<'_>, body: &View) {
        let app = cx.app;
        let theme = cx.theme;
        let state = cx.state;

        body.add(&page_title(app, theme, cx.width, "PAYOUTS", "epoch credit"));
        body.add(&rule(app, theme, cx.width));

        // ---- epoch --------------------------------------------------------
        match state.epoch.as_ref() {
            Some(epoch) => {
                let progress = epoch_progress(epoch.starts_at, epoch.ends_at, state.updated_at);
                body.add(&line(
                    app,
                    theme,
                    vec![
                        format!(" {} ", icons::CLOCK).fg(theme.accent),
                        format!("epoch {}", epoch.epoch).fg(theme.fg),
                        format!("  · {} phase", epoch.phase).fg(theme.muted),
                        format!("  · {} left", remaining(epoch.ends_at, state.updated_at))
                            .fg(theme.dim),
                    ],
                ));
                body.add(&View::new(app).height(1).child(&gauge(
                    app,
                    theme,
                    Gauge::new(
                        format!("epoch {} window", epoch.epoch),
                        progress,
                        if progress.is_some_and(|value| value >= 0.9) {
                            Tone::Warning
                        } else {
                            Tone::Accent
                        },
                    ),
                )));
            }
            None => {
                body.add(&empty_line(
                    app,
                    theme,
                    "no epoch yet · the pool assigns the credit window after the handshake",
                ));
            }
        }

        body.add(&rule(app, theme, cx.width));

        // ---- credit -------------------------------------------------------
        match state.credit.as_ref() {
            Some(credit) => {
                let accepted = format_count(credit.accepted_shares);
                if cx.height >= 24 {
                    body.add(
                        &View::new(app)
                            .row()
                            .gap(1)
                            .child(&stat_card(
                                app,
                                theme,
                                &StatCard {
                                    icon: icons::CHECK,
                                    label: "ACCEPTED SHARES".to_owned(),
                                    value: accepted,
                                    detail: Some(format!("epoch {}", credit.epoch)),
                                    tone: Tone::Success,
                                    spark: None,
                                },
                            ))
                            .child(&stat_card(
                                app,
                                theme,
                                &StatCard {
                                    icon: icons::CLOCK,
                                    label: "PENDING SCORE".to_owned(),
                                    value: credit.pending_score.clone(),
                                    detail: Some("awaiting final verdicts".to_owned()),
                                    tone: Tone::Warning,
                                    spark: None,
                                },
                            ))
                            .child(&stat_card(
                                app,
                                theme,
                                &StatCard {
                                    icon: icons::PAYOUTS,
                                    label: "CREDITED SCORE".to_owned(),
                                    value: credit.credited_score.clone(),
                                    detail: Some(format!("unit {} · credited", credit.unit)),
                                    tone: Tone::Accent,
                                    spark: None,
                                },
                            )),
                    );
                }
                body.add(&line(
                    app,
                    theme,
                    vec![
                        format!(" {:<10}", "credit").fg(theme.dim),
                        format!("epoch {}", credit.epoch).fg(theme.fg),
                        format!(
                            "  · {} accepted shares",
                            format_count(credit.accepted_shares)
                        )
                        .fg(theme.muted),
                        format!("  · pending {}", credit.pending_score).fg(theme.warning),
                        format!("  · credited {}", credit.credited_score).fg(theme.success),
                    ],
                ));
            }
            None => {
                body.add(&line(
                    app,
                    theme,
                    vec![
                        format!(" {:<10}", "credit").fg(theme.dim),
                        "awaiting the pool's credit message".fg(theme.muted),
                    ],
                ));
                body.add(&empty_line(
                    app,
                    theme,
                    "credit appears only after the pool accepts a share for the current epoch",
                ));
            }
        }

        // ---- session ledger ----------------------------------------------
        body.add(&rule(app, theme, cx.width));
        let (ledger, tone) = ledger_state(cx);
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {} ", icons::DOT).fg(tone.color(theme)),
                "ledger  ".fg(theme.dim),
                ledger.fg(tone.color(theme)),
            ],
        ));
        let updated = if state.updated_at == 0 {
            "—".to_owned()
        } else {
            format!("{}", state.updated_at / 1000)
        };
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {:<10}", "").fg(theme.dim),
                format!(
                    "connection {} · last update {updated} (unix s)",
                    state.connection.label()
                )
                .fg(theme.muted),
            ],
        ));
        if let Some(epoch) = state.epoch.as_ref() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {:<10}", "").fg(theme.dim),
                    format!(
                        "window {} → {} (unix s)",
                        epoch.starts_at / 1000,
                        epoch.ends_at / 1000
                    )
                    .fg(theme.dim),
                ],
            ));
        }

        body.add(&line(
            app,
            theme,
            vec![
                format!(" {:<10}", "session").fg(theme.dim),
                format!(
                    "submitted {}  accepted {}  rejected {}  pending {}  inflight {}",
                    format_count(state.shares.submitted),
                    format_count(state.shares.accepted),
                    format_count(state.shares.rejected),
                    format_count(state.shares.provider_pending),
                    format_count(state.shares.inflight),
                )
                .fg(theme.fg),
            ],
        ));
        if state.shares.duplicates > 0 || state.shares.stale > 0 {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {:<10}", "").fg(theme.dim),
                    format!(
                        "stale {} · duplicates {}",
                        format_count(state.shares.stale),
                        format_count(state.shares.duplicates)
                    )
                    .fg(theme.dim),
                ],
            ));
        }

        let credited: Vec<_> = state
            .shares
            .verdicts
            .iter()
            .filter(|row| row.final_ && row.credit.is_some())
            .take(4)
            .collect();
        if !credited.is_empty() && cx.height >= 30 {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {:<10}", "credits").fg(theme.dim),
                    "recent final verdicts".fg(theme.muted),
                ],
            ));
            for row in credited {
                body.add(&line(
                    app,
                    theme,
                    vec![
                        format!("   {:<8}", short_id(&row.share_id)).fg(theme.dim),
                        format!("{:<14}", row.status).fg(theme.fg),
                        row.credit
                            .as_deref()
                            .unwrap_or("—")
                            .to_owned()
                            .fg(theme.accent),
                        row.reason
                            .as_deref()
                            .map(|reason| format!("  · {reason}").fg(theme.warning))
                            .unwrap_or_else(|| Span::raw("")),
                    ],
                ));
            }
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

        // ---- invariants ---------------------------------------------------
        body.add(&rule(app, theme, cx.width));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {} ", icons::INFO).fg(theme.dim),
                "read-only · credit and scores are pool-issued".fg(theme.muted),
            ],
        ));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {:<10}", "").fg(theme.dim),
                "this device holds no wallet, private key, or payout authority".fg(theme.dim),
            ],
        ));
        body.add(&line(
            app,
            theme,
            vec![
                format!(" {:<10}", "").fg(theme.dim),
                "pool-issued decimals · r refresh · no payout is ever constructed".fg(theme.dim),
            ],
        ));
    }
}

fn ledger_state(cx: &PageCtx<'_>) -> (String, Tone) {
    let state = cx.state;
    if let Some(credit) = state.credit.as_ref() {
        return (
            format!(
                "credited · epoch {} · {} accepted · score {}",
                credit.epoch,
                format_count(credit.accepted_shares),
                credit.credited_score
            ),
            Tone::Success,
        );
    }
    match state.connection {
        ConnectionKind::Ready => (
            "synced · no credit for this epoch yet".to_owned(),
            Tone::Muted,
        ),
        ConnectionKind::Connecting | ConnectionKind::Handshaking => (
            "syncing · the ledger opens after the handshake".to_owned(),
            Tone::Accent,
        ),
        ConnectionKind::Unassigned => (
            "unassigned · the pool has not issued work to this rig".to_owned(),
            Tone::Warning,
        ),
        ConnectionKind::Degraded => (
            "degraded · no fresh credit while the session recovers".to_owned(),
            Tone::Warning,
        ),
        ConnectionKind::Closed => (
            "stale · session closed; last credit is retained".to_owned(),
            Tone::Warning,
        ),
        ConnectionKind::Unknown => ("unavailable · no session yet".to_owned(), Tone::Dim),
    }
}

fn epoch_progress(starts_at: u64, ends_at: u64, now: u64) -> Option<f64> {
    if ends_at <= starts_at || now == 0 {
        return None;
    }
    Some(((now.saturating_sub(starts_at) as f64) / ((ends_at - starts_at) as f64)).clamp(0.0, 1.0))
}

fn remaining(ends_at: u64, now: u64) -> String {
    if now == 0 || ends_at == 0 {
        return "—".to_owned();
    }
    if ends_at <= now {
        return "closed".to_owned();
    }
    let seconds = (ends_at - now) / 1000;
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else {
        format!("{minutes}m {secs:02}s")
    }
}

fn empty_line(app: &opentui::App, theme: &Theme, text: &str) -> Text {
    line(
        app,
        theme,
        vec![
            format!(" {} ", icons::ELLIPSIS).fg(theme.dim),
            text.to_owned().fg(theme.dim),
        ],
    )
}

fn line(app: &opentui::App, _theme: &Theme, spans: Vec<Span<'static>>) -> Text {
    Text::new(app, spans)
        .truncate(true)
        .wrap(WrapMode::None)
        .height(1)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_clamped_and_needs_time() {
        assert_eq!(epoch_progress(0, 0, 1), None);
        assert_eq!(epoch_progress(100, 200, 0), None);
        assert_eq!(epoch_progress(100, 200, 150), Some(0.5));
        assert_eq!(epoch_progress(100, 200, 300), Some(1.0));
        assert_eq!(epoch_progress(100, 200, 50), Some(0.0));
    }

    #[test]
    fn remaining_is_compact() {
        assert_eq!(remaining(1_000, 10_000), "closed");
        assert_eq!(remaining(10_000, 1_000), "0m 09s");
        assert_eq!(remaining(0, 1_000), "—");
        assert_eq!(remaining(100_000, 40_000), "1m 00s");
        assert_eq!(remaining(3_700_000, 1_000), "1h 01m");
    }

    #[test]
    fn counts_use_thin_spaces() {
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1\u{2009}000");
        assert_eq!(format_count(1_234_567), "1\u{2009}234\u{2009}567");
    }
}
