//! Optional worker console. Headless mode never enters this module.

use crate::config;
use crate::runner::{self, Options};
use crate::scoring;
use crate::ui;
use anyhow::{Context, Result, bail};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget, Wrap};
use ratatui::{Frame, Terminal};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{self, IsTerminal};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const TICK: Duration = Duration::from_millis(100);
const FEED_LIMIT: usize = 120;
const TRIT_ZERO: Color = Color::Rgb(42, 47, 43);
const TRIT_ONE: Color = Color::Rgb(84, 210, 168);
const TRIT_TWO: Color = Color::Rgb(212, 166, 76);
const LINKS: usize = scoring::POPULATION * 3;
const LUT_CELLS: usize = scoring::POPULATION * 27;

pub async fn run(options: Options) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("--tui needs an interactive terminal; use --no-tui for headless mode");
    }

    let once = options.once;
    let name = options.name.clone();
    let gateway = options
        .gateway
        .clone()
        .or_else(stored_gateway)
        .unwrap_or_else(|| crate::api::DEFAULT_GATEWAY.to_string());
    let log_path = std::env::var("GLYPH_POOL_LOG_FILE")
        .unwrap_or_else(|_| "/tmp/glyph-pool-miner.log".to_string());

    let (tx, mut rx) = mpsc::unbounded_channel();
    let progress = Arc::new(Mutex::new(None));
    if !ui::install(tx, Arc::clone(&progress)) {
        bail!("the console event channel is already installed");
    }

    terminal::enable_raw_mode().context("enable raw mode")?;
    let _guard = TerminalGuard;
    execute!(io::stdout(), EnterAlternateScreen, crossterm::cursor::Hide)
        .context("enter alternate screen")?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).context("create terminal")?;
    terminal.clear()?;

    let mut app = App::new(name, gateway, log_path);
    let mut runner: Option<JoinHandle<Result<()>>> = Some(tokio::spawn(runner::run(options)));
    let mut receiver_open = true;
    let mut quit = false;

    loop {
        if let Some(value) = ui::take_progress() {
            app.apply(value);
        }
        terminal.draw(|frame| app.draw(frame))?;

        while event::poll(Duration::ZERO)? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                let ctrl_c =
                    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c');
                if ctrl_c || matches!(key.code, KeyCode::Char('q') | KeyCode::Esc) {
                    quit = true;
                }
            }
        }
        if quit {
            if let Some(handle) = runner.take() {
                handle.abort();
            }
            break;
        }

        drain_events(&mut app, &mut rx);
        let finished = app.finished.is_some();
        if finished {
            if once
                && app
                    .finished_at
                    .is_some_and(|at| at.elapsed() >= Duration::from_secs(3))
            {
                break;
            }
            tokio::time::sleep(TICK).await;
            continue;
        }

        tokio::select! {
            _ = tokio::time::sleep(TICK) => {}
            maybe = rx.recv(), if receiver_open => {
                match maybe {
                    Some(value) => app.apply(value),
                    None => receiver_open = false,
                }
            }
            result = async {
                match runner.as_mut() {
                    Some(handle) => handle.await,
                    None => std::future::pending().await,
                }
            } => {
                runner = None;
                drain_events(&mut app, &mut rx);
                app.finish(result);
            }
        }
    }

    drop(terminal);
    drop(_guard);
    if quit {
        // A blocking scan cannot be cancelled through the async task. The
        // terminal is already restored; exit now instead of making runtime
        // shutdown wait for the remaining lease range.
        std::process::exit(0);
    }
    if let Some(error) = app.error {
        return Err(anyhow::anyhow!(error));
    }
    Ok(())
}

fn stored_gateway() -> Option<String> {
    let path = config::default_config_path().ok()?;
    config::load(&path)
        .ok()
        .flatten()
        .map(|stored| stored.gateway)
}

