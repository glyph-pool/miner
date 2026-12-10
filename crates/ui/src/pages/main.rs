//! One main page: header values, summary, hashrate, shares, pool, device,
//! performance, and the log rendered by the shell.
//!
//! Every value comes from the latest [`UiState`] snapshot; history only records
//! hashrate the pool or scorer actually reported. Nothing is projected.

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use opentui::prelude::*;

use crate::icons;
use crate::pages::{
    ConnectionKind, DeviceInfo, EpochInfo, JobInfo, PageCtx, RunState, UiState, VerdictRow,
};
use crate::theme::{Theme, Tone};
use crate::widgets::fit;

/// The 30-minute live line keeps at most this many samples (one per second).
const RING_LEN: usize = 3_600;
const SAMPLE_INTERVAL_MS: u64 = 1_000;
const LIVE_WINDOW_MS: u64 = 30 * 60 * 1_000;
/// The ring also feeds the one-hour average, so it keeps a full hour.
const HISTORY_MS: u64 = 60 * 60 * 1_000;
const AVERAGE_WINDOWS: [(&str, u64); 5] = [
    ("1m", 60 * 1_000),
    ("5m", 5 * 60 * 1_000),
    ("15m", 15 * 60 * 1_000),
    ("30m", 30 * 60 * 1_000),
    ("1h", 60 * 60 * 1_000),
];

#[derive(Clone, Copy, Debug)]
struct Sample {
    at: u64,
    hashes_per_second: f64,
}

/// Identity of the session a sample belongs to. A new job, endpoint, or
/// connection resets the ring instead of blending two sessions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SessionKey {
    connection: ConnectionKind,
    endpoint: Option<String>,
    job: Option<String>,
}

/// The one main page and its hashrate history.
pub struct MainPage {
    samples: VecDeque<Sample>,
    session: SessionKey,
    last_sample_at: u64,
    last_updated: u64,
}

impl Default for MainPage {
    fn default() -> Self {
        Self {
            samples: VecDeque::with_capacity(RING_LEN),
            session: SessionKey::default(),
            last_sample_at: 0,
            last_updated: 0,
        }
    }
}

