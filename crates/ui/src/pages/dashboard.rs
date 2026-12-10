//! Dashboard: live stat cards, sparklines, epoch and deadline progress, share
//! counters, connection/scorer state, and the newest pool verdicts.
//!
//! Every value comes from the latest [`UiState`] snapshot; history only records
//! values the pool or scorer actually reported. Nothing is projected.

use std::time::{SystemTime, UNIX_EPOCH};

use opentui::prelude::*;

use crate::icons;
use crate::pages::{Page, PageCtx, PageId, RunState, ScorerState, Tone};
use crate::theme::Theme;
use crate::widgets::{
    Cell, Gauge, Sparkline, StatCard, Table, gauge, page_title, rule, sparkline, stat_card, table,
};

const HISTORY_LEN: usize = 48;

#[derive(Default)]
pub struct DashboardPage {
    hashrate_history: Vec<f64>,
    rate_history: Vec<f64>,
    last_updated: u64,
}

impl Page for DashboardPage {
    fn id(&self) -> PageId {
        PageId::Dashboard
    }

    fn render(&mut self, cx: &PageCtx<'_>, body: &View) {
        let app = cx.app;
        let theme = cx.theme;
        let state = cx.state;
        self.sample(state);

        let now = now_ms();
        let updated = if state.updated_at == 0 {
            "updated —".to_owned()
        } else {
            format!("updated {}", clock(state.updated_at))
        };
        body.add(&page_title(app, theme, cx.width, "DASHBOARD", &updated));
        body.add(&rule(app, theme, cx.width));

        // ---- stat cards ---------------------------------------------------
        let endpoint = state
            .endpoint
            .as_deref()
            .unwrap_or(cx.config.api_url.as_str());
        let hashrate_value = state
            .hashrate
            .as_ref()
            .map(|hashrate| format!("{} H/s", hashrate.hashes_per_second))
            .unwrap_or_else(|| "—".to_owned());
        let hashrate_detail = state.hashrate.as_ref().map(|hashrate| {
            format!(
                "pool report · {} ms window",
                format_count(hashrate.window_ms)
            )
        });
        let shares_detail = format!(
            "{} submitted · {} rejected · {} pending",
            format_count(state.shares.submitted),
            format_count(state.shares.rejected),
            format_count(state.shares.provider_pending),
        );
        let scorer_detail_text = scorer_detail(state);
        let card_spark = (self.hashrate_history.len() > 1).then(|| self.hashrate_history.clone());
        let wide = cx.width >= 76;
        let card_count = if wide { 4 } else { 3 };
        let card_width = cx
            .width
            .saturating_sub(card_count - 1)
            .saturating_div(card_count)
            .max(16);

        let cards = View::new(app).row().gap(1);
        cards.add(
            &stat_card(
                app,
                theme,
                &StatCard {
                    icon: icons::DOT,
                    label: "ASSIGNMENT".to_owned(),
                    value: state.connection.label().to_owned(),
                    detail: Some(endpoint.to_owned()),
                    tone: state.connection.tone(),
                    spark: None,
                },
            )
            .width(card_width),
        );
        cards.add(
            &stat_card(
                app,
                theme,
                &StatCard {
                    icon: icons::SPARK_FULL,
                    label: "HASHRATE".to_owned(),
                    value: hashrate_value,
                    detail: hashrate_detail,
                    tone: if state.hashrate.is_some() {
                        Tone::Accent
                    } else {
                        Tone::Muted
                    },
                    spark: card_spark,
                },
            )
            .width(card_width),
        );
        if wide {
            cards.add(
                &stat_card(
                    app,
                    theme,
                    &StatCard {
                        icon: icons::PAYOUTS,
                        label: "SHARES".to_owned(),
                        value: format_count(state.shares.accepted),
                        detail: Some(shares_detail),
                        tone: if state.shares.rejected > 0 {
                            Tone::Warning
                        } else {
                            Tone::Success
                        },
                        spark: None,
                    },
                )
                .width(card_width),
            );
        }
        cards.add(
            &stat_card(
                app,
                theme,
                &StatCard {
                    icon: icons::SPARK_EMPTY,
                    label: "SCORER".to_owned(),
                    value: format!(
                        "{} · {}",
                        if state.device.is_empty() {
                            "cpu"
                        } else {
                            state.device.as_str()
                        },
                        scorer_label(state.scorer.state)
                    ),
                    detail: Some(scorer_detail_text),
                    tone: scorer_tone(state.scorer.state),
                    spark: None,
                },
            )
            .width(card_width),
        );
        body.add(&cards);

        // ---- progress -----------------------------------------------------
        body.add(&rule(app, theme, cx.width));
        body.add(&gauge(app, theme, epoch_gauge(state, now)));
        body.add(&gauge(app, theme, deadline_gauge(state, now)));
        if cx.height >= 38 {
            body.add(&gauge(app, theme, score_gauge(state)));
        }
        if self.rate_history.len() > 1 {
            body.add(
                &View::new(app)
                    .row()
                    .gap(1)
                    .height(1)
                    .child(&row_label(app, theme, icons::MINING, "attempts/s"))
                    .child(&sparkline(
                        app,
                        theme,
                        Sparkline::new(self.rate_history.clone(), None, Tone::Normal),
                    )),
            );
        }

        // ---- identity and live state --------------------------------------
        body.add(&rule(app, theme, cx.width));
        let rig = state.rig_masked.as_deref().unwrap_or("not configured");
        body.add(&key_line(
            app,
            theme,
            icons::WORKERS,
            "rig",
            rig,
            if state.rig_configured {
                Tone::Normal
            } else {
                Tone::Warning
            },
            Some(&format!("  assignment {}", state.connection.label())),
        ));
        if cx.height >= 30 {
            body.add(&key_line(
                app,
                theme,
                icons::INFO,
                "credential",
                &credential_text(cx),
                Tone::Muted,
                Some(&format!("  api {}", cx.config.api_url)),
            ));
            let epoch_text = match &state.epoch {
                Some(epoch) => format!("{} / {}", epoch.epoch, epoch.phase),
                None => "—".to_owned(),
            };
            body.add(&key_line(
                app,
                theme,
                icons::CLOCK,
                "epoch",
                &epoch_text,
                Tone::Normal,
                None,
            ));
        }
        let job_text = match &state.job {
            Some(job) => format!(
                "{}  deadline {}",
                job.job_id,
                deadline_text(job.deadline, now)
            ),
            None => "awaiting assignment".to_owned(),
        };
        body.add(&key_line(
            app,
            theme,
            icons::MINING,
            "job",
            &job_text,
            Tone::Normal,
            None,
        ));
        if let Some(job) = &state.job {
            let anchor = format!(
                "{}  parent shift {}  ann {} bytes",
                job.anchor_tick,
                job.parent_shift
                    .map(|shift| shift.to_string())
                    .unwrap_or_else(|| "—".to_owned()),
                format_count(job.parent_ann_bytes as u64),
            );
            body.add(&key_line(
                app,
                theme,
                icons::ANN,
                "anchor",
                &anchor,
                Tone::Muted,
                None,
            ));
        }
        body.add(&key_line(
            app,
            theme,
            icons::CHECK,
            "task",
            &artifact_label(state),
            artifact_tone(state.artifact.state),
            Some(&format!("  scorer {}", scorer_detail(state))),
        ));
        let share_line = if cx.height >= 30 {
            format!(
                "accepted {} · provider-pending {} · duplicate {} · rejected {} · dropped {}",
                format_count(state.shares.accepted),
                format_count(state.shares.provider_pending),
                format_count(state.shares.duplicates),
                format_count(state.shares.rejected),
                format_count(state.shares.dropped),
            )
        } else {
            compact_share_line(state)
        };
        body.add(&key_line(
            app,
            theme,
            icons::CHECK,
            "shares",
            &share_line,
            if state.shares.rejected > 0 {
                Tone::Warning
            } else {
                Tone::Success
            },
            None,
        ));
        let worker = format!(
            "{}  attempts {}  {}  candidates {}  hashrate {}",
            run_label(state.worker.state),
            format_count(state.worker.attempts),
            rate_text(state.worker.attempts_per_second),
            format_count(state.worker.candidates),
            state
                .hashrate
                .as_ref()
                .map(|hashrate| format!("{} H/s", hashrate.hashes_per_second))
                .unwrap_or_else(|| "—".to_owned()),
        );
        if cx.height >= 30 {
            body.add(&key_line(
                app,
                theme,
                icons::MINING,
                "worker",
                &worker,
                run_tone(state.worker.state),
                None,
            ));
        }
        let best = state
            .worker
            .best
            .as_ref()
            .map(|best| {
                format!(
                    "error {} · shift {}/168 · nonce {} · {}",
                    best.score,
                    best.shift,
                    short(&best.nonce, 12),
                    best.parent_error
                        .map(|error| format!("parent error {error}"))
                        .unwrap_or_else(|| "parent unrated".to_owned()),
                )
            })
            .unwrap_or_else(|| "—".to_owned());
        if cx.height >= 30 {
            body.add(&key_line(
                app,
                theme,
                icons::GAUGE_FULL,
                "local best",
                &best,
                Tone::Normal,
                None,
            ));
        }

        if cx.height >= 38 {
            let credit = state
                .credit
                .as_ref()
                .map(|credit| {
                    format!(
                        "{} credited · {} pending · {} accepted {}",
                        credit.credited_score,
                        credit.pending_score,
                        format_count(credit.accepted_shares),
                        credit.unit,
                    )
                })
                .unwrap_or_else(|| "—".to_owned());
            body.add(&key_line(
                app,
                theme,
                icons::PAYOUTS,
                "credit",
                &credit,
                Tone::Normal,
                None,
            ));
            let session = format!(
                "{}  uptime {}  rtt {}  inflight {}/{}  queued {}",
                state
                    .session_id
                    .as_deref()
                    .map(|id| short(id, 12))
                    .unwrap_or_else(|| "—".to_owned()),
                state
                    .connected_since
                    .map(|since| duration_text(now.saturating_sub(since)))
                    .unwrap_or_else(|| "—".to_owned()),
                state
                    .rtt_ms
                    .map(|rtt| format!("{}ms", rtt.round() as i64))
                    .unwrap_or_else(|| "—".to_owned()),
                format_count(state.shares.inflight),
                format_count(state.shares.queued.saturating_add(state.shares.inflight)),
                format_count(state.shares.queued),
            );
            body.add(&key_line(
                app,
                theme,
                icons::DOT,
                "session",
                &session,
                Tone::Muted,
                None,
            ));
        }

        // ---- verdicts -----------------------------------------------------
        if cx.height >= 30 {
            body.add(&rule(app, theme, cx.width));
            let rows: Vec<Vec<Cell>> = state
                .shares
                .verdicts
                .iter()
                .take(5)
                .map(|verdict| {
                    let tone = verdict_tone(&verdict.status, verdict.final_);
                    vec![
                        Cell::new(clock(verdict.at), Tone::Muted),
                        Cell::new(short(&verdict.share_id, 10), Tone::Normal),
                        Cell::new(verdict.stage.clone(), Tone::Muted),
                        Cell::new(verdict.status.clone(), tone),
                        Cell::new(
                            verdict.reason.clone().unwrap_or_else(|| {
                                if verdict.final_ {
                                    "final".to_owned()
                                } else {
                                    "provisional".to_owned()
                                }
                            }),
                            Tone::Muted,
                        ),
                        Cell::new(
                            verdict.score.clone().unwrap_or_else(|| "—".to_owned()),
                            Tone::Normal,
                        ),
                    ]
                })
                .collect();
            if rows.is_empty() {
                body.add(&line(
                    app,
                    theme,
                    vec![
                        format!("  {:<11}", "verdicts").fg(theme.dim),
                        "no verdicts in this session; values are never synthesized".fg(theme.muted),
                    ],
                ));
            } else {
                body.add(&table(
                    app,
                    theme,
                    &Table {
                        headers: vec!["time", "share", "stage", "status", "reason", "score"],
                        widths: table_widths(cx.width),
                        rows,
                    },
                ));
            }
        }

        // ---- footer -------------------------------------------------------
        body.add(&rule(app, theme, cx.width));
        if let Some(error) = state.errors.first() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {} ", icons::WARN).fg(theme.error),
                    format!("{}  {}", error.code, error.message).fg(theme.error),
                ],
            ));
        } else if state.connection.is_ready() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {} ", icons::INFO).fg(theme.dim),
                    "values are as received from the pool and scorer; no projected earnings"
                        .fg(theme.muted),
                ],
            ));
        } else {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {} ", icons::WARN).fg(theme.warning),
                    format!(
                        "{} · {}",
                        state.connection.label(),
                        if state.reconnecting {
                            "reconnecting"
                        } else {
                            "waiting for the pool"
                        }
                    )
                    .fg(theme.warning),
                ],
            ));
        }
    }
}