fn drain_events(app: &mut App, rx: &mut mpsc::UnboundedReceiver<Value>) {
    if let Some(value) = ui::take_progress() {
        app.apply(value);
    }
    while let Ok(value) = rx.try_recv() {
        app.apply(value);
    }
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

#[derive(Clone)]
struct FeedItem {
    at: Instant,
    kind: String,
    text: String,
}

struct LeaseView {
    identity: String,
    lease_id: String,
    epoch: u64,
    phase: String,
    arm_l: u32,
    arm_k: u32,
    attempts: u32,
    anchor_tick: u64,
    nonce_start: u64,
    nonce_count: u64,
    parent: bool,
    parent_score: Option<u32>,
    parent_shift: Option<u32>,
}

struct AnnView {
    shift: u32,
    score: u32,
    nonce: String,
    digest: String,
    initial: Vec<u8>,
    lut: Vec<u32>,
    edge_targets: usize,
    received: Instant,
}

struct App {
    worker: String,
    gateway: String,
    log_path: String,
    started: Instant,
    mode: String,
    cpu_threads: u64,
    gpus: Vec<String>,
    fallback: Option<String>,
    connected: bool,
    lease: Option<LeaseView>,
    best: Option<(u32, u32)>,
    progress: Option<Value>,
    lease_count: u64,
    candidate_count: u64,
    submitted: u64,
    accepted: u64,
    rejected: u64,
    pending: u64,
    ann: Option<AnnView>,
    feed: VecDeque<FeedItem>,
    status: String,
    finished: Option<String>,
    finished_at: Option<Instant>,
    error: Option<String>,
}

impl App {
    fn new(worker: String, gateway: String, log_path: String) -> Self {
        Self {
            worker,
            gateway,
            log_path,
            started: Instant::now(),
            mode: "resolving devices".to_string(),
            cpu_threads: 0,
            gpus: Vec::new(),
            fallback: None,
            connected: false,
            lease: None,
            best: None,
            progress: None,
            lease_count: 0,
            candidate_count: 0,
            submitted: 0,
            accepted: 0,
            rejected: 0,
            pending: 0,
            ann: None,
            feed: VecDeque::new(),
            status: "starting".to_string(),
            finished: None,
            finished_at: None,
            error: None,
        }
    }

    fn apply(&mut self, value: Value) {
        if value.get("event").is_none() {
            if let Some(status) = value.get("status").and_then(Value::as_str) {
                let reason = value.get("reason").and_then(Value::as_str).unwrap_or("");
                self.feed("status", format!("{status} · {reason}"));
                if status != "no_admissible" {
                    self.status = status.to_string();
                }
                return;
            }
        }
        match value.get("event").and_then(Value::as_str) {
            Some("devices") => {
                self.mode = value
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                self.cpu_threads = value
                    .get("cpu_threads")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                self.gpus = value
                    .get("gpus")
                    .and_then(Value::as_array)
                    .map(|gpus| {
                        gpus.iter()
                            .filter_map(|gpu| {
                                let index = gpu.get("index")?.as_u64()?;
                                let name = gpu.get("name").and_then(Value::as_str).unwrap_or("");
                                Some(format!("#{index} {name}"))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.fallback = value
                    .get("fallback_reason")
                    .and_then(Value::as_str)
                    .filter(|reason| !reason.is_empty())
                    .map(str::to_string);
                self.feed(
                    "device",
                    format!(
                        "mode {} · {} cpus · {} gpus",
                        self.mode,
                        self.cpu_threads,
                        self.gpus.len()
                    ),
                );
                self.status = "waiting for a lease".to_string();
            }
            Some("lease") => {
                let identity = value
                    .get("identity")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let lease_id = value
                    .get("lease_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let phase = value
                    .get("phase")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.connected = true;
                self.status = format!("scanning · {phase}");
                self.feed(
                    "lease",
                    format!(
                        "{} · {} · L{} K{}",
                        short(&lease_id, 18),
                        phase,
                        value.get("arm_l").and_then(Value::as_u64).unwrap_or(0),
                        value.get("arm_k").and_then(Value::as_u64).unwrap_or(0)
                    ),
                );
                self.progress = None;
                ui::clear_progress();
                self.lease = Some(LeaseView {
                    identity,
                    lease_id,
                    epoch: value.get("epoch").and_then(Value::as_u64).unwrap_or(0),
                    phase,
                    arm_l: value.get("arm_l").and_then(Value::as_u64).unwrap_or(0) as u32,
                    arm_k: value.get("arm_k").and_then(Value::as_u64).unwrap_or(0) as u32,
                    attempts: value.get("attempts").and_then(Value::as_u64).unwrap_or(0) as u32,
                    anchor_tick: value
                        .get("anchor_tick")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    nonce_start: value
                        .get("nonce_start")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    nonce_count: value
                        .get("nonce_count")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    parent: value
                        .get("parent")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    parent_score: value
                        .get("parent_score")
                        .and_then(Value::as_u64)
                        .map(|v| v as u32),
                    parent_shift: value
                        .get("parent_shift")
                        .and_then(Value::as_u64)
                        .map(|v| v as u32),
                });
            }
            Some("scan_progress") => {
                if !self.progress_matches_lease(&value) {
                    return;
                }
                self.note_best(&value);
                if let Some(walks) = value.get("walks").and_then(Value::as_u64) {
                    let rate = value
                        .get("walks_per_sec")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    self.status = if rate > 0.0 {
                        format!("scanning · {walks} walks · {rate:.1}/s")
                    } else {
                        format!("scanning · {walks} walks")
                    };
                }
                self.progress = Some(value);
            }
            Some("gpu_progress") => {
                if !self.progress_matches_lease(&value) {
                    return;
                }
                let done = value.get("done").and_then(Value::as_bool).unwrap_or(false);
                if done {
                    self.status = "gpu batch complete".to_string();
                }
            }
            Some("lease_attempt") => {
                self.lease_count += 1;
                self.note_best(&value);
                let exit = value
                    .get("exit")
                    .and_then(Value::as_str)
                    .unwrap_or("complete");
                let best = value
                    .get("best_error")
                    .and_then(Value::as_i64)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".to_string());
                self.feed(
                    "scan",
                    format!(
                        "{} · best {best} · {} walks · {exit}",
                        short(
                            value.get("lease_id").and_then(Value::as_str).unwrap_or(""),
                            14
                        ),
                        value.get("walks").and_then(Value::as_u64).unwrap_or(0)
                    ),
                );
                self.status = "waiting for a lease".to_string();
            }
            Some("candidate") => {
                self.candidate_count += 1;
                let score = value.get("score").and_then(Value::as_u64).unwrap_or(0) as u32;
                let shift = value.get("shift").and_then(Value::as_u64).unwrap_or(0) as u32;
                if self.best.is_none_or(|(current_shift, current_error)| {
                    shift > current_shift || (shift == current_shift && score < current_error)
                }) {
                    self.best = Some((shift, score));
                }
                let nonce = value
                    .get("nonce")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(ann) = value.get("ann_hex").and_then(Value::as_str) {
                    if let Some(view) = AnnView::decode(shift, score, nonce.clone(), ann) {
                        let better = self.ann.as_ref().is_none_or(|current| {
                            view.shift > current.shift
                                || (view.shift == current.shift && view.score < current.score)
                        });
                        if better {
                            self.feed(
                                "ann",
                                format!("new best · shift {shift} · error {score} · {nonce}"),
                            );
                            self.ann = Some(view);
                        }
                    }
                }
                self.feed(
                    "candidate",
                    format!(
                        "offset {} · shift {shift} · error {score}",
                        value.get("offset").and_then(Value::as_u64).unwrap_or(0)
                    ),
                );
            }
            Some("submission") => {
                let status = value
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                self.submitted += 1;
                match status {
                    "accepted" | "duplicate" => self.accepted += 1,
                    "rejected" => self.rejected += 1,
                    "pending" => self.pending += 1,
                    _ => {}
                }
                let reason = value
                    .get("reason")
                    .and_then(Value::as_str)
                    .filter(|reason| !reason.is_empty())
                    .map(|reason| format!(" · {reason}"))
                    .unwrap_or_default();
                self.feed(
                    "submit",
                    format!(
                        "{} · {} · error {}{reason}",
                        status,
                        short(
                            value.get("lease_id").and_then(Value::as_str).unwrap_or(""),
                            14
                        ),
                        value.get("score").and_then(Value::as_u64).unwrap_or(0)
                    ),
                );
            }
            Some("pending_retry") => {
                self.pending = value.get("retained").and_then(Value::as_u64).unwrap_or(0);
                if self.pending > 0 {
                    self.feed("wal", format!("pending retry · {} retained", self.pending));
                }
            }
            Some("status") => {
                let status = value
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("status");
                let reason = value.get("reason").and_then(Value::as_str).unwrap_or("");
                self.feed("status", format!("{status} · {reason}"));
                if status != "no_admissible" {
                    self.status = status.to_string();
                }
            }
            _ => {
                if value.get("epoch").is_some() && value.get("leases").is_some() {
                    self.feed(
                        "cycle",
                        format!(
                            "epoch {} · tick {} · candidates {} · accepted {}",
                            value.get("epoch").and_then(Value::as_u64).unwrap_or(0),
                            value.get("tick").and_then(Value::as_u64).unwrap_or(0),
                            value.get("candidates").and_then(Value::as_u64).unwrap_or(0),
                            value.get("accepted").and_then(Value::as_u64).unwrap_or(0)
                        ),
                    );
                }
            }
        }
    }

    fn progress_matches_lease(&self, value: &Value) -> bool {
        let Some(current) = self.lease.as_ref() else {
            return false;
        };
        value.get("lease_id").and_then(Value::as_str) == Some(current.lease_id.as_str())
    }

    fn note_best(&mut self, value: &Value) {
        let Some(shift) = value.get("best_shift").and_then(Value::as_u64) else {
            return;
        };
        let Some(error) = value.get("best_error").and_then(Value::as_u64) else {
            return;
        };
        let candidate = (shift as u32, error as u32);
        if self.best.is_none_or(|(current_shift, current_error)| {
            candidate.0 > current_shift
                || (candidate.0 == current_shift && candidate.1 < current_error)
        }) {
            self.best = Some(candidate);
        }
    }

    fn feed(&mut self, kind: impl Into<String>, text: impl Into<String>) {
        if self.feed.len() >= FEED_LIMIT {
            self.feed.pop_front();
        }
        self.feed.push_back(FeedItem {
            at: Instant::now(),
            kind: kind.into(),
            text: text.into(),
        });
    }

    fn finish(&mut self, result: std::result::Result<Result<()>, tokio::task::JoinError>) {
        self.finished_at = Some(Instant::now());
        match result {
            Ok(Ok(())) => {
                self.finished = Some("worker stopped".to_string());
                self.status = "stopped".to_string();
                self.feed("exit", "worker stopped");
            }
            Ok(Err(error)) => {
                self.error = Some(error.to_string());
                self.finished = Some(format!("worker failed: {error}"));
                self.status = "failed".to_string();
                self.feed("error", format!("worker failed · {error}"));
            }
            Err(error) => {
                self.error = Some(error.to_string());
                self.finished = Some(format!("worker task failed: {error}"));
                self.status = "failed".to_string();
                self.feed("error", format!("worker task failed · {error}"));
            }
        }
    }

    fn draw(&self, frame: &mut Frame) {
        let area = frame.area();
        if area.width < 80 || area.height < 24 {
            let text = Paragraph::new("Terminal too small — need 80×24 or larger")
                .alignment(Alignment::Center)
                .block(Block::bordered());
            frame.render_widget(text, area);
            return;
        }

        let chunks = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(12),
            Constraint::Length(2),
        ])
        .split(area);
        self.draw_header(frame, chunks[0]);
        let body = Layout::horizontal([
            Constraint::Percentage(27),
            Constraint::Min(34),
            Constraint::Percentage(29),
        ])
        .split(chunks[1]);
        self.draw_left(frame, body[0]);
        self.draw_center(frame, body[1]);
        self.draw_feed(frame, body[2]);
        self.draw_footer(frame, chunks[2]);
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let state = if self.finished.is_some() {
            "stopped"
        } else if self.connected {
            "live"
        } else {
            "waiting"
        };
        let gpus = self.gpus.len();
        let devices = if gpus > 0 {
            format!("{} gpu{}", gpus, if gpus == 1 { "" } else { "s" })
        } else {
            format!("{} cpu", self.cpu_threads)
        };
        let left = Line::from(vec![
            Span::styled(
                " GLYPH POOL ",
                Style::default()
                    .fg(Color::Rgb(230, 230, 220))
                    .bg(Color::Rgb(52, 92, 76))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(
                self.worker.clone(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(" · "),
            Span::styled(self.gateway.clone(), Style::default().fg(Color::DarkGray)),
        ]);
        let right = Line::from(vec![
            Span::styled(
                format!(" {state} "),
                Style::default().fg(match state {
                    "live" => TRIT_ONE,
                    "stopped" => Color::DarkGray,
                    "waiting" => TRIT_TWO,
                    _ => Color::DarkGray,
                }),
            ),
            Span::raw(" · "),
            Span::raw(devices),
            Span::raw(" · "),
            Span::raw(format!("{:>6.0}s", self.started.elapsed().as_secs_f64())),
        ]);
        let block = Block::default().borders(Borders::BOTTOM);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let halves = Layout::horizontal([Constraint::Min(30), Constraint::Length(28)]).split(inner);
        frame.render_widget(Paragraph::new(left), halves[0]);
        frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), halves[1]);
    }

    fn draw_left(&self, frame: &mut Frame, area: Rect) {
        let mut lines = Vec::new();
        if let Some(lease) = &self.lease {
            lines.push(kv("identity", short(&lease.identity, 22)));
            lines.push(kv("lease", short(&lease.lease_id, 22)));
            lines.push(kv("epoch", lease.epoch.to_string()));
            lines.push(kv("phase", lease.phase.clone()));
            lines.push(kv("arm", format!("L{} · K{}", lease.arm_l, lease.arm_k)));
            lines.push(kv("attempts", lease.attempts.to_string()));
            lines.push(kv("anchor", lease.anchor_tick.to_string()));
            lines.push(kv(
                "nonce",
                format!("{} + {}", lease.nonce_start, lease.nonce_count),
            ));
            lines.push(kv(
                "parent",
                if lease.parent {
                    format!(
                        "shift {} · score {}",
                        lease.parent_shift.unwrap_or(0),
                        lease
                            .parent_score
                            .map(|score| score.to_string())
                            .unwrap_or_else(|| "-".to_string())
                    )
                } else {
                    "virtual root".to_string()
                },
            ));
            lines.push(Line::default());
        } else {
            lines.push(Line::from(Span::styled(
                "waiting for lease",
                Style::default().fg(Color::DarkGray),
            )));
            lines.push(Line::default());
        }
        let walks = self
            .progress
            .as_ref()
            .and_then(|value| value.get("walks"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rate = self
            .progress
            .as_ref()
            .and_then(|value| value.get("walks_per_sec"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        lines.push(kv("walks", walks.to_string()));
        lines.push(kv("rate", format!("{rate:.1}/s")));
        lines.push(kv(
            "best seen",
            self.best
                .map(|(shift, error)| format!("shift {shift} · error {error}"))
                .unwrap_or_else(|| "-".to_string()),
        ));
        lines.push(kv("leases", self.lease_count.to_string()));
        lines.push(kv("candidates", self.candidate_count.to_string()));
        lines.push(kv(
            "submitted",
            format!(
                "{} · {} ok · {} rej",
                self.submitted, self.accepted, self.rejected
            ),
        ));
        if self.pending > 0 {
            lines.push(kv("pending", self.pending.to_string()));
        }
        lines.push(Line::default());
        lines.push(kv(
            "mode",
            format!(
                "{} · {} cpu{}",
                self.mode,
                self.cpu_threads,
                if self.gpus.is_empty() {
                    String::new()
                } else {
                    format!(" · {} gpu", self.gpus.len())
                }
            ),
        ));
        if let Some(fallback) = &self.fallback {
            lines.push(Line::from(Span::styled(
                format!("fallback: {fallback}"),
                Style::default().fg(TRIT_TWO),
            )));
        }
        lines.push(Line::from(Span::styled(
            format!("log {}", short(&self.log_path, 24)),
            Style::default().fg(Color::DarkGray),
        )));
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(" session ")),
            area,
        );
    }

    fn draw_center(&self, frame: &mut Frame, area: Rect) {
        let title = match &self.ann {
            Some(ann) => format!(
                " ANN · shift {} · error {} · {} ",
                ann.shift,
                ann.score,
                short(&ann.digest, 10)
            ),
            None => " ANN · waiting for first admissible network ".to_string(),
        };
        let block = Block::bordered().title(title);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let Some(ann) = &self.ann else {
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(""),
                    Line::from(Span::styled(
                        "no candidate yet",
                        Style::default().fg(Color::DarkGray),
                    )),
                    Line::from(Span::styled(
                        "the center will show the real 1024-neuron network",
                        Style::default().fg(Color::DarkGray),
                    )),
                ])
                .alignment(Alignment::Center)
                .block(Block::bordered()),
                inner,
            );
            return;
        };
        let sections = Layout::vertical([Constraint::Min(16), Constraint::Length(1)]).split(inner);
        frame.render_widget(
            AnnGrid {
                initial: &ann.initial,
            },
            sections[0],
        );
        let lut_line = format!("LUT  {}", spark(&ann.lut, 27));
        let meta = Line::from(vec![
            Span::styled("■ ", Style::default().fg(TRIT_ONE)),
            Span::raw("1  "),
            Span::styled("■ ", Style::default().fg(TRIT_TWO)),
            Span::raw("2  "),
            Span::styled("■ ", Style::default().fg(TRIT_ZERO)),
            Span::raw("0  "),
            Span::raw(format!("{} targets · ", ann.edge_targets)),
            Span::styled(
                format!(
                    "{} · {} · {}",
                    lut_line,
                    short(&ann.nonce, 14),
                    format_age(ann.received)
                ),
                Style::default().fg(Color::DarkGray),
            ),
        ]);
        frame.render_widget(Paragraph::new(meta), sections[1]);
    }

    fn draw_feed(&self, frame: &mut Frame, area: Rect) {
        let lines: Vec<Line> = self
            .feed
            .iter()
            .rev()
            .take(area.height.saturating_sub(2) as usize)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|item| {
                Line::from(vec![
                    Span::styled(
                        format!(
                            "{:>5.0}s ",
                            item.at.duration_since(self.started).as_secs_f64()
                        ),
                        Style::default().fg(Color::DarkGray),
                    ),
                    Span::styled(
                        format!("{:<9}", short(&item.kind, 9)),
                        Style::default()
                            .fg(kind_color(&item.kind))
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(short(&item.text, 64)),
                ])
            })
            .collect();
        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::bordered().title(" activity "))
                .wrap(Wrap { trim: true }),
            area,
        );
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        let status = self.finished.clone().unwrap_or_else(|| self.status.clone());
        let left = Line::from(vec![
            Span::styled("q", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" quit · "),
            Span::styled("ctrl-c", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(" quit"),
        ]);
        let right = Line::from(Span::styled(
            format!(" {status} "),
            Style::default().fg(if self.error.is_some() {
                Color::Rgb(230, 100, 100)
            } else {
                Color::DarkGray
            }),
        ));
        let halves = Layout::horizontal([Constraint::Length(28), Constraint::Min(20)]).split(area);
        frame.render_widget(Paragraph::new(left), halves[0]);
        frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), halves[1]);
    }
}

impl AnnView {
    fn decode(shift: u32, score: u32, nonce: String, hex_ann: &str) -> Option<Self> {
        let bytes = hex::decode(hex_ann).ok()?;
        if bytes.len() != scoring::ANN_BYTES
            || bytes.len() < LINKS * 2 + scoring::POPULATION + LUT_CELLS
        {
            return None;
        }
        let initial = bytes[LINKS * 2..LINKS * 2 + scoring::POPULATION].to_vec();
        let lut_bytes =
            &bytes[LINKS * 2 + scoring::POPULATION..LINKS * 2 + scoring::POPULATION + LUT_CELLS];
        let mut lut = vec![0u32; 27];
        for &trit in lut_bytes {
            if let Some(slot) = lut.get_mut(trit as usize) {
                *slot += 1;
            }
        }
        let mut targets = [false; scoring::POPULATION];
        for chunk in bytes[..LINKS * 2].chunks_exact(2) {
            let index = u16::from_le_bytes([chunk[0], chunk[1]]) as usize;
            if index < targets.len() {
                targets[index] = true;
            }
        }
        let digest = hex::encode(&scoring::ann_digest(&bytes)[..4]);
        Some(Self {
            shift,
            score,
            nonce,
            digest,
            initial,
            lut,
            edge_targets: targets.iter().filter(|target| **target).count(),
            received: Instant::now(),
        })
    }
}

struct AnnGrid<'a> {
    initial: &'a [u8],
}

