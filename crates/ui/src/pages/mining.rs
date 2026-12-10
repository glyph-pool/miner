//! Mining: job/task metadata, score progress, hashrate, nonce range, live
//! controls, and the pool verdict table.

use std::time::{SystemTime, UNIX_EPOCH};

use opentui::prelude::*;

use ::mining::MiningCommand;

use crate::icons;
use crate::pages::{ArtifactState, Page, PageCtx, PageId, RunState, ScorerState, Tone};
use crate::theme::Theme;
use crate::widgets::{Cell, Gauge, StatCard, Table, gauge, page_title, rule, stat_card, table};

const HISTORY_LEN: usize = 48;

#[derive(Default)]
pub struct MiningPage {
    rate_history: Vec<f64>,
    last_updated: u64,
}

impl Page for MiningPage {
    fn id(&self) -> PageId {
        PageId::Mining
    }

    fn render(&mut self, cx: &PageCtx<'_>, body: &View) {
        let app = cx.app;
        let theme = cx.theme;
        let state = cx.state;
        self.sample(state);
        let now = now_ms();
        let compact = cx.height < 30;
        let tall = cx.height >= 40;

        let right = if !state.rig_configured {
            "no rig ID".to_owned()
        } else if state.paused {
            "paused by user".to_owned()
        } else {
            state.connection.label().to_owned()
        };
        body.add(&page_title(app, theme, cx.width, "MINING", &right));
        body.add(&rule(app, theme, cx.width));

        // ---- cards --------------------------------------------------------
        let rate = state.worker.attempts_per_second;
        let hashrate = state
            .hashrate
            .as_ref()
            .map(|hashrate| format!("{} H/s", hashrate.hashes_per_second))
            .unwrap_or_else(|| "—".to_owned());
        let best = state.worker.best.as_ref();
        let rate_spark = (self.rate_history.len() > 1).then(|| self.rate_history.clone());
        let wide = !compact && cx.width >= 76;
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
                    icon: icons::MINING,
                    label: "WORKER".to_owned(),
                    value: run_label(state.worker.state).to_owned(),
                    detail: Some(format!(
                        "{} attempts · {}",
                        format_count(state.worker.attempts),
                        rate_text(rate)
                    )),
                    tone: run_tone(state.worker.state),
                    spark: rate_spark,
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
                    value: hashrate,
                    detail: state.hashrate.as_ref().map(|hashrate| {
                        format!("pool report · {} ms", format_count(hashrate.window_ms))
                    }),
                    tone: if state.hashrate.is_some() {
                        Tone::Accent
                    } else {
                        Tone::Muted
                    },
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
                    icon: icons::GAUGE_FULL,
                    label: "LOCAL BEST".to_owned(),
                    value: best
                        .map(|best| format!("error {}", best.score))
                        .unwrap_or_else(|| "—".to_owned()),
                    detail: best.map(|best| {
                        format!(
                            "shift {}/168 · nonce {}",
                            best.shift,
                            short(&best.nonce, 10)
                        )
                    }),
                    tone: best.map(|_| Tone::Normal).unwrap_or(Tone::Muted),
                    spark: None,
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
                        icon: icons::CHECK,
                        label: "SHARES".to_owned(),
                        value: format_count(state.shares.accepted),
                        detail: Some(format!(
                            "{} inflight · {} queued · {} rejected",
                            format_count(state.shares.inflight),
                            format_count(state.shares.queued),
                            format_count(state.shares.rejected)
                        )),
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
        body.add(&cards);

        // ---- progress -----------------------------------------------------
        body.add(&rule(app, theme, cx.width));
        if compact {
            body.add(&gauge(app, theme, score_gauge(state)));
            body.add(&gauge(app, theme, deadline_gauge(state, now)));
        } else {
            body.add(&gauge(app, theme, epoch_gauge(state, now)));
            body.add(&gauge(app, theme, score_gauge(state)));
            body.add(&gauge(app, theme, deadline_gauge(state, now)));
        }

        // ---- task and job metadata ---------------------------------------
        body.add(&rule(app, theme, cx.width));
        if !compact {
            body.add(&key_line(
                app,
                theme,
                icons::WORKERS,
                "rig",
                state.rig_masked.as_deref().unwrap_or("not configured"),
                if state.rig_configured {
                    Tone::Normal
                } else {
                    Tone::Warning
                },
                Some(&format!(
                    "  {}",
                    state
                        .endpoint
                        .as_deref()
                        .unwrap_or(cx.config.api_url.as_str())
                )),
            ));
            let session = format!(
                "{}  offset {}  rtt {}",
                state
                    .session_id
                    .as_deref()
                    .map(|id| short(id, 14))
                    .unwrap_or_else(|| "—".to_owned()),
                state
                    .server_offset_ms
                    .map(|offset| format!("{offset:+.0}ms"))
                    .unwrap_or_else(|| "—".to_owned()),
                state
                    .rtt_ms
                    .map(|rtt| format!("{}ms", rtt.round() as i64))
                    .unwrap_or_else(|| "—".to_owned()),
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

            let epoch_text = match &state.epoch {
                Some(epoch) => format!("epoch {} · {}", epoch.epoch, epoch.phase),
                None => "phase —".to_owned(),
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

        if let Some(job) = &state.job {
            body.add(&key_line(
                app,
                theme,
                icons::MINING,
                "job",
                &format!("{}  max error {}", job.job_id, job.pool_threshold),
                Tone::Normal,
                Some(&format!(
                    "  network {}  issued {}",
                    job.network_threshold,
                    clock(job.issued_at)
                )),
            ));
            let parent = format!(
                "{}/{} · error {} · shift {}/168 · ann {} bytes",
                job.parent_tick,
                job.parent_index,
                job.parent_score,
                job.parent_shift
                    .map(|shift| shift.to_string())
                    .unwrap_or_else(|| "—".to_owned()),
                format_count(job.parent_ann_bytes as u64),
            );
            body.add(&key_line(
                app,
                theme,
                icons::ANN,
                "parent",
                &parent,
                Tone::Muted,
                None,
            ));
            body.add(&key_line(
                app,
                theme,
                icons::ARROW_UP,
                "nonce",
                &format!("{} … {}", job.nonce_min, job.nonce_max),
                Tone::Normal,
                None,
            ));
        } else {
            body.add(&key_line(
                app,
                theme,
                icons::MINING,
                "job",
                "awaiting assignment",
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
            Some(&format!("  scorer {}", scorer_line(state))),
        ));
        if state.artifact.state == ArtifactState::Error
            && let Some(error) = &state.artifact.error
        {
            body.add(&line(
                app,
                theme,
                vec![
                    format!("  {:<11}", "").fg(theme.dim),
                    format!("{} {error}", icons::WARN).fg(theme.error),
                ],
            ));
        }

        // ---- live feed ----------------------------------------------------
        body.add(&rule(app, theme, cx.width));
        if !compact {
            body.add(&key_line(
                app,
                theme,
                icons::MINING,
                "worker",
                &format!(
                    "{}  attempts {}  {}  candidates {}  elapsed {}",
                    run_label(state.worker.state),
                    format_count(state.worker.attempts),
                    rate_text(rate),
                    format_count(state.worker.candidates),
                    duration_text(state.worker.elapsed_ms),
                ),
                run_tone(state.worker.state),
                None,
            ));
            let best_line = state
                .worker
                .best
                .as_ref()
                .map(|best| {
                    format!(
                        "error {} (lower better) · shift {}/168 · nonce {}{}",
                        best.score,
                        best.shift,
                        best.nonce,
                        best.parent_error
                            .map(|error| format!(" · parent error {error}"))
                            .unwrap_or_else(|| " · parent unrated".to_owned()),
                    )
                })
                .unwrap_or_else(|| "—".to_owned());
            body.add(&key_line(
                app,
                theme,
                icons::GAUGE_FULL,
                "local best",
                &best_line,
                Tone::Normal,
                None,
            ));
        }

        let shares = if compact {
            format!(
                "{} accepted · {} rejected · {} dropped",
                format_count(state.shares.accepted),
                format_count(state.shares.rejected),
                format_count(state.shares.dropped),
            )
        } else {
            format!(
                "{} submitted · {} accepted · {} rejected · {} stale · {} duplicate · {} dropped",
                format_count(state.shares.submitted),
                format_count(state.shares.accepted),
                format_count(state.shares.rejected),
                format_count(state.shares.stale),
                format_count(state.shares.duplicates),
                format_count(state.shares.dropped),
            )
        };
        body.add(&key_line(
            app,
            theme,
            icons::CHECK,
            "shares",
            &shares,
            Tone::Normal,
            None,
        ));

        if tall {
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
            let feed = format!(
                "{}  queue {}{}",
                if state.paused {
                    "paused by user"
                } else if state.shares.queue_full {
                    "paused (queue)"
                } else if state.scorer.state == ScorerState::Unavailable
                    || state.worker.state == RunState::Error
                {
                    "paused (scorer)"
                } else {
                    "live"
                },
                format_count(state.shares.queued),
                if state.shares.queue_full {
                    " · backpressure queue full"
                } else {
                    " · backpressure none"
                },
            );
            body.add(&key_line(
                app,
                theme,
                icons::INFO,
                "feed",
                &feed,
                if state.paused {
                    Tone::Warning
                } else {
                    Tone::Normal
                },
                None,
            ));
            if let Some(reason) = &state.worker.stop_reason {
                body.add(&key_line(
                    app,
                    theme,
                    icons::WARN,
                    "stop",
                    reason,
                    Tone::Warning,
                    None,
                ));
            }
        }

        // ---- controls -----------------------------------------------------
        if !compact {
            body.add(&rule(app, theme, cx.width));
        }
        let controls = View::new(app).row().gap(2).height(1);
        controls.add(&control(
            app,
            theme,
            if state.paused { "resume" } else { "pause" },
            if state.paused {
                MiningCommand::Resume
            } else {
                MiningCommand::Pause
            },
            cx.commands,
            Tone::Accent,
        ));
        controls.add(&control(
            app,
            theme,
            "reconnect",
            MiningCommand::Reconnect,
            cx.commands,
            Tone::Normal,
        ));
        controls.add(&control(
            app,
            theme,
            "refresh",
            MiningCommand::Refresh,
            cx.commands,
            Tone::Normal,
        ));
        controls.add(&control(
            app,
            theme,
            "start",
            MiningCommand::Start,
            cx.commands,
            Tone::Success,
        ));
        if !compact {
            controls.add(&line(
                app,
                theme,
                vec![
                    " ".fg(theme.dim),
                    format!("{} ", icons::INFO).fg(theme.dim),
                    "controls act on the live session".fg(theme.dim),
                ],
            ));
        }
        body.add(&controls);

        // ---- verdicts -----------------------------------------------------
        if cx.height >= 32 {
            body.add(&rule(app, theme, cx.width));
            let limit = if tall { 8 } else { 4 };
            let rows: Vec<Vec<Cell>> = state
                .shares
                .verdicts
                .iter()
                .take(limit)
                .map(|verdict| {
                    let tone = verdict_tone(&verdict.status, verdict.final_);
                    vec![
                        Cell::new(clock(verdict.at), Tone::Muted),
                        Cell::new(short(&verdict.share_id, 12), Tone::Normal),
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
                        Cell::new(
                            verdict.credit.clone().unwrap_or_else(|| "—".to_owned()),
                            Tone::Muted,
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
                        "no share has been judged in this session".fg(theme.muted),
                    ],
                ));
            } else {
                body.add(&table(
                    app,
                    theme,
                    &Table {
                        headers: vec![
                            "time", "share", "stage", "status", "reason", "score", "credit",
                        ],
                        widths: table_widths(cx.width),
                        rows,
                    },
                ));
            }
        }

        // ---- footer -------------------------------------------------------
        if !compact {
            body.add(&rule(app, theme, cx.width));
        }
        if let Some(error) = state.errors.first() {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {} ", icons::WARN).fg(theme.error),
                    format!("{}  {}", error.code, error.message).fg(theme.error),
                ],
            ));
        } else {
            body.add(&line(
                app,
                theme,
                vec![
                    format!(" {} ", icons::INFO).fg(theme.dim),
                    "pool and scorer events only; no synthetic metrics".fg(theme.muted),
                ],
            ));
        }
        if state.reconnecting {
            body.add(&line(
                app,
                theme,
                vec![format!(" {} reconnecting", icons::DOT).fg(theme.warning)],
            ));
        }
    }
}

impl MiningPage {
    fn sample(&mut self, state: &crate::pages::UiState) {
        if state.updated_at != 0 && state.updated_at == self.last_updated {
            return;
        }
        self.last_updated = state.updated_at;
        if let Some(rate) = state.worker.attempts_per_second
            && rate.is_finite()
        {
            if self.rate_history.len() >= HISTORY_LEN {
                self.rate_history.remove(0);
            }
            self.rate_history.push(rate.max(0.0));
        }
    }
}

fn control(
    app: &opentui::App,
    theme: &Theme,
    label: &'static str,
    command: MiningCommand,
    commands: Option<&std::sync::mpsc::Sender<MiningCommand>>,
    tone: Tone,
) -> Text {
    let color = tone_color(theme, tone);
    let text = Text::new(
        app,
        vec![
            format!("{} ", icons::PROMPT).fg(color),
            format!("{label} ").fg(color),
        ],
    )
    .truncate(true)
    .wrap(WrapMode::None)
    .height(1)
    .width((label.chars().count() as u16 + 3).max(8));
    if let Some(commands) = commands.cloned() {
        text.on_click(move |_cx, _event| {
            let _ = commands.send(command.clone());
        })
    } else {
        text
    }
}

fn epoch_gauge(state: &crate::pages::UiState, now: u64) -> Gauge {
    let Some(epoch) = &state.epoch else {
        return Gauge::new("phase —".to_owned(), None, Tone::Muted);
    };
    let total = epoch.ends_at.saturating_sub(epoch.starts_at);
    let elapsed = now.saturating_sub(epoch.starts_at).min(total);
    let ratio = (total > 0).then(|| elapsed as f64 / total as f64);
    Gauge::new(
        format!(
            "phase {} · epoch {}{}",
            epoch.phase,
            epoch.epoch,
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
            "deadline {}{}",
            if job.deadline <= now {
                "passed".to_owned()
            } else {
                format!("{}s", remaining.div_ceil(1000))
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
    match job
        .pool_threshold
        .parse::<f64>()
        .ok()
        .filter(|value| *value > 0.0)
    {
        Some(threshold) => {
            let ratio = (1.0 - f64::from(best.score) / threshold).clamp(0.0, 1.0);
            Gauge::new(
                format!(
                    "score error {} · pool max {} · shift {}/168",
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
            format!("score error {} · shift {}/168", best.score, best.shift),
            None,
            Tone::Normal,
        ),
    }
}

fn artifact_label(state: &crate::pages::UiState) -> String {
    match state.artifact.state {
        ArtifactState::Verified => format!(
            "verified{} · {} targets · shiftLimit {}{}",
            if state.artifact.from_cache {
                " · cache"
            } else {
                ""
            },
            state
                .artifact
                .targets
                .map(|targets| targets.to_string())
                .unwrap_or_else(|| "?".to_owned()),
            state
                .artifact
                .shift_limit
                .map(|shift| shift.to_string())
                .unwrap_or_else(|| "?".to_owned()),
            if state.artifact.public_key_available {
                " · public key"
            } else {
                ""
            }
        ),
        ArtifactState::Fetching => "fetching".to_owned(),
        ArtifactState::Error => format!(
            "error · {}",
            state.artifact.error.as_deref().unwrap_or("artifact.error")
        ),
        ArtifactState::None => "—".to_owned(),
    }
}

fn artifact_tone(state: ArtifactState) -> Tone {
    match state {
        ArtifactState::Verified => Tone::Success,
        ArtifactState::Fetching => Tone::Accent,
        ArtifactState::Error => Tone::Error,
        ArtifactState::None => Tone::Muted,
    }
}

fn scorer_line(state: &crate::pages::UiState) -> String {
    let scorer = &state.scorer;
    match scorer.state {
        ScorerState::Ready => {
            let mut line = format!(
                "ready · {}",
                scorer
                    .backend
                    .clone()
                    .unwrap_or_else(|| "backend".to_owned())
            );
            if let Some(abi) = scorer.abi {
                line.push_str(&format!(" · ABI {abi}"));
            }
            if let Some(version) = &scorer.version {
                line.push_str(&format!(" · v{version}"));
            }
            if let Some(path) = &scorer.path {
                line.push_str(&format!(" · {}", shorten_path(path)));
            }
            line
        }
        ScorerState::Unavailable => format!(
            "unavailable · {}",
            scorer.error.as_deref().unwrap_or("scorer.unavailable")
        ),
        ScorerState::Loading => "loading shared library".to_owned(),
        ScorerState::Idle => "not started".to_owned(),
    }
}

fn verdict_tone(status: &str, final_: bool) -> Tone {
    let status = status.to_ascii_lowercase();
    if status.contains("accept") || status.contains("valid") || status == "credited" {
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
    vec![8, 12, 9, 9, width.saturating_sub(60).max(8), 8, 8]
}

fn shorten_path(path: &str) -> String {
    let parts: Vec<&str> = path.rsplit('/').take(2).collect();
    if parts.len() < 2 {
        return path.to_owned();
    }
    format!("…/{}/{}", parts[1], parts[0])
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
    use crate::pages::{BestInfo, ConnectionKind, HashrateInfo, JobInfo, UiState};
    use crate::theme::Theme;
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
            page: PageId::Mining,
            state,
            config: &config,
            commands: None,
        };
        MiningPage::default().render(&ctx, &body);
        harness.render().text()
    }

    #[test]
    fn empty_state_renders_awaiting_assignment_and_controls() {
        let text = render(60, 18, &UiState::default());
        assert!(text.contains("MINING"), "{text}");
        assert!(text.contains("awaiting assignment"), "{text}");
        assert!(text.contains("pause") && text.contains("refresh"), "{text}");
        assert!(text.contains("no synthetic metrics"), "{text}");
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn ready_state_renders_job_nonce_and_score_progress() {
        let mut state = UiState::default();
        state.connection = ConnectionKind::Ready;
        state.rig_configured = true;
        state.rig_masked = Some("abcd…wxyz".to_owned());
        state.job = Some(JobInfo {
            job_id: "job-01".to_owned(),
            pool_threshold: "4096".to_owned(),
            network_threshold: "1024".to_owned(),
            nonce_min: "1".to_owned(),
            nonce_max: "ffff".to_owned(),
            ..JobInfo::default()
        });
        state.worker.state = RunState::Running;
        state.worker.best = Some(BestInfo {
            score: 1024,
            shift: 7,
            nonce: "nonce-01".to_owned(),
            parent_error: Some(12),
        });
        state.hashrate = Some(HashrateInfo {
            hashes_per_second: "1234".to_owned(),
            window_ms: 5_000,
        });
        let text = render(80, 30, &state);
        assert!(text.contains("job-01"), "{text}");
        assert!(text.contains("ffff"), "{text}");
        assert!(text.contains("score error 1024"), "{text}");
        assert!(text.contains("1234"), "{text}");
        assert!(text.contains("accepted"), "{text}");
    }
}
