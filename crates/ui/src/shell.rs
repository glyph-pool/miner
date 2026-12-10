//! The OpenTUI shell: one scrolling dashboard, a fixed header, a status bar,
//! and the `Ctrl+K` settings overlay.
//!
//! Only this module touches chrome widgets. The mining supervisor is polled on
//! a timer; the UI thread never blocks on the network, the scorer, or a channel.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use opentui::prelude::*;

use crate::UiConfig;
use crate::app::MiningFeed;
use crate::icons;
use crate::pages::{MainPage, PageCtx, SettingsOverlay, UiState};
use crate::theme::{Theme, Tone};

/// Below this the shell shows a size gate instead of a cramped layout.
pub const MIN_WIDTH: u16 = 80;
pub const MIN_HEIGHT: u16 = 24;

/// Global key hints shown in the footer, help, and settings overlay.
pub const KEY_HINTS: &[(&str, &str)] = &[
    ("ctrl+k", "settings"),
    ("↑↓", "scroll"),
    ("pgup/pgdn", "page"),
    ("r", "refresh"),
    ("R", "reconnect"),
    ("space", "pause/resume"),
    ("?", "keys"),
    ("q", "quit"),
];

/// The subset that fits one footer line at the minimum width.
const FOOTER_HINTS: &[(&str, &str)] = &[
    ("ctrl+k", "settings"),
    ("r", "refresh"),
    ("R", "reconnect"),
    ("?", "keys"),
    ("q", "quit"),
];

const POLL_INTERVAL: Duration = Duration::from_millis(250);
const SETTINGS_WIDTH: u16 = 76;
/// Two header lines plus the status bar sit around the scrolling grid.
const CHROME_HEIGHT: u16 = 3;

/// Builds the app, installs handlers, and runs until quit.
pub(crate) fn run(config: UiConfig, feed: MiningFeed) -> anyhow::Result<()> {
    let theme = Theme::dark();
    let options = AppOptions::default()
        .with_theme(theme.app_theme())
        .with_title("glyph-miner");
    let app = App::new(options)?;
    let shell = Rc::new(RefCell::new(Shell::new(&app, config, feed)));
    install(&app, &shell);
    app.run()?;
    Ok(())
}

/// Installs the shell's key, resize, and timer handlers. Shared with tests so
/// the real key path is exercised.
fn install(app: &App, shell: &Rc<RefCell<Shell>>) {
    let weak = Rc::downgrade(shell);
    app.on_key_capture({
        let weak = weak.clone();
        move |cx, key| {
            if let Some(shell) = weak.upgrade() {
                shell.borrow_mut().handle_key(cx, key);
            }
        }
    });
    app.on_resize({
        let weak = weak.clone();
        move |cx, _width, _height| {
            if let Some(shell) = weak.upgrade() {
                shell.borrow_mut().resize(cx.app());
            }
        }
    });
    app.set_interval(POLL_INTERVAL, {
        let weak = weak.clone();
        move |cx| {
            if let Some(shell) = weak.upgrade() {
                shell.borrow_mut().tick(cx.app());
            }
        }
    });
}

struct Shell {
    config: UiConfig,
    theme: Theme,
    feed: MiningFeed,
    state: UiState,
    page: MainPage,
    settings: SettingsOverlay,
    clock: String,
    show_help: bool,
    confirm_quit: bool,
    dirty: bool,
    // Widgets.
    main: View,
    header_left: Text,
    header_right: Text,
    header_identity: Text,
    scroll: ScrollBox,
    status: Text,
    hints: Text,
    settings_root: View,
    settings_text: Text,
    help: View,
    quit: View,
    quit_text: Text,
    size_gate: View,
    size_text: Text,
}

