//! Recovered timers and solution pacing.
//!
//! Every duration below is copied from the provider client's decompiled
//! constants (`/home/alez/decomp/jetski/REPORT.md`, section 5). They are policy
//! values, not tunables: use them when a caller needs the provider's cadence.

use std::time::{Duration, Instant};

/// Keepalive/worker report interval.
pub const KEEPALIVE: Duration = Duration::from_secs(60);
/// Task and worker refresh interval.
pub const TASK_REFRESH: Duration = Duration::from_secs(300);
/// WebSocket ping ticker.
pub const WS_PING: Duration = Duration::from_secs(30);
/// WebSocket read deadline, refreshed by pong.
pub const WS_READ_DEADLINE: Duration = Duration::from_secs(90);
/// Session dial timeout.
pub const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Solution submitter tick.
pub const SOLUTION_SUBMIT_TICK: Duration = Duration::from_millis(250);
/// Solution directory watcher poll.
pub const SOLUTION_WATCH_POLL: Duration = Duration::from_secs(10);
/// Pending-solution backfill interval.
pub const SOLUTION_BACKFILL: Duration = Duration::from_secs(15);
/// Runtime summary ticker.
pub const RUNTIME_SUMMARY: Duration = Duration::from_secs(10);
/// Runner watchdog ticker.
pub const RUNNER_WATCHDOG: Duration = Duration::from_secs(2);
/// Background tick.
pub const BACKGROUND_TICK: Duration = Duration::from_secs(1);
/// Package download HTTP timeout.
pub const PACKAGE_TIMEOUT: Duration = Duration::from_secs(60);
/// Worker control command deadline.
pub const WORKER_CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
/// Worker stop grace.
pub const WORKER_STOP_GRACE: Duration = Duration::from_secs(5);
/// Worker crash backoff base.
pub const WORKER_CRASH_BASE: Duration = Duration::from_secs(2);
/// Worker crash backoff cap.
pub const WORKER_CRASH_CAP: Duration = Duration::from_secs(30);
/// Uptime after which the crash counter resets.
pub const WORKER_CRASH_RESET_AFTER: Duration = Duration::from_secs(15);
/// Solution submission ack wait.
pub const SOLUTION_ACK_TIMEOUT: Duration = Duration::from_secs(60);
/// Solution retry base delay.
pub const SOLUTION_RETRY_BASE: Duration = Duration::from_millis(250);
/// Solution retry cap.
pub const SOLUTION_RETRY_CAP: Duration = Duration::from_secs(5);
/// Solution age expiry.
pub const SOLUTION_EXPIRY: Duration = Duration::from_secs(3600);
/// Solutions queued older than this are backlog.
pub const BACKLOG_THRESHOLD: Duration = Duration::from_secs(5);
/// Backlog token refill rate (tokens per second).
pub const BACKLOG_REFILL_PER_SECOND: f64 = 25.0;
/// Backlog burst size.
pub const BACKLOG_BURST: f64 = 50.0;
/// The provider's bound in its pending-solution flush loop.
pub const SOLUTION_ATTEMPTS_MAX: u32 = 128;

