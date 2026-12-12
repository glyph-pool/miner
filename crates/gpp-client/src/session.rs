//! Connection state machine, heartbeat bookkeeping and the resend-exact share
//! outbox. Everything here is socket-free so state transitions are unit
//! testable without a network.

use std::collections::{HashMap, VecDeque};

use gpp_core::{
    Category, Credit, Difficulty, Epoch, Error, Hashrate, Job, JobCancel, Share, Stats, Verdict,
    Welcome,
};
use rmpv::Value;

use crate::{ClientConfig, ConnectionState, Event, wire};

pub(crate) const QUEUE_LIMIT: usize = 4096;
/// Jobs the client still accepts shares for: the newest job (active) plus the
/// successor it is preparing. A third job retires the oldest immediately.
const ACCEPTED_JOB_LIMIT: usize = 2;
const HANDSHAKE_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 15_000;
const DEFAULT_HEARTBEAT_TIMEOUT_MS: u64 = 45_000;
const DEFAULT_MAX_INFLIGHT: usize = 8;
const DEFAULT_SHARE_DEADLINE_GRACE_MS: u64 = 2_000;
const DEFAULT_MAX_FRAME_BYTES: usize = gpp_core::MAX_FRAME_BYTES;

/// A protocol-level failure that ends the current connection.
#[derive(Debug)]
pub(crate) struct Failure {
    pub error: Error,
    pub close_code: u16,
    pub fresh_hello: bool,
    /// True when the error was already published as an `Event::Error`.
    pub reported: bool,
}

impl Failure {
    pub(crate) fn terminal(&self) -> bool {
        crate::close::is_terminal(self.close_code)
    }
}

#[derive(Debug)]
pub(crate) struct CloseOutcome {
    pub code: u16,
    pub reason: String,
    pub reconnect_after_ms: u64,
    pub fresh_hello: bool,
}

struct OutboxEntry {
    share_id: String,
    message_id: String,
    job_id: String,
    /// Job deadline carried with the frame so old-job retries stop on their own
    /// deadline even after the job leaves the accepted set.
    deadline: u64,
    bytes: Vec<u8>,
    sent: bool,
    attempts: u32,
}

#[derive(Default)]
struct Outbox {
    entries: HashMap<String, OutboxEntry>,
    by_message: HashMap<String, String>,
    queued: VecDeque<String>,
}

impl Outbox {
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn inflight(&self) -> usize {
        self.entries.values().filter(|entry| entry.sent).count()
    }

    fn insert(&mut self, entry: OutboxEntry) {
        self.by_message
            .insert(entry.message_id.clone(), entry.share_id.clone());
        self.queued.push_back(entry.share_id.clone());
        self.entries.insert(entry.share_id.clone(), entry);
    }

    fn share_for_message(&self, message_id: &str) -> Option<String> {
        self.by_message.get(message_id).cloned()
    }

    fn remove_share(&mut self, share_id: &str) -> Option<OutboxEntry> {
        let entry = self.entries.remove(share_id)?;
        self.by_message.remove(&entry.message_id);
        self.queued.retain(|candidate| candidate != share_id);
        Some(entry)
    }

    fn drop_where(&mut self, predicate: impl Fn(&OutboxEntry) -> bool) -> Vec<String> {
        let dropped: Vec<String> = self
            .entries
            .values()
            .filter(|entry| predicate(entry))
            .map(|entry| entry.share_id.clone())
            .collect();
        for share_id in &dropped {
            self.remove_share(share_id);
        }
        dropped
    }

    fn requeue_unsent(&mut self) {
        let mut resent: Vec<String> = self
            .entries
            .values_mut()
            .filter_map(|entry| {
                if !entry.sent {
                    return None;
                }
                entry.sent = false;
                Some(entry.share_id.clone())
            })
            .collect();
        resent.sort();
        for share_id in resent {
            if !self.queued.contains(&share_id) {
                self.queued.push_back(share_id);
            }
        }
    }
}

struct JobMeta {
    job_id: String,
    epoch: u64,
    deadline: u64,
    raw: Value,
}

pub(crate) struct Session {
    requested_capabilities: Vec<String>,
    state: ConnectionState,
    session_id: Option<String>,
    protocol_version: Option<String>,
    granted: Vec<String>,
    resume_token: Option<String>,
    fresh_hello: bool,
    server_time: Option<u64>,
    server_offset_ms: Option<f64>,
    rtt_ms: Option<f64>,
    last_inbound_ms: u64,
    heartbeat_interval_ms: u64,
    heartbeat_timeout_ms: u64,
    max_inflight: usize,
    share_deadline_grace_ms: u64,
    max_frame_bytes: usize,
    next_ping_nonce: u64,
    pending_pings: HashMap<u64, u64>,
    last_ping_ms: u64,
    epoch_no: Option<u64>,
    epoch_phase: Option<String>,
    /// Accepted jobs, oldest first; the last entry is the active job. Shares
    /// stay acceptable for every entry until it is cancelled or expires.
    jobs: VecDeque<JobMeta>,
    outbox: Outbox,
    events: Vec<Event>,
    outgoing: Vec<Vec<u8>>,
    flush_at_ms: Option<u64>,
    handshake_deadline_ms: Option<u64>,
}

impl Session {
    pub(crate) fn new(requested_capabilities: Vec<String>) -> Self {
        Self {
            requested_capabilities,
            state: ConnectionState::Closed,
            session_id: None,
            protocol_version: None,
            granted: Vec::new(),
            resume_token: None,
            fresh_hello: false,
            server_time: None,
            server_offset_ms: None,
            rtt_ms: None,
            last_inbound_ms: 0,
            heartbeat_interval_ms: DEFAULT_HEARTBEAT_INTERVAL_MS,
            heartbeat_timeout_ms: DEFAULT_HEARTBEAT_TIMEOUT_MS,
            max_inflight: DEFAULT_MAX_INFLIGHT,
            share_deadline_grace_ms: DEFAULT_SHARE_DEADLINE_GRACE_MS,
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            next_ping_nonce: 0,
            pending_pings: HashMap::new(),
            last_ping_ms: 0,
            epoch_no: None,
            epoch_phase: None,
            jobs: VecDeque::new(),
            outbox: Outbox::default(),
            events: Vec::new(),
            outgoing: Vec::new(),
            flush_at_ms: None,
            handshake_deadline_ms: None,
        }
    }

