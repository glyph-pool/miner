//! First-run setup screen.
//!
//! This runs before the mining supervisor starts, so a new operator chooses a
//! Rig ID, device mode, thread count, accounting mode and release channel in one
//! place. The Rig ID is never logged; it is written to the credential file by
//! the caller after this screen returns.

use opentui::prelude::*;

use crate::icons;
use crate::theme::Theme;

#[derive(Clone, Debug)]
pub struct SetupDefaults {
    pub rig_id: String,
    pub device: String,
    pub threads: usize,
    pub accounting_mode: Option<String>,
    pub channel: String,
}

impl Default for SetupDefaults {
    fn default() -> Self {
        Self {
            rig_id: String::new(),
            device: "cpu".to_owned(),
            threads: default_threads(),
            accounting_mode: None,
            channel: "stable".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupResult {
    pub rig_id: String,
    pub device: String,
    pub threads: usize,
    pub accounting_mode: Option<String>,
    pub channel: String,
}

/// Run the setup screen. `Ok(None)` means the operator cancelled.
pub fn run(defaults: SetupDefaults) -> anyhow::Result<Option<SetupResult>> {
    let theme = Theme::dark();
    let app = App::new(
        AppOptions::default()
            .with_theme(theme.app_theme())
            .with_title("glyph-miner setup"),
    )?;
    app.root().bg(theme.background);
    app.root()
        .justify(Justify::Center)
        .align_items(Align::Center);

    let title = Text::new(&app, "GLYPH POOL / MINER")
        .fg(theme.bold)
        .bold()
        .height(1);
    let subtitle = Text::new(&app, "First-run setup").fg(theme.muted).height(1);
    let art = Text::new(&app, icons::LOGO_ART.join("\n"))
        .fg(theme.accent)
        .height(icons::LOGO_ART.len() as u16)
        .wrap(WrapMode::None);
    let splash = View::new(&app).row().justify(Justify::Center).child(&art);

    let rig = Input::new(&app)
        .placeholder("Rig ID from the pool dashboard")
        .set_value(defaults.rig_id.clone())
        .grow(1.0);
    let device = Select::new(&app)
        .options(["cpu", "gpu", "auto"])
        .select(device_index(&defaults.device));
    let threads = Input::new(&app)
        .placeholder("scoring threads")
        .set_value(defaults.threads.to_string());
    let accounting = Select::new(&app)
        .options(["keep pool setting", "solo", "pplns"])
        .select(accounting_index(defaults.accounting_mode.as_deref()));
    let channel = Select::new(&app)
        .options(["stable", "beta", "nightly"])
        .select(channel_index(&defaults.channel));

    let error = Text::new(&app, "").fg(theme.error).height(1);
    let hint = Text::new(&app, "Tab: next field · Ctrl+S: save · Esc: cancel")
        .fg(theme.dim)
        .height(1);

    let card = View::new(&app)
        .column()
        .width(Length::Percent(80.0))
        .max_width(72)
        .border(BorderStyle::Rounded)
        .border_color(theme.border)
        .padding(2)
        .gap(1)
        .child(&title)
        .child(&subtitle)
        .child(&splash)
        .child(&field(&app, "rig id", &rig, &theme))
        .child(&field(&app, "device", &device, &theme))
        .child(&field(&app, "threads", &threads, &theme))
        .child(&field(&app, "accounting", &accounting, &theme))
        .child(&field(&app, "channel", &channel, &theme))
        .child(&error)
        .child(&hint);
    app.root().add(&card);

    let result = std::rc::Rc::new(std::cell::RefCell::new(None));
    app.on_key({
        let result = result.clone();
        let rig = rig.clone();
        let device = device.clone();
        let threads = threads.clone();
        let accounting = accounting.clone();
        let channel = channel.clone();
        let error = error.clone();
        move |cx, key| {
            if key.matches("ctrl+s") {
                let rig_value = rig.value().trim().to_owned();
                if rig_value.is_empty() {
                    error.set_text("Rig ID is required.");
                    return;
                }
                if rig_value.chars().any(char::is_whitespace) {
                    error.set_text("Rig ID must not contain whitespace.");
                    return;
                }
                let Ok(thread_count) = threads.value().trim().parse::<usize>() else {
                    error.set_text("Threads must be a number from 1 to 256.");
                    return;
                };
                if !(1..=256).contains(&thread_count) {
                    error.set_text("Threads must be between 1 and 256.");
                    return;
                }
                let accounting_mode = match accounting.selected() {
                    1 => Some("solo".to_owned()),
                    2 => Some("pplns".to_owned()),
                    _ => None,
                };
                let channel_value = match channel.selected() {
                    1 => "beta",
                    2 => "nightly",
                    _ => "stable",
                };
                let device_value = match device.selected() {
                    1 => "gpu",
                    2 => "auto",
                    _ => "cpu",
                };
                *result.borrow_mut() = Some(SetupResult {
                    rig_id: rig_value,
                    device: device_value.to_owned(),
                    threads: thread_count,
                    accounting_mode,
                    channel: channel_value.to_owned(),
                });
                cx.quit();
            } else if key.matches("escape") {
                cx.quit();
            }
        }
    });
    rig.focus();
    app.run()?;
    let value = result.borrow_mut().take();
    Ok(value)
}

fn field<'a>(app: &App, label: &str, widget: &'a impl Widget, theme: &Theme) -> View {
    View::new(app)
        .row()
        .height(1)
        .gap(1)
        .child(
            &Text::new(app, format!("{label:<11}"))
                .fg(theme.dim)
                .width(11),
        )
        .child(widget)
}

fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map(|value| value.get().saturating_sub(1))
        .unwrap_or(1)
        .max(1)
}

fn device_index(value: &str) -> usize {
    match value {
        "gpu" => 1,
        "auto" => 2,
        _ => 0,
    }
}

fn accounting_index(value: Option<&str>) -> usize {
    match value {
        Some("solo") => 1,
        Some("pplns") => 2,
        _ => 0,
    }
}

fn channel_index(value: &str) -> usize {
    match value {
        "beta" => 1,
        "nightly" => 2,
        _ => 0,
    }
}
