//! One main page: a responsive grid of panels over the latest [`UiState`].
//!
//! Every value comes from the latest snapshot; history only records hashrate
//! the pool or scorer actually reported. Nothing is projected. The grid keeps
//! four bands and lets the shell scroll when the terminal is too short for
//! every band, so no panel is ever drawn half inside another.

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use opentui::prelude::*;

use crate::icons;
use crate::pages::{
    ConnectionKind, DeviceInfo, EpochInfo, JobInfo, PageCtx, RunState, UiState, VerdictRow,
};
use crate::theme::{Theme, Tone};
use crate::widgets::{Cell, Table, clip, fit, table};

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

/// Four equal columns per band at every width.
const COLUMNS: u16 = 4;
/// One blank cell between adjacent panels.
const GAP: u16 = 1;
/// Natural band heights; the body scrolls when the terminal cannot hold them.
const BAND_MIN: [u16; 4] = [4, 6, 8, 6];
/// Share of spare height each band takes on tall terminals.
const BAND_WEIGHT: [u32; 4] = [10, 30, 35, 25];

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

    /// Renders the four bands into the scrolling body.
    pub fn render(&mut self, cx: &PageCtx<'_>, body: &View) {
        let app = cx.app;
        let theme = cx.theme;
        let state = cx.state;
        let now = now_ms();
        let layout = Layout::new(cx.width, cx.height);

        // Band one: the mark and the pool session.
        let row = band(app, layout.heights[0]);
        row.add(&text_panel(
            app,
            theme,
            "GLYPH POOL",
            2.0,
            art_lines(theme, layout.content(2), layout.rows(0)),
            layout.rows(0),
        ));
        row.add(&text_panel(
            app,
            theme,
            "NETWORK · POOL",
            2.0,
            network_lines(theme, state, layout.content(2), layout.rows(0), now),
            layout.rows(0),
        ));
        body.add(&row);

        // Band two: the session at a glance.
        let row = band(app, layout.heights[1]);
        let width = layout.content(1);
        row.add(&text_panel(
            app,
            theme,
            "SUMMARY",
            1.0,
            summary_lines(theme, state, width, now),
            layout.rows(1),
        ));
        row.add(&text_panel(
            app,
            theme,
            "HASHRATE",
            1.0,
            self.hashrate_lines(theme, state, width, layout.rows(1), now),
            layout.rows(1),
        ));
        row.add(&text_panel(
            app,
            theme,
            "SHARES",
            1.0,
            shares_lines(theme, state, width),
            layout.rows(1),
        ));
        row.add(&text_panel(
            app,
            theme,
            "POOL",
            1.0,
            pool_lines(theme, state, cx.config, width, now),
            layout.rows(1),
        ));
        body.add(&row);

        // Band three: hardware.
        let row = band(app, layout.heights[2]);
        row.add(&text_panel(
            app,
            theme,
            "CPU",
            1.0,
            cpu_lines(theme, state, layout.content(1)),
            layout.rows(2),
        ));
        row.add(&text_panel(
            app,
            theme,
            &gpu_title(state),
            2.0,
            gpu_lines(theme, state, layout.content(2), layout.rows(2)),
            layout.rows(2),
        ));
        row.add(&text_panel(
            app,
            theme,
            "UTIL / POWER",
            1.0,
            utilization_lines(theme, state, layout.content(1), layout.rows(2)),
            layout.rows(2),
        ));
        body.add(&row);

        // Band four: history, log, and controls.
        let row = band(app, layout.heights[3]);
        let wide = cx.width >= 120;
        let (log_grow, controls_grow, log_span) = if wide { (2.0, 1.0, 2) } else { (2.0, 1.0, 2) };
        row.add(&performance_panel(
            app,
            theme,
            self,
            layout.content(1),
            layout.rows(3),
            now,
        ));
        row.add(&text_panel(
            app,
            theme,
            "LOG",
            log_grow,
            log_lines(theme, state, layout.content(log_span), layout.rows(3)),
            layout.rows(3),
        ));
        let controls_title = if layout.content(3 - log_span) < 20 {
            "CTRL"
        } else {
            "CONTROLS · CONFIG"
        };
        row.add(&text_panel(
            app,
            theme,
            controls_title,
            controls_grow,
            controls_lines(
                theme,
                state,
                cx.config,
                layout.content(3 - log_span),
                layout.rows(3),
            ),
            layout.rows(3),
        ));
        body.add(&row);
    }

    fn hashrate_lines(
        &self,
        theme: &Theme,
        state: &UiState,
        width: u16,
        rows: u16,
        now: u64,
    ) -> Vec<Vec<Span<'static>>> {
        let columns = usize::from(width);
        let live = state
            .hashrate
            .as_ref()
            .and_then(|hashrate| parse_hps(&hashrate.hashes_per_second))
            .map(format_rate)
            .unwrap_or_else(|| "—".to_owned());
        let window = state
            .hashrate
            .as_ref()
            .map(|hashrate| format!("{} ms", format_count(hashrate.window_ms)))
            .unwrap_or_else(|| "—".to_owned());
        let pairs = vec![
            ("live", live, Tone::Normal),
            ("window", window, Tone::Muted),
            ("samples", self.samples.len().to_string(), Tone::Muted),
        ];
        let mut lines = pack_facts(theme, columns, pairs);

        if usize::from(rows) > lines.len() {
            lines.push(self.spark_line(theme, columns, now));
        }
        if usize::from(rows) > lines.len() {
            let mut breakdown = pack_facts(theme, columns, breakdown_pairs(state));
            lines.append(&mut breakdown);
        }
        let values = self.window_values(now, LIVE_WINDOW_MS);
        let extras: Vec<Vec<Span<'static>>> = vec![
            match values.iter().copied().reduce(f64::max) {
                Some(max) => vec!["max ".fg(theme.muted), format_rate(max).fg(theme.fg)],
                None => vec!["max —".fg(theme.muted)],
            },
            vec!["span ".fg(theme.muted), self.coverage().fg(theme.fg)],
            vec!["window live 30m".fg(theme.muted)],
        ];
        for extra in extras {
            if usize::from(rows) > lines.len() {
                lines.push(extra);
            }
        }
        lines
    }

    fn spark_line(&self, theme: &Theme, width: usize, now: u64) -> Vec<Span<'static>> {
        let values = self.window_values(now, LIVE_WINDOW_MS);
        let bars = width.saturating_sub(5).max(1);
        let mut spans = vec![Span::raw("30m ").fg(theme.dim)];
        if values.is_empty() {
            spans.push(clip("— no samples", bars).fg(theme.muted));
        } else {
            spans.push(spark_string(&values, bars).fg(theme.accent));
        }
        spans
    }

    fn performance_lines(&self, theme: &Theme, width: u16, now: u64) -> Vec<Vec<Span<'static>>> {
        let columns = usize::from(width);
        let short = columns < 20;
        let mut lines = Vec::with_capacity(3);
        let mut spans = Vec::new();
        let mut used = 0usize;
        for (label, window) in AVERAGE_WINDOWS {
            let value = match self.average_samples(now, window).0 {
                Some(value) if short => compact_number(value),
                Some(value) => compact_value(value),
                None => "—".to_owned(),
            };
            let item = label.chars().count() + 1 + value.chars().count();
            if used > 0 && used + 1 + item > columns {
                lines.push(std::mem::take(&mut spans));
                used = 0;
            }
            if used > 0 {
                spans.push(" ".fg(theme.dim));
                used += 1;
            }
            spans.push(format!("{label} ").fg(theme.muted));
            spans.push(value.fg(theme.fg));
            used += item;
        }
        if !spans.is_empty() {
            lines.push(spans);
        }
        lines
    }

    #[cfg(test)]
    fn compact_average(&self, now: u64, window_ms: u64) -> String {
        match self.average_samples(now, window_ms).0 {
            Some(value) => compact_value(value),
            None => "—".to_owned(),
        }
    }

    fn average_samples(&self, now: u64, window_ms: u64) -> (Option<f64>, u64) {
        let mut sum = 0.0;
        let mut count = 0u64;
        for sample in &self.samples {
            if now.saturating_sub(sample.at) <= window_ms {
                sum += sample.hashes_per_second;
                count += 1;
            }
        }
        ((count > 0).then(|| sum / count as f64), count)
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

/// Fixed heights and column width for one render.
struct Layout {
    heights: [u16; 4],
    column: u16,
}

impl Layout {
    fn new(width: u16, height: u16) -> Self {
        let minimum: u16 = BAND_MIN.iter().sum();
        let mut heights = BAND_MIN;
        if height > minimum {
            let extra = usize::from(height - minimum);
            let total: usize = BAND_WEIGHT.iter().map(|weight| *weight as usize).sum();
            let mut assigned = 0usize;
            let mut remainders: Vec<(usize, usize)> = Vec::with_capacity(4);
            for (index, weight) in BAND_WEIGHT.iter().enumerate() {
                let exact = extra * *weight as usize;
                let add = exact / total;
                heights[index] += add as u16;
                assigned += add;
                remainders.push((exact % total, index));
            }
            remainders.sort_by(|left, right| right.0.cmp(&left.0).then(right.1.cmp(&left.1)));
            let mut leftover = extra - assigned;
            let mut cursor = 0;
            while leftover > 0 {
                heights[remainders[cursor % 4].1] += 1;
                leftover -= 1;
                cursor += 1;
            }
        }
        let column = width.saturating_sub(GAP * (COLUMNS - 1)) / COLUMNS;
        Self { heights, column }
    }

    /// Content width of a panel spanning `span` columns, after border and
    /// padding. Flex distributes rounding between siblings, so this is the
    /// conservative width: never wider than the panel actually gets.
    fn content(&self, span: u16) -> u16 {
        (self.column * span).saturating_sub(4)
    }

    /// Content height of a band, after the border.
    fn rows(&self, index: usize) -> u16 {
        self.heights[index].saturating_sub(2)
    }
}

/// Header line one: mode and algorithm.
pub fn header_mode(state: &UiState, config: &crate::UiConfig) -> String {
    let mode = if config.device.is_empty() {
        state.device.clone()
    } else {
        config.device.clone()
    };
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
    format!("mode {mode} · algo {algorithm}")
}

/// Header line two: network, rig, connection, latency, worker.
pub fn header_network(state: &UiState) -> String {
    let network = state
        .job
        .as_ref()
        .map(|job| {
            format!(
                "net {}/{}",
                threshold(Some(job.pool_threshold.as_str())),
                threshold(Some(job.network_threshold.as_str()))
            )
        })
        .unwrap_or_else(|| "net —".to_owned());
    let rig = state.rig_masked.as_deref().unwrap_or("not configured");
    let mut line = format!("{network} · rig {rig} · {}", state.connection.label());
    if let Some(rtt) = state.rtt_ms {
        line.push_str(&format!(" · rtt {rtt:.0}ms"));
    }
    if !state.worker.state.label().is_empty() {
        line.push_str(&format!(" · scoring {}", state.worker.state.label()));
    }
    line
}

fn band(app: &App, height: u16) -> View {
    View::new(app)
        .row()
        .width(Length::Percent(100.0))
        .height(height)
        .shrink(0.0)
        .gap(GAP)
}

fn panel(app: &App, theme: &Theme, title: &str, grow: f32) -> (View, View) {
    let body = View::new(app).column();
    let frame = View::new(app)
        .column()
        .grow(grow)
        .height(Length::Percent(100.0))
        .border(BorderStyle::Rounded)
        .border_color(theme.border)
        .title(format!(" {title} "))
        .title_color(theme.muted)
        .padding_x(1)
        .overflow(Overflow::Hidden)
        .child(&body);
    (frame, body)
}

fn text_panel(
    app: &App,
    theme: &Theme,
    title: &str,
    grow: f32,
    lines: Vec<Vec<Span<'static>>>,
    rows: u16,
) -> View {
    let (frame, body) = panel(app, theme, title, grow);
    for spans in lines.into_iter().take(usize::from(rows)) {
        body.add(&text_line(app, spans));
    }
    frame
}

fn performance_panel(
    app: &App,
    theme: &Theme,
    page: &MainPage,
    width: u16,
    rows: u16,
    now: u64,
) -> View {
    let (frame, body) = panel(app, theme, "PERFORMANCE", 1.0);
    if rows >= 7 {
        let period = 8u16;
        let samples = 8u16;
        let average = width.saturating_sub(period + samples).max(8);
        let mut spec = Table::new(
            vec!["period", "avg H/s", "samples"],
            vec![period, average, samples],
        );
        for (label, window) in AVERAGE_WINDOWS {
            let (value, count) = page.average_samples(now, window);
            spec = spec.row(vec![
                Cell::new(label, Tone::Normal),
                Cell::new(
                    value.map(format_rate).unwrap_or_else(|| "—".to_owned()),
                    Tone::Normal,
                ),
                Cell::new(count.to_string(), Tone::Muted),
            ]);
        }
        body.add(&table(app, theme, &spec));
        if rows >= 8 {
            body.add(&text_line(
                app,
                vec!["span ".fg(theme.muted), page.coverage().fg(theme.fg)],
            ));
        }
    } else {
        for spans in page.performance_lines(theme, width.saturating_sub(1), now) {
            body.add(&text_line(app, spans));
        }
    }
    frame
}

fn art_lines(theme: &Theme, width: u16, rows: u16) -> Vec<Vec<Span<'static>>> {
    let width = usize::from(width);
    icons::LOGO_ART
        .iter()
        .take(usize::from(rows))
        .map(|line| {
            let pad = width.saturating_sub(line.chars().count()) / 2;
            vec![format!("{}{line}", " ".repeat(pad)).fg(theme.accent)]
        })
        .collect()
}

