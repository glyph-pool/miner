//! Provider reconnect policy and primary/fallback state machine.
//!
//! Recovered from `pool/reconnect.go` and the `(*reconnectState).disconnected`
//! disassembly (`/home/alez/decomp/jetski/REPORT.md`, sections 5 and 8).
//!
//! The state machine is intentionally literal:
//!
//! * a fallback session that authenticated returns to the primary immediately
//!   and clears the fallback round counter;
//! * a fallback session that did not authenticate bumps the fallback round
//!   counter and backs off through [`ReconnectPolicy::delays`];
//! * a stable primary session clears every counter;
//! * once failed over, a failed primary probe switches straight back to the
//!   fallback;
//! * the fifth failed primary probe selects the fallback without waiting when
//!   a fallback exists, otherwise it uses the cap delay.

use std::time::Duration;

use reqwest::Url;

/// Recovered default policy: 5/10/20/30 s backoff, 10 s attempt timeout,
/// stable after 60 s, probe the primary every 600 s ± 30 s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub delays: [Duration; 4],
    pub attempt_timeout: Duration,
    pub stable_after: Duration,
    pub probe_interval: Duration,
    pub probe_jitter: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            delays: [
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(20),
                Duration::from_secs(30),
            ],
            attempt_timeout: Duration::from_secs(10),
            stable_after: Duration::from_secs(60),
            probe_interval: Duration::from_secs(600),
            probe_jitter: Duration::from_secs(30),
        }
    }
}

impl ReconnectPolicy {
    /// The backoff for a one-based failure/round counter. The provider clamps
    /// both ends to `0..=3`.
    pub fn delay(&self, counter: u32) -> Duration {
        let index = counter.saturating_sub(1).min(3) as usize;
        self.delays[index]
    }

    /// Primary probe delay: `probe_interval - probe_jitter + U[0, 2*jitter]`.
    ///
    /// `entropy` is the caller's uniform 64-bit draw; when the recovered
    /// policy has no jitter, the interval is returned unchanged.
    pub fn next_probe_delay(&self, entropy: u64) -> Duration {
        if self.probe_jitter.is_zero() {
            return self.probe_interval;
        }
        let jitter_ns = self.probe_jitter.as_nanos();
        let span = jitter_ns * 2 + 1;
        let offset = u128::from(entropy) % span;
        let base = self.probe_interval.as_nanos().saturating_sub(jitter_ns);
        duration_from_nanos(base + offset)
    }
}

fn duration_from_nanos(nanos: u128) -> Duration {
    Duration::new(
        (nanos / 1_000_000_000) as u64,
        (nanos % 1_000_000_000) as u32,
    )
}

/// The part of a finished session that the reconnect state machine inspects.
/// The provider also carries the error, but its error is only logged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionResult {
    pub authenticated: bool,
    pub stable: bool,
}