    // ---- inspection -------------------------------------------------------

    pub(crate) fn state(&self) -> ConnectionState {
        self.state
    }

    pub(crate) fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

    #[cfg(test)]
    pub(crate) fn granted(&self) -> &[String] {
        &self.granted
    }

    pub(crate) fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub(crate) fn drain_outgoing(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.outgoing)
    }

    pub(crate) fn has_capability(&self, capability: &str) -> bool {
        self.granted.iter().any(|granted| granted == capability)
    }

    pub(crate) fn report_error(&mut self, error: Error) {
        self.report(error);
    }

    pub(crate) fn request_fresh_hello(&mut self) {
        self.resume_token = None;
        self.fresh_hello = true;
    }

    fn report(&mut self, error: Error) {
        self.events.push(Event::Error(error));
    }

    fn set_state(&mut self, state: ConnectionState) {
        if self.state == state {
            return;
        }
        self.state = state;
        self.events.push(Event::State(state));
    }

    pub(crate) fn mark_closed(&mut self) {
        self.handshake_deadline_ms = None;
        self.flush_at_ms = None;
        self.pending_pings.clear();
        self.set_state(ConnectionState::Closed);
    }

    pub(crate) fn mark_degraded(&mut self) {
        self.handshake_deadline_ms = None;
        self.flush_at_ms = None;
        self.pending_pings.clear();
        self.set_state(ConnectionState::Degraded);
    }

    pub(crate) fn note_inbound(&mut self, now_ms: u64) {
        self.last_inbound_ms = now_ms;
    }

    // ---- connection lifecycle --------------------------------------------

    pub(crate) fn begin_connect(&mut self, now_ms: u64) {
        self.session_id = None;
        self.protocol_version = None;
        self.granted.clear();
        self.pending_pings.clear();
        self.handshake_deadline_ms = None;
        self.flush_at_ms = None;
        self.outgoing.clear();
        self.last_inbound_ms = now_ms;
        self.set_state(ConnectionState::Connecting);
    }

    pub(crate) fn on_open(&mut self, config: &ClientConfig, now_ms: u64) -> Result<(), Error> {
        self.set_state(ConnectionState::Handshaking);
        self.handshake_deadline_ms = Some(now_ms + HANDSHAKE_TIMEOUT_MS);
        let resume = if self.fresh_hello {
            None
        } else {
            self.resume_token.as_deref()
        };
        let frame = wire::hello_frame(
            &wire::Hello {
                rig_id: &config.rig_id,
                // The pool assigns the lease lane; the miner only claims a
                // local GPU. An explicit lane is a local GPU override, not a
                // protocol lane.
                lane: None,
                client_version: &config.client_version,
                platform: &config.platform,
                arch: &config.arch,
                capabilities: &self.requested_capabilities,
                accounting_mode: config.accounting_mode.as_deref(),
                resume_token: resume,
            },
            now_ms,
        )?;
        self.outgoing.push(frame);
        Ok(())
    }

    pub(crate) fn on_welcome(&mut self, welcome: Welcome, now_ms: u64) -> Result<(), Failure> {
        self.handshake_deadline_ms = None;
        if !version_supported(&welcome.protocol_version) {
            return Err(failure(
                wire::error(
                    "protocol.version",
                    format!(
                        "negotiated unsupported version {}",
                        welcome.protocol_version
                    ),
                    Category::Protocol,
                    false,
                ),
                4003,
                false,
            ));
        }
        self.session_id = Some(welcome.session_id.clone());
        self.protocol_version = Some(welcome.protocol_version.clone());
        self.granted = welcome
            .capabilities
            .iter()
            .filter(|capability| self.requested_capabilities.contains(capability))
            .cloned()
            .collect();
        self.resume_token = welcome.resume_token.clone();
        self.heartbeat_interval_ms = welcome.heartbeat.interval_ms.max(1000);
        self.heartbeat_timeout_ms = welcome.heartbeat.timeout_ms;
        self.max_frame_bytes = welcome.limits.max_frame_bytes as usize;
        self.max_inflight = (welcome.limits.max_inflight_shares as usize).max(1);
        self.share_deadline_grace_ms = welcome.limits.share_deadline_grace_ms;
        self.server_time = Some(welcome.server_time);
        if self.server_offset_ms.is_none() {
            self.server_offset_ms = Some(welcome.server_time as f64 - now_ms as f64);
        }
        // A completed handshake always yields a token usable on the next
        // reconnection; never reuse an accepted token inside this handshake.
        self.fresh_hello = false;
        self.last_ping_ms = now_ms.saturating_sub(self.heartbeat_interval_ms);
        self.set_state(ConnectionState::Unassigned);
        self.events.push(Event::Welcome(welcome));
        self.outbox.requeue_unsent();
        self.flush(now_ms);
        Ok(())
    }

    // ---- inbound messages -------------------------------------------------

    pub(crate) fn on_epoch(&mut self, epoch: Epoch) -> Result<(), Failure> {
        if self.session_id.is_none() {
            return Err(violation("epoch arrived before welcome"));
        }
        let stale: Vec<String> = self
            .jobs
            .iter()
            .filter(|job| job.epoch != epoch.epoch)
            .map(|job| job.job_id.clone())
            .collect();
        for job_id in &stale {
            self.jobs.retain(|job| &job.job_id != job_id);
            for share_id in self.outbox.drop_where(|entry| &entry.job_id == job_id) {
                self.events.push(Event::ShareDropped {
                    share_id,
                    reason: "job_changed".to_owned(),
                });
            }
        }
        if !stale.is_empty() && self.jobs.is_empty() && self.state == ConnectionState::Ready {
            self.set_state(ConnectionState::Unassigned);
        }
        self.epoch_no = Some(epoch.epoch);
        self.epoch_phase = Some(epoch.phase.clone());
        self.events.push(Event::Epoch(epoch));
        Ok(())
    }

    pub(crate) fn on_job(&mut self, job: Job, raw: Value, now_ms: u64) -> Result<(), Failure> {
        if self.session_id.is_none() {
            return Err(violation("job arrived before welcome"));
        }
        if let Some(epoch) = self.epoch_no
            && job.epoch != epoch
        {
            return Err(violation("job epoch does not match the current epoch"));
        }
        let same_job = match self.jobs.iter().find(|meta| meta.job_id == job.job_id) {
            Some(meta) => {
                if meta.raw != raw {
                    return Err(violation("job fields changed under the same jobId"));
                }
                true
            }
            None => false,
        };
        if same_job {
            if self.state != ConnectionState::Ready {
                self.set_state(ConnectionState::Ready);
                self.flush(now_ms);
                self.events.push(Event::Job(Box::new(job)));
            }
            return Ok(());
        }
        // Keep the accepted set bounded (active + successor). Retiring the
        // oldest job is the miner's mirror of the pool expiring an overlapped
        // grace slot, so only that job's queued shares are dropped.
        if self.jobs.len() >= ACCEPTED_JOB_LIMIT
            && let Some(retired) = self.jobs.pop_front()
        {
            for share_id in self
                .outbox
                .drop_where(|entry| entry.job_id == retired.job_id)
            {
                self.events.push(Event::ShareDropped {
                    share_id,
                    reason: "job_changed".to_owned(),
                });
            }
        }
        self.jobs.push_back(JobMeta {
            job_id: job.job_id.clone(),
            epoch: job.epoch,
            deadline: job.deadline,
            raw,
        });
        self.set_state(ConnectionState::Ready);
        self.flush(now_ms);
        self.events.push(Event::Job(Box::new(job)));
        Ok(())
    }

    pub(crate) fn on_job_cancel(&mut self, cancel: JobCancel) {
        let was_active = self
            .jobs
            .back()
            .is_some_and(|job| job.job_id == cancel.job_id);
        self.jobs.retain(|job| job.job_id != cancel.job_id);
        for share_id in self
            .outbox
            .drop_where(|entry| entry.job_id == cancel.job_id)
        {
            self.events.push(Event::ShareDropped {
                share_id,
                reason: "job_cancelled".to_owned(),
            });
        }
        if was_active && self.jobs.is_empty() {
            self.set_state(ConnectionState::Unassigned);
        }
        self.events.push(Event::JobCancel(cancel));
    }

    pub(crate) fn on_difficulty(&mut self, difficulty: Difficulty) -> Result<(), Failure> {
        if self.session_id.is_none() {
            return Err(violation("difficulty arrived before welcome"));
        }
        self.events.push(Event::Difficulty(difficulty));
        Ok(())
    }

    pub(crate) fn on_verdict(&mut self, verdict: Verdict, now_ms: u64) {
        if verdict.final_ {
            self.outbox.remove_share(&verdict.share_id);
        }
        self.events.push(Event::Verdict(verdict));
        self.flush(now_ms);
    }

    pub(crate) fn on_credit(&mut self, credit: Credit) {
        self.events.push(Event::Credit(credit));
    }

    pub(crate) fn on_stats(&mut self, stats: Stats) {
        self.events.push(Event::Stats(stats));
    }

    pub(crate) fn on_ping(&mut self, nonce: u64, now_ms: u64) {
        if let Ok(frame) = wire::pong_frame(nonce, self.server_time, now_ms) {
            self.outgoing.push(frame);
        }
    }

    pub(crate) fn on_pong(&mut self, nonce: u64, server_time: Option<u64>, now_ms: u64) {
        let Some(sent_at) = self.pending_pings.remove(&nonce) else {
            return;
        };
        let rtt_ms = now_ms.saturating_sub(sent_at) as f64;
        self.rtt_ms = Some(rtt_ms);
        if let Some(server_time) = server_time {
            self.server_time = Some(server_time);
            self.server_offset_ms = Some(server_time as f64 - now_ms as f64 + rtt_ms / 2.0);
        }
        self.events.push(Event::Latency {
            rtt_ms,
            offset_ms: self.server_offset_ms.unwrap_or(0.0),
        });
    }

    pub(crate) fn on_server_error(&mut self, payload: &Value, now_ms: u64) -> Option<Failure> {
        let code = wire::field(payload, "code").and_then(wire::as_str);
        let message = wire::field(payload, "message").and_then(wire::as_str);
        let retryable = wire::field(payload, "retryable").and_then(wire::as_bool);
        let (Some(code), Some(message), Some(retryable)) = (code, message, retryable) else {
            self.report(wire::error(
                "protocol.invalid_payload",
                "invalid error payload",
                Category::Protocol,
                false,
            ));
            return None;
        };
        let code = code.to_string();
        let message = message.to_string();
        let ref_id = wire::field(payload, "ref")
            .and_then(wire::as_str)
            .map(str::to_string);
        let retry_after_ms = wire::field(payload, "retryAfterMs").and_then(wire::as_u64);

        let make_error = || {
            wire::error(
                &format!("pool.{code}"),
                message.clone(),
                Category::Pool,
                retryable,
            )
        };
        self.report(make_error());

        if let Some(reference) = ref_id
            && let Some(share_id) = self.outbox.share_for_message(&reference)
        {
            if !retryable {
                // A non-retryable per-share rejection releases the in-flight
                // slot and the supervisor's durable pending record.
                self.outbox.remove_share(&share_id);
                self.events.push(Event::ShareDropped {
                    share_id,
                    reason: code.clone(),
                });
            } else {
                if let Some(entry) = self.outbox.entries.get_mut(&share_id) {
                    entry.sent = false;
                    entry.attempts = entry.attempts.saturating_add(1);
                }
                if !self.outbox.queued.contains(&share_id) {
                    self.outbox.queued.push_back(share_id);
                }
                self.schedule_flush(now_ms, retry_after_ms.unwrap_or(250));
            }
        }

        let auth_failure = matches!(
            code.as_str(),
            "AUTH_REQUIRED" | "AUTH_INVALID" | "AUTH_EXPIRED"
        );
        if auth_failure {
            return Some(Failure {
                error: make_error(),
                close_code: 4001,
                fresh_hello: false,
                reported: true,
            });
        }
        None
    }

    pub(crate) fn on_server_close(&mut self, payload: &Value) -> Option<CloseOutcome> {
        let code = wire::field(payload, "code").and_then(wire::as_u64);
        let reason = wire::field(payload, "reason").and_then(wire::as_str);
        let (Some(code), Some(reason)) = (code, reason) else {
            self.report(wire::error(
                "protocol.invalid_payload",
                "invalid close payload",
                Category::Protocol,
                false,
            ));
            return None;
        };
        let reconnect_after_ms = wire::field(payload, "reconnectAfterMs")
            .and_then(wire::as_u64)
            .unwrap_or(0);
        Some(CloseOutcome {
            code: code.min(u16::MAX as u64) as u16,
            reason: reason.to_string(),
            reconnect_after_ms,
            fresh_hello: crate::close::fresh_hello(code.min(u16::MAX as u64) as u16),
        })
    }

    // ---- outbound commands -------------------------------------------------

    pub(crate) fn submit(
        &mut self,
        share_id: &str,
        message_id: &str,
        share: Share,
        now_ms: u64,
    ) -> Result<(), Error> {
        if !gpp_core::is_uuid_v7(share_id) {
            return Err(wire::error(
                "protocol.invalid_payload",
                "share id must be a canonical UUIDv7",
                Category::Protocol,
                false,
            ));
        }
        if !gpp_core::is_ulid(message_id) {
            return Err(wire::error(
                "protocol.invalid_payload",
                "message id must be a canonical ULID",
                Category::Protocol,
                false,
            ));
        }
        if self.outbox.entries.contains_key(share_id) {
            // A replay of the same durable share is idempotent: the entry is
            // already queued or in flight.
            return Ok(());
        }
        if self.state != ConnectionState::Ready || self.jobs.is_empty() {
            return Err(wire::error(
                "pool.no_job",
                "no active GPP/1 job",
                Category::Pool,
                false,
            ));
        }
        if let Some(phase) = &self.epoch_phase
            && phase != "mining"
        {
            return Err(wire::error(
                "pool.phase_closed",
                "the epoch is not in the mining phase",
                Category::Pool,
                false,
            ));
        }
        let Some(job) = self.jobs.iter().find(|job| job.job_id == share.job_id) else {
            return Err(wire::error(
                "pool.stale_job",
                "the solution belongs to a job that is not active",
                Category::Pool,
                false,
            ));
        };
        if let Some(epoch) = self.epoch_no
            && job.epoch != epoch
        {
            return Err(wire::error(
                "pool.stale_job",
                "the active job belongs to a previous epoch",
                Category::Pool,
                false,
            ));
        }
        if now_ms > job.deadline.saturating_add(self.share_deadline_grace_ms) {
            return Err(wire::error(
                "pool.deadline_passed",
                "the job deadline has passed",
                Category::Pool,
                false,
            ));
        }
        if self.outbox.len() >= QUEUE_LIMIT {
            return Err(wire::error(
                "pool.queue_full",
                "the pending share queue is full",
                Category::Pool,
                false,
            ));
        }

        let bytes = wire::share_frame(share_id, message_id, &share, now_ms)?;
        self.outbox.insert(OutboxEntry {
            share_id: share_id.to_owned(),
            message_id: message_id.to_owned(),
            job_id: job.job_id.clone(),
            deadline: job.deadline,
            bytes,
            sent: false,
            attempts: 0,
        });
        self.flush(now_ms);
        Ok(())
    }

    pub(crate) fn report_hashrate(&mut self, hashrate: Hashrate, now_ms: u64) -> Result<(), Error> {
        if !self.has_capability("gpp/hashrate-1") {
            return Err(wire::error(
                "protocol.capability_unsupported",
                "the pool did not grant gpp/hashrate-1",
                Category::Protocol,
                false,
            ));
        }
        if self.state != ConnectionState::Ready && self.state != ConnectionState::Unassigned {
            return Err(wire::error(
                "transport.not_ready",
                "the GPP/1 session is not ready",
                Category::Transport,
                true,
            ));
        }
        let frame = wire::hashrate_frame(&hashrate, now_ms)?;
        self.outgoing.push(frame);
        Ok(())
    }

    /// Sends a latency probe without reconnecting or inventing job state.
    pub(crate) fn refresh(&mut self, now_ms: u64) -> bool {
        if self.state != ConnectionState::Ready && self.state != ConnectionState::Unassigned {
            return false;
        }
        self.send_ping(now_ms).is_ok()
    }

    pub(crate) fn stop_frame(&self, now_ms: u64, code: u16, reason: &str) -> Option<Vec<u8>> {
        wire::close_frame(code, reason, false, now_ms).ok()
    }

    fn send_ping(&mut self, now_ms: u64) -> Result<(), Error> {
        self.next_ping_nonce = self.next_ping_nonce.wrapping_add(1);
        self.pending_pings.insert(self.next_ping_nonce, now_ms);
        self.last_ping_ms = now_ms;
        let frame = wire::ping_frame(self.next_ping_nonce, now_ms)?;
        self.outgoing.push(frame);
        Ok(())
    }

    // ---- periodic tick -----------------------------------------------------

    pub(crate) fn tick(&mut self, now_ms: u64) -> Option<Failure> {
        if self.state == ConnectionState::Handshaking
            && self
                .handshake_deadline_ms
                .is_some_and(|deadline| now_ms > deadline)
        {
            return Some(failure(
                wire::error(
                    "transport.handshake_timeout",
                    "the pool did not send welcome",
                    Category::Transport,
                    true,
                ),
                4006,
                false,
            ));
        }
        if matches!(
            self.state,
            ConnectionState::Ready | ConnectionState::Unassigned
        ) {
            if now_ms.saturating_sub(self.last_inbound_ms) > self.heartbeat_timeout_ms {
                return Some(failure(
                    wire::error(
                        "transport.heartbeat_timeout",
                        "the pool missed the liveness deadline",
                        Category::Transport,
                        true,
                    ),
                    4006,
                    false,
                ));
            }
            if now_ms.saturating_sub(self.last_ping_ms) >= self.heartbeat_interval_ms {
                if let Err(error) = self.send_ping(now_ms) {
                    return Some(failure(error, 1006, false));
                }
                let stale_after = self.heartbeat_interval_ms.saturating_mul(2);
                self.pending_pings
                    .retain(|_, sent_at| now_ms.saturating_sub(*sent_at) <= stale_after);
            }
        }
        self.expire_jobs(now_ms);
        if let Some(flush_at) = self.flush_at_ms
            && now_ms >= flush_at
        {
            self.flush_at_ms = None;
            self.flush(now_ms);
        }
        None
    }

    // ---- share outbox ------------------------------------------------------

    /// Drops accepted jobs whose deadline (plus the pool's grace) has passed,
    /// along with their queued shares.
    fn expire_jobs(&mut self, now_ms: u64) {
        let grace = self.share_deadline_grace_ms;
        let expired: Vec<String> = self
            .jobs
            .iter()
            .filter(|job| now_ms > job.deadline.saturating_add(grace))
            .map(|job| job.job_id.clone())
            .collect();
        if expired.is_empty() {
            return;
        }
        for job_id in expired {
            self.jobs.retain(|job| job.job_id != job_id);
            for share_id in self.outbox.drop_where(|entry| entry.job_id == job_id) {
                self.events.push(Event::ShareDropped {
                    share_id,
                    reason: "deadline".to_owned(),
                });
            }
        }
        if self.jobs.is_empty() && self.state == ConnectionState::Ready {
            self.set_state(ConnectionState::Unassigned);
        }
    }

    fn flush(&mut self, now_ms: u64) {
        if let Some(at) = self.flush_at_ms
            && now_ms < at
        {
            return;
        }
        if self.state != ConnectionState::Ready {
            return;
        }
        if let Some(phase) = &self.epoch_phase
            && phase != "mining"
        {
            return;
        }
        self.expire_jobs(now_ms);
        // Each frame retries until its own job deadline even if the job left
        // the accepted set in the meantime.
        let grace = self.share_deadline_grace_ms;
        for share_id in self
            .outbox
            .drop_where(|entry| now_ms > entry.deadline.saturating_add(grace))
        {
            self.events.push(Event::ShareDropped {
                share_id,
                reason: "deadline".to_owned(),
            });
        }
        // A share stays retryable while its job is accepted. The oldest job
        // leaves the bounded set only when a third job arrives; cancel and
        // deadline already removed their own entries above/elsewhere.
        for share_id in self
            .outbox
            .drop_where(|entry| !self.jobs.iter().any(|job| job.job_id == entry.job_id))
        {
            self.events.push(Event::ShareDropped {
                share_id,
                reason: "job_changed".to_owned(),
            });
        }
        if self.state != ConnectionState::Ready {
            return;
        }
        while self.outbox.inflight() < self.max_inflight {
            let Some(share_id) = self.outbox.queued.pop_front() else {
                break;
            };
            let Some(entry) = self.outbox.entries.get_mut(&share_id) else {
                continue;
            };
            if entry.sent {
                continue;
            }
            entry.sent = true;
            self.outgoing.push(entry.bytes.clone());
        }
    }

    fn schedule_flush(&mut self, now_ms: u64, delay_ms: u64) {
        self.flush_at_ms = Some(now_ms.saturating_add(delay_ms.max(50)));
    }

    #[cfg(test)]
    fn queued_share_ids(&self) -> Vec<String> {
        self.outbox.queued.iter().cloned().collect()
    }

    #[cfg(test)]
    fn outbox_len(&self) -> usize {
        self.outbox.len()
    }

    #[cfg(test)]
    fn inflight(&self) -> usize {
        self.outbox.inflight()
    }

    #[cfg(test)]
    fn last_error(&self) -> Option<&Error> {
        self.events.iter().rev().find_map(|event| match event {
            Event::Error(error) => Some(error),
            _ => None,
        })
    }
}