impl MainPage {
    /// Records a hashrate sample at most once per second, resetting when the
    /// session changes. Called from the shell timer, so it also advances while
    /// the terminal is not repainted.
    pub fn sample(&mut self, state: &UiState) {
        let key = SessionKey {
            connection: state.connection,
            endpoint: state.endpoint.clone(),
            job: state.job.as_ref().map(|job| job.job_id.clone()),
        };
        if key != self.session {
            self.session = key;
            self.samples.clear();
            self.last_sample_at = 0;
            self.last_updated = 0;
        }
        if state.updated_at != 0 {
            if state.updated_at == self.last_updated {
                return;
            }
            self.last_updated = state.updated_at;
        }
        let Some(hashrate) = &state.hashrate else {
            return;
        };
        let Some(value) = parse_hps(&hashrate.hashes_per_second) else {
            return;
        };
        let at = if state.updated_at > 0 {
            state.updated_at
        } else {
            now_ms()
        };
        if at < self.last_sample_at || at.saturating_sub(self.last_sample_at) < SAMPLE_INTERVAL_MS {
            return;
        }
        self.last_sample_at = at;
        if self.samples.len() >= RING_LEN {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample {
            at,
            hashes_per_second: value,
        });
        while let Some(front) = self.samples.front() {
            if at.saturating_sub(front.at) > HISTORY_MS {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }

    /// Renders every card into the scrolling body.
    pub fn render(&mut self, cx: &PageCtx<'_>, body: &View) {
        let app = cx.app;
        let theme = cx.theme;
        let state = cx.state;
        let now = now_ms();

        body.add(&card(
            app,
            theme,
            "SUMMARY",
            self.summary_lines(theme, state, now),
        ));
        body.add(&card(app, theme, "HASHRATE", self.hashrate_lines(cx, now)));
        body.add(&card(app, theme, "SHARES", shares_lines(theme, state)));
        body.add(&card(
            app,
            theme,
            "POOL",
            pool_lines(theme, state, cx.config, now),
        ));
        for device in devices(state) {
            body.add(&card(
                app,
                theme,
                &device_title(device),
                device_lines(theme, device),
            ));
        }
        if devices(state).is_empty() {
            body.add(&card(
                app,
                theme,
                "CPU / GPU",
                vec![
                    facts(
                        theme,
                        vec![
                            ("devices", "—".to_owned(), Tone::Muted),
                            (
                                "detail",
                                "no per-device telemetry reported".to_owned(),
                                Tone::Muted,
                            ),
                        ],
                    ),
                    facts(
                        theme,
                        vec![(
                            "total",
                            state
                                .hashrate
                                .as_ref()
                                .map(|hashrate| format!("{} H/s", hashrate.hashes_per_second))
                                .unwrap_or_else(|| "—".to_owned()),
                            Tone::Normal,
                        )],
                    ),
                ],
            ));
        }
        body.add(&card(
            app,
            theme,
            "PERFORMANCE",
            self.performance_lines(cx, now),
        ));
    }

    fn summary_lines(&self, theme: &Theme, state: &UiState, now: u64) -> Vec<Vec<Span<'static>>> {
        let worker = &state.worker;
        let uptime = state
            .connected_since
            .map(|since| duration_text(now.saturating_sub(since)))
            .unwrap_or_else(|| "—".to_owned());
        let best = worker
            .best
            .as_ref()
            .map(|best| format!("{} (shift {}/168)", best.score, best.shift))
            .unwrap_or_else(|| "—".to_owned());
        let errors = if state.errors.is_empty() {
            "0".to_owned()
        } else {
            state.errors.len().to_string()
        };
        vec![
            facts(
                theme,
                vec![
                    (
                        "worker",
                        worker.state.label().to_owned(),
                        run_tone(worker.state),
                    ),
                    ("uptime", uptime, Tone::Normal),
                    (
                        "attempts/s",
                        rate_text(worker.attempts_per_second),
                        Tone::Normal,
                    ),
                ],
            ),
            facts(
                theme,
                vec![
                    ("attempts", format_count(worker.attempts), Tone::Normal),
                    ("candidates", format_count(worker.candidates), Tone::Normal),
                    ("best", best, Tone::Normal),
                ],
            ),
            facts(
                theme,
                vec![
                    (
                        "accepted",
                        format_count(state.shares.accepted),
                        Tone::Success,
                    ),
                    (
                        "rejected",
                        format_count(state.shares.rejected),
                        if state.shares.rejected > 0 {
                            Tone::Warning
                        } else {
                            Tone::Normal
                        },
                    ),
                    (
                        "errors",
                        errors,
                        if state.errors.is_empty() {
                            Tone::Normal
                        } else {
                            Tone::Warning
                        },
                    ),
                ],
            ),
        ]
    }

    fn hashrate_lines(&self, cx: &PageCtx<'_>, now: u64) -> Vec<Vec<Span<'static>>> {
        let theme = cx.theme;
        let state = cx.state;
        let live = state
            .hashrate
            .as_ref()
            .map(|hashrate| format!("{} H/s", hashrate.hashes_per_second))
            .unwrap_or_else(|| "—".to_owned());
        let window = state
            .hashrate
            .as_ref()
            .map(|hashrate| format!("{} ms", format_count(hashrate.window_ms)))
            .unwrap_or_else(|| "—".to_owned());
        let mut lines = vec![facts(
            theme,
            vec![
                (
                    "live",
                    live,
                    if state.hashrate.is_some() {
                        Tone::Normal
                    } else {
                        Tone::Muted
                    },
                ),
                ("window", window, Tone::Muted),
                ("samples", self.samples.len().to_string(), Tone::Muted),
            ],
        )];

        // A 30-minute line drawn from the UI ring, never a projection.
        let values = self.window_values(now, LIVE_WINDOW_MS);
        let chart_width = usize::from(cx.width).saturating_sub(30).max(1);
        let mut chart = vec![
            Span::raw("30m ").style(Style::new().fg(theme.muted)),
            spark_string(&values, chart_width).fg(theme.fg),
        ];
        if let Some(max) = values.iter().copied().reduce(f64::max) {
            chart.push(format!("  max {max:.1} H/s").fg(theme.dim));
        } else {
            chart.push("  sample the live hashrate to build a line".fg(theme.dim));
        }
        lines.push(chart);

        let breakdown = breakdown_text(state);
        lines.push(facts(theme, breakdown));
        lines
    }

    fn performance_lines(&self, cx: &PageCtx<'_>, now: u64) -> Vec<Vec<Span<'static>>> {
        let theme = cx.theme;
        let width = usize::from(cx.width).saturating_sub(16).max(30);
        let column = (width / AVERAGE_WINDOWS.len()).max(5);
        let mut head = vec![Span::raw("avg H/s ").style(Style::new().fg(theme.muted))];
        let mut row = vec![Span::raw("        ").style(Style::new().fg(theme.dim))];
        for (label, window) in AVERAGE_WINDOWS {
            head.push(fit(label, column).fg(theme.dim));
            let value = self.average(now, window);
            row.push(fit(&value, column).fg(if value == "—" {
                theme.muted
            } else {
                theme.fg
            }));
        }
        let coverage = self.coverage();
        vec![
            head,
            row,
            facts(
                theme,
                vec![
                    ("window", "1m 5m 15m 30m 1h".to_owned(), Tone::Muted),
                    ("samples", self.samples.len().to_string(), Tone::Muted),
                    ("span", coverage, Tone::Muted),
                ],
            ),
        ]
    }

    fn average(&self, now: u64, window_ms: u64) -> String {
        let mut sum = 0.0;
        let mut count = 0u64;
        for sample in &self.samples {
            if now.saturating_sub(sample.at) <= window_ms {
                sum += sample.hashes_per_second;
                count += 1;
            }
        }
        if count == 0 {
            "—".to_owned()
        } else {
            format!("{:.1}", sum / count as f64)
        }
    }

    fn coverage(&self) -> String {
        match (self.samples.front(), self.samples.back()) {
            (Some(first), Some(last)) => duration_text(last.at.saturating_sub(first.at)),
            _ => "—".to_owned(),
        }
    }

    fn window_values(&self, now: u64, window_ms: u64) -> Vec<f64> {
        self.samples
            .iter()
            .filter(|sample| now.saturating_sub(sample.at) <= window_ms)
            .map(|sample| sample.hashes_per_second)
            .collect()
    }
}

/// Header line one: mode, algorithm, network thresholds.
pub fn header_summary(state: &UiState, config: &crate::UiConfig) -> String {
    let mode = state
        .accounting_mode
        .as_deref()
        .or(config.accounting_mode.as_deref())
        .unwrap_or("pool default");
    let algorithm = state
        .job
        .as_ref()
        .filter(|job| !job.algorithm_id.is_empty())
        .map(|job| {
            if job.algorithm_version.is_empty() {
                job.algorithm_id.clone()
            } else {
                format!("{}/{}", job.algorithm_id, job.algorithm_version)
            }
        })
        .unwrap_or_else(|| "—".to_owned());
    let network = state
        .job
        .as_ref()
        .map(|job| {
            format!(
                "{}/{}",
                if job.pool_threshold.is_empty() {
                    "—"
                } else {
                    job.pool_threshold.as_str()
                },
                if job.network_threshold.is_empty() {
                    "—"
                } else {
                    job.network_threshold.as_str()
                }
            )
        })
        .unwrap_or_else(|| "—".to_owned());
    format!("mode {mode} · algo {algorithm} · net {network}")
}

/// Header line two: connection, rig, epoch, and job.
pub fn header_identity(state: &UiState, now: u64) -> String {
    let rig = state.rig_masked.as_deref().unwrap_or("not configured");
    let epoch = state
        .epoch
        .as_ref()
        .map(epoch_text)
        .unwrap_or_else(|| "—".to_owned());
    let job = state
        .job
        .as_ref()
        .map(|job| format!("{} ({})", short(&job.job_id, 16), deadline_text(job, now)))
        .unwrap_or_else(|| "—".to_owned());
    format!(
        "{} · rig {rig} · epoch {epoch} · job {job}",
        state.connection.label(),
    )
}

fn shares_lines(theme: &Theme, state: &UiState) -> Vec<Vec<Span<'static>>> {
    let shares = &state.shares;
    let submitted = facts(
        theme,
        vec![
            ("submitted", format_count(shares.submitted), Tone::Normal),
            ("inflight", format_count(shares.inflight), Tone::Normal),
            ("queued", format_count(shares.queued), Tone::Normal),
            ("accepted", format_count(shares.accepted), Tone::Success),
        ],
    );
    let verdict = facts(
        theme,
        vec![
            (
                "rejected",
                format_count(shares.rejected),
                if shares.rejected > 0 {
                    Tone::Warning
                } else {
                    Tone::Normal
                },
            ),
            ("stale", format_count(shares.stale), Tone::Normal),
            ("duplicates", format_count(shares.duplicates), Tone::Normal),
            (
                "provider pending",
                format_count(shares.provider_pending),
                Tone::Normal,
            ),
        ],
    );
    let recent = recent_verdicts(theme, &shares.verdicts);
    vec![submitted, verdict, recent]
}

fn recent_verdicts(theme: &Theme, verdicts: &[VerdictRow]) -> Vec<Span<'static>> {
    let mut spans = vec!["recent ".to_owned().fg(theme.muted)];
    if verdicts.is_empty() {
        spans.push("— none in this session".to_owned().fg(theme.muted));
        return spans;
    }
    for (index, verdict) in verdicts.iter().take(2).enumerate() {
        if index > 0 {
            spans.push(" · ".to_owned().fg(theme.dim));
        }
        spans.push(format!("{} ", clock(verdict.at)).fg(theme.dim));
        spans.push(short(&verdict.share_id, 10).fg(theme.fg));
        spans.push(" ".to_owned().fg(theme.dim));
        spans.push(verdict.status.clone().fg(if verdict.final_ {
            Tone::Normal.color(theme)
        } else {
            Tone::Muted.color(theme)
        }));
    }
    spans
}

fn pool_lines(
    theme: &Theme,
    state: &UiState,
    config: &crate::UiConfig,
    now: u64,
) -> Vec<Vec<Span<'static>>> {
    let endpoint = state.endpoint.as_deref().unwrap_or("—");
    let lane = config
        .lane
        .map(|lane| lane.to_string())
        .unwrap_or_else(|| "all".to_owned());
    let first = facts(
        theme,
        vec![
            ("endpoint", endpoint.to_owned(), Tone::Normal),
            (
                "rig",
                state.rig_masked.clone().unwrap_or_else(|| "—".to_owned()),
                Tone::Normal,
            ),
            ("lane", lane, Tone::Muted),
        ],
    );
    let epoch = state
        .epoch
        .as_ref()
        .map(|epoch| format!("{} {}", epoch.epoch, progress_text(epoch, now)))
        .unwrap_or_else(|| "—".to_owned());
    let job = state
        .job
        .as_ref()
        .map(|job| format!("{} · {}", short(&job.job_id, 18), deadline_text(job, now)))
        .unwrap_or_else(|| "—".to_owned());
    let second = facts(
        theme,
        vec![("epoch", epoch, Tone::Normal), ("job", job, Tone::Normal)],
    );
    let third = facts(
        theme,
        vec![
            (
                "difficulty",
                format!(
                    "pool {} / network {}",
                    threshold(state.job.as_ref().map(|job| job.pool_threshold.as_str())),
                    threshold(state.job.as_ref().map(|job| job.network_threshold.as_str())),
                ),
                Tone::Normal,
            ),
            (
                "rtt",
                state
                    .rtt_ms
                    .map(|rtt| format!("{} ms", rtt.round() as i64))
                    .unwrap_or_else(|| "—".to_owned()),
                Tone::Normal,
            ),
        ],
    );
    let credits = state
        .credit
        .as_ref()
        .map(|credit| {
            format!(
                "{} credited · {} pending",
                credit.credited_score, credit.pending_score
            )
        })
        .unwrap_or_else(|| "—".to_owned());
    let fourth = facts(
        theme,
        vec![
            ("credits", credits, Tone::Normal),
            (
                "accepted shares",
                state
                    .credit
                    .as_ref()
                    .map(|credit| format_count(credit.accepted_shares))
                    .unwrap_or_else(|| "—".to_owned()),
                Tone::Normal,
            ),
        ],
    );
    vec![first, second, third, fourth]
}