impl Widget for AnnGrid<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        const SIDE: usize = 32;
        const ROWS: usize = SIDE / 2;
        if self.initial.len() < SIDE * SIDE || area.width < SIDE as u16 || area.height < ROWS as u16
        {
            return;
        }
        let x0 = area.x + area.width.saturating_sub(SIDE as u16) / 2;
        let y0 = area.y + area.height.saturating_sub(ROWS as u16) / 2;
        for row in 0..ROWS {
            for col in 0..SIDE {
                let top = self.initial[row * 2 * SIDE + col] as usize;
                let bottom = self.initial[(row * 2 + 1) * SIDE + col] as usize;
                let cell = &mut buf[(x0 + col as u16, y0 + row as u16)];
                cell.set_symbol("▀");
                cell.set_style(Style::default().fg(trit_color(top)).bg(trit_color(bottom)));
            }
        }
    }
}

fn trit_color(value: usize) -> Color {
    match value {
        1 => TRIT_ONE,
        2 => TRIT_TWO,
        _ => TRIT_ZERO,
    }
}

fn kind_color(kind: &str) -> Color {
    match kind {
        "ann" => TRIT_ONE,
        "candidate" => TRIT_TWO,
        "submit" => Color::Rgb(130, 170, 230),
        "error" => Color::Rgb(230, 100, 100),
        "scan" | "lease" | "cycle" => Color::Rgb(170, 180, 170),
        _ => Color::DarkGray,
    }
}

