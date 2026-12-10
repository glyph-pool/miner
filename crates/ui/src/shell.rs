//! The OpenTUI shell: header, sidebar, page body, footer, and overlays.
//!
//! Only this module (and the pages it hands a body view to) touches widgets.
//! The mining supervisor is polled on a timer; the UI thread never blocks on
//! the network, the scorer, or a channel.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use opentui::prelude::*;

use crate::UiConfig;
use crate::app::MiningFeed;
use crate::icons;
use crate::pages::UiState;
use crate::pages::{
    AnnPage, DashboardPage, MiningPage, Page, PageCtx, PageId, PayoutsPage, SettingsPage,
    WorkersPage,
};
use crate::theme::{Theme, Tone};

/// Below this the shell shows a size gate instead of a cramped layout.
pub const MIN_WIDTH: u16 = 80;
pub const MIN_HEIGHT: u16 = 24;

/// Global key hints shown in the footer and documented in Settings.
pub const KEY_HINTS: &[(&str, &str)] = &[
    ("1-6", "pages"),
    ("[ ]", "prev/next"),
    ("g", "jump"),
    ("r", "refresh"),
    ("R", "reconnect"),
    ("?", "keys"),
    ("q", "quit"),
];

/// The subset that fits one footer line at the minimum width.
const FOOTER_HINTS: &[(&str, &str)] = &[
    ("1-6", "pages"),
    ("[ ]", "cycle"),
    ("r", "refresh"),
    ("R", "reconnect"),
    ("?", "keys"),
    ("q", "quit"),
];
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const LEADER_TIMEOUT: Duration = Duration::from_millis(750);