impl Shell {
    fn new(app: &App, config: UiConfig, feed: MiningFeed) -> Self {
        let theme = Theme::dark();
        let state = UiState::initial(&config);
        let clock = utc_hms();
        app.root().bg(theme.background);

        // Header: brand, mode/algorithm/network, then the compact identity line.
        let header_left = text_line(app).grow(1.0);
        let header_right = text_line(app).shrink(0.0);
        let header_top = View::new(app)
            .row()
            .height(1)
            .shrink(0.0)
            .bg(theme.surface)
            .padding_x(1)
            .child(&header_left)
            .child(&header_right);
        let header_identity = text_line(app);
        let header_bottom = View::new(app)
            .row()
            .height(1)
            .shrink(0.0)
            .bg(theme.surface)
            .padding_x(1)
            .child(&header_identity);
        let header = View::new(app)
            .column()
            .height(2)
            .shrink(0.0)
            .child(&header_top)
            .child(&header_bottom);

        // One scrolling body. Cards keep their natural height; only the
        // viewport clips, and the scrollbar appears only when content overflows.
        let scroll = ScrollBox::new(app)
            .grow(1.0)
            .scrollbars(true)
            .vertical_scrollbar_always(false);

        // Status bar: live session state on the left, key hints on the right.
        let status = text_line(app).grow(1.0);
        let hints = text_line(app).shrink(0.0);
        let status_row = View::new(app)
            .row()
            .height(1)
            .shrink(0.0)
            .bg(theme.surface)
            .padding_x(1)
            .child(&status)
            .child(&hints);

        let main = View::new(app)
            .column()
            .grow(1.0)
            .child(&header)
            .child(&scroll)
            .child(&status_row);

        // Overlays and the size gate.
        let settings_text = Text::new(app, "").wrap(WrapMode::None).truncate(true);
        let settings_card = View::new(app)
            .column()
            .width(SETTINGS_WIDTH)
            .border(BorderStyle::Rounded)
            .border_color(theme.accent)
            .title(" SETTINGS · CTRL+K ")
            .title_color(theme.bold)
            .bg(theme.surface)
            .padding_x(1)
            .child(&settings_text);
        let settings_root = View::new(app)
            .absolute()
            .position(Edge::Left, 0)
            .position(Edge::Top, 0)
            .width(Length::Percent(100.0))
            .height(Length::Percent(100.0))
            .justify(Justify::Center)
            .align_items(Align::Center)
            .bg(theme.background)
            .z_index(40)
            .visible(false)
            .child(&settings_card);

        let help = modal(app, &theme, " KEY MAP ", 66, help_content(&theme));
        let quit_text = Text::new(app, "").wrap(WrapMode::None).height(4);
        let quit = modal_with(app, &theme, " QUIT ", 66, &quit_text);
        let size_text = Text::new(app, "").wrap(WrapMode::None).height(1);
        let size_gate = View::new(app)
            .column()
            .padding(1)
            .gap(0)
            .bg(theme.background)
            .child(
                &Text::new(app, format!("{} GLYPH POOL / MINER", icons::LOGO))
                    .fg(theme.bold)
                    .bold()
                    .height(1),
            )
            .child(&Text::new(app, "").height(1))
            .child(&Text::new(app, "terminal too small").fg(theme.fg).height(1))
            .child(&size_text)
            .child(
                &Text::new(app, "resize to continue · ctrl+c quit")
                    .fg(theme.dim)
                    .height(1),
            );

        let mut shell = Self {
            config,
            theme,
            feed,
            state,
            page: MainPage::default(),
            settings: SettingsOverlay::new(),
            clock,
            show_help: false,
            confirm_quit: false,
            dirty: true,
            main,
            header_left,
            header_right,
            header_identity,
            scroll,
            status,
            hints,
            settings_root,
            settings_text,
            help,
            quit,
            quit_text,
            size_gate,
            size_text,
        };
        app.root().add(&shell.main);
        app.root().add(&shell.settings_root);
        app.root().add(&shell.help);
        app.root().add(&shell.quit);
        app.root().add(&shell.size_gate);
        app.focus(&shell.scroll);
        shell.page.sample(&shell.state);
        shell.refresh(app);
        shell
    }