impl DashboardPage {
    fn sample(&mut self, state: &crate::pages::UiState) {
        if state.updated_at != 0 && state.updated_at == self.last_updated {
            return;
        }
        self.last_updated = state.updated_at;
        if let Some(hashrate) = &state.hashrate
            && let Ok(value) = hashrate.hashes_per_second.parse::<f64>()
        {
            push_capped(&mut self.hashrate_history, value);
        }
        if let Some(rate) = state.worker.attempts_per_second
            && rate.is_finite()
        {
            push_capped(&mut self.rate_history, rate.max(0.0));
        }
    }
}

fn push_capped(values: &mut Vec<f64>, value: f64) {
    if values.len() >= HISTORY_LEN {
        values.remove(0);
    }
    values.push(value);
}

fn epoch_gauge(state: &crate::pages::UiState, now: u64) -> Gauge {
    let Some(epoch) = &state.epoch else {
        return Gauge::new("epoch —".to_owned(), None, Tone::Muted);
    };
    let total = epoch.ends_at.saturating_sub(epoch.starts_at);
    let elapsed = now.saturating_sub(epoch.starts_at).min(total);
    let ratio = (total > 0).then(|| elapsed as f64 / total as f64);
    Gauge::new(
        format!(
            "epoch {} · {}{}",
            epoch.epoch,
            epoch.phase,
            ratio
                .map(|ratio| format!(" · {:.0}%", ratio * 100.0))
                .unwrap_or_else(|| " · progress unknown".to_owned())
        ),
        ratio,
        Tone::Accent,
    )
}