fn device_title(device: &DeviceInfo) -> String {
    let kind = device.kind_label().to_ascii_uppercase();
    match device.model.as_deref() {
        Some(model) if !model.is_empty() => format!("{kind} · {model}"),
        _ => format!("{kind} · {}", device.id),
    }
}

fn device_lines(theme: &Theme, device: &DeviceInfo) -> Vec<Vec<Span<'static>>> {
    vec![
        facts(
            theme,
            vec![
                (
                    "hashrate",
                    format!("{} H/s", device.hashes_per_second),
                    Tone::Normal,
                ),
                (
                    "utilization",
                    percent(device.utilization_percent),
                    Tone::Normal,
                ),
                (
                    "threads",
                    device
                        .threads
                        .map(|threads| threads.to_string())
                        .unwrap_or_else(|| "—".to_owned()),
                    Tone::Normal,
                ),
            ],
        ),
        facts(
            theme,
            vec![
                ("temperature", celsius(device.temperature_c), Tone::Normal),
                ("power", watts(device.power_w), Tone::Normal),
                ("fan", fan(device), Tone::Normal),
            ],
        ),
        facts(
            theme,
            vec![
                ("core clock", mhz(device.core_clock_mhz), Tone::Normal),
                ("memory clock", mhz(device.memory_clock_mhz), Tone::Normal),
                ("memory", memory(device), Tone::Normal),
            ],
        ),
    ]
}