    fn handle_key(&mut self, cx: &mut Cx<'_>, key: &KeyEvent) {
        let app = cx.app();
        if key.matches("ctrl+c") {
            app.quit();
            cx.stop_propagation();
            return;
        }
        if key.matches("ctrl+k") {
            self.toggle_settings();
            self.refresh(app);
            cx.stop_propagation();
            cx.prevent_default();
            return;
        }
        if self.settings.open {
            if key.matches("escape") || key.matches("q") {
                self.settings.close();
                self.dirty = true;
                self.refresh(app);
            } else if key.matches("up") || key.matches("k") {
                let len = self.settings_rows().len();
                self.settings.move_selection(-1, len);
                self.refresh(app);
            } else if key.matches("down") || key.matches("j") {
                let len = self.settings_rows().len();
                self.settings.move_selection(1, len);
                self.refresh(app);
            } else if key.matches("enter") {
                if let Some(command) = self.settings.activate(&self.state, &self.config) {
                    self.feed.send(command);
                }
                self.refresh(app);
            }
            cx.stop_propagation();
            cx.prevent_default();
            return;
        }
        if self.show_help {
            if key.matches("escape") || key.matches("?") {
                self.show_help = false;
                self.refresh(app);
            }
            cx.stop_propagation();
            return;
        }
        if self.confirm_quit {
            if key.matches("enter") {
                app.quit();
            } else if key.matches("escape") {
                self.confirm_quit = false;
                self.refresh(app);
            }
            cx.stop_propagation();
            return;
        }
        if key.matches("?") {
            self.show_help = true;
            self.refresh(app);
            cx.stop_propagation();
            return;
        }
        if key.matches("q") {
            if self.state.pending_shares() > 0 {
                self.confirm_quit = true;
                let inflight = self.state.shares.inflight;
                let queued = self.state.shares.queued;
                self.quit_text.set_text(format!(
                    " {inflight} in-flight and {queued} queued share(s) are unresolved.\n\
                     Quitting stops production; unresolved shares stay queued.\n\
                     \n [enter] quit        [esc] keep mining"
                ));
                self.refresh(app);
                return;
            }
            app.quit();
            return;
        }
        if key.matches("R") {
            self.feed.send(mining::MiningCommand::Reconnect);
            cx.stop_propagation();
            return;
        }
        if key.matches("r") {
            self.feed.send(mining::MiningCommand::Refresh);
            cx.stop_propagation();
            return;
        }
        if key.matches("space") {
            let command = if self.state.paused {
                mining::MiningCommand::Resume
            } else {
                mining::MiningCommand::Pause
            };
            self.feed.send(command);
            cx.stop_propagation();
            cx.prevent_default();
            return;
        }
        // Body scrolling: one line, one page, or the ends.
        let action = if key.matches("up") || key.matches("k") {
            Some(ScrollAction::Up)
        } else if key.matches("down") || key.matches("j") {
            Some(ScrollAction::Down)
        } else if key.matches("pageup") {
            Some(ScrollAction::PageUp)
        } else if key.matches("pagedown") {
            Some(ScrollAction::PageDown)
        } else if key.matches("home") {
            Some(ScrollAction::Top)
        } else if key.matches("end") {
            Some(ScrollAction::Bottom)
        } else {
            None
        };
        if let Some(action) = action {
            self.scroll.perform(action);
            cx.stop_propagation();
            cx.prevent_default();
        }
    }

    fn toggle_settings(&mut self) {
        self.settings.toggle();
        self.show_help = false;
        self.confirm_quit = false;
        self.dirty = true;
    }

    fn settings_rows(&self) -> Vec<crate::pages::SettingRow> {
        self.settings.rows(&self.state, &self.config)
    }

    fn tick(&mut self, app: &App) {
        let mut dirty = false;
        if let Some(snapshot) = self.feed.drain() {
            let next = UiState::from_snapshot(&snapshot, &self.config);
            if next != self.state {
                self.state = next;
                dirty = true;
            }
        }
        self.page.sample(&self.state);
        let clock = utc_hms();
        if clock != self.clock {
            self.clock = clock;
        }
        self.dirty |= dirty;
        self.refresh(app);
    }

    fn resize(&mut self, app: &App) {
        self.dirty = true;
        self.refresh(app);
    }