fn deadline_gauge(state: &crate::pages::UiState, now: u64) -> Gauge {
    let Some(job) = &state.job else {
        return Gauge::new("deadline —".to_owned(), None, Tone::Muted);
    };
    let total = job.deadline.saturating_sub(job.issued_at);
    let elapsed = now.saturating_sub(job.issued_at).min(total);
    let ratio = (total > 0).then(|| elapsed as f64 / total as f64);
    let remaining = job.deadline.saturating_sub(now);
    let tone = if job.deadline <= now {
        Tone::Error
    } else if remaining <= 30_000 {
        Tone::Warning
    } else {
        Tone::Success
    };
    Gauge::new(
        format!(
            "job deadline · {} · {}{}",
            clock(job.deadline),
            if job.deadline <= now {
                "passed".to_owned()
            } else {
                format!("{}s left", remaining.div_ceil(1000))
            },
            ratio
                .map(|ratio| format!(" · {:.0}%", ratio * 100.0))
                .unwrap_or_else(|| " · progress unknown".to_owned())
        ),
        ratio,
        tone,
    )
}

fn score_gauge(state: &crate::pages::UiState) -> Gauge {
    let Some(best) = &state.worker.best else {
        return Gauge::new("local best error —".to_owned(), None, Tone::Muted);
    };
    let Some(job) = &state.job else {
        return Gauge::new(
            format!("local best error {}", best.score),
            None,
            Tone::Muted,
        );
    };
    let threshold = job
        .pool_threshold
        .parse::<f64>()
        .ok()
        .filter(|value| *value > 0.0);
    match threshold {
        Some(threshold) => {
            let ratio = (1.0 - f64::from(best.score) / threshold).clamp(0.0, 1.0);
            Gauge::new(
                format!(
                    "local best error {} · pool max {} · shift {}/168",
                    best.score, job.pool_threshold, best.shift
                ),
                Some(ratio),
                if f64::from(best.score) <= threshold {
                    Tone::Success
                } else {
                    Tone::Warning
                },
            )
        }
        None => Gauge::new(
            format!("local best error {} · shift {}/168", best.score, best.shift),
            None,
            Tone::Normal,
        ),
    }
}