fn network_lines(
    theme: &Theme,
    state: &UiState,
    width: u16,
    rows: u16,
    now: u64,
) -> Vec<Vec<Span<'static>>> {
    let width = usize::from(width);
    let epoch = state
        .epoch
        .as_ref()
        .map(|epoch| format!("epoch {} {}", epoch.epoch, progress_text(epoch, now)))
        .unwrap_or_else(|| "epoch —".to_owned());
    let difficulty = state
        .job
        .as_ref()
        .map(|job| {
            format!(
                "pool dif {} · network {}",
                threshold(Some(job.pool_threshold.as_str())),
                threshold(Some(job.network_threshold.as_str()))
            )
        })
        .unwrap_or_else(|| "pool dif — · network —".to_owned());
    let latency = state
        .rtt_ms
        .map(|rtt| format!("rtt {rtt:.0} ms"))
        .unwrap_or_else(|| "rtt —".to_owned());
    let job = state
        .job
        .as_ref()
        .map(|job| {
            format!(
                "job {} · {}",
                short(&job.job_id, 18),
                deadline_text(job, now)
            )
        })
        .unwrap_or_else(|| "job —".to_owned());
    let session = format!("{} · {latency} · {epoch}", state.connection.label());
    let endpoint = state.endpoint.as_deref().unwrap_or("—");
    let width = width.saturating_sub(1);
    if rows <= 2 {
        return vec![
            vec![clip(&session, width).fg(state.connection.tone().color(theme))],
            vec![clip(&format!("{difficulty} · {job}"), width).fg(theme.fg)],
        ];
    }
    let mut lines = vec![
        vec![clip(&session, width).fg(state.connection.tone().color(theme))],
        vec![clip(&format!("pool {endpoint}"), width).fg(theme.muted)],
    ];
    if rows >= 4 {
        lines.push(vec![clip(&difficulty, width).fg(theme.fg)]);
        lines.push(vec![clip(&job, width).fg(theme.muted)]);
    } else {
        lines.push(vec![
            clip(&format!("{difficulty} · {job}"), width).fg(theme.fg),
        ]);
    }
    lines
}