fn breakdown_text(state: &UiState) -> Vec<(&'static str, String, Tone)> {
    let devices = devices(state);
    if devices.is_empty() {
        return vec![
            ("breakdown", "—".to_owned(), Tone::Muted),
            (
                "total",
                state
                    .hashrate
                    .as_ref()
                    .map(|hashrate| format!("{} H/s", hashrate.hashes_per_second))
                    .unwrap_or_else(|| "—".to_owned()),
                Tone::Normal,
            ),
        ];
    }
    let mut cpu = 0.0;
    let mut gpu = 0.0;
    let mut cpu_seen = false;
    let mut gpu_seen = false;
    let mut total = 0.0;
    for device in devices {
        let Some(value) = parse_hps(&device.hashes_per_second) else {
            continue;
        };
        total += value;
        if device.kind_label() == "cpu" {
            cpu += value;
            cpu_seen = true;
        } else {
            gpu += value;
            gpu_seen = true;
        }
    }
    let mut out = Vec::with_capacity(3);
    out.push((
        "cpu",
        if cpu_seen {
            format!("{cpu:.1} H/s")
        } else {
            "—".to_owned()
        },
        Tone::Normal,
    ));
    out.push((
        "gpu",
        if gpu_seen {
            format!("{gpu:.1} H/s")
        } else {
            "—".to_owned()
        },
        Tone::Normal,
    ));
    out.push(("total", format!("{total:.1} H/s"), Tone::Normal));
    out
}