    /// Repaints the chrome every call and rebuilds the page only when dirty.
    fn refresh(&mut self, app: &App) {
        let (width, height) = app.size();
        let small = width < MIN_WIDTH || height < MIN_HEIGHT;
        self.main.visible(!small);
        self.size_gate.visible(small);
        self.settings_root.visible(self.settings.open && !small);
        self.help.visible(self.show_help && !small);
        self.quit.visible(self.confirm_quit && !small);
        if small {
            self.size_text.set_text(format!(
                "{}x{} · requires {MIN_WIDTH}x{MIN_HEIGHT}",
                width, height
            ));
            return;
        }
        self.update_header();
        self.update_footer(app);
        if self.settings.open {
            let inner = SETTINGS_WIDTH.saturating_sub(4);
            let spans = self
                .settings
                .content(&self.theme, &self.state, &self.config, inner);
            self.settings_text.set_text(spans);
            self.settings_root.visible(true);
        }
        if self.dirty {
            self.render_body(app);
            self.dirty = false;
        }
    }

    fn update_header(&mut self) {
        let version = self.config.version.clone();
        let mode = crate::pages::main::header_mode(&self.state, &self.config);
        let mut left = vec![
            format!(" {} ", icons::LOGO).fg(self.theme.accent).bold(),
            format!("GLYPH POOL MINER v{version}")
                .fg(self.theme.bold)
                .bold(),
            "  ·  ".fg(self.theme.dim),
            mode.fg(self.theme.muted),
        ];
        if !self.state.rig_configured {
            left.push("  ·  rig required".to_owned().fg(self.theme.warning));
        }
        self.header_left.set_text(left);
        self.header_right
            .set_text(vec![format!("{} UTC", self.clock).fg(self.theme.dim)]);

        let mut identity =
            vec![crate::pages::main::header_network(&self.state).fg(self.theme.muted)];
        if let Some(epoch) = &self.state.epoch {
            identity.push("  ·  ".fg(self.theme.dim));
            identity.push(format!("epoch {} {}", epoch.epoch, epoch.phase).fg(self.theme.muted));
        }
        self.header_identity.set_text(identity);
    }

