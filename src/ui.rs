//! Process-local event fan-out for the optional terminal console.
//!
//! Headless mode keeps the historical contract: every event is printed as one
//! JSON object on stdout. TUI mode installs a sender before the worker starts;
//! the same event is then delivered to the console instead of stdout.

use serde::Serialize;
use serde_json::Value;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::mpsc::UnboundedSender;

static SENDER: OnceLock<UnboundedSender<Value>> = OnceLock::new();
static PROGRESS: OnceLock<Arc<Mutex<Option<Value>>>> = OnceLock::new();

/// Install the console receiver. Returns false if called twice; the worker can
/// still run, but only the first console receives events.
pub fn install(sender: UnboundedSender<Value>, progress: Arc<Mutex<Option<Value>>>) -> bool {
    if SENDER.set(sender).is_err() {
        return false;
    }
    let _ = PROGRESS.set(progress);
    true
}

pub fn take_progress() -> Option<Value> {
    PROGRESS
        .get()
        .and_then(|slot| slot.lock().ok().and_then(|mut value| value.take()))
}

fn is_progress(value: &Value) -> bool {
    matches!(
        value.get("event").and_then(Value::as_str),
        Some("scan_progress" | "gpu_progress")
    )
}

pub fn active() -> bool {
    SENDER.get().is_some()
}

/// Publish an event. Headless mode prints it exactly as before; console mode
/// sends it to the renderer and stays off stdout.
pub fn emit(value: Value) {
    match SENDER.get() {
        Some(sender) => {
            if is_progress(&value) {
                if let Some(slot) = PROGRESS.get() {
                    if let Ok(mut latest) = slot.lock() {
                        *latest = Some(value);
                        return;
                    }
                }
            }
            let _ = sender.send(value);
        }
        None => println!("{value}"),
    }
}

/// Publish only when a console is installed. Used for large or console-only
/// events such as the full candidate ANN.
pub fn emit_if_ui(value: Value) {
    if let Some(sender) = SENDER.get() {
        let _ = sender.send(value);
    }
}

/// TUI-only progress: coalesce into the latest-value slot and never write to
/// headless stdout. Used by aggregate GPU round events.
pub fn emit_progress_if_ui(value: Value) {
    if let Some(slot) = PROGRESS.get() {
        if let Ok(mut latest) = slot.lock() {
            *latest = Some(value);
        }
    }
}

pub fn clear_progress() {
    if let Some(slot) = PROGRESS.get() {
        if let Ok(mut latest) = slot.lock() {
            *latest = None;
        }
    }
}

/// Preserve a struct's serialized field order in headless output while still
/// delivering the parsed event to a console.
pub fn emit_serialized<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<()> {
    let text = serde_json::to_string(value)?;
    match SENDER.get() {
        Some(sender) => {
            if let Ok(value) = serde_json::from_str(&text) {
                let _ = sender.send(value);
            }
        }
        None => println!("{text}"),
    }
    Ok(())
}