fn summary_lines(theme: &Theme, state: &UiState, width: u16, now: u64) -> Vec<Vec<Span<'static>>> {
    let worker = &state.worker;
    let uptime = state
        .connected_since
        .map(|since| duration_text(now.saturating_sub(since)))
        .unwrap_or_else(|| "—".to_owned());
    let total = state
        .hashrate
        .as_ref()
        .and_then(|hashrate| parse_hps(&hashrate.hashes_per_second))
        .map(format_rate)
        .unwrap_or_else(|| "—".to_owned());
    let best = worker
        .best
        .as_ref()
        .map(|best| format!("{} shift {}", best.score, best.shift))
        .unwrap_or_else(|| "—".to_owned());
    let mut pairs = vec![
        (
            "status",
            worker.state.label().to_owned(),
            run_tone(worker.state),
        ),
        ("uptime", uptime, Tone::Muted),
        ("total", total, Tone::Normal),
    ];
    let mut breakdown = breakdown_pairs(state);
    pairs.append(&mut breakdown);
    pairs.push((
        "shares",
        format!(
            "{} / {}",
            format_count(state.shares.accepted),
            format_count(state.shares.rejected)
        ),
        Tone::Normal,
    ));
    pairs.push((
        "attempts/s",
        rate_text(worker.attempts_per_second),
        Tone::Normal,
    ));
    pairs.push(("job attempts", format_count(worker.attempts), Tone::Normal));
    pairs.push((
        "job candidates",
        format_count(worker.candidates),
        Tone::Normal,
    ));
    pairs.push(("job best", best, Tone::Normal));
    pairs.push((
        "errors",
        state.errors.len().to_string(),
        if state.errors.is_empty() {
            Tone::Muted
        } else {
            Tone::Warning
        },
    ));
    pack_facts(theme, usize::from(width), pairs)
}