fn kv(label: &str, value: impl Into<String>) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<10}"), Style::default().fg(Color::DarkGray)),
        Span::raw(value.into()),
    ])
}

fn short(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    let head: String = value.chars().take(limit.saturating_sub(1)).collect();
    format!("{head}…")
}

fn format_age(at: Instant) -> String {
    format!("seen {:.0}s ago", at.elapsed().as_secs_f64())
}

fn spark(values: &[u32], width: usize) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let max = values.iter().copied().max().unwrap_or(0).max(1);
    values
        .iter()
        .take(width)
        .map(|value| BLOCKS[((*value as usize * (BLOCKS.len() - 1)) / max as usize).min(7)])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ann_decoding_uses_canonical_offsets() {
        let mut bytes = vec![0u8; scoring::ANN_BYTES];
        for (index, slot) in bytes[..LINKS * 2].chunks_exact_mut(2).enumerate() {
            slot.copy_from_slice(&((index % scoring::POPULATION) as u16).to_le_bytes());
        }
        for (index, slot) in bytes[LINKS * 2..LINKS * 2 + scoring::POPULATION]
            .iter_mut()
            .enumerate()
        {
            *slot = (index % 3) as u8;
        }
        for slot in &mut bytes[LINKS * 2 + scoring::POPULATION..] {
            *slot = 2;
        }
        let view = AnnView::decode(3, 1200, "deadbeef".to_string(), &hex::encode(bytes))
            .expect("valid ANN");
        assert_eq!(view.shift, 3);
        assert_eq!(view.score, 1200);
        assert_eq!(view.initial[0], 0);
        assert_eq!(view.initial[1], 1);
        assert_eq!(view.lut[2], LUT_CELLS as u32);
        assert_eq!(view.edge_targets, scoring::POPULATION);
    }

    #[test]
    fn duplicate_submission_counts_as_accepted() {
        let mut app = App::new(
            "worker".to_string(),
            "http://gateway".to_string(),
            "/tmp/log".to_string(),
        );
        app.apply(serde_json::json!({
            "event": "submission",
            "lease_id": "l_1",
            "score": 4100,
            "status": "duplicate"
        }));
        assert_eq!(app.accepted, 1);
        assert_eq!(app.rejected, 0);
    }

    #[test]
    fn stale_lease_progress_is_discarded() {
        let mut app = App::new(
            "worker".to_string(),
            "http://gateway".to_string(),
            "/tmp/log".to_string(),
        );
        app.apply(serde_json::json!({
            "event": "lease",
            "identity": "id",
            "lease_id": "l_old",
            "phase": "root"
        }));
        app.apply(serde_json::json!({
            "event": "scan_progress",
            "lease_id": "l_old",
            "walks": 8
        }));
        assert!(app.progress.is_some());
        app.apply(serde_json::json!({
            "event": "lease",
            "identity": "id",
            "lease_id": "l_new",
            "phase": "root"
        }));
        assert!(app.progress.is_none());
        app.apply(serde_json::json!({
            "event": "scan_progress",
            "lease_id": "l_old",
            "walks": 99
        }));
        assert!(app.progress.is_none());
        app.apply(serde_json::json!({
            "event": "scan_progress",
            "lease_id": "l_new",
            "walks": 9
        }));
        assert_eq!(
            app.progress
                .as_ref()
                .and_then(|v| v.get("walks"))
                .and_then(Value::as_u64),
            Some(9)
        );
    }

    #[test]
    fn draining_the_queue_applies_final_events() {
        let mut app = App::new(
            "worker".to_string(),
            "http://gateway".to_string(),
            "/tmp/log".to_string(),
        );
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(serde_json::json!({
            "event": "submission",
            "lease_id": "l_1",
            "score": 4100,
            "status": "accepted"
        }))
        .expect("queue");
        drain_events(&mut app, &mut rx);
        assert_eq!(app.accepted, 1);
    }

    #[test]
    fn eight_by_twenty_four_terminal_fits_the_ann_grid() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new(
            "worker".to_string(),
            "http://gateway".to_string(),
            "/tmp/log".to_string(),
        );
        let mut initial = vec![0u8; scoring::POPULATION];
        for (index, trit) in initial.iter_mut().enumerate() {
            *trit = (index % 3) as u8;
        }
        app.ann = Some(AnnView {
            shift: 95,
            score: 2909,
            nonce: "deadbeef".to_string(),
            digest: "12345678".to_string(),
            initial,
            lut: vec![1; 27],
            edge_targets: 1024,
            received: Instant::now(),
        });
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("ANN"));
        assert!(text.contains('▀'));
        assert!(!text.contains("Terminal too small"));
    }

    #[test]
    fn candidate_event_updates_the_displayed_network() {
        let mut app = App::new(
            "worker".to_string(),
            "http://gateway".to_string(),
            "/tmp/log".to_string(),
        );
        let ann = vec![0u8; scoring::ANN_BYTES];
        app.apply(serde_json::json!({
            "event": "candidate",
            "lease_id": "l_1",
            "offset": 7,
            "nonce": "00",
            "score": 4067,
            "shift": 0,
            "ann_hex": hex::encode(ann),
        }));
        assert!(app.ann.is_some());
        assert_eq!(app.candidate_count, 1);
        assert_eq!(
            app.feed.back().map(|item| item.kind.as_str()),
            Some("candidate")
        );
    }

    #[test]
    fn app_renders_the_ann_panel_with_a_real_network() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = App::new(
            "worker".to_string(),
            "http://gateway".to_string(),
            "/tmp/log".to_string(),
        );
        let mut initial = vec![0u8; scoring::POPULATION];
        for (index, trit) in initial.iter_mut().enumerate() {
            *trit = (index % 3) as u8;
        }
        app.ann = Some(AnnView {
            shift: 95,
            score: 2909,
            nonce: "deadbeef".to_string(),
            digest: "12345678".to_string(),
            initial,
            lut: vec![1; 27],
            edge_targets: 1024,
            received: Instant::now(),
        });
        app.status = "scanning".to_string();
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("ANN"));
        assert!(text.contains("2909"));
        assert!(text.contains('▀'));
    }

    #[test]
    fn status_events_without_event_name_reach_the_feed() {
        let mut app = App::new(
            "worker".to_string(),
            "http://gateway".to_string(),
            "/tmp/log".to_string(),
        );
        app.apply(serde_json::json!({
            "status": "not_configured",
            "lease_id": "l_1",
            "reason": "missing task data"
        }));
        assert_eq!(
            app.feed.back().map(|item| item.kind.as_str()),
            Some("status")
        );
        assert_eq!(app.status, "not_configured");
    }

    #[test]
    fn malformed_ann_is_rejected() {
        assert!(AnnView::decode(0, 0, String::new(), "00").is_none());
        assert!(AnnView::decode(0, 0, String::new(), "zz").is_none());
    }
    #[test]
    fn ann_grid_renders_trit_pairs() {
        let mut initial = vec![0u8; scoring::POPULATION];
        initial[0] = 1;
        initial[32] = 2;
        let mut buffer = Buffer::empty(Rect::new(0, 0, 32, 16));
        AnnGrid { initial: &initial }.render(Rect::new(0, 0, 32, 16), &mut buffer);
        assert_eq!(buffer[(0, 0)].symbol(), "▀");
        assert_eq!(buffer[(0, 0)].fg, TRIT_ONE);
        assert_eq!(buffer[(0, 0)].bg, TRIT_TWO);
        assert_eq!(buffer[(31, 15)].fg, TRIT_ZERO);
    }
}