fn devices(state: &UiState) -> &[DeviceInfo] {
    state
        .hashrate
        .as_ref()
        .map(|hashrate| hashrate.devices.as_slice())
        .unwrap_or(&[])
}

fn card(app: &App, theme: &Theme, title: &str, lines: Vec<Vec<Span<'static>>>) -> View {
    let body = View::new(app).column().padding_x(1);
    for spans in lines {
        body.add(&text_line(app, spans));
    }
    View::new(app)
        .column()
        .width(Length::Percent(100.0))
        .border(BorderStyle::Rounded)
        .border_color(theme.border)
        .title(format!(" {title} "))
        .title_color(theme.muted)
        .child(&body)
}

fn text_line(app: &App, spans: Vec<Span<'static>>) -> Text {
    Text::new(app, spans)
        .truncate(true)
        .wrap(WrapMode::None)
        .height(1)
}

fn facts(theme: &Theme, pairs: Vec<(&str, String, Tone)>) -> Vec<Span<'static>> {
    let mut spans = Vec::with_capacity(pairs.len() * 3);
    for (index, (label, value, tone)) in pairs.into_iter().enumerate() {
        if index > 0 {
            spans.push(" · ".to_owned().fg(theme.dim));
        }
        spans.push(format!("{label} ").fg(theme.muted));
        spans.push(value.fg(tone.color(theme)));
    }
    spans
}