/// Exponential submit retry with the provider's FNV-1a jitter.
///
/// The provider formats the key as `"{key}:{attempts}"`, hashes it with
/// 32-bit FNV-1a, derives `80 + hash % 41` percent jitter, then caps the
/// result at five seconds.
pub fn solution_retry_delay(key: &str, attempts: u32) -> Duration {
    let attempts = attempts.max(1);
    let mut delay = SOLUTION_RETRY_BASE;
    let mut index = 1u32;
    while index < attempts && delay < SOLUTION_RETRY_CAP {
        delay = delay.saturating_mul(2).min(SOLUTION_RETRY_CAP);
        index += 1;
    }
    let hash = fnv1a_32(format!("{key}:{attempts}").as_bytes());
    let jitter_percent = 80 + hash % 41;
    let jittered = delay.saturating_mul(jitter_percent) / 100;
    jittered.min(SOLUTION_RETRY_CAP)
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Provider worker crash backoff: `2s * 2^(crash-1)`, capped at 30 s.
pub fn worker_crash_backoff(crashes: u32) -> Duration {
    let exponent = crashes.saturating_sub(1).min(16);
    let delay = WORKER_CRASH_BASE.saturating_mul(1u32 << exponent);
    delay.min(WORKER_CRASH_CAP)
}

/// True when a solution is older than the provider's one-hour expiry.
pub fn solution_expired(created_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(created_at) > SOLUTION_EXPIRY
}

/// True when a restored/retried/old solution belongs to the backlog path.
pub fn is_backlog_solution(
    restored: bool,
    attempts: u32,
    queued_at: Option<Instant>,
    now: Instant,
) -> bool {
    if restored || attempts > 0 {
        return true;
    }
    match queued_at {
        None => true,
        Some(queued_at) => now.saturating_duration_since(queued_at) >= BACKLOG_THRESHOLD,
    }
}

/// Provider backlog token bucket: 25 tokens/s refill, burst 50, one token per
/// backlog submission. The first call seeds a full bucket when empty.
#[derive(Debug, Clone, Default)]
pub struct BacklogTokenBucket {
    tokens: f64,
    refill_at: Option<Instant>,
}

impl BacklogTokenBucket {
    pub fn tokens(&self) -> f64 {
        self.tokens
    }

    /// Take one token if available.
    pub fn take(&mut self, now: Instant) -> bool {
        match self.refill_at {
            None => {
                self.refill_at = Some(now);
                if self.tokens <= 0.0 {
                    self.tokens = BACKLOG_BURST;
                }
            }
            Some(refill_at) if now > refill_at => {
                let elapsed = now.saturating_duration_since(refill_at).as_secs_f64();
                self.tokens =
                    (self.tokens + elapsed * BACKLOG_REFILL_PER_SECOND).min(BACKLOG_BURST);
                self.refill_at = Some(now);
            }
            Some(_) => {}
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_curve_matches_recovered_values() {
        // Independently computed from FNV-1a("abc:<attempts>").
        assert_eq!(
            solution_retry_delay("abc", 1),
            Duration::from_nanos(297_500_000)
        );
        assert_eq!(solution_retry_delay("abc", 2), Duration::from_millis(550));
        assert_eq!(solution_retry_delay("abc", 3), Duration::from_millis(1_010));
        assert_eq!(solution_retry_delay("abc", 5), Duration::from_millis(4_560));
        assert_eq!(solution_retry_delay("abc", 6), SOLUTION_RETRY_CAP);
        assert_eq!(
            solution_retry_delay("solution-1", 1),
            Duration::from_millis(225)
        );
        assert_eq!(
            solution_retry_delay("solution-1", 5),
            Duration::from_millis(3_800)
        );
        assert_eq!(
            solution_retry_delay("abc", 0),
            solution_retry_delay("abc", 1)
        );
    }

    #[test]
    fn backlog_bucket_starts_full_and_refills() {
        let start = Instant::now();
        let mut bucket = BacklogTokenBucket::default();
        assert!(bucket.take(start));
        assert!((bucket.tokens() - 49.0).abs() < f64::EPSILON);
        assert!(bucket.take(start));
        assert!((bucket.tokens() - 48.0).abs() < f64::EPSILON);
        // 40 ms at 25 tokens/s is exactly one token.
        assert!(bucket.take(start + Duration::from_millis(40)));
        assert!((bucket.tokens() - 48.0).abs() < f64::EPSILON);
        // No elapsed time and an exhausted bucket refuses.
        let mut empty = BacklogTokenBucket {
            tokens: 0.0,
            refill_at: Some(start),
        };
        assert!(!empty.take(start));
    }

    #[test]
    fn backlog_and_expiry_thresholds_are_recovered() {
        let now = Instant::now();
        assert!(is_backlog_solution(false, 0, None, now));
        assert!(is_backlog_solution(true, 0, Some(now), now));
        assert!(is_backlog_solution(false, 1, Some(now), now));
        assert!(is_backlog_solution(
            false,
            0,
            Some(now - BACKLOG_THRESHOLD),
            now
        ));
        assert!(!is_backlog_solution(
            false,
            0,
            Some(now - BACKLOG_THRESHOLD + Duration::from_millis(1)),
            now
        ));
        assert!(!solution_expired(now, now));
        assert!(!solution_expired(now - SOLUTION_EXPIRY, now));
        assert!(solution_expired(
            now - SOLUTION_EXPIRY - Duration::from_nanos(1),
            now
        ));
    }

    #[test]
    fn worker_crash_backoff_matches_the_supervisor() {
        assert_eq!(worker_crash_backoff(1), Duration::from_secs(2));
        assert_eq!(worker_crash_backoff(2), Duration::from_secs(4));
        assert_eq!(worker_crash_backoff(4), Duration::from_secs(16));
        assert_eq!(worker_crash_backoff(5), WORKER_CRASH_CAP);
        assert_eq!(worker_crash_backoff(40), WORKER_CRASH_CAP);
    }
}