fn shares_lines(theme: &Theme, state: &UiState, width: u16) -> Vec<Vec<Span<'static>>> {
    let shares = &state.shares;
    let pairs = vec![
        ("accepted", format_count(shares.accepted), Tone::Success),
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
        ("duplicates", format_count(shares.duplicates), Tone::Muted),
        (
            "provider pending",
            format_count(shares.provider_pending),
            Tone::Muted,
        ),
        (
            "inflight",
            format!("{} / queued {}", shares.inflight, shares.queued),
            if shares.queue_full {
                Tone::Warning
            } else {
                Tone::Normal
            },
        ),
        ("dropped", format_count(shares.dropped), Tone::Muted),
    ];
    let mut lines = pack_facts(theme, usize::from(width), pairs);
    if shares.verdicts.is_empty() {
        lines.push(vec![
            "recent ".fg(theme.muted),
            "— none in this session".fg(theme.muted),
        ]);
    } else {
        lines.push(recent_verdicts(theme, &shares.verdicts));
    }
    lines
}

fn recent_verdicts(theme: &Theme, verdicts: &[VerdictRow]) -> Vec<Span<'static>> {
    let mut spans = vec!["recent ".to_owned().fg(theme.muted)];
    for (index, verdict) in verdicts.iter().take(2).enumerate() {
        if index > 0 {
            spans.push(" · ".to_owned().fg(theme.dim));
        }
        spans.push(format!("{} ", clock(verdict.at)).fg(theme.dim));
        spans.push(short(&verdict.share_id, 8).fg(theme.fg));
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
    width: u16,
    now: u64,
) -> Vec<Vec<Span<'static>>> {
    let width = usize::from(width);
    let endpoint = state.endpoint.as_deref().unwrap_or("—");
    let rig = state.rig_masked.as_deref().unwrap_or("—");
    let lane = config
        .lane
        .map(|lane| lane.to_string())
        .unwrap_or_else(|| "all".to_owned());
    let epoch = state
        .epoch
        .as_ref()
        .map(|epoch| format!("{} {}", epoch.epoch, progress_text(epoch, now)))
        .unwrap_or_else(|| "—".to_owned());
    let job = state
        .job
        .as_ref()
        .map(|job| format!("{} · {}", short(&job.job_id, 12), deadline_text(job, now)))
        .unwrap_or_else(|| "—".to_owned());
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
    let mut lines = vec![
        vec![format!("pool {endpoint}").fg(theme.muted)],
        vec![
            "rig ".fg(theme.muted),
            clip(rig, width.saturating_sub(9)).fg(theme.fg),
            format!(" · lane {lane}").fg(theme.muted),
        ],
        vec![
            "epoch ".fg(theme.muted),
            clip(&epoch, width.saturating_sub(6)).fg(theme.fg),
        ],
        vec![
            "job ".fg(theme.muted),
            clip(&job, width.saturating_sub(4)).fg(theme.muted),
        ],
        vec![
            "rtt ".fg(theme.muted),
            state
                .rtt_ms
                .map(|rtt| format!("{rtt:.0} ms"))
                .unwrap_or_else(|| "—".to_owned())
                .fg(theme.fg),
        ],
        vec![format!("credits {credits}").fg(theme.muted)],
    ];
    lines.truncate(6);
    lines
}