fn spark_string(values: &[f64], width: usize) -> String {
    if values.is_empty() {
        return "—".to_owned();
    }
    let width = width.max(1);
    let bucket = values.len().div_ceil(width).max(1);
    let max = values.iter().copied().fold(0.0_f64, f64::max);
    let last = icons::SPARK_BARS.len() - 1;
    let mut bars = String::new();
    for chunk in values.chunks(bucket) {
        let mean = chunk.iter().sum::<f64>() / chunk.len() as f64;
        let ratio = if max > 0.0 {
            (mean / max).clamp(0.0, 1.0)
        } else {
            0.0
        };
        bars.push(icons::SPARK_BARS[(ratio * last as f64).round() as usize]);
    }
    bars
}

fn run_tone(state: RunState) -> Tone {
    match state {
        RunState::Running => Tone::Success,
        RunState::Starting | RunState::Paused => Tone::Accent,
        RunState::Error => Tone::Error,
        RunState::Idle | RunState::Stopped => Tone::Muted,
    }
}

fn epoch_text(epoch: &EpochInfo) -> String {
    format!("{} {}", epoch.epoch, epoch.phase)
}

fn progress_text(epoch: &EpochInfo, now: u64) -> String {
    let total = epoch.ends_at.saturating_sub(epoch.starts_at);
    if total == 0 {
        return epoch.phase.clone();
    }
    let elapsed = now.saturating_sub(epoch.starts_at).min(total);
    format!(
        "{} {:.0}%",
        epoch.phase,
        elapsed as f64 / total as f64 * 100.0
    )
}

fn deadline_text(job: &JobInfo, now: u64) -> String {
    if job.deadline == 0 {
        return "deadline —".to_owned();
    }
    if job.deadline <= now {
        return "deadline passed".to_owned();
    }
    format!("{}s left", (job.deadline - now).div_ceil(1_000))
}

fn threshold(value: Option<&str>) -> &str {
    match value {
        Some(value) if !value.is_empty() => value,
        _ => "—",
    }
}

fn percent(value: Option<f64>) -> String {
    match value {
        Some(value) if value.is_finite() => format!("{value:.1}%"),
        _ => "—".to_owned(),
    }
}

fn celsius(value: Option<f64>) -> String {
    match value {
        Some(value) if value.is_finite() => format!("{value:.1} C"),
        _ => "—".to_owned(),
    }
}

fn watts(value: Option<f64>) -> String {
    match value {
        Some(value) if value.is_finite() => format!("{value:.1} W"),
        _ => "—".to_owned(),
    }
}

fn fan(device: &DeviceInfo) -> String {
    match (device.fan_percent, device.fan_rpm) {
        (Some(percent), Some(rpm)) if percent.is_finite() => {
            format!("{percent:.0}% {rpm} rpm")
        }
        (Some(percent), None) if percent.is_finite() => format!("{percent:.0}%"),
        (None, Some(rpm)) => format!("{rpm} rpm"),
        _ => "—".to_owned(),
    }
}

fn mhz(value: Option<u32>) -> String {
    match value {
        Some(value) => format!("{value} MHz"),
        None => "—".to_owned(),
    }
}

fn memory(device: &DeviceInfo) -> String {
    match (device.memory_used_mb, device.memory_total_mb) {
        (Some(used), Some(total)) => format!("{used}/{total} MB"),
        (Some(used), None) => format!("{used} MB used"),
        (None, Some(total)) => format!("—/{total} MB"),
        _ => "—".to_owned(),
    }
}

