//! Line-oriented runtime output. This is the default surface for a rig: no
//! terminal state, no alternate screen, and every state change on stdout.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mining::{ConnectionState, LogLevel, MiningCommand, MiningHandle, MiningSnapshot};

const SUMMARY_INTERVAL_MS: u64 = 30_000;

pub fn run(handle: MiningHandle) -> Result<(), String> {
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = Arc::clone(&stop);
        ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst))
            .map_err(|error| format!("cannot install Ctrl-C handler: {error}"))?;
    }

    let mut previous: Option<MiningSnapshot> = None;
    let mut last_error_count = 0usize;
    let mut last_log_at = 0u64;
    let mut last_summary = 0u64;

    while !stop.load(Ordering::SeqCst) {
        match handle.snapshots.recv_timeout(Duration::from_millis(500)) {
            Ok(snapshot) => {
                emit_changes(
                    &snapshot,
                    previous.as_ref(),
                    &mut last_error_count,
                    &mut last_log_at,
                );
                let now = snapshot.updated_at;
                if now.saturating_sub(last_summary) >= SUMMARY_INTERVAL_MS {
                    last_summary = now;
                    print_summary(&snapshot);
                }
                previous = Some(snapshot);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let _ = handle.commands.send(MiningCommand::Stop);
    println!("{} INFO miner stopping", timestamp(now_ms()));
    Ok(())
}

fn emit_changes(
    snapshot: &MiningSnapshot,
    previous: Option<&MiningSnapshot>,
    last_error_count: &mut usize,
    last_log_at: &mut u64,
) {
    let first = previous.is_none();
    let old = previous;

    if first {
        println!(
            "{} INFO miner starting rig={} endpoint={} device={:?} accounting={}",
            timestamp(snapshot.updated_at),
            snapshot.rig_label,
            snapshot.endpoint,
            snapshot.device,
            snapshot.accounting_mode.as_deref().unwrap_or("pool"),
        );
    }

    if old.is_none_or(|old| {
        old.connection != snapshot.connection || old.reconnecting != snapshot.reconnecting
    }) {
        let level = if snapshot.reconnecting {
            "WARN"
        } else {
            "INFO"
        };
        println!(
            "{} {} connection={} reconnecting={}",
            timestamp(snapshot.updated_at),
            level,
            connection_label(snapshot.connection),
            snapshot.reconnecting,
        );
    }

    if old.is_none_or(|old| old.session_id != snapshot.session_id)
        && let Some(session) = snapshot.session_id.as_deref()
    {
        println!(
            "{} INFO session={} rtt={}",
            timestamp(snapshot.updated_at),
            session,
            snapshot
                .rtt_ms
                .map(|rtt| format!("{rtt:.0}ms"))
                .unwrap_or_else(|| "-".to_owned()),
        );
    }

    if !first && old.is_some_and(|old| old.paused != snapshot.paused) {
        println!(
            "{} INFO miner {}",
            timestamp(snapshot.updated_at),
            if snapshot.paused { "paused" } else { "resumed" }
        );
    }

    if old.and_then(|old| old.job.as_ref().map(|job| job.job_id.as_str()))
        != snapshot.job.as_ref().map(|job| job.job_id.as_str())
    {
        match snapshot.job.as_ref() {
            Some(job) => println!(
                "{} INFO job={} epoch={} deadline={} parent_score={}",
                timestamp(snapshot.updated_at),
                job.job_id,
                job.epoch,
                timestamp(job.deadline),
                job.parent_score,
            ),
            None => println!("{} INFO job=none", timestamp(snapshot.updated_at)),
        }
    }

    if old.is_none_or(|old| old.scorer.state != snapshot.scorer.state) {
        println!(
            "{} INFO scorer={:?} backend={} version={}",
            timestamp(snapshot.updated_at),
            snapshot.scorer.state,
            snapshot.scorer.backend.as_deref().unwrap_or("-"),
            snapshot.scorer.version.as_deref().unwrap_or("-"),
        );
    }

    if old.is_none_or(|old| old.worker.state != snapshot.worker.state) {
        println!(
            "{} INFO worker={:?} attempts={} candidates={} rate={}",
            timestamp(snapshot.updated_at),
            snapshot.worker.state,
            snapshot.worker.attempts,
            snapshot.worker.candidates,
            snapshot
                .hashrate
                .as_ref()
                .map(|rate| rate.hashes_per_second.as_str())
                .unwrap_or("-"),
        );
    }

    if old.is_none_or(|old| shares_changed(&old.shares, &snapshot.shares)) {
        println!(
            "{} INFO shares accepted={} rejected={} stale={} pending={} duplicates={} dropped={}",
            timestamp(snapshot.updated_at),
            snapshot.shares.accepted,
            snapshot.shares.rejected,
            snapshot.shares.stale,
            snapshot.shares.provider_pending,
            snapshot.shares.duplicates,
            snapshot.shares.dropped,
        );
    }

    if snapshot.errors.len() > *last_error_count {
        for error in snapshot
            .errors
            .iter()
            .take(snapshot.errors.len() - *last_error_count)
        {
            println!(
                "{} ERROR {} {}",
                timestamp(error.at),
                error.code,
                error.message
            );
        }
        *last_error_count = snapshot.errors.len();
    }

    for entry in snapshot.logs.iter().rev() {
        if entry.at <= *last_log_at {
            continue;
        }
        let level = match entry.level {
            LogLevel::Info => "INFO",
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERROR",
        };
        println!("{} {} {}", timestamp(entry.at), level, entry.message);
        *last_log_at = (*last_log_at).max(entry.at);
    }
}

fn shares_changed(old: &mining::SharesView, new: &mining::SharesView) -> bool {
    old.submitted != new.submitted
        || old.inflight != new.inflight
        || old.queued != new.queued
        || old.accepted != new.accepted
        || old.rejected != new.rejected
        || old.stale != new.stale
        || old.provider_pending != new.provider_pending
        || old.duplicates != new.duplicates
        || old.dropped != new.dropped
}

fn print_summary(snapshot: &MiningSnapshot) {
    let job = snapshot
        .job
        .as_ref()
        .map(|job| format!("{} epoch={}", job.job_id, job.epoch))
        .unwrap_or_else(|| "none".to_owned());
    println!(
        "{} SUMMARY conn={} job={} rate={} attempts={} candidates={} accepted={} rejected={} stale={} pending={} rtt={}",
        timestamp(snapshot.updated_at),
        connection_label(snapshot.connection),
        job,
        snapshot
            .hashrate
            .as_ref()
            .map(|rate| rate.hashes_per_second.as_str())
            .unwrap_or("-"),
        snapshot.worker.attempts,
        snapshot.worker.candidates,
        snapshot.shares.accepted,
        snapshot.shares.rejected,
        snapshot.shares.stale,
        snapshot.shares.provider_pending,
        snapshot
            .rtt_ms
            .map(|rtt| format!("{rtt:.0}ms"))
            .unwrap_or_else(|| "-".to_owned()),
    );
    if let Some(hashrate) = snapshot.hashrate.as_ref() {
        for device in &hashrate.devices {
            let model = device.model.as_deref().unwrap_or("-");
            let mut parts = vec![
                format!("id={}", device.id),
                format!("kind={}", device.kind.as_deref().unwrap_or("-")),
                format!("rate={}", device.hashes_per_second),
            ];
            if device.model.is_some() {
                parts.push(format!("model={model}"));
            }
            if let Some(value) = device.utilization_percent {
                parts.push(format!("util={value:.0}%"));
            }
            if let Some(value) = device.temperature_c {
                parts.push(format!("temp={value:.0}C"));
            }
            if let Some(value) = device.power_w {
                parts.push(format!("power={value:.0}W"));
            }
            if let Some(value) = device.fan_percent {
                parts.push(format!("fan={value:.0}%"));
            }
            if let Some(value) = device.core_clock_mhz {
                parts.push(format!("core={value}MHz"));
            }
            if let Some(value) = device.memory_clock_mhz {
                parts.push(format!("mem={value}MHz"));
            }
            if let (Some(used), Some(total)) = (device.memory_used_mb, device.memory_total_mb) {
                parts.push(format!("vram={used}/{total}MB"));
            }
            if let Some(value) = device.threads {
                parts.push(format!("threads={value}"));
            }
            println!(
                "{} DEVICE {}",
                timestamp(snapshot.updated_at),
                parts.join(" ")
            );
        }
    }
}

fn connection_label(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connecting => "connecting",
        ConnectionState::Handshaking => "handshaking",
        ConnectionState::Ready => "ready",
        ConnectionState::Unassigned => "unassigned",
        ConnectionState::Degraded => "degraded",
        ConnectionState::Closed => "closed",
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn timestamp(ms: u64) -> String {
    let seconds = ms / 1000;
    let h = (seconds / 3600) % 24;
    let m = (seconds / 60) % 60;
    let s = seconds % 60;
    format!("{h:02}:{m:02}:{s:02}")
}