fn scorer_detail(state: &crate::pages::UiState) -> String {
    let scorer = &state.scorer;
    match scorer.state {
        ScorerState::Ready => {
            let mut detail = scorer.backend.clone().unwrap_or_else(|| "ready".to_owned());
            if let Some(abi) = scorer.abi {
                detail.push_str(&format!(" · ABI {abi}"));
            }
            if let Some(version) = &scorer.version {
                detail.push_str(&format!(" · v{version}"));
            }
            detail
        }
        ScorerState::Unavailable => format!(
            "unavailable · {}",
            scorer.error.as_deref().unwrap_or("scorer.unavailable")
        ),
        ScorerState::Loading => "loading shared library".to_owned(),
        ScorerState::Idle => "library not started".to_owned(),
    }
}

fn scorer_label(state: ScorerState) -> &'static str {
    match state {
        ScorerState::Idle => "idle",
        ScorerState::Loading => "loading",
        ScorerState::Ready => "ready",
        ScorerState::Unavailable => "unavailable",
    }
}

fn scorer_tone(state: ScorerState) -> Tone {
    match state {
        ScorerState::Ready => Tone::Success,
        ScorerState::Loading => Tone::Accent,
        ScorerState::Unavailable => Tone::Error,
        ScorerState::Idle => Tone::Muted,
    }
}

