//! Line-oriented headless mode. This is the diagnostic surface for a rig:
//! no terminal state, no alternate screen, every state change on stdout.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mining::{ConnectionState, LogLevel, MiningCommand, MiningHandle, MiningSnapshot};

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
                log_snapshot(
                    &snapshot,
                    previous.as_ref(),
                    &mut last_error_count,
                    &mut last_log_at,
                );
                let now = snapshot.updated_at;
                if now.saturating_sub(last_summary) >= 10_000 {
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
    println!("glyph-miner headless: stopping");
    Ok(())
}

fn log_snapshot(
    snapshot: &MiningSnapshot,
    previous: Option<&MiningSnapshot>,
    last_error_count: &mut usize,
    last_log_at: &mut u64,
) {
    let changed = previous.is_none_or(|old| {
        old.connection != snapshot.connection
            || old.session_id != snapshot.session_id
            || old.reconnecting != snapshot.reconnecting
            || old.paused != snapshot.paused
            || old.job.as_ref().map(|job| &job.job_id)
                != snapshot.job.as_ref().map(|job| &job.job_id)
            || old.hashrate != snapshot.hashrate
            || old.worker.state != snapshot.worker.state
            || old.scorer.state != snapshot.scorer.state
            || old.shares.accepted != snapshot.shares.accepted
            || old.shares.rejected != snapshot.shares.rejected
    });
    if changed {
        println!(
            "{} conn={:?} session={} job={} rate={} worker={:?} scorer={:?} shares={}/{} reconnecting={}",
            timestamp(snapshot.updated_at),
            snapshot.connection,
            snapshot.session_id.as_deref().unwrap_or("-"),
            snapshot
                .job
                .as_ref()
                .map(|job| job.job_id.as_str())
                .unwrap_or("-"),
            snapshot
                .hashrate
                .as_ref()
                .map(|rate| rate.hashes_per_second.as_str())
                .unwrap_or("-"),
            snapshot.worker.state,
            snapshot.scorer.state,
            snapshot.shares.accepted,
            snapshot.shares.rejected,
            snapshot.reconnecting,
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
    if snapshot.connection == ConnectionState::Closed && snapshot.reconnecting {
        println!(
            "{} WARN connection closed; reconnecting",
            timestamp(snapshot.updated_at)
        );
    }
}

fn print_summary(snapshot: &MiningSnapshot) {
    let job = snapshot
        .job
        .as_ref()
        .map(|job| format!("{} epoch={}", job.job_id, job.epoch))
        .unwrap_or_else(|| "none".to_owned());
    println!(
        "{} SUMMARY conn={:?} job={} rate={} attempts={} candidates={} accepted={} rejected={} errors={}",
        timestamp(snapshot.updated_at),
        snapshot.connection,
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
        snapshot.errors.len(),
    );
}

fn timestamp(ms: u64) -> String {
    let seconds = ms / 1000;
    let h = (seconds / 3600) % 24;
    let m = (seconds / 60) % 60;
    let s = seconds % 60;
    format!("{h:02}:{m:02}:{s:02}")
}