fn gpu_title(state: &UiState) -> String {
    let count = gpu_devices(state).len();
    if count == 0 {
        "GPU".to_owned()
    } else {
        format!("GPU · {count} devices")
    }
}

fn gpu_lines(theme: &Theme, state: &UiState, width: u16, rows: u16) -> Vec<Vec<Span<'static>>> {
    let devices = gpu_devices(state);
    let widths = gpu_columns(usize::from(width));
    let compact = usize::from(width) < 60;
    let mut lines = Vec::with_capacity(usize::from(rows));
    let headers = if compact {
        ["#", "rate", "ut%", "tmp", "pow", "core", "mem", "fan"]
    } else {
        ["model", "hash", "util", "temp", "pow", "core", "mem", "fan"]
    };
    let mut header = Vec::with_capacity(headers.len());
    for (index, header_text) in headers.iter().enumerate() {
        header.push(fit(header_text, widths[index]).fg(theme.dim).bold());
    }
    lines.push(header);
    lines.push(vec![
        theme
            .rule(widths.iter().sum::<usize>() as u16)
            .fg(theme.border),
    ]);
    if devices.is_empty() {
        lines.push(vec!["— no GPU telemetry reported".fg(theme.muted)]);
        return lines;
    }
    let budget = usize::from(rows);
    let show_total = budget >= 5;
    let device_budget = budget
        .saturating_sub(2)
        .saturating_sub(if show_total { 1 } else { 0 })
        .max(1);
    let visible = devices.len().min(device_budget);
    for (index, device) in devices.iter().take(visible).enumerate() {
        lines.push(gpu_row(theme, device, &widths, compact, index));
    }
    if devices.len() > visible {
        lines.push(vec![
            format!("+{} more GPU", devices.len() - visible).fg(theme.muted),
        ]);
    }
    if show_total {
        let total: f64 = devices
            .iter()
            .take(visible)
            .filter_map(|device| parse_hps(&device.hashes_per_second))
            .sum();
        let power: f64 = devices
            .iter()
            .take(visible)
            .filter_map(|device| device.power_w)
            .sum();
        let mut total_row = Vec::with_capacity(widths.len());
        total_row.push(fit(if compact { "*" } else { "total" }, widths[0]).fg(theme.muted));
        total_row.push(fit(&compact_value(total), widths[1]).fg(theme.fg));
        total_row.push(fit("—", widths[2]).fg(theme.dim));
        total_row.push(fit("—", widths[3]).fg(theme.dim));
        total_row.push(fit(&format!("{power:.0}W"), widths[4]).fg(theme.fg));
        for width in &widths[5..] {
            total_row.push(fit("—", *width).fg(theme.dim));
        }
        lines.push(total_row);
    }
    lines
}

fn gpu_row(
    theme: &Theme,
    device: &DeviceInfo,
    widths: &[usize],
    compact: bool,
    index: usize,
) -> Vec<Span<'static>> {
    let memory = device
        .memory_clock_mhz
        .map(|mhz| mhz.to_string())
        .unwrap_or_else(|| "—".to_owned());
    let core = device
        .core_clock_mhz
        .map(|mhz| mhz.to_string())
        .unwrap_or_else(|| "—".to_owned());
    let cells = [
        if compact {
            index.to_string()
        } else {
            compact_model(device)
        },
        compact_rate_text(&device.hashes_per_second),
        device
            .utilization_percent
            .map(|value| format!("{value:.0}%"))
            .unwrap_or_else(|| "—".to_owned()),
        device
            .temperature_c
            .map(|value| format!("{value:.0}C"))
            .unwrap_or_else(|| "—".to_owned()),
        device
            .power_w
            .map(|value| format!("{value:.0}W"))
            .unwrap_or_else(|| "—".to_owned()),
        core,
        memory,
        device
            .fan_percent
            .map(|value| format!("{value:.0}%"))
            .or_else(|| device.fan_rpm.map(|value| format!("{value}rpm")))
            .unwrap_or_else(|| "—".to_owned()),
    ];
    cells
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let tone = match index {
                1 => Tone::Normal,
                2 => Tone::Accent,
                _ => Tone::Muted,
            };
            fit(text, widths[index]).fg(tone.color(theme))
        })
        .collect()
}