fn run_label(state: RunState) -> &'static str {
    match state {
        RunState::Idle => "idle",
        RunState::Starting => "starting",
        RunState::Running => "running",
        RunState::Paused => "paused",
        RunState::Stopped => "stopped",
        RunState::Error => "error",
    }
}

fn run_tone(state: RunState) -> Tone {
    match state {
        RunState::Running => Tone::Success,
        RunState::Starting => Tone::Accent,
        RunState::Paused => Tone::Warning,
        RunState::Error => Tone::Error,
        RunState::Idle | RunState::Stopped => Tone::Muted,
    }
}

fn artifact_label(state: &crate::pages::UiState) -> String {
    match state.artifact.state {
        crate::pages::ArtifactState::Verified => format!(
            "verified{} · {} targets",
            if state.artifact.from_cache {
                " · cached"
            } else {
                ""
            },
            state
                .artifact
                .targets
                .map(|targets| targets.to_string())
                .unwrap_or_else(|| "?".to_owned())
        ),
        crate::pages::ArtifactState::Fetching => "fetching".to_owned(),
        crate::pages::ArtifactState::Error => format!(
            "error · {}",
            state.artifact.error.as_deref().unwrap_or("artifact.error")
        ),
        crate::pages::ArtifactState::None => "—".to_owned(),
    }
}

fn artifact_tone(state: crate::pages::ArtifactState) -> Tone {
    match state {
        crate::pages::ArtifactState::Verified => Tone::Success,
        crate::pages::ArtifactState::Fetching => Tone::Accent,
        crate::pages::ArtifactState::Error => Tone::Error,
        crate::pages::ArtifactState::None => Tone::Muted,
    }
}

fn compact_share_line(state: &crate::pages::UiState) -> String {
    format!(
        "accepted {} · rejected {} · pending {}",
        format_count(state.shares.accepted),
        format_count(state.shares.rejected),
        format_count(state.shares.provider_pending),
    )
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
        "none" | "" => "not configured".to_owned(),
        other => other.to_owned(),
    }
}

fn verdict_tone(status: &str, final_: bool) -> Tone {
    let status = status.to_ascii_lowercase();
    if status.contains("accept") || status == "credited" || status.contains("valid") {
        Tone::Success
    } else if status.contains("reject") || status.contains("invalid") || status.contains("error") {
        Tone::Error
    } else if status.contains("stale") || status.contains("duplicate") {
        Tone::Warning
    } else if final_ {
        Tone::Normal
    } else {
        Tone::Accent
    }
}

fn row_label(app: &opentui::App, theme: &Theme, icon: &'static str, label: &str) -> Text {
    Text::new(
        app,
        vec![
            format!(" {icon} ").fg(theme.accent),
            format!("{label:<18}").fg(theme.dim),
        ],
    )
    .truncate(true)
    .wrap(WrapMode::None)
    .height(1)
    .width(22)
}

fn key_line(
    app: &opentui::App,
    theme: &Theme,
    icon: &'static str,
    label: &str,
    value: &str,
    tone: Tone,
    suffix: Option<&str>,
) -> Text {
    let mut spans = vec![
        format!(" {icon} ").fg(tone_color(theme, tone)),
        format!("{label:<11}").fg(theme.dim),
        value.to_owned().fg(tone_color(theme, tone)),
    ];
    if let Some(suffix) = suffix {
        spans.push(suffix.to_owned().fg(theme.muted));
    }
    line(app, theme, spans)
}