    fn update_footer(&mut self, app: &App) {
        let state = &self.state;
        let theme = self.theme;
        let compact = app.size().0 < 110;

        let hints_list: &[(&str, &str)] = if compact {
            &[
                ("ctrl+k", "settings"),
                ("↑↓", "scroll"),
                ("?", "help"),
                ("q", "quit"),
            ]
        } else {
            FOOTER_HINTS
        };
        let mut hints: Vec<Span<'static>> = Vec::with_capacity(hints_list.len() * 3 + 1);
        let mut hints_width = 0usize;
        if !hints_list.is_empty() {
            hints.push(" · ".to_owned().fg(theme.dim));
            hints_width += 3;
        }
        for (index, (key, action)) in hints_list.iter().enumerate() {
            let separator = if index > 0 { 3 } else { 0 };
            hints_width += separator + key.chars().count() + 1 + action.chars().count();
            if index > 0 {
                hints.push(" · ".to_owned().fg(theme.dim));
            }
            hints.push((*key).to_owned().fg(theme.muted));
            hints.push(format!(" {action}").fg(theme.dim));
        }
        self.hints.set_text(hints);

        // The status text gets whatever the hints leave, minus padding and a
        // spare cell so the styled runs never trigger per-span truncation.
        let available = usize::from(app.size().0)
            .saturating_sub(2)
            .saturating_sub(hints_width)
            .saturating_sub(1);
        let mut spans: Vec<Span<'static>> = Vec::with_capacity(20);
        let mut used = 0usize;
        spans.push(format!(" {} ", icons::LOGO).fg(theme.accent).bold());
        let mut push = |text: String, tone: Tone, used: &mut usize| {
            let length = text.chars().count();
            if *used + length > available {
                return false;
            }
            *used += length;
            spans.push(text.fg(tone.color(&theme)));
            true
        };
        let _ = push(
            state.connection.label().to_owned(),
            state.connection.tone(),
            &mut used,
        );
        let rate = state
            .hashrate
            .as_ref()
            .and_then(|hashrate| hashrate.hashes_per_second.parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(crate::pages::main::format_rate)
            .unwrap_or_else(|| "—".to_owned());
        if push(" · ".to_owned(), Tone::Dim, &mut used) {
            push(rate, Tone::Normal, &mut used);
        }
        let total = state.shares.accepted + state.shares.rejected;
        let percent = if total > 0 {
            format!(
                " ({:.2}%)",
                state.shares.rejected as f64 / total as f64 * 100.0
            )
        } else {
            " (—)".to_owned()
        };
        if push(" · A ".to_owned(), Tone::Muted, &mut used) {
            push(
                format!(
                    "{} R:{}",
                    crate::pages::main::format_count(state.shares.accepted),
                    crate::pages::main::format_count(state.shares.rejected)
                ),
                if state.shares.rejected > 0 {
                    Tone::Warning
                } else {
                    Tone::Success
                },
                &mut used,
            );
            push(percent, Tone::Muted, &mut used);
        }
        if !compact {
            let uptime = state
                .connected_since
                .map(|since| {
                    crate::pages::main::duration_text(
                        crate::pages::main::now_ms().saturating_sub(since),
                    )
                })
                .unwrap_or_else(|| "—".to_owned());
            if push(" · up ".to_owned(), Tone::Muted, &mut used) {
                push(uptime, Tone::Muted, &mut used);
            }
            if let Some(epoch) = &state.epoch
                && push(" · epoch ".to_owned(), Tone::Muted, &mut used)
            {
                push(epoch.phase.clone(), Tone::Muted, &mut used);
            }
        }
        self.status.set_text(spans);
    }

    fn render_body(&mut self, app: &App) {
        let (width, height) = app.size();
        let Shell {
            theme,
            state,
            config,
            scroll,
            page,
            feed,
            ..
        } = self;
        let ctx = PageCtx {
            app,
            theme,
            width,
            height: height.saturating_sub(CHROME_HEIGHT),
            state,
            config,
            commands: feed.commands(),
        };
        let content = scroll.content_view();
        content.clear();
        page.render(&ctx, content);
    }
}

/// One-row text with no wrapping, clipped to its layout width.
fn text_line(app: &App) -> Text {
    Text::new(app, "")
        .wrap(WrapMode::None)
        .truncate(true)
        .height(1)
}

/// A centered modal over a dimming, opaque backdrop. The card content is
/// supplied by the caller.
fn modal(app: &App, theme: &Theme, title: &str, width: u16, content: Vec<Span<'static>>) -> View {
    let text = Text::new(app, content).wrap(WrapMode::None).truncate(true);
    modal_with(app, theme, title, width, &text)
}

fn modal_with(app: &App, theme: &Theme, title: &str, width: u16, content: &Text) -> View {
    let card = View::new(app)
        .column()
        .width(width)
        .border(BorderStyle::Rounded)
        .border_color(theme.accent)
        .title(title)
        .title_color(theme.bold)
        .bg(theme.surface)
        .padding_x(1)
        .child(content);
    View::new(app)
        .absolute()
        .position(Edge::Left, 0)
        .position(Edge::Top, 0)
        .width(Length::Percent(100.0))
        .height(Length::Percent(100.0))
        .justify(Justify::Center)
        .align_items(Align::Center)
        .bg(theme.background)
        .z_index(40)
        .visible(false)
        .child(&card)
}

fn help_content(theme: &Theme) -> Vec<Span<'static>> {
    let rows = [
        (" KEYS", Tone::Accent),
        (
            "  ctrl+k  settings overlay (↑↓ select, enter) ",
            Tone::Normal,
        ),
        ("  ↑↓/j k  scroll the page one line", Tone::Normal),
        ("  pgup/pgdn  page; home/end  top/bottom", Tone::Normal),
        ("  r       refresh the pool session", Tone::Normal),
        ("  R       reconnect", Tone::Normal),
        ("  space   pause or resume scoring", Tone::Normal),
        ("  ?       this key map; esc closes", Tone::Normal),
        ("  q       quit; ctrl+c quits immediately", Tone::Normal),
        ("", Tone::Dim),
        (
            "  absent values stay as — and are never invented",
            Tone::Muted,
        ),
        ("  only the accounting mode changes at runtime", Tone::Muted),
        ("", Tone::Dim),
        ("  esc or ? closes", Tone::Dim),
    ];
    let mut spans = Vec::with_capacity(rows.len() * 2);
    for (index, (line, tone)) in rows.iter().enumerate() {
        if index > 0 {
            spans.push("\n".to_owned().fg(theme.fg));
        }
        spans.push((*line).to_owned().fg(tone.color(theme)));
    }
    spans
}