fn gpu_columns(width: usize) -> [usize; 8] {
    // Leave one cell spare: several styled runs on one row make OpenTUI's
    // text truncate its final cell when the runs exactly fill the width.
    let target = width.saturating_sub(1);
    if target >= 59 {
        let mut columns = [16usize, 10, 5, 5, 6, 6, 8, 3];
        columns[0] += target - 59;
        columns
    } else if target >= 33 {
        let mut columns = [2usize, 6, 4, 4, 5, 5, 4, 3];
        let extra = target - 33;
        columns[1] += extra;
        columns
    } else {
        [2usize, 5, 3, 3, 4, 4, 4, 3]
    }
}

fn cpu_lines(theme: &Theme, state: &UiState, width: u16) -> Vec<Vec<Span<'static>>> {
    let Some(device) = state.hashrate.as_ref().and_then(|hashrate| {
        hashrate
            .devices
            .iter()
            .find(|device| device.kind_label() == "cpu")
    }) else {
        return vec![vec!["— no CPU telemetry reported".fg(theme.muted)]];
    };
    let mut pairs = vec![
        (
            "hash",
            compact_rate_text(&device.hashes_per_second),
            Tone::Normal,
        ),
        ("util", percent(device.utilization_percent), Tone::Normal),
        ("temp", celsius(device.temperature_c), Tone::Normal),
        ("power", watts(device.power_w), Tone::Normal),
    ];
    if let Some(threads) = device.threads {
        pairs.push(("threads", threads.to_string(), Tone::Muted));
    }
    if let Some(clock) = device.core_clock_mhz {
        pairs.push(("clock", format!("{clock} MHz"), Tone::Muted));
    }
    pairs.push(("memory", memory(device), Tone::Muted));
    pack_facts(theme, usize::from(width), pairs)
}

fn utilization_lines(
    theme: &Theme,
    state: &UiState,
    width: u16,
    rows: u16,
) -> Vec<Vec<Span<'static>>> {
    let devices = devices(state);
    let mut lines = Vec::with_capacity(usize::from(rows));
    for device in devices
        .iter()
        .take(usize::from(rows).saturating_sub(1).max(1))
    {
        lines.push(meter_line(
            theme,
            &device_label(device),
            device.utilization_percent.map(|value| value / 100.0),
            usize::from(width),
        ));
    }
    let power: f64 = devices.iter().filter_map(|device| device.power_w).sum();
    let hottest = devices
        .iter()
        .filter_map(|device| device.temperature_c)
        .reduce(f64::max);
    let mut pairs = Vec::new();
    if devices.iter().any(|device| device.power_w.is_some()) {
        pairs.push(("power", format!("{power:.1} W"), Tone::Normal));
    }
    if let Some(temperature) = hottest {
        pairs.push(("temp", format!("{temperature:.1} C"), Tone::Normal));
    }
    if pairs.is_empty() {
        pairs.push(("telemetry", "—".to_owned(), Tone::Muted));
    }
    lines.extend(pack_facts(theme, usize::from(width), pairs));
    lines
}

fn meter_line(theme: &Theme, label: &str, ratio: Option<f64>, width: usize) -> Vec<Span<'static>> {
    let label = clip(label, 4);
    let percent = match ratio {
        Some(ratio) => format!("{:>3.0}%", ratio.clamp(0.0, 1.0) * 100.0),
        None => "  —".to_owned(),
    };
    let bar_width = width.saturating_sub(label.chars().count() + 1 + percent.chars().count() + 1);
    let mut spans = vec![
        format!("{label} ").fg(theme.muted),
        percent.clone().fg(if ratio.is_some() {
            Tone::Normal.color(theme)
        } else {
            theme.dim
        }),
    ];
    if bar_width >= 3 {
        let filled = ratio
            .map(|ratio| (ratio.clamp(0.0, 1.0) * bar_width as f64).round() as usize)
            .unwrap_or(0);
        let full: String = std::iter::repeat_n(icons::GAUGE_FULL, filled).collect();
        let empty: String = std::iter::repeat_n(icons::GAUGE_EMPTY, bar_width - filled).collect();
        spans = vec![
            format!("{label} ").fg(theme.muted),
            full.fg(if ratio.is_some() {
                Tone::Accent.color(theme)
            } else {
                theme.dim
            }),
            empty.fg(theme.dim),
            format!(" {percent}").fg(if ratio.is_some() {
                Tone::Normal.color(theme)
            } else {
                theme.dim
            }),
        ];
    }
    spans
}

fn log_lines(theme: &Theme, state: &UiState, width: u16, rows: u16) -> Vec<Vec<Span<'static>>> {
    let width = usize::from(width);
    let mut lines = Vec::with_capacity(usize::from(rows));
    for entry in state.logs.iter().take(usize::from(rows)) {
        let (glyph, tone) = match entry.kind {
            crate::pages::LogKind::Info => (icons::INFO, Tone::Muted),
            crate::pages::LogKind::Warn => (icons::WARN, Tone::Warning),
            crate::pages::LogKind::Error => (icons::CROSS, Tone::Error),
        };
        let prefix = format!("{glyph} {} ", log_clock(entry.at));
        let message = clip(&entry.message, width.saturating_sub(prefix.chars().count()));
        lines.push(vec![prefix.fg(theme.dim), message.fg(tone.color(theme))]);
    }
    if lines.is_empty() {
        lines.push(vec!["— no events".fg(theme.muted)]);
    }
    lines
}