fn version_supported(version: &str) -> bool {
    let mut parts = version.split('.');
    let major = parts.next().and_then(|part| part.parse::<u32>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u32>().ok());
    matches!((major, minor), (Some(1), Some(0)))
}

pub(crate) fn failure(error: Error, close_code: u16, fresh_hello: bool) -> Failure {
    Failure {
        error,
        close_code,
        fresh_hello,
        reported: false,
    }
}

pub(crate) fn violation(message: impl Into<String>) -> Failure {
    failure(
        wire::error("protocol.violation", message, Category::Protocol, false),
        4004,
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submit_share(session: &mut Session, share: Share, now: u64) -> Result<(), Error> {
        session.submit(&gpp_core::new_uuid_v7(), &gpp_core::new_ulid(), share, now)
    }
    use gpp_core::decode_payload;

    fn config() -> ClientConfig {
        ClientConfig {
            ws_url: "ws://127.0.0.1:1".to_string(),
            rig_id: "rig-test".to_string(),
            lane: None,
            accounting_mode: None,
            client_version: "0.2.1".to_string(),
            platform: "linux".to_string(),
            arch: "x86_64".to_string(),
        }
    }

    fn welcome_value(version: &str, capabilities: &[&str], max_inflight: u64) -> Value {
        welcome_value_with_grace(version, capabilities, max_inflight, 2_000)
    }

    fn welcome_value_with_grace(
        version: &str,
        capabilities: &[&str],
        max_inflight: u64,
        grace: u64,
    ) -> Value {
        wire::object(vec![
            ("sessionId", wire::string("01ARZ3NDEKTSV4RRFFQ69G5FAV")),
            ("protocolVersion", wire::string(version)),
            (
                "capabilities",
                wire::array(
                    capabilities
                        .iter()
                        .map(|capability| wire::string(*capability))
                        .collect(),
                ),
            ),
            ("serverTime", Value::from(1_000u64)),
            (
                "heartbeat",
                wire::object(vec![
                    ("intervalMs", Value::from(15_000u64)),
                    ("timeoutMs", Value::from(45_000u64)),
                ]),
            ),
            ("resumed", Value::from(false)),
            (
                "limits",
                wire::object(vec![
                    ("maxFrameBytes", Value::from(262_144u64)),
                    ("maxInflightShares", Value::from(max_inflight)),
                    ("shareDeadlineGraceMs", Value::from(grace)),
                ]),
            ),
        ])
    }

    fn welcome(version: &str, capabilities: &[&str], max_inflight: u64) -> Welcome {
        decode_payload::<Welcome>(&welcome_value(version, capabilities, max_inflight)).unwrap()
    }

    fn epoch_value(epoch: u64) -> Value {
        wire::object(vec![
            ("epoch", Value::from(epoch)),
            ("phase", wire::string("mining")),
            ("startsAt", Value::from(1_000u64)),
            ("endsAt", Value::from(61_000u64)),
        ])
    }

    fn job_value(job_id: &str, epoch: u64, deadline: u64, seed: u8) -> Value {
        wire::object(vec![
            ("jobId", wire::string(job_id)),
            ("epoch", Value::from(epoch)),
            ("issuedAt", Value::from(1_000u64)),
            ("deadline", Value::from(deadline)),
            (
                "anchor",
                wire::object(vec![
                    ("tick", Value::from(7u64)),
                    ("digest", wire::binary(vec![seed; 32])),
                ]),
            ),
            ("seed", wire::binary(vec![seed; 32])),
            (
                "parent",
                wire::object(vec![
                    ("tick", Value::from(6u64)),
                    ("index", Value::from(1u64)),
                    ("score", wire::string("100")),
                    ("ann", wire::binary(vec![0u8; gpp_core::PARENT_ANN_BYTES])),
                ]),
            ),
            (
                "task",
                wire::object(vec![
                    ("topologyHash", wire::binary(vec![1u8; 32])),
                    ("dataHash", wire::binary(vec![2u8; 32])),
                    ("artifactUrl", wire::string("https://example.com/task.bin")),
                    ("artifactSha256", wire::binary(vec![3u8; 32])),
                    ("sizeBytes", Value::from(1024u64)),
                ]),
            ),
            (
                "thresholds",
                wire::object(vec![
                    ("pool", wire::string("100")),
                    ("network", wire::string("200")),
                ]),
            ),
            (
                "nonce",
                wire::object(vec![
                    ("min", wire::string("0")),
                    ("max", wire::string("18446744073709551615")),
                ]),
            ),
            (
                "algorithm",
                wire::object(vec![
                    ("id", wire::string("bpp9000")),
                    ("version", wire::string("1")),
                ]),
            ),
        ])
    }

    fn job(job_id: &str, epoch: u64, deadline: u64, seed: u8) -> Job {
        decode_payload::<Job>(&job_value(job_id, epoch, deadline, seed)).unwrap()
    }

    fn verdict_value(share_id: &str) -> Value {
        wire::object(vec![
            ("shareId", wire::string(share_id)),
            ("status", wire::string("accepted")),
            ("stage", wire::string("pool")),
            ("final", Value::from(true)),
            ("duplicate", Value::from(false)),
        ])
    }

    fn job_cancel_value(job_id: &str) -> Value {
        wire::object(vec![
            ("jobId", wire::string(job_id)),
            ("reason", wire::string("replaced")),
        ])
    }

    fn ready_session(max_inflight: u64) -> Session {
        let mut session = Session::new(vec!["gpp/hashrate-1".to_string()]);
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session
            .on_welcome(welcome("1.0.0", &["gpp/hashrate-1"], max_inflight), 1_000)
            .unwrap();
        session
            .on_job(
                job("01ARZ3NDEKTSV4RRFFQ69G5FAW", 5, 60_000, 3),
                job_value("01ARZ3NDEKTSV4RRFFQ69G5FAW", 5, 60_000, 3),
                1_000,
            )
            .unwrap();
        session
    }

    fn share(job_id: &str) -> Share {
        Share {
            job_id: job_id.to_string(),
            solution: [9u8; 32],
            nonce: "123456789".to_string(),
            score: "100".to_string(),
            shift: 0,
            ranking: "0".to_string(),
            parent_error: "0".to_string(),
            parent_shift: 0,
        }
    }

    #[test]
    fn welcome_negotiates_and_reaches_unassigned() {
        let mut session = Session::new(vec!["gpp/hashrate-1".to_string()]);
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        assert_eq!(session.state(), ConnectionState::Handshaking);
        let hello = session.drain_outgoing();
        assert_eq!(hello.len(), 1);
        session
            .on_welcome(
                welcome("1.0.0", &["gpp/hashrate-1", "gpp/stats-1"], 8),
                1_000,
            )
            .unwrap();
        assert_eq!(session.state(), ConnectionState::Unassigned);
        assert_eq!(session.granted(), ["gpp/hashrate-1"]);
        assert!(session.has_capability("gpp/hashrate-1"));
    }

    #[test]
    fn unsupported_welcome_version_is_a_protocol_version_failure() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        let error = session
            .on_welcome(welcome("2.0.0", &[], 8), 1_000)
            .unwrap_err();
        assert_eq!(error.close_code, 4003);
        assert_eq!(error.error.code, "protocol.version");
        assert!(error.terminal());
        assert_eq!(session.state(), ConnectionState::Handshaking);
    }

    #[test]
    fn messages_before_welcome_are_violations() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        let error = session
            .on_job(
                job("01ARZ3NDEKTSV4RRFFQ69G5FAW", 5, 60_000, 3),
                job_value("01ARZ3NDEKTSV4RRFFQ69G5FAW", 5, 60_000, 3),
                1_000,
            )
            .unwrap_err();
        assert_eq!(error.close_code, 4004);
        assert_eq!(error.error.code, "protocol.violation");
        let error = session
            .on_epoch(decode_payload::<Epoch>(&epoch_value(5)).unwrap())
            .unwrap_err();
        assert_eq!(error.close_code, 4004);
    }

    #[test]
    fn job_moves_to_ready_and_rejects_field_changes() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session.on_welcome(welcome("1.0.0", &[], 8), 1_000).unwrap();
        let job_id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        session
            .on_job(
                job(job_id, 5, 60_000, 3),
                job_value(job_id, 5, 60_000, 3),
                1_000,
            )
            .unwrap();
        assert_eq!(session.state(), ConnectionState::Ready);
        assert!(matches!(session.drain_events().last(), Some(Event::Job(_))));

        // The same job replay is idempotent.
        session
            .on_job(
                job(job_id, 5, 60_000, 3),
                job_value(job_id, 5, 60_000, 3),
                1_010,
            )
            .unwrap();
        assert!(session.drain_events().is_empty());

        // Same id, different fields is a protocol violation.
        let error = session
            .on_job(
                job(job_id, 5, 60_000, 4),
                job_value(job_id, 5, 60_000, 4),
                1_020,
            )
            .unwrap_err();
        assert_eq!(error.close_code, 4004);
    }

    #[test]
    fn job_epoch_mismatch_is_a_violation() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session.on_welcome(welcome("1.0.0", &[], 8), 1_000).unwrap();
        session
            .on_epoch(decode_payload::<Epoch>(&epoch_value(5)).unwrap())
            .unwrap();
        let error = session
            .on_job(
                job("01ARZ3NDEKTSV4RRFFQ69G5FAW", 4, 60_000, 3),
                job_value("01ARZ3NDEKTSV4RRFFQ69G5FAW", 4, 60_000, 3),
                1_000,
            )
            .unwrap_err();
        assert_eq!(error.close_code, 4004);
    }

    #[test]
    fn submit_batches_to_the_inflight_limit_and_final_verdict_releases_it() {
        let mut session = ready_session(1);
        session.drain_events();
        session.drain_outgoing();

        submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_000).unwrap();
        assert_eq!(session.inflight(), 1);
        assert_eq!(session.queued_share_ids().len(), 0);
        assert_eq!(session.drain_outgoing().len(), 1);

        submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_000).unwrap();
        assert_eq!(session.inflight(), 1);
        assert_eq!(session.outbox_len(), 2);
        assert_eq!(session.drain_outgoing().len(), 0);
        assert_eq!(session.queued_share_ids().len(), 1);

        // A final verdict releases the in-flight slot and unblocks the queue.
        let first = session
            .outbox
            .entries
            .values()
            .find(|entry| entry.sent)
            .map(|entry| entry.share_id.clone())
            .unwrap();
        session.on_verdict(
            decode_payload::<Verdict>(&verdict_value(&first)).unwrap(),
            1_200,
        );
        assert_eq!(session.outbox_len(), 1);
        assert_eq!(session.drain_outgoing().len(), 1);
        assert_eq!(session.inflight(), 1);
        assert_eq!(session.queued_share_ids().len(), 0);
    }

    #[test]
    fn share_frame_carries_the_parent_proof() {
        let mut session = ready_session(8);
        session.drain_outgoing();
        let mut share = share("01ARZ3NDEKTSV4RRFFQ69G5FAW");
        share.parent_error = "1000000000001".to_string();
        share.parent_shift = 4;

        submit_share(&mut session, share, 1_000).unwrap();
        let frames = session.drain_outgoing();
        assert_eq!(frames.len(), 1);
        let envelope = gpp_core::decode_envelope(&frames[0]).unwrap();
        assert_eq!(envelope.kind, "share");
        let payload: gpp_core::SharePayload = decode_payload(&envelope.payload).unwrap();
        assert_eq!(payload.parent_error.as_deref(), Some("1000000000001"));
        assert_eq!(payload.parent_shift, Some(4));
    }

    #[test]
    fn submit_requires_ready_and_mining_phase() {
        let mut session = Session::new(Vec::new());
        let error = submit_share(&mut session, share("x"), 1_000).unwrap_err();
        assert_eq!(error.code, "pool.no_job");

        let mut session = ready_session(8);
        session
            .on_epoch(decode_payload::<Epoch>(&epoch_value(5)).unwrap())
            .unwrap();
        session.epoch_phase = Some("closing".to_string());
        let error =
            submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_000).unwrap_err();
        assert_eq!(error.code, "pool.phase_closed");
    }

    #[test]
    fn submit_rejects_a_stale_job_and_a_passed_deadline() {
        let mut session = ready_session(8);
        let error = submit_share(&mut session, share("other-job"), 1_000).unwrap_err();
        assert_eq!(error.code, "pool.stale_job");

        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session.on_welcome(welcome("1.0.0", &[], 8), 1_000).unwrap();
        let job_id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        session
            .on_job(
                job(job_id, 5, 2_000, 3),
                job_value(job_id, 5, 2_000, 3),
                1_000,
            )
            .unwrap();
        let error = submit_share(&mut session, share(job_id), 5_000).unwrap_err();
        assert_eq!(error.code, "pool.deadline_passed");
    }

    #[test]
    fn epoch_change_clears_the_job_and_its_shares() {
        let mut session = ready_session(8);
        submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_000).unwrap();
        assert_eq!(session.outbox_len(), 1);
        session
            .on_epoch(decode_payload::<Epoch>(&epoch_value(6)).unwrap())
            .unwrap();
        assert_eq!(session.state(), ConnectionState::Unassigned);
        assert_eq!(session.outbox_len(), 0);
    }

    #[test]
    fn job_replacement_keeps_old_job_shares() {
        let mut session = ready_session(8);
        submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_000).unwrap();
        assert_eq!(session.outbox_len(), 1);
        let next_id = "01ARZ3NDEKTSV4RRFFQ69G5FAX";
        session
            .on_job(
                job(next_id, 5, 60_000, 3),
                job_value(next_id, 5, 60_000, 3),
                1_000,
            )
            .unwrap();
        assert_eq!(session.outbox_len(), 1, "the old job's share is retried");
        assert!(
            session
                .drain_events()
                .iter()
                .all(|event| !matches!(event, Event::ShareDropped { .. }))
        );

        // The old job is still accepted until the pool cancels it or its
        // deadline passes, so a late candidate from the old worker submits.
        submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_100).unwrap();
        assert_eq!(session.outbox_len(), 2);
    }

    #[test]
    fn a_third_job_retires_the_oldest_jobs_shares() {
        let mut session = ready_session(8);
        submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_000).unwrap();
        let second = "01ARZ3NDEKTSV4RRFFQ69G5FAX";
        let third = "01ARZ3NDEKTSV4RRFFQ69G5FAY";
        session
            .on_job(
                job(second, 5, 60_000, 4),
                job_value(second, 5, 60_000, 4),
                1_000,
            )
            .unwrap();
        session
            .on_job(
                job(third, 5, 60_000, 5),
                job_value(third, 5, 60_000, 5),
                1_000,
            )
            .unwrap();
        assert_eq!(session.outbox_len(), 0);
        assert!(session.drain_events().iter().any(|event| matches!(
            event,
            Event::ShareDropped { reason, .. } if reason == "job_changed"
        )));
        let error =
            submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_100).unwrap_err();
        assert_eq!(error.code, "pool.stale_job");
        submit_share(&mut session, share(second), 1_100).unwrap();
    }

    #[test]
    fn job_cancel_drops_only_that_jobs_shares() {
        let mut session = ready_session(8);
        submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_000).unwrap();
        let next_id = "01ARZ3NDEKTSV4RRFFQ69G5FAX";
        session
            .on_job(
                job(next_id, 5, 60_000, 3),
                job_value(next_id, 5, 60_000, 3),
                1_000,
            )
            .unwrap();
        submit_share(&mut session, share(next_id), 1_000).unwrap();
        assert_eq!(session.outbox_len(), 2);
        session.on_job_cancel(
            decode_payload::<JobCancel>(&job_cancel_value("01ARZ3NDEKTSV4RRFFQ69G5FAW")).unwrap(),
        );
        assert_eq!(session.outbox_len(), 1);
        assert_eq!(session.state(), ConnectionState::Ready);
        let error =
            submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_100).unwrap_err();
        assert_eq!(error.code, "pool.stale_job");
    }

    #[test]
    fn job_cancel_of_the_active_job_reaches_unassigned() {
        let mut session = ready_session(8);
        session.on_job_cancel(
            decode_payload::<JobCancel>(&job_cancel_value("01ARZ3NDEKTSV4RRFFQ69G5FAW")).unwrap(),
        );
        assert_eq!(session.state(), ConnectionState::Unassigned);
    }

    #[test]
    fn job_deadline_expiry_drops_the_accepted_job() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session
            .on_welcome(
                decode_payload::<Welcome>(&welcome_value_with_grace("1.0.0", &[], 8, 0)).unwrap(),
                1_000,
            )
            .unwrap();
        let job_id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        session
            .on_job(
                job(job_id, 5, 2_000, 3),
                job_value(job_id, 5, 2_000, 3),
                1_000,
            )
            .unwrap();
        submit_share(&mut session, share(job_id), 1_000).unwrap();
        assert_eq!(session.outbox_len(), 1);
        session.drain_events();
        assert!(session.tick(3_000).is_none());
        assert_eq!(session.outbox_len(), 0);
        assert_eq!(session.state(), ConnectionState::Unassigned);
        assert!(session.drain_events().iter().any(|event| matches!(
            event,
            Event::ShareDropped { reason, .. } if reason == "deadline"
        )));
    }

    #[test]
    fn deadline_flush_drops_unresolved_shares() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session
            .on_welcome(
                decode_payload::<Welcome>(&welcome_value_with_grace("1.0.0", &[], 8, 0)).unwrap(),
                1_000,
            )
            .unwrap();
        let job_id = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
        session
            .on_job(
                job(job_id, 5, 2_000, 3),
                job_value(job_id, 5, 2_000, 3),
                1_000,
            )
            .unwrap();
        submit_share(&mut session, share(job_id), 1_000).unwrap();
        assert_eq!(session.outbox_len(), 1);
        session.flush(5_000);
        assert_eq!(session.outbox_len(), 0);
    }

    #[test]
    fn latency_is_measured_from_a_pong() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session.on_welcome(welcome("1.0.0", &[], 8), 1_000).unwrap();
        session.drain_events();
        session.drain_outgoing();

        assert!(session.refresh(2_000));
        let frames = session.drain_outgoing();
        assert_eq!(frames.len(), 1);
        let envelope = gpp_core::decode_envelope(&frames[0]).unwrap();
        let nonce = wire::field(&envelope.payload, "nonce")
            .and_then(wire::as_u64)
            .unwrap();
        session.on_pong(nonce, Some(10_000), 2_050);
        let events = session.drain_events();
        assert!(matches!(
            events.last(),
            Some(Event::Latency { rtt_ms, .. }) if (*rtt_ms - 50.0).abs() < f64::EPSILON
        ));
    }

    #[test]
    fn heartbeat_times_out_without_inbound_traffic() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session.on_welcome(welcome("1.0.0", &[], 8), 1_000).unwrap();
        assert!(session.tick(2_000).is_none());
        let failure = session.tick(1_000 + 45_001).unwrap();
        assert_eq!(failure.error.code, "transport.heartbeat_timeout");
        assert_eq!(failure.close_code, 4006);
        assert!(!failure.terminal());
    }

    #[test]
    fn handshake_times_out_without_welcome() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        assert!(session.tick(10_500).is_none());
        let failure = session.tick(11_500).unwrap();
        assert_eq!(failure.error.code, "transport.handshake_timeout");
    }

    #[test]
    fn server_ping_is_answered_with_a_pong() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session.on_welcome(welcome("1.0.0", &[], 8), 1_000).unwrap();
        session.drain_outgoing();
        session.on_ping(42, 1_100);
        let frames = session.drain_outgoing();
        assert_eq!(frames.len(), 1);
        let envelope = gpp_core::decode_envelope(&frames[0]).unwrap();
        assert_eq!(envelope.kind, "pong");
        assert_eq!(
            wire::field(&envelope.payload, "nonce").and_then(wire::as_u64),
            Some(42)
        );
        assert_eq!(
            wire::field(&envelope.payload, "serverTime").and_then(wire::as_u64),
            Some(1_000)
        );
    }

    #[test]
    fn auth_server_errors_stop_the_session() {
        let mut session = Session::new(Vec::new());
        session.begin_connect(1_000);
        session.on_open(&config(), 1_000).unwrap();
        session.on_welcome(welcome("1.0.0", &[], 8), 1_000).unwrap();
        session.drain_events();
        let payload = wire::object(vec![
            ("code", wire::string("AUTH_INVALID")),
            ("message", wire::string("rig token rejected")),
            ("retryable", Value::from(false)),
        ]);
        let failure = session.on_server_error(&payload, 1_100).unwrap();
        assert_eq!(failure.close_code, 4001);
        assert!(failure.terminal());
        assert!(failure.reported);
        assert_eq!(
            session.last_error().map(|error| error.code.as_str()),
            Some("pool.AUTH_INVALID")
        );
    }

    #[test]
    fn retryable_server_errors_requeue_the_share() {
        let mut session = ready_session(1);
        submit_share(&mut session, share("01ARZ3NDEKTSV4RRFFQ69G5FAW"), 1_000).unwrap();
        let message_id = session
            .outbox
            .entries
            .values()
            .next()
            .map(|entry| entry.message_id.clone())
            .unwrap();
        session.drain_outgoing();
        let payload = wire::object(vec![
            ("code", wire::string("PROVIDER_BUSY")),
            ("message", wire::string("try again")),
            ("retryable", Value::from(true)),
            ("ref", wire::string(message_id)),
            ("retryAfterMs", Value::from(120u64)),
        ]);
        assert!(session.on_server_error(&payload, 1_100).is_none());
        assert_eq!(session.inflight(), 0);
        assert_eq!(session.queued_share_ids().len(), 1);
        assert_eq!(session.outbox.entries.values().next().unwrap().attempts, 1);
        assert!(session.tick(1_190).is_none());
        assert_eq!(session.inflight(), 0);
        session.tick(1_250);
        assert_eq!(session.inflight(), 1);
    }

    #[test]
    fn fatal_parse_failures_are_not_terminal_close_1000() {
        let failure = violation("text WebSocket frames are a GPP/1 protocol violation");
        assert_eq!(failure.close_code, 4004);
        assert!(failure.terminal());
        assert!(crate::close::is_terminal(1009));
        assert!(!crate::close::is_terminal(1006));
    }
}