/// UTC `HH:MM:SS`, independent of the local timezone.
fn utc_hms() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let second = seconds % 60;
    let minute = (seconds / 60) % 60;
    let hour = (seconds / 3600) % 24;
    format!("{hour:02}:{minute:02}:{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentui::testing::TestApp;

    fn config() -> UiConfig {
        UiConfig {
            api_url: "https://api.test".to_owned(),
            ws_url: "wss://ws.test/gpp".to_owned(),
            version: "0.2.1".to_owned(),
            channel: "stable".to_owned(),
            rig_masked: Some("abcd…wxyz".to_owned()),
            rig_source: "file".to_owned(),
            rig_storage: Some(std::path::PathBuf::from("/tmp/credentials")),
            accounting_mode: Some("solo".to_owned()),
            threads: 4,
            device: "cpu".to_owned(),
            ..UiConfig::default()
        }
    }

    fn shell_at(width: u16, height: u16) -> (TestApp, Rc<RefCell<Shell>>) {
        let app = TestApp::with_options(
            width,
            height,
            AppOptions::default().with_theme(Theme::dark().app_theme()),
        );
        let shell = Rc::new(RefCell::new(Shell::new(
            &app,
            config(),
            MiningFeed::disconnected(),
        )));
        install(&app, &shell);
        (app, shell)
    }

    fn seeded_state() -> UiState {
        use crate::pages::{
            ConnectionKind, DeviceInfo, HashrateInfo, LogInfo, SharesInfo, WorkerInfo,
        };
        let device =
            |id: &str, model: &str, rate: &str, util: f64, temp: f64, power: f64| DeviceInfo {
                id: id.to_owned(),
                hashes_per_second: rate.to_owned(),
                kind: Some(if id == "cpu" { "cpu" } else { "gpu" }.to_owned()),
                model: Some(model.to_owned()),
                utilization_percent: Some(util),
                temperature_c: Some(temp),
                power_w: Some(power),
                fan_percent: Some(66.0),
                core_clock_mhz: Some(2745),
                memory_used_mb: Some(10501),
                memory_total_mb: Some(24576),
                threads: (id == "cpu").then_some(32),
                ..DeviceInfo::default()
            };
        let mut state = UiState {
            connection: ConnectionKind::Ready,
            rig_configured: true,
            rig_masked: Some("abcd…wxyz".to_owned()),
            endpoint: Some("wss://pool.glyphq.org/ws".to_owned()),
            rtt_ms: Some(28.0),
            device: "cpu+gpu".to_owned(),
            hashrate: Some(HashrateInfo {
                hashes_per_second: "4892000000".to_owned(),
                window_ms: 1_000,
                devices: vec![
                    device("cpu", "Ryzen 9", "1736000000", 96.8, 71.2, 142.4),
                    device(
                        "gpu0",
                        "NVIDIA GeForce RTX 3090",
                        "1879000000",
                        99.0,
                        63.0,
                        311.0,
                    ),
                    device(
                        "gpu1",
                        "NVIDIA GeForce RTX 3090",
                        "1277000000",
                        99.0,
                        61.0,
                        199.8,
                    ),
                ],
            }),
            shares: SharesInfo {
                submitted: 14_363,
                accepted: 14_326,
                rejected: 37,
                stale: 21,
                ..SharesInfo::default()
            },
            worker: WorkerInfo {
                state: crate::pages::RunState::Running,
                attempts: 1_234,
                ..WorkerInfo::default()
            },
            logs: vec![
                LogInfo {
                    at: 3_600_000,
                    kind: crate::pages::LogKind::Info,
                    message: "share accepted (8573721) +343.1 MH/s".to_owned(),
                },
                LogInfo {
                    at: 3_600_000,
                    kind: crate::pages::LogKind::Warn,
                    message: "pool requested reconnect".to_owned(),
                },
            ],
            ..UiState::default()
        };
        state.worker.elapsed_ms = 0;
        state
    }

    fn seed(app: &TestApp, shell: &Rc<RefCell<Shell>>) {
        let mut shell = shell.borrow_mut();
        shell.state = seeded_state();
        shell.page = MainPage::default();
        shell.dirty = true;
        shell.refresh(app);
    }

    #[test]
    fn the_main_page_renders_the_grid_and_status_at_80x24() {
        let (app, shell) = shell_at(80, 24);
        seed(&app, &shell);
        let text = app.render().text();
        for label in [
            "GLYPH POOL MINER",
            "v0.2.1",
            "mode cpu",
            "SUMMARY",
            "HASHRATE",
            "SHARES",
            "POOL",
            "NETWORK · POOL",
        ] {
            assert!(text.contains(label), "missing {label}: {text}");
        }
        assert!(text.contains("ctrl+k settings"), "{text}");
        assert!(text.contains("q quit"), "{text}");
        assert!(!text.contains("terminal too small"), "{text}");
        // The grid is taller than the viewport, so the last band is reached by
        // scrolling; neither the panels nor the status bar are clipped.
        app.press("end");
        let text = app.render().text();
        for label in ["PERFORMANCE", "LOG", "CTRL", "CPU", "GPU"] {
            assert!(text.contains(label), "missing {label}: {text}");
        }
        let capture = app.render();
        assert!(capture.row(22).contains('╰'), "{}", capture.row(22));
        assert!(capture.row(23).contains("q quit"), "{}", capture.row(23));
    }

    #[test]
    fn a_tall_terminal_shows_every_panel() {
        let (app, shell) = shell_at(140, 40);
        seed(&app, &shell);
        let text = app.render().text();
        for label in [
            "NETWORK · POOL",
            "SUMMARY",
            "HASHRATE",
            "SHARES",
            "POOL",
            "CPU",
            "GPU · 2 devices",
            "UTIL / POWER",
            "PERFORMANCE",
            "LOG",
            "CONTROLS · CONFIG",
        ] {
            assert!(text.contains(label), "missing {label}: {text}");
        }
        assert!(text.contains("14,326"), "{text}");
        assert!(text.contains("RTX3090"), "{text}");
        assert!(text.contains("share accepted"), "{text}");
        assert!(text.contains("A 14,326 R:37"), "{text}");
        let capture = app.render();
        assert!(capture.row(38).contains('╰'), "{}", capture.row(38));
        assert!(capture.row(39).contains("q quit"), "{}", capture.row(39));
    }

    #[test]
    fn scrolling_reaches_the_same_panels_and_returns_to_the_top() {
        let (app, _shell) = shell_at(80, 24);
        let top = app.render().row(2).to_string();
        assert!(top.contains('╭'), "{top}");
        app.press("end");
        let bottom = app.render();
        assert!(bottom.text().contains("PERFORMANCE"), "{}", bottom.text());
        app.press("home");
        let top_again = app.render().row(2).to_string();
        assert_eq!(top, top_again);
    }

    #[test]
    fn ctrl_k_lists_every_setting() {
        let (app, shell) = shell_at(80, 24);
        app.press("ctrl+k");
        let text = app.render().text();
        for label in [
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
            assert!(text.contains(label), "missing {label}: {text}");
        }
        assert!(text.contains("read-only"), "{text}");
        for _ in 0..6 {
            app.press("down");
        }
        assert_eq!(shell.borrow().settings.selected, 6);
        assert_eq!(shell.borrow().settings_rows()[6].label, "ACCOUNTING MODE");
        // Esc returns to the page.
        app.press("escape");
        let text = app.render().text();
        assert!(text.contains("SUMMARY"), "{text}");
        assert!(!text.contains("API URL"), "{text}");
    }

    #[test]
    fn a_small_terminal_shows_the_gate_instead_of_the_shell() {
        let (app, _shell) = shell_at(79, 23);
        let text = app.render().text();
        assert!(text.contains("terminal too small"), "{text}");
        assert!(text.contains("80x24"), "{text}");
    }

    #[test]
    fn number_keys_no_longer_navigate() {
        let (app, _shell) = shell_at(100, 30);
        app.press("2");
        app.press("[");
        let text = app.render().text();
        assert!(text.contains("SUMMARY"), "{text}");
        assert!(text.contains("POOL"), "{text}");
    }

    #[test]
    fn clock_format_is_zero_padded_utc() {
        let clock = utc_hms();
        assert_eq!(clock.len(), 8);
        assert_eq!(clock.chars().filter(|c| *c == ':').count(), 2);
    }
}