fn controls_lines(
    theme: &Theme,
    state: &UiState,
    config: &crate::UiConfig,
    width: u16,
    rows: u16,
) -> Vec<Vec<Span<'static>>> {
    let columns = usize::from(width);
    let keys = vec![
        ("ctrl+k", "settings".to_owned(), Tone::Normal),
        ("r", "refresh".to_owned(), Tone::Muted),
        ("R", "reconnect".to_owned(), Tone::Muted),
        ("space", "pause".to_owned(), Tone::Muted),
        ("?", "help".to_owned(), Tone::Muted),
        ("q", "quit".to_owned(), Tone::Muted),
    ];
    let mode = state
        .accounting_mode
        .as_deref()
        .or(config.accounting_mode.as_deref())
        .unwrap_or("pool default");
    let device = if config.device.is_empty() {
        state.device.clone()
    } else {
        config.device.clone()
    };
    let lane = config
        .lane
        .map(|lane| lane.to_string())
        .unwrap_or_else(|| "all".to_owned());
    let config_pairs = vec![
        ("mode", mode.to_owned(), Tone::Normal),
        ("device", device, Tone::Normal),
        ("threads", config.threads.to_string(), Tone::Muted),
        ("lane", lane, Tone::Muted),
        ("channel", config.channel.clone(), Tone::Muted),
    ];
    let key_lines = pack_facts(theme, columns, keys);
    let mut config_lines = pack_facts(theme, columns, config_pairs);
    config_lines.push(vec![
        "config ".fg(theme.muted),
        short(
            &config.config_path.display().to_string(),
            columns.saturating_sub(7),
        )
        .fg(theme.dim),
    ]);

    let rows = usize::from(rows);
    let mut lines = Vec::with_capacity(rows);
    if rows <= 4 && key_lines.len() > 2 {
        lines.extend(key_lines.into_iter().take(2));
        lines.extend(config_lines.into_iter().take(rows.saturating_sub(2)));
    } else {
        lines.extend(key_lines);
        lines.extend(config_lines);
    }
    lines.truncate(rows);
    lines
}

fn breakdown_pairs(state: &UiState) -> Vec<(&'static str, String, Tone)> {
    let devices = devices(state);
    let mut cpu = 0.0;
    let mut gpu = 0.0;
    let mut cpu_seen = false;
    let mut gpu_seen = false;
    for device in devices {
        let Some(value) = parse_hps(&device.hashes_per_second) else {
            continue;
        };
        if device.kind_label() == "cpu" {
            cpu += value;
            cpu_seen = true;
        } else {
            gpu += value;
            gpu_seen = true;
        }
    }
    vec![
        (
            "cpu",
            if cpu_seen {
                format_rate(cpu)
            } else {
                "—".to_owned()
            },
            Tone::Normal,
        ),
        (
            "gpu",
            if gpu_seen {
                format_rate(gpu)
            } else {
                "—".to_owned()
            },
            Tone::Normal,
        ),
    ]
}

fn devices(state: &UiState) -> &[DeviceInfo] {
    state
        .hashrate
        .as_ref()
        .map(|hashrate| hashrate.devices.as_slice())
        .unwrap_or(&[])
}

fn gpu_devices(state: &UiState) -> Vec<&DeviceInfo> {
    devices(state)
        .iter()
        .filter(|device| device.kind_label() != "cpu")
        .collect()
}

fn device_label(device: &DeviceInfo) -> String {
    let id = device.id.to_ascii_uppercase();
    if id.starts_with("CPU") {
        "CPU".to_owned()
    } else if id.starts_with("GPU") {
        id
    } else {
        device.kind_label().to_ascii_uppercase()
    }
}

fn text_line(app: &App, spans: Vec<Span<'static>>) -> Text {
    Text::new(app, spans)
        .truncate(true)
        .wrap(WrapMode::None)
        .height(1)
}

/// Packs `(label, value)` facts into rows of at most `width` cells.
fn pack_facts(
    theme: &Theme,
    width: usize,
    pairs: Vec<(&str, String, Tone)>,
) -> Vec<Vec<Span<'static>>> {
    let width = width.max(4);
    let mut lines = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for (label, value, tone) in pairs {
        let label = clip(label, width.saturating_sub(2).max(1));
        let mut value = value;
        let mut item = label.chars().count() + 1 + value.chars().count();
        if used == 0 && item > width {
            let room = width.saturating_sub(label.chars().count() + 1);
            value = clip(&value, room);
            item = label.chars().count() + 1 + value.chars().count();
        }
        if used > 0 && used + 3 + item > width {
            lines.push(std::mem::take(&mut spans));
            used = 0;
        }
        if used > 0 {
            spans.push(" · ".to_owned().fg(theme.dim));
            used += 3;
        }
        spans.push(format!("{label} ").fg(theme.muted));
        spans.push(value.fg(tone.color(theme)));
        used += item;
    }
    if !spans.is_empty() {
        lines.push(spans);
    }
    lines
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
        Some(value) if value.is_finite() => format!("{value:.0} C"),
        _ => "—".to_owned(),
    }
}