fn line(app: &opentui::App, _theme: &Theme, spans: Vec<Span<'static>>) -> Text {
    Text::new(app, spans)
        .truncate(true)
        .wrap(WrapMode::None)
        .height(1)
}

fn tone_color(theme: &Theme, tone: Tone) -> Color {
    match tone {
        Tone::Normal => theme.fg,
        Tone::Muted => theme.muted,
        Tone::Dim => theme.dim,
        Tone::Accent => theme.accent,
        Tone::Success => theme.success,
        Tone::Warning => theme.warning,
        Tone::Error => theme.error,
    }
}

fn table_widths(width: u16) -> Vec<u16> {
    let width = width.saturating_sub(8);
    vec![8, 10, 9, width.saturating_sub(57).max(8), 14, 8]
}

fn clock(ms: u64) -> String {
    let secs = (ms / 1000) % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn duration_text(ms: u64) -> String {
    let total = ms / 1000;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else {
        format!("{minutes}m{seconds:02}s")
    }
}

fn deadline_text(deadline: u64, now: u64) -> String {
    if deadline == 0 {
        return "—".to_owned();
    }
    if deadline <= now {
        return format!("{} (passed)", clock(deadline));
    }
    format!("{} ({}s)", clock(deadline), (deadline - now).div_ceil(1000))
}

fn rate_text(rate: Option<f64>) -> String {
    match rate {
        Some(rate) if rate.is_finite() => format!("{rate:.1}/s"),
        _ => "rate —".to_owned(),
    }
}

fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn short(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_owned()
    } else {
        let head: String = value.chars().take(max).collect();
        format!("{head}…")
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UiConfig;
    use crate::pages::{BestInfo, ConnectionKind, HashrateInfo, JobInfo, ScorerInfo, UiState};
    use opentui::testing::TestApp;

    fn render(width: u16, height: u16, state: &UiState) -> String {
        let harness = TestApp::new(width, height + 6);
        let app = harness.app();
        let theme = Theme::dark();
        let config = UiConfig::default();
        let body = View::new(app).column().width(width).height(height);
        app.root().add(&body);
        let ctx = PageCtx {
            app,
            theme: &theme,
            width,
            height,
            page: PageId::Dashboard,
            state,
            config: &config,
            commands: None,
        };
        DashboardPage::default().render(&ctx, &body);
        harness.render().text()
    }

    #[test]
    fn empty_state_renders_unknown_cards_and_gauges() {
        let text = render(60, 18, &UiState::default());
        assert!(text.contains("DASHBOARD"), "{text}");
        assert!(text.contains("unknown"), "{text}");
        assert!(text.contains("epoch —"), "{text}");
        assert!(text.contains("awaiting assignment"), "{text}");
    }

    #[test]
    fn ready_state_renders_live_metrics_without_projection() {
        let mut state = UiState::default();
        state.connection = ConnectionKind::Ready;
        state.rig_configured = true;
        state.rig_masked = Some("abcd…wxyz".to_owned());
        state.job = Some(JobInfo {
            job_id: "job-02".to_owned(),
            pool_threshold: "2048".to_owned(),
            parent_shift: Some(9),
            ..JobInfo::default()
        });
        state.scorer = ScorerInfo {
            state: ScorerState::Ready,
            backend: Some("cpu".to_owned()),
            device: "cpu".to_owned(),
            abi: Some(1),
            version: Some("0.2.1".to_owned()),
            ..ScorerInfo::default()
        };
        state.worker.best = Some(BestInfo {
            score: 512,
            shift: 8,
            nonce: "abcdef".to_owned(),
            parent_error: None,
        });
        state.hashrate = Some(HashrateInfo {
            hashes_per_second: "999".to_owned(),
            window_ms: 1_000,
        });
        state.ann.ann_bytes = 34_816;
        let text = render(80, 30, &state);
        assert!(text.contains("* live"), "{text}");
        assert!(text.contains("999 H/s"), "{text}");
        assert!(text.contains("job-02"), "{text}");
        assert!(text.contains("local best error 512"), "{text}");
        assert!(text.contains("no projected earnings"), "{text}");
    }
}