/// Builds the app, installs handlers, and runs until quit.
pub(crate) fn run(config: UiConfig, feed: MiningFeed) -> anyhow::Result<()> {
    let theme = Theme::dark();
    let options = AppOptions::default()
        .with_theme(theme.app_theme())
        .with_title("glyph-miner");
    let app = App::new(options)?;
    let shell = Rc::new(RefCell::new(Shell::new(&app, config, feed)));
    let weak = Rc::downgrade(&shell);
    shell.borrow().install_nav(&app, weak.clone());

    app.on_key({
        let weak = weak.clone();
        move |cx, key| {
            if let Some(shell) = weak.upgrade() {
                shell.borrow_mut().handle_key(cx, key, &weak);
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
    app.run()?;
    Ok(())
}

struct Shell {
    config: UiConfig,
    theme: Theme,
    pages: Vec<Box<dyn Page>>,
    feed: MiningFeed,
    state: UiState,
    page: PageId,
    spinner: usize,
    clock: String,
    show_help: bool,
    confirm_quit: bool,
    leader: bool,
    dirty: bool,
    // Widgets.
    main: View,
    header_left: Text,
    header_right: Text,
    nav: Vec<Text>,
    body: View,
    log_lines: Vec<Text>,
    status: Text,
    hints: Text,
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

        // Header: brand and breadcrumb left, connection/epoch/clock right.
        let header_left = text_line(app).grow(1.0);
        let header_right = text_line(app).shrink(0.0);
        let header = View::new(app)
            .row()
            .height(1)
            .shrink(0.0)
            .bg(theme.surface)
            .padding_x(1)
            .child(&header_left)
            .child(&header_right);

        // Centered navigation. The page body and log panel share the same
        // max width so the eye follows one column instead of a sidebar.
        let nav_row = View::new(app)
            .row()
            .width(Length::Percent(100.0))
            .height(1)
            .shrink(0.0)
            .justify(Justify::Center)
            .gap(1)
            .bg(theme.surface);
        let mut nav = Vec::with_capacity(PageId::ALL.len());
        for page in PageId::ALL {
            let item = Text::new(app, format!(" {} {}", page.icon(), page.label()))
                .wrap(WrapMode::None)
                .truncate(true)
                .height(1);
            nav_row.add(&item);
            nav.push(item);
        }

        // Content column, centered and width-bounded.
        let body = View::new(app)
            .column()
            .grow(1.0)
            .padding_edge(Edge::Top, 1)
            .overflow(Overflow::Hidden);
        let content = View::new(app)
            .column()
            .width(Length::Percent(90.0))
            .max_width(110)
            .grow(1.0)
            .overflow(Overflow::Hidden)
            .child(&body);
        let middle = View::new(app)
            .row()
            .grow(1.0)
            .justify(Justify::Center)
            .overflow(Overflow::Hidden)
            .child(&content);

        // Recent events, newest first. This is the only place the shell writes
        // free-form diagnostics; pages stay focused on their own data.
        let log_panel = View::new(app)
            .column()
            .width(Length::Percent(90.0))
            .max_width(110)
            .height(7)
            .shrink(0.0)
            .bg(theme.surface)
            .border_sides(Sides::TOP)
            .border_color(theme.border)
            .padding_x(1);
        log_panel.add(
            &Text::new(app, " LOG ")
                .fg(theme.dim)
                .height(1)
                .wrap(WrapMode::None)
                .truncate(true),
        );
        let mut log_lines = Vec::with_capacity(5);
        for _ in 0..5 {
            let line = text_line(app);
            log_panel.add(&line);
            log_lines.push(line);
        }
        let log_row = View::new(app)
            .row()
            .height(7)
            .shrink(0.0)
            .justify(Justify::Center)
            .child(&log_panel);

        // Footer: full-width status and key-hint bars.
        let status = text_line(app).grow(1.0);
        let hints = text_line(app).grow(1.0);
        let status_row = View::new(app)
            .row()
            .height(1)
            .shrink(0.0)
            .bg(theme.surface)
            .padding_x(1)
            .child(&status);
        let hints_row = View::new(app)
            .row()
            .height(1)
            .shrink(0.0)
            .bg(theme.surface)
            .padding_x(1)
            .child(&hints);

        let main = View::new(app)
            .column()
            .grow(1.0)
            .child(&header)
            .child(&nav_row)
            .child(&middle)
            .child(&log_row)
            .child(&status_row)
            .child(&hints_row);

        // Overlays and the size gate.
        let help = modal(app, &theme, " KEY MAP ", 66, help_content(&theme));
        let quit_text = Text::new(app, "").wrap(WrapMode::None).height(1);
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

        let pages: Vec<Box<dyn Page>> = vec![
            Box::new(DashboardPage::default()),
            Box::new(MiningPage::default()),
            Box::new(WorkersPage),
            Box::new(AnnPage),
            Box::new(PayoutsPage),
            Box::new(SettingsPage),
        ];
        debug_assert_eq!(pages.len(), PageId::ALL.len());
        for (page, widget) in pages.iter().zip(PageId::ALL) {
            debug_assert_eq!(page.id(), widget);
        }

        let mut shell = Self {
            config,
            theme,
            pages,
            feed,
            state,
            page: PageId::Dashboard,
            spinner: 0,
            clock,
            show_help: false,
            confirm_quit: false,
            leader: false,
            dirty: true,
            main,
            header_left,
            header_right,
            nav,
            body,
            log_lines,
            status,
            hints,
            help,
            quit,
            quit_text,
            size_gate,
            size_text,
        };
        app.root().add(&shell.main);
        app.root().add(&shell.help);
        app.root().add(&shell.quit);
        app.root().add(&shell.size_gate);
        shell.refresh(app);
        shell
    }

    /// Clickable sidebar entries; each navigates on the left click.
    fn install_nav(&self, app: &App, weak: Weak<RefCell<Shell>>) {
        for (index, item) in self.nav.iter().enumerate() {
            let page = PageId::ALL[index];
            item.mouse_pointer(MousePointer::POINTER);
            item.on_click({
                let weak = weak.clone();
                move |cx, _event| {
                    if let Some(shell) = weak.upgrade() {
                        shell.borrow_mut().navigate(cx.app(), page);
                    }
                }
            });
        }
        app.request_redraw();
    }

    fn navigate(&mut self, app: &App, page: PageId) {
        if self.page == page {
            return;
        }
        self.page = page;
        self.dirty = true;
        self.refresh(app);
    }

    fn handle_key(&mut self, cx: &mut Cx<'_>, key: &KeyEvent, weak: &Weak<RefCell<Shell>>) {
        let app = cx.app();
        if key.matches("ctrl+c") {
            app.quit();
            return;
        }
        if self.show_help {
            if key.matches("escape") || key.matches("?") {
                self.show_help = false;
                self.refresh(app);
            }
            return;
        }
        if self.confirm_quit {
            if key.matches("enter") {
                app.quit();
            } else if key.matches("escape") {
                self.confirm_quit = false;
                self.refresh(app);
            }
            return;
        }
        if key.matches("?") {
            self.show_help = true;
            self.refresh(app);
            return;
        }
        if self.leader {
            self.leader = false;
            if !key.matches("escape")
                && let KeyCode::Char(letter) = key.code
                && let Some(page) = PageId::from_hotkey(letter)
            {
                self.navigate(app, page);
            }
            return;
        }
        if key.matches("g") && !key.modifiers.contains(Modifiers::CTRL) {
            self.leader = true;
            let weak = weak.clone();
            app.set_timeout(LEADER_TIMEOUT, move |cx| {
                if let Some(shell) = weak.upgrade() {
                    let mut shell = shell.borrow_mut();
                    if shell.leader {
                        shell.leader = false;
                        shell.refresh(cx.app());
                    }
                }
            });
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
        if key.code == KeyCode::Char('r')
            && !key.modifiers.contains(Modifiers::CTRL)
            && !key.modifiers.contains(Modifiers::ALT)
            && !key.modifiers.contains(Modifiers::SHIFT)
        {
            self.feed.send(mining::MiningCommand::Refresh);
            return;
        }
        if (key.code == KeyCode::Char('R')
            || (key.code == KeyCode::Char('r') && key.modifiers.contains(Modifiers::SHIFT)))
            && !key.modifiers.contains(Modifiers::CTRL)
        {
            self.feed.send(mining::MiningCommand::Reconnect);
            return;
        }
        if key.code == KeyCode::Char(' ') && self.page == PageId::Mining {
            let command = if self.state.paused {
                mining::MiningCommand::Resume
            } else {
                mining::MiningCommand::Pause
            };
            self.feed.send(command);
            return;
        }
        if let KeyCode::Char(character) = key.code
            && !key.modifiers.contains(Modifiers::CTRL)
            && !key.modifiers.contains(Modifiers::ALT)
        {
            if let Some(page) = PageId::from_number(character) {
                self.navigate(app, page);
                return;
            }
            if character == '[' {
                self.navigate(app, self.page.cycle(-1));
                return;
            }
            if character == ']' {
                self.navigate(app, self.page.cycle(1));
                return;
            }
        }
        if key.matches("shift+tab") || key.matches("left") || key.matches("up") {
            self.navigate(app, self.page.cycle(-1));
            return;
        }
        if key.matches("tab") || key.matches("right") || key.matches("down") {
            self.navigate(app, self.page.cycle(1));
        }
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
        if self.state.pending_connection() {
            self.spinner = self.spinner.wrapping_add(1);
        }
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
        self.help.visible(self.show_help && !small);
        self.quit.visible(self.confirm_quit && !small);
        if small {
            self.size_text.set_text(format!(
                "{}x{} · requires {MIN_WIDTH}x{MIN_HEIGHT}",
                width, height
            ));
            return;
        }
        self.update_nav();
        self.update_header();
        self.update_footer(app);
        self.update_logs();
        if self.dirty {
            self.render_body(app);
            self.dirty = false;
        }
    }

    fn content_size(&self, app: &App) -> (u16, u16) {
        let (width, height) = app.size();
        let content_width = width.saturating_sub(2).min(110).max(1);
        let content_height = height.saturating_sub(10).max(1);
        (content_width, content_height)
    }

    fn update_logs(&mut self) {
        for (index, line) in self.log_lines.iter().enumerate() {
            let Some(entry) = self.state.logs.get(index) else {
                line.set_text("");
                continue;
            };
            let (glyph, tone) = match entry.kind {
                crate::pages::LogKind::Info => ("·", self.theme.muted),
                crate::pages::LogKind::Warn => ("!", self.theme.warning),
                crate::pages::LogKind::Error => ("x", self.theme.error),
            };
            line.set_text(vec![
                format!(" {glyph} ").fg(tone),
                format!("{:>8}  ", log_clock(entry.at)).fg(self.theme.dim),
                entry.message.clone().fg(self.theme.fg),
            ]);
        }
    }

    fn update_nav(&mut self) {
        for (index, item) in self.nav.iter().enumerate() {
            let page = PageId::ALL[index];
            let active = page == self.page;
            let (fg, bg) = if active {
                (self.theme.inverse_fg, Some(self.theme.inverse_bg))
            } else {
                (self.theme.muted, None)
            };
            let mut icon = Span::styled(format!(" {} ", page.icon()), Style::new().fg(fg));
            let mut label = Span::styled(
                page.label().to_owned(),
                Style::new().fg(if active { self.theme.bold } else { fg }),
            );
            if let Some(background) = bg {
                icon = icon.style(Style::new().bg(background));
                label = label.style(Style::new().bg(background));
            }
            item.set_text(vec![icon, label]);
        }
    }

    fn update_header(&mut self) {
        let page = self.page;
        let mut left = vec![
            format!(" {} ", icons::LOGO).fg(self.theme.accent).bold(),
            " GLYPH POOL".fg(self.theme.bold).bold(),
            " / MINER".fg(self.theme.dim),
            "  ›  ".fg(self.theme.dim),
            page.label().to_owned().fg(self.theme.muted),
        ];
        if !self.state.rig_configured {
            left.push("   rig required".to_owned().fg(self.theme.warning));
        }
        self.header_left.set_text(left);

        let connection = self.state.connection;
        let mut right = vec![self.connection_span(connection)];
        if connection.is_ready()
            && let Some(rtt) = self.state.rtt_ms
        {
            right.push(format!("  {rtt:.0}ms").fg(self.theme.muted));
        }
        if let Some(epoch) = &self.state.epoch {
            right.push(format!("  epoch {} · {}", epoch.epoch, epoch.phase).fg(self.theme.muted));
        }
        right.push(format!("  {}Z", self.clock).fg(self.theme.dim));
        self.header_right.set_text(right);
    }

    fn connection_span(&self, connection: crate::pages::ConnectionKind) -> Span<'static> {
        let tone = connection.tone().color(&self.theme);
        let text = if connection.is_pending() {
            let frame = icons::SPINNER[self.spinner % icons::SPINNER.len()];
            let label = connection.label();
            let rest = label.get(1..).map(str::trim).unwrap_or(label);
            format!("{frame} {rest}")
        } else {
            connection.label().to_owned()
        };
        text.fg(tone)
    }

    fn update_footer(&mut self, app: &App) {
        let state = &self.state;
        let theme = self.theme;
        let compact = app.size().0 < 110;
        let mut spans: Vec<Span<'static>> = Vec::with_capacity(24);
        let mut push = |label: &'static str, value: String, tone: Tone| {
            spans.push(format!(" {label} ").fg(theme.dim));
            spans.push(value.fg(tone.color(&theme)));
        };
        let rig = state
            .rig_masked
            .clone()
            .unwrap_or_else(|| "not configured".to_owned());
        push(
            "rig",
            rig,
            if state.rig_configured {
                Tone::Normal
            } else {
                Tone::Warning
            },
        );
        if !compact {
            push("store", state.rig_source.clone(), Tone::Muted);
        }
        push(
            "conn",
            state.connection.label().to_owned(),
            state.connection.tone(),
        );
        if !compact {
            push(
                "epoch",
                state
                    .epoch
                    .as_ref()
                    .map(|epoch| epoch.phase.clone())
                    .unwrap_or_else(|| "—".to_owned()),
                Tone::Muted,
            );
        }
        push(
            "shares",
            format!("{}/{}q", state.shares.inflight, state.shares.queued),
            if state.shares.queue_full {
                Tone::Warning
            } else {
                Tone::Normal
            },
        );
        if !compact {
            push(
                "credit",
                state
                    .credit
                    .as_ref()
                    .map(|credit| credit.credited_score.clone())
                    .unwrap_or_else(|| "—".to_owned()),
                Tone::Normal,
            );
        }
        push(
            "scorer",
            format!("{} {}", state.scorer.device, state.scorer.state.label()),
            state.scorer.state.tone(),
        );
        if !compact {
            push(
                "clock",
                state
                    .server_offset_ms
                    .map(|offset| format!("{offset:+.0}ms"))
                    .unwrap_or_else(|| "—".to_owned()),
                Tone::Muted,
            );
        }
        if state.errors.is_empty() {
            push("errors", "ok".to_owned(), Tone::Success);
        } else {
            push("errors", state.errors.len().to_string(), Tone::Warning);
        }
        self.status.set_text(spans);

        let mut hints: Vec<Span<'static>> = Vec::with_capacity(FOOTER_HINTS.len() * 2);
        for (index, (key, action)) in FOOTER_HINTS.iter().enumerate() {
            if index > 0 {
                hints.push(" · ".to_owned().fg(theme.dim));
            }
            hints.push((*key).to_owned().fg(theme.muted));
            hints.push(format!(" {action}").fg(theme.dim));
        }
        if let Some(error) = state.errors.first() {
            hints.push("   ".to_owned().fg(theme.dim));
            hints.push(format!("{} {}", icons::WARN, error.message).fg(theme.warning));
        }
        self.hints.set_text(hints);
    }

    fn render_body(&mut self, app: &App) {
        let (width, height) = self.content_size(app);
        let Shell {
            theme,
            state,
            config,
            body,
            pages,
            page,
            feed,
            ..
        } = self;
        let ctx = PageCtx {
            app,
            theme,
            width,
            height,
            page: *page,
            state,
            config,
            commands: feed.commands(),
        };
        body.clear();
        pages[page.index()].render(&ctx, body);
    }
}

fn log_clock(ms: u64) -> String {
    let seconds = ms / 1000;
    let day = seconds % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3600, (day % 3600) / 60, day % 60)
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
        (" GLOBAL", Tone::Accent),
        (
            "  1-6   dashboard mining workers ann payouts settings",
            Tone::Normal,
        ),
        (
            "  [ ]   previous/next page; tab next, shift+tab previous",
            Tone::Normal,
        ),
        ("  g     then d/m/w/a/p/s to jump", Tone::Normal),
        (
            "  r     refresh; R reconnect; space pause/resume on mining",
            Tone::Normal,
        ),
        ("  q     quit; ctrl+c quits immediately", Tone::Normal),
        ("", Tone::Dim),
        (" PAGES", Tone::Accent),
        (
            "  dashboard  session, epoch, shares, credit, hashrate",
            Tone::Normal,
        ),
        (
            "  mining     job, target, nonce range, live worker",
            Tone::Normal,
        ),
        (
            "  workers    rig identity, scorer, candidates, verdicts",
            Tone::Normal,
        ),
        (
            "  ann        provider tree projection and walk state",
            Tone::Normal,
        ),
        (
            "  payouts    epoch credit and accepted shares",
            Tone::Normal,
        ),
        (
            "  settings   config provenance, paths, channel, version",
            Tone::Normal,
        ),
        ("", Tone::Dim),
        (
            "  absent values stay as — or an explicit waiting line",
            Tone::Muted,
        ),
        (
            "  no hashrate, score, tree, credit, or payout is invented",
            Tone::Muted,
        ),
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
            version: "0.2.1".to_owned(),
            channel: "stable".to_owned(),
            rig_masked: Some("abcd…wxyz".to_owned()),
            rig_source: "file".to_owned(),
            ..UiConfig::default()
        }
    }

    fn shell_at(width: u16, height: u16) -> TestApp {
        let app = TestApp::with_options(
            width,
            height,
            AppOptions::default().with_theme(Theme::dark().app_theme()),
        );
        let _shell = Shell::new(&app, config(), MiningFeed::disconnected());
        app
    }

    #[test]
    fn the_shell_builds_at_both_gate_sizes() {
        for (width, height) in [(80, 24), (160, 50)] {
            let app = shell_at(width, height);
            let capture = app.render();
            let text = capture.text();
            assert_eq!(capture.width, u32::from(width));
            assert_eq!(capture.height, u32::from(height));
            assert!(text.contains("GLYPH POOL"), "{width}x{height}: {text}");
            assert!(text.contains("dashboard"), "{width}x{height}: {text}");
            assert!(text.contains("settings"), "{width}x{height}: {text}");
            assert!(
                !text.contains("terminal too small"),
                "{width}x{height}: {text}"
            );
            assert!(text.contains("? keys"), "{width}x{height}: {text}");
            assert!(text.contains("rig abcd…wxyz"), "{width}x{height}: {text}");
        }
    }

    #[test]
    fn a_small_terminal_shows_the_gate_instead_of_the_shell() {
        let app = shell_at(79, 23);
        let text = app.render().text();
        assert!(text.contains("terminal too small"), "{text}");
        assert!(text.contains("80x24"), "{text}");
    }

    #[test]
    fn navigation_repaints_the_breadcrumb_and_body() {
        let app = TestApp::with_options(
            100,
            30,
            AppOptions::default().with_theme(Theme::dark().app_theme()),
        );
        let shell = Rc::new(RefCell::new(Shell::new(
            &app,
            config(),
            MiningFeed::disconnected(),
        )));
        assert!(app.render().text().contains("DASHBOARD"));
        shell.borrow_mut().navigate(&app, PageId::Settings);
        let text = app.render().text();
        assert!(text.contains("SETTINGS"), "{text}");
        assert!(text.contains("settings"), "{text}");
    }

    #[test]
    fn clock_format_is_zero_padded_utc() {
        let clock = utc_hms();
        assert_eq!(clock.len(), 8);
        assert_eq!(clock.chars().filter(|c| *c == ':').count(), 2);
    }
}