fn watts(value: Option<f64>) -> String {
    match value {
        Some(value) if value.is_finite() => format!("{value:.0} W"),
        _ => "—".to_owned(),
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

/// `4.892 GH/s`, with the unit shown.
pub(crate) fn format_rate(value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        return "—".to_owned();
    }
    let (scaled, unit) = scale(value);
    if unit.is_empty() {
        format!("{scaled} H/s")
    } else {
        format!("{scaled} {unit}H/s")
    }
}

/// `4.9`, for the narrow performance strip.
fn compact_number(value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        return "—".to_owned();
    }
    let (scaled, _) = scale(value);
    scaled
}

/// `4.89G`, for table cells.
fn compact_value(value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        return "—".to_owned();
    }
    let (scaled, unit) = scale(value);
    format!("{scaled}{unit}")
}

fn scale(value: f64) -> (String, &'static str) {
    let units = [(1e12, "T"), (1e9, "G"), (1e6, "M"), (1e3, "K")];
    for (threshold, unit) in units {
        if value >= threshold {
            let scaled = value / threshold;
            let text = if scaled >= 100.0 {
                format!("{scaled:.0}")
            } else if scaled >= 10.0 {
                format!("{scaled:.1}")
            } else {
                format!("{scaled:.2}")
            };
            return (text, unit);
        }
    }
    (format!("{value:.0}"), "")
}

fn compact_rate_text(raw: &str) -> String {
    match parse_hps(raw) {
        Some(value) => compact_value(value),
        None if raw.is_empty() => "—".to_owned(),
        None => clip(raw, 7),
    }
}

fn compact_model(device: &DeviceInfo) -> String {
    let raw = device
        .model
        .as_deref()
        .filter(|model| !model.is_empty())
        .unwrap_or(&device.id);
    let stripped = raw
        .replace("NVIDIA ", "")
        .replace("GeForce ", "")
        .replace("AMD ", "")
        .replace("Radeon ", "")
        .replace(' ', "");
    if stripped.is_empty() {
        "—".to_owned()
    } else {
        stripped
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

fn log_clock(ms: u64) -> String {
    clock(ms)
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
        assert_eq!(page.compact_average(20_000, 60_000), "200");
        assert_eq!(page.compact_average(60_000, 1_000), "—");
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
            device: "auto".to_owned(),
            ..UiConfig::default()
        };
        let mut state = UiState::default();
        state.job = Some(JobInfo {
            algorithm_id: "glyph".to_owned(),
            algorithm_version: "1".to_owned(),
            pool_threshold: "2048".to_owned(),
            network_threshold: "4096".to_owned(),
            ..JobInfo::default()
        });
        let summary = header_mode(&state, &config);
        assert!(summary.contains("mode auto"), "{summary}");
        assert!(summary.contains("glyph/1"), "{summary}");
        let network = header_network(&state);
        assert!(network.contains("2048/4096"), "{network}");
    }

    #[test]
    fn missing_device_fields_stay_dashes() {
        let theme = Theme::dark();
        let lines = gpu_lines(
            &theme,
            &UiState {
                hashrate: Some(crate::pages::HashrateInfo {
                    hashes_per_second: "0".to_owned(),
                    window_ms: 0,
                    devices: vec![DeviceInfo {
                        id: "gpu0".to_owned(),
                        hashes_per_second: "0".to_owned(),
                        ..DeviceInfo::default()
                    }],
                }),
                ..UiState::default()
            },
            40,
            8,
        );
        let text: String = lines
            .iter()
            .flatten()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains('—'), "{text}");
        assert!(!text.contains("0C"), "{text}");
    }

    #[test]
    fn packed_facts_never_exceed_the_width() {
        let theme = Theme::dark();
        let pairs = vec![
            ("accepted", "14,326".to_owned(), Tone::Success),
            ("rejected", "37".to_owned(), Tone::Warning),
            ("stale", "21".to_owned(), Tone::Normal),
        ];
        for width in [12usize, 18, 30, 60] {
            let rows = pack_facts(&theme, width, pairs.clone());
            for row in rows {
                let text: String = row.iter().map(|span| span.content.as_ref()).collect();
                assert!(text.chars().count() <= width, "{width}: {text}");
            }
        }
    }

    #[test]
    fn summary_line_reports_best_and_counts() {
        let theme = Theme::dark();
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
        let text: String = summary_lines(&theme, &state, 40, 0)
            .iter()
            .flatten()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains("running"), "{text}");
        assert!(text.contains("512"), "{text}");
        assert!(text.contains("shares 4 / 1"), "{text}");
    }
}