impl SessionResult {
    /// A session is stable when it authenticated and lasted at least
    /// `policy.stable_after`.
    pub fn from_duration(
        authenticated: bool,
        duration: Duration,
        policy: &ReconnectPolicy,
    ) -> Self {
        Self {
            authenticated,
            stable: authenticated && duration >= policy.stable_after,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconnectState {
    using_fallback: bool,
    failed_over: bool,
    primary_failures: u32,
    failed_rounds: u32,
}

impl ReconnectState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn using_fallback(&self) -> bool {
        self.using_fallback
    }

    pub fn failed_over(&self) -> bool {
        self.failed_over
    }

    pub fn primary_failures(&self) -> u32 {
        self.primary_failures
    }

    pub fn failed_rounds(&self) -> u32 {
        self.failed_rounds
    }

    /// Advance the state after a session ended and return the delay before the
    /// next dial. Zero means dial the next address immediately.
    pub fn disconnected(
        &mut self,
        result: SessionResult,
        has_fallback: bool,
        policy: &ReconnectPolicy,
    ) -> Duration {
        if self.using_fallback {
            self.using_fallback = false;
            if result.authenticated {
                self.failed_rounds = 0;
                return Duration::ZERO;
            }
            self.failed_rounds = (self.failed_rounds + 1).min(4);
            return policy.delay(self.failed_rounds);
        }
        if result.stable {
            self.using_fallback = false;
            self.failed_over = false;
            self.primary_failures = 0;
            self.failed_rounds = 0;
            return Duration::ZERO;
        }
        if self.failed_over {
            self.using_fallback = true;
            return Duration::ZERO;
        }
        self.primary_failures = (self.primary_failures + 1).min(5);
        if has_fallback && self.primary_failures >= 5 {
            self.using_fallback = true;
            self.failed_over = true;
            return Duration::ZERO;
        }
        policy.delay(self.primary_failures)
    }
}

/// Substitute the provider's fallback mirror host while preserving scheme,
/// port, path and query. Returns `None` for an unparsable URL, userinfo, a
/// non-`ws`/`wss` scheme, or a host without a recovered mirror. The recovered
/// client only maps the two provider hosts.
pub fn fallback_address(primary: &str) -> Option<String> {
    let mut url = Url::parse(primary).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if !matches!(url.scheme(), "ws" | "wss") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let mirror = match host.as_str() {
        "solo.jtskxpool.ai" => "solo-jtskxpoolmirror.b-cdn.net",
        "pplns.jtskxpool.ai" => "pplns-jtskxpoolmirror.b-cdn.net",
        _ => return None,
    };
    let port = url.port();
    url.set_host(Some(mirror)).ok()?;
    url.set_port(port).ok()?;
    Some(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_defaults_match_the_recovered_table() {
        let policy = ReconnectPolicy::default();
        assert_eq!(
            policy.delays,
            [
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(20),
                Duration::from_secs(30)
            ]
        );
        assert_eq!(policy.attempt_timeout, Duration::from_secs(10));
        assert_eq!(policy.stable_after, Duration::from_secs(60));
        assert_eq!(policy.probe_interval, Duration::from_secs(600));
        assert_eq!(policy.probe_jitter, Duration::from_secs(30));
    }

    #[test]
    fn primary_backoff_caps_and_switches_to_fallback_on_the_fifth_failure() {
        let policy = ReconnectPolicy::default();
        let failed = SessionResult::default();
        let mut state = ReconnectState::default();

        assert_eq!(
            state.disconnected(failed, true, &policy),
            Duration::from_secs(5)
        );
        assert_eq!(
            state.disconnected(failed, true, &policy),
            Duration::from_secs(10)
        );
        assert_eq!(
            state.disconnected(failed, true, &policy),
            Duration::from_secs(20)
        );
        assert_eq!(
            state.disconnected(failed, true, &policy),
            Duration::from_secs(30)
        );
        assert!(!state.using_fallback());
        assert_eq!(state.disconnected(failed, true, &policy), Duration::ZERO);
        assert!(state.using_fallback());
        assert!(state.failed_over());
        assert_eq!(state.primary_failures(), 5);

        // Without a fallback the fifth failure keeps the cap delay.
        let mut no_fallback = ReconnectState::default();
        for _ in 0..4 {
            no_fallback.disconnected(failed, false, &policy);
        }
        assert_eq!(
            no_fallback.disconnected(failed, false, &policy),
            Duration::from_secs(30)
        );
        assert!(!no_fallback.using_fallback());
        assert_eq!(
            no_fallback.disconnected(failed, false, &policy),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn fallback_rounds_and_returns_follow_the_disassembly() {
        let policy = ReconnectPolicy::default();
        let failed = SessionResult::default();
        let mut state = ReconnectState::default();
        for _ in 0..5 {
            state.disconnected(failed, true, &policy);
        }
        assert!(state.using_fallback());

        // A failed fallback session returns to the primary after a round delay.
        assert_eq!(
            state.disconnected(failed, true, &policy),
            Duration::from_secs(5)
        );
        assert!(!state.using_fallback());
        assert_eq!(state.failed_rounds(), 1);
        // The failed-over primary probes the fallback immediately.
        assert_eq!(state.disconnected(failed, true, &policy), Duration::ZERO);
        assert!(state.using_fallback());
        // Another failed fallback takes the next round delay.
        assert_eq!(
            state.disconnected(failed, true, &policy),
            Duration::from_secs(10)
        );

        // An authenticated fallback clears fallback rounds and retries primary.
        let authenticated = SessionResult {
            authenticated: true,
            stable: false,
        };
        let mut state = ReconnectState::default();
        for _ in 0..5 {
            state.disconnected(failed, true, &policy);
        }
        assert_eq!(
            state.disconnected(authenticated, true, &policy),
            Duration::ZERO
        );
        assert!(!state.using_fallback());
        assert_eq!(state.failed_rounds(), 0);
    }

    #[test]
    fn stable_primary_resets_every_counter() {
        let policy = ReconnectPolicy::default();
        let failed = SessionResult::default();
        let stable = SessionResult {
            authenticated: true,
            stable: true,
        };
        let mut state = ReconnectState::default();
        for _ in 0..4 {
            state.disconnected(failed, true, &policy);
        }
        assert!(state.primary_failures() > 0);
        assert_eq!(state.disconnected(stable, true, &policy), Duration::ZERO);
        assert_eq!(state.primary_failures(), 0);
        assert_eq!(state.failed_rounds(), 0);
        assert!(!state.failed_over());
        assert!(!state.using_fallback());
    }

    #[test]
    fn probe_jitter_is_inclusive_and_zero_jitter_is_fixed() {
        let policy = ReconnectPolicy::default();
        assert_eq!(policy.next_probe_delay(0), Duration::from_secs(570));
        assert_eq!(
            policy.next_probe_delay(1),
            Duration::from_secs(570) + Duration::from_nanos(1)
        );
        assert_eq!(
            policy.next_probe_delay(60_000_000_000),
            Duration::from_secs(570) + Duration::from_secs(60)
        );
        let fixed = ReconnectPolicy {
            probe_jitter: Duration::ZERO,
            ..policy
        };
        assert_eq!(fixed.next_probe_delay(123), Duration::from_secs(600));
    }

    #[test]
    fn session_stability_needs_authentication_and_the_window() {
        let policy = ReconnectPolicy::default();
        assert!(!SessionResult::from_duration(false, Duration::from_secs(120), &policy).stable);
        assert!(!SessionResult::from_duration(true, Duration::from_secs(59), &policy).stable);
        assert!(SessionResult::from_duration(true, Duration::from_secs(60), &policy).stable);
    }

    #[test]
    fn fallback_substitutes_only_the_recovered_hosts() {
        assert_eq!(
            fallback_address("wss://solo.jtskxpool.ai/ws").as_deref(),
            Some("wss://solo-jtskxpoolmirror.b-cdn.net/ws")
        );
        assert_eq!(
            fallback_address("wss://PPLNS.jtskxpool.ai.:8443/ws?x=1").as_deref(),
            Some("wss://pplns-jtskxpoolmirror.b-cdn.net:8443/ws?x=1")
        );
        assert_eq!(fallback_address("ws://example.invalid/ws"), None);
        assert_eq!(fallback_address("https://solo.jtskxpool.ai/ws"), None);
        assert_eq!(fallback_address("wss://user@solo.jtskxpool.ai/ws"), None);
        assert_eq!(fallback_address("not a url"), None);
    }
}