fn rate_text(rate: Option<f64>) -> String {
    match rate {
        Some(rate) if rate.is_finite() => format!("{rate:.1}"),
        _ => "—".to_owned(),
    }
}

fn parse_hps(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

pub(crate) fn format_count(value: u64) -> String {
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

pub(crate) fn clock(ms: u64) -> String {
    let secs = (ms / 1_000) % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}

pub(crate) fn duration_text(ms: u64) -> String {
    let total = ms / 1_000;
    let hours = total / 3_600;
    let minutes = (total % 3_600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m{seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

pub(crate) fn short(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_owned()
    } else {
        let head: String = value.chars().take(max).collect();
        format!("{head}…")
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UiConfig;
    use crate::pages::{BestInfo, SharesInfo, WorkerInfo};

    fn sample_page() -> MainPage {
        let mut page = MainPage::default();
        page.samples.push_back(Sample {
            at: 10_000,
            hashes_per_second: 100.0,
        });
        page.samples.push_back(Sample {
            at: 20_000,
            hashes_per_second: 300.0,
        });
        page
    }

    #[test]
    fn averages_only_use_samples_inside_the_window() {
        let page = sample_page();
        assert_eq!(page.average(20_000, 60_000), "200.0");
        assert_eq!(page.average(60_000, 1_000), "—");
        assert_eq!(page.coverage(), "10s");
    }

    #[test]
    fn a_new_session_clears_history() {
        let mut page = sample_page();
        page.session = SessionKey {
            connection: ConnectionKind::Ready,
            endpoint: Some("a".to_owned()),
            job: None,
        };
        let mut state = UiState::default();
        state.connection = ConnectionKind::Closed;
        page.sample(&state);
        assert!(page.samples.is_empty());
    }

    #[test]
    fn sparkline_covers_the_window_and_names_absence() {
        assert_eq!(spark_string(&[], 10), "—");
        let bars = spark_string(&[1.0, 2.0, 4.0], 10);
        assert_eq!(bars.chars().count(), 3);
        assert!(bars.ends_with('█'));
    }

    #[test]
    fn header_names_mode_algorithm_and_network() {
        let config = UiConfig {
            accounting_mode: Some("solo".to_owned()),
            ..UiConfig::default()
        };
        let mut state = UiState::default();
        state.job = Some(JobInfo {
            algorithm_id: "bpp9000".to_owned(),
            algorithm_version: "1".to_owned(),
            pool_threshold: "2048".to_owned(),
            network_threshold: "4096".to_owned(),
            ..JobInfo::default()
        });
        let summary = header_summary(&state, &config);
        assert!(summary.contains("mode solo"), "{summary}");
        assert!(summary.contains("bpp9000/1"), "{summary}");
        assert!(summary.contains("2048/4096"), "{summary}");
    }

    #[test]
    fn missing_device_fields_stay_dashes() {
        let theme = Theme::dark();
        let lines = device_lines(
            &theme,
            &DeviceInfo {
                id: "gpu0".to_owned(),
                hashes_per_second: "0.0".to_owned(),
                ..DeviceInfo::default()
            },
        );
        let text: String = lines
            .iter()
            .flatten()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains("—"), "{text}");
        assert!(!text.contains("0.0 C"), "{text}");
    }

    #[test]
    fn summary_line_reports_best_and_counts() {
        let theme = Theme::dark();
        let page = MainPage::default();
        let mut state = UiState::default();
        state.worker = WorkerInfo {
            state: RunState::Running,
            candidates: 3,
            best: Some(BestInfo {
                score: 512,
                shift: 8,
                nonce: "abc".to_owned(),
                parent_error: None,
            }),
            ..WorkerInfo::default()
        };
        state.shares = SharesInfo {
            accepted: 4,
            rejected: 1,
            ..SharesInfo::default()
        };
        let text: String = page
            .summary_lines(&theme, &state, 0)
            .iter()
            .flatten()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains("running"), "{text}");
        assert!(text.contains("512"), "{text}");
        assert!(text.contains("accepted 4"), "{text}");
    }
}
