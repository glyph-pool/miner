//! Async GPP/1 WebSocket client.
//!
//! The client owns one connection at a time: handshake, heartbeat, resume
//! tokens, the share outbox and reconnect backoff. Callers only see an event
//! stream and a command channel; the pool stays authoritative for jobs,
//! verdicts and credit.

mod close;
mod session;
mod wire;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use gpp_core::{Category, Error, MAX_FRAME_BYTES};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::CapacityError;
use tokio_tungstenite::tungstenite::handshake::client::Response;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

use crate::close::is_terminal;
use crate::session::{CloseOutcome, Failure, Session};

/// How long an outbound connect may take before it counts as a transport
/// failure and the reconnect loop takes over.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RECONNECT_BASE_MS: f64 = 1_000.0;
const RECONNECT_MAX_MS: f64 = 60_000.0;
const EVENT_BUFFER: usize = 1024;
const COMMAND_BUFFER: usize = 256;
const TICK_MS: u64 = 100;

/// Requested capabilities, in the same order as the TypeScript client.
const DEFAULT_CAPABILITIES: [&str; 5] = [
    "gpp/resume-1",
    "gpp/two-stage-verdict-1",
    "gpp/hashrate-1",
    "gpp/credit-1",
    "gpp/stats-1",
];

/// Everything needed to open a GPP/1 session for one rig.
#[derive(Clone)]
pub struct ClientConfig {
    pub ws_url: String,
    pub rig_id: String,
    pub lane: Option<u32>,
    pub accounting_mode: Option<String>,
    pub client_version: String,
    pub platform: String,
    pub arch: String,
}

/// Imperative actions accepted by a running client.
pub enum Command {
    SubmitShare {
        share_id: String,
        message_id: String,
        share: gpp_core::Share,
    },
    Hashrate(Box<gpp_core::Hashrate>),
    Ping,
    Reconnect,
    Stop,
}

/// Observable session events, in arrival order.
pub enum Event {
    State(ConnectionState),
    Welcome(gpp_core::Welcome),
    Epoch(gpp_core::Epoch),
    Job(Box<gpp_core::Job>),
    JobCancel(gpp_core::JobCancel),
    Difficulty(gpp_core::Difficulty),
    Credit(gpp_core::Credit),
    Verdict(gpp_core::Verdict),
    Stats(gpp_core::Stats),
    Latency {
        rtt_ms: f64,
        offset_ms: f64,
    },
    Error(Error),
    /// A queued share was discarded locally because its job rotated or its
    /// deadline passed. The supervisor must release its durable pending record.
    ShareDropped {
        share_id: String,
        reason: String,
    },
    Closed {
        retryable: bool,
    },
}

/// Session lifecycle. `Ready` requires an active job; `Unassigned` means the
/// handshake completed but the pool has not issued a job yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConnectionState {
    Connecting,
    Handshaking,
    Ready,
    Unassigned,
    Degraded,
    Closed,
}

pub struct ClientHandle {
    pub events: mpsc::Receiver<Event>,
    pub commands: mpsc::Sender<Command>,
}

/// Starts the client on the current Tokio runtime.
pub fn spawn(config: ClientConfig) -> ClientHandle {
    let (events_tx, events_rx) = mpsc::channel(EVENT_BUFFER);
    let (commands_tx, commands_rx) = mpsc::channel(COMMAND_BUFFER);
    tokio::spawn(run(config, events_tx, commands_rx));
    ClientHandle {
        events: events_rx,
        commands: commands_tx,
    }
}

/// Appends the GPP/1 route unless the caller already configured it.
pub fn endpoint_for(ws_url: &str) -> String {
    let base = ws_url.trim_end_matches('/');
    if base.ends_with("/gpp/v1") {
        base.to_string()
    } else {
        format!("{base}/gpp/v1")
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn pseudo_random_fraction() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    f64::from(nanos % 1000) / 1000.0
}

fn retry_delay(attempts: u32, lower_bound_ms: u64) -> u64 {
    let exponent = attempts.min(16) as i32;
    let exponential = (RECONNECT_BASE_MS * 2f64.powi(exponent)).min(RECONNECT_MAX_MS);
    let jittered = (exponential * pseudo_random_fraction()) as u64;
    jittered.max(lower_bound_ms)
}

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

enum End {
    Stop,
    ManualReconnect,
    TransportLost,
    WsClose(Option<CloseFrame>),
    ServerClose(CloseOutcome),
    Failure(Failure),
}

#[derive(Debug)]
enum Dispatch {
    Continue,
    Close(CloseOutcome),
}

enum Pump {
    Continue,
    ReceiverGone,
    Failed(Failure),
}

async fn run(
    config: ClientConfig,
    events: mpsc::Sender<Event>,
    mut commands: mpsc::Receiver<Command>,
) {
    let mut config = config;
    config.rig_id = config.rig_id.trim().to_string();
    let mut session = Session::new(
        DEFAULT_CAPABILITIES
            .iter()
            .map(|capability| (*capability).to_string())
            .collect(),
    );

    if config.rig_id.is_empty() {
        session.report_error(wire::error(
            "auth.rig_token_missing",
            "no rig ID is configured",
            Category::Auth,
            false,
        ));
        session.mark_closed();
        send_all(&events, session.drain_events()).await;
        let _ = events.send(Event::Closed { retryable: false }).await;
        return;
    }

    let mut attempts: u32 = 0;
    loop {
        session.begin_connect(now_ms());
        if !send_all(&events, session.drain_events()).await {
            return;
        }

        let (mut ws, response) = match connect(&config).await {
            Ok(connection) => connection,
            Err(error) => {
                session.report_error(error);
                if !send_all(&events, session.drain_events()).await {
                    return;
                }
                session.mark_degraded();
                if !send_all(&events, session.drain_events()).await {
                    return;
                }
                let _ = events.send(Event::Closed { retryable: true }).await;
                let delay = retry_delay(attempts, 0);
                attempts = attempts.saturating_add(1);
                tokio::time::sleep(Duration::from_millis(delay)).await;
                continue;
            }
        };

        if let Some(selected) = selected_subprotocol(&response)
            && selected != wire::SUBPROTOCOL_NAME
        {
            let failure = session::failure(
                wire::error(
                    "protocol.version",
                    format!("pool selected unsupported subprotocol {selected}"),
                    Category::Protocol,
                    false,
                ),
                4003,
                false,
            );
            close_socket(&mut ws, failure.close_code, &failure.error.message).await;
            session.report_error(failure.error);
            if !send_all(&events, session.drain_events()).await {
                return;
            }
            session.mark_closed();
            if !send_all(&events, session.drain_events()).await {
                return;
            }
            let _ = events.send(Event::Closed { retryable: false }).await;
            return;
        }

        if let Err(error) = session.on_open(&config, now_ms()) {
            close_socket(&mut ws, 4006, &error.message).await;
            session.report_error(error);
            if !send_all(&events, session.drain_events()).await {
                return;
            }
            session.mark_degraded();
            if !send_all(&events, session.drain_events()).await {
                return;
            }
            let _ = events.send(Event::Closed { retryable: true }).await;
            let delay = retry_delay(attempts, 0);
            attempts = attempts.saturating_add(1);
            tokio::time::sleep(Duration::from_millis(delay)).await;
            continue;
        }

        let mut ticker = tokio::time::interval(Duration::from_millis(TICK_MS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let pre_end = match pump(&mut ws, &mut session, &events).await {
            Pump::Continue => None,
            Pump::ReceiverGone => return,
            Pump::Failed(failure) => Some(End::Failure(failure)),
        };

        let end = 'session: {
            if let Some(end) = pre_end {
                break 'session end;
            }
            loop {
                tokio::select! {
                    biased;
                    incoming = ws.next() => {
                        match incoming {
                            None => break End::TransportLost,
                            Some(Err(error)) => break End::Failure(read_failure(&error)),
                            Some(Ok(Message::Binary(bytes))) => {
                                let now = now_ms();
                                session.note_inbound(now);
                                match dispatch(&mut session, &bytes, now) {
                                    Ok(Dispatch::Continue) => {}
                                    Ok(Dispatch::Close(outcome)) => {
                                        close_socket(&mut ws, outcome.code, &outcome.reason).await;
                                        if !send_all(&events, session.drain_events()).await {
                                            return;
                                        }
                                        break End::ServerClose(outcome);
                                    }
                                    Err(failure) => break End::Failure(failure),
                                }
                                match pump(&mut ws, &mut session, &events).await {
                                    Pump::Continue => {}
                                    Pump::ReceiverGone => return,
                                    Pump::Failed(failure) => break End::Failure(failure),
                                }
                                if matches!(session.state(), ConnectionState::Unassigned | ConnectionState::Ready) {
                                    attempts = 0;
                                }
                            }
                            Some(Ok(Message::Text(_))) => {
                                break End::Failure(session::violation(
                                    "text WebSocket frames are a GPP/1 protocol violation",
                                ));
                            }
                            Some(Ok(Message::Close(frame))) => break End::WsClose(frame),
                            Some(Ok(_)) => {}
                        }
                    }
                    command = commands.recv() => {
                        match command {
                            None | Some(Command::Stop) => break End::Stop,
                            Some(Command::Reconnect) => break End::ManualReconnect,
                            Some(command) => {
                                let now = now_ms();
                                match command {
                                    Command::SubmitShare { share_id, message_id, share } => {
                                        if let Err(error) =
                                            session.submit(&share_id, &message_id, share, now)
                                        {
                                            session.report_error(error);
                                        }
                                    }
                                    Command::Hashrate(hashrate) => {
                                        if let Err(error) = session.report_hashrate(*hashrate, now) {
                                            session.report_error(error);
                                        }
                                    }
                                    Command::Ping => {
                                        session.refresh(now);
                                    }
                                    Command::Stop | Command::Reconnect => unreachable!(),
                                }
                                match pump(&mut ws, &mut session, &events).await {
                                    Pump::Continue => {}
                                    Pump::ReceiverGone => return,
                                    Pump::Failed(failure) => break End::Failure(failure),
                                }
                            }
                        }
                    }
                    _ = ticker.tick() => {
                        let now = now_ms();
                        if let Some(failure) = session.tick(now) {
                            break End::Failure(failure);
                        }
                        match pump(&mut ws, &mut session, &events).await {
                            Pump::Continue => {}
                            Pump::ReceiverGone => return,
                            Pump::Failed(failure) => break End::Failure(failure),
                        }
                    }
                }
            }
        };

        let mut fresh_hello = false;
        let delay;
        match end {
            End::Stop => {
                if let Some(frame) = session.stop_frame(now_ms(), 1000, "miner shutdown") {
                    let _ = ws.send(Message::binary(frame)).await;
                }
                close_socket(&mut ws, 1000, "miner shutdown").await;
                session.mark_closed();
                if !send_all(&events, session.drain_events()).await {
                    return;
                }
                let _ = events.send(Event::Closed { retryable: false }).await;
                return;
            }
            End::ManualReconnect => {
                close_socket(&mut ws, 1000, "manual reconnect").await;
                delay = 0;
            }
            End::TransportLost => {
                delay = retry_delay(attempts, 0);
                attempts = attempts.saturating_add(1);
            }
            End::WsClose(frame) => {
                let code = frame
                    .as_ref()
                    .map(|frame| u16::from(frame.code))
                    .unwrap_or(1006);
                if is_terminal(code) {
                    session.mark_closed();
                    if !send_all(&events, session.drain_events()).await {
                        return;
                    }
                    let _ = events.send(Event::Closed { retryable: false }).await;
                    return;
                }
                fresh_hello = close::fresh_hello(code);
                delay = retry_delay(attempts, 0);
                attempts = attempts.saturating_add(1);
            }
            End::ServerClose(outcome) => {
                if is_terminal(outcome.code) {
                    session.mark_closed();
                    if !send_all(&events, session.drain_events()).await {
                        return;
                    }
                    let _ = events.send(Event::Closed { retryable: false }).await;
                    return;
                }
                fresh_hello = outcome.fresh_hello;
                delay = retry_delay(attempts, outcome.reconnect_after_ms);
                attempts = attempts.saturating_add(1);
            }
            End::Failure(failure) => {
                let terminal = failure.terminal();
                let close_code = failure.close_code;
                let fresh = failure.fresh_hello;
                if failure.reported {
                    close_socket(&mut ws, close_code, &failure.error.message).await;
                } else {
                    let message = failure.error.message.clone();
                    close_socket(&mut ws, close_code, &message).await;
                    session.report_error(failure.error);
                }
                if terminal {
                    session.mark_closed();
                    if !send_all(&events, session.drain_events()).await {
                        return;
                    }
                    let _ = events.send(Event::Closed { retryable: false }).await;
                    return;
                }
                fresh_hello = fresh;
                delay = retry_delay(attempts, 0);
                attempts = attempts.saturating_add(1);
            }
        }

        if fresh_hello {
            session.request_fresh_hello();
        }
        session.mark_degraded();
        if !send_all(&events, session.drain_events()).await {
            return;
        }
        let _ = events.send(Event::Closed { retryable: true }).await;
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

async fn connect(config: &ClientConfig) -> Result<(WsStream, Response), Error> {
    let endpoint = endpoint_for(&config.ws_url);
    let mut request = endpoint.as_str().into_client_request().map_err(|error| {
        wire::error(
            "transport.connect_failed",
            format!("cannot build the WebSocket request: {error}"),
            Category::Transport,
            true,
        )
    })?;
    request.headers_mut().insert(
        SEC_WEBSOCKET_PROTOCOL,
        HeaderValue::from_static(wire::SUBPROTOCOL_NAME),
    );
    let ws_config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_FRAME_BYTES))
        .max_message_size(Some(MAX_FRAME_BYTES))
        .write_buffer_size(0)
        .read_buffer_size(16 * 1024);
    let attempt = tokio::time::timeout(
        CONNECT_TIMEOUT,
        connect_async_with_config(request, Some(ws_config), true),
    )
    .await
    .map_err(|_| {
        wire::error(
            "transport.connect_timeout",
            "the WebSocket connection timed out",
            Category::Transport,
            true,
        )
    })?;
    attempt.map_err(|error| {
        wire::error(
            "transport.connect_failed",
            format!("cannot connect the WebSocket: {error}"),
            Category::Transport,
            true,
        )
    })
}

fn read_failure(error: &WsError) -> Failure {
    if matches!(
        error,
        WsError::Capacity(CapacityError::MessageTooLong { .. })
    ) {
        return session::failure(
            wire::error(
                "transport.frame_too_large",
                "MessagePack frame exceeds the limit",
                Category::Transport,
                false,
            ),
            1009,
            false,
        );
    }
    session::failure(
        wire::error(
            "transport.socket",
            format!("the WebSocket reported an error: {error}"),
            Category::Transport,
            true,
        ),
        1006,
        false,
    )
}

fn selected_subprotocol(response: &Response) -> Option<String> {
    response
        .headers()
        .get(SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

async fn close_socket(ws: &mut WsStream, code: u16, reason: &str) {
    let reason = truncate_reason(reason);
    let frame = CloseFrame {
        code: CloseCode::from(code),
        reason: reason.into(),
    };
    if ws.send(Message::Close(Some(frame))).await.is_ok() {
        let _ = ws.flush().await;
    }
    let _ = ws.close(None).await;
}

fn truncate_reason(reason: &str) -> String {
    let mut end = reason.len().min(123);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_string()
}

async fn send_all(events: &mpsc::Sender<Event>, events_to_send: Vec<Event>) -> bool {
    for event in events_to_send {
        if events.send(event).await.is_err() {
            return false;
        }
    }
    true
}

async fn pump(ws: &mut WsStream, session: &mut Session, events: &mpsc::Sender<Event>) -> Pump {
    for event in session.drain_events() {
        if events.send(event).await.is_err() {
            return Pump::ReceiverGone;
        }
    }
    let frames = session.drain_outgoing();
    if frames.is_empty() {
        return Pump::Continue;
    }
    for frame in frames {
        if let Err(error) = ws.send(Message::binary(frame)).await {
            return Pump::Failed(session::failure(
                wire::error(
                    "transport.send",
                    format!("cannot write a GPP/1 frame: {error}"),
                    Category::Transport,
                    true,
                ),
                1006,
                false,
            ));
        }
    }
    if let Err(error) = ws.flush().await {
        return Pump::Failed(session::failure(
            wire::error(
                "transport.send",
                format!("cannot flush the WebSocket: {error}"),
                Category::Transport,
                true,
            ),
            1006,
            false,
        ));
    }
    Pump::Continue
}

fn dispatch(session: &mut Session, bytes: &[u8], now_ms: u64) -> Result<Dispatch, Failure> {
    if bytes.len() > session.max_frame_bytes() {
        return Err(session::failure(
            wire::error(
                "transport.frame_too_large",
                "MessagePack frame exceeds the limit",
                Category::Transport,
                false,
            ),
            1009,
            false,
        ));
    }
    let envelope = match gpp_core::decode_envelope(bytes) {
        Ok(envelope) => envelope,
        Err(error) => {
            if error.code == "protocol.unknown_type" {
                session.report_error(error);
                return Ok(Dispatch::Continue);
            }
            let close_code = if error.code == "protocol.version" {
                4003
            } else {
                4004
            };
            return Err(session::failure(error, close_code, false));
        }
    };

    match envelope.kind.as_str() {
        "welcome" => match gpp_core::decode_payload::<gpp_core::Welcome>(&envelope.payload) {
            Ok(welcome) => {
                session.on_welcome(welcome, now_ms)?;
                Ok(Dispatch::Continue)
            }
            Err(error) => {
                session.report_error(invalid_payload("welcome", &error));
                Ok(Dispatch::Continue)
            }
        },
        "epoch" => match gpp_core::decode_payload::<gpp_core::Epoch>(&envelope.payload) {
            Ok(epoch) => {
                session.on_epoch(epoch)?;
                Ok(Dispatch::Continue)
            }
            Err(error) => {
                session.report_error(invalid_payload("epoch", &error));
                Ok(Dispatch::Continue)
            }
        },
        "job" => match gpp_core::decode_payload::<gpp_core::Job>(&envelope.payload) {
            Ok(job) => {
                session.on_job(job, envelope.payload, now_ms)?;
                Ok(Dispatch::Continue)
            }
            Err(error) => {
                session.report_error(invalid_payload("job", &error));
                Ok(Dispatch::Continue)
            }
        },
        "job_cancel" => match gpp_core::decode_payload::<gpp_core::JobCancel>(&envelope.payload) {
            Ok(cancel) => {
                session.on_job_cancel(cancel);
                Ok(Dispatch::Continue)
            }
            Err(error) => {
                session.report_error(invalid_payload("job_cancel", &error));
                Ok(Dispatch::Continue)
            }
        },
        "difficulty" => match gpp_core::decode_payload::<gpp_core::Difficulty>(&envelope.payload) {
            Ok(difficulty) => {
                session.on_difficulty(difficulty)?;
                Ok(Dispatch::Continue)
            }
            Err(error) => {
                session.report_error(invalid_payload("difficulty", &error));
                Ok(Dispatch::Continue)
            }
        },
        "verdict" => match gpp_core::decode_payload::<gpp_core::Verdict>(&envelope.payload) {
            Ok(verdict) => {
                session.on_verdict(verdict, now_ms);
                Ok(Dispatch::Continue)
            }
            Err(error) => {
                session.report_error(invalid_payload("verdict", &error));
                Ok(Dispatch::Continue)
            }
        },
        "credit" => match gpp_core::decode_payload::<gpp_core::Credit>(&envelope.payload) {
            Ok(credit) => {
                session.on_credit(credit);
                Ok(Dispatch::Continue)
            }
            Err(error) => {
                session.report_error(invalid_payload("credit", &error));
                Ok(Dispatch::Continue)
            }
        },
        "stats" => match gpp_core::decode_payload::<gpp_core::Stats>(&envelope.payload) {
            Ok(stats) => {
                session.on_stats(stats);
                Ok(Dispatch::Continue)
            }
            Err(error) => {
                session.report_error(invalid_payload("stats", &error));
                Ok(Dispatch::Continue)
            }
        },
        "ping" => match wire::field(&envelope.payload, "nonce").and_then(wire::as_u64) {
            Some(nonce) => {
                session.on_ping(nonce, now_ms);
                Ok(Dispatch::Continue)
            }
            None => {
                session.report_error(invalid_payload(
                    "ping",
                    &wire::error(
                        "protocol.invalid_payload",
                        "missing nonce",
                        Category::Protocol,
                        false,
                    ),
                ));
                Ok(Dispatch::Continue)
            }
        },
        "pong" => {
            let nonce = wire::field(&envelope.payload, "nonce").and_then(wire::as_u64);
            let server_time = wire::field(&envelope.payload, "serverTime").and_then(wire::as_u64);
            match nonce {
                Some(nonce) => {
                    session.on_pong(nonce, server_time, now_ms);
                    Ok(Dispatch::Continue)
                }
                None => {
                    session.report_error(invalid_payload(
                        "pong",
                        &wire::error(
                            "protocol.invalid_payload",
                            "missing nonce",
                            Category::Protocol,
                            false,
                        ),
                    ));
                    Ok(Dispatch::Continue)
                }
            }
        }
        "error" => match session.on_server_error(&envelope.payload, now_ms) {
            Some(failure) => Err(failure),
            None => Ok(Dispatch::Continue),
        },
        "close" => match session.on_server_close(&envelope.payload) {
            Some(outcome) => Ok(Dispatch::Close(outcome)),
            None => Ok(Dispatch::Continue),
        },
        // Pool-to-miner messages cannot use these types; the pool's error
        // path is authoritative, so ignore them instead of inventing meaning.
        "hello" | "share" | "hashrate" => Ok(Dispatch::Continue),
        kind => {
            session.report_error(wire::error(
                "protocol.unknown_type",
                format!("unknown GPP/1 type {kind}"),
                Category::Protocol,
                false,
            ));
            Ok(Dispatch::Continue)
        }
    }
}

fn invalid_payload(kind: &str, error: &Error) -> Error {
    wire::error(
        "protocol.invalid_payload",
        format!("invalid {kind} payload: {}", error.message),
        Category::Protocol,
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_appends_the_gpp_route_once() {
        assert_eq!(
            endpoint_for("wss://api.pool.glyphq.org"),
            "wss://api.pool.glyphq.org/gpp/v1"
        );
        assert_eq!(
            endpoint_for("wss://api.pool.glyphq.org/"),
            "wss://api.pool.glyphq.org/gpp/v1"
        );
        assert_eq!(
            endpoint_for("wss://api.pool.glyphq.org/gpp/v1"),
            "wss://api.pool.glyphq.org/gpp/v1"
        );
        assert_eq!(
            endpoint_for("ws://127.0.0.1:8080///"),
            "ws://127.0.0.1:8080/gpp/v1"
        );
    }

    #[test]
    fn retry_delay_stays_within_bounds() {
        assert!(retry_delay(0, 0) <= 1_000);
        assert!(retry_delay(20, 0) <= 60_000);
        assert!(retry_delay(0, 5_000) >= 5_000);
        assert!(retry_delay(16, 0) <= 60_000);
    }

    #[test]
    fn close_reasons_are_truncated_on_a_char_boundary() {
        let long = "é".repeat(200);
        let truncated = truncate_reason(&long);
        assert!(truncated.len() <= 123);
        assert!(truncated.is_char_boundary(truncated.len()));
    }

    #[test]
    fn server_close_outcomes_follow_the_close_table() {
        let described = close::describe(4008).unwrap();
        assert_eq!(described.name, "RESUME_UNKNOWN");
        assert!(close::fresh_hello(4008));
        assert!(!is_terminal(4008));
        assert!(is_terminal(4000));
    }

    #[test]
    fn oversized_frames_are_rejected_before_decoding() {
        let mut session = Session::new(Vec::new());
        let bytes = vec![0u8; MAX_FRAME_BYTES + 1];
        let failure = dispatch(&mut session, &bytes, 1_000).unwrap_err();
        assert_eq!(failure.error.code, "transport.frame_too_large");
        assert_eq!(failure.close_code, 1009);
        assert!(failure.terminal());
    }

    #[test]
    fn oversized_ws_frames_close_with_1009() {
        let failure = read_failure(&WsError::Capacity(CapacityError::MessageTooLong {
            size: MAX_FRAME_BYTES + 1,
            max_size: MAX_FRAME_BYTES,
        }));
        assert_eq!(failure.error.code, "transport.frame_too_large");
        assert_eq!(failure.close_code, 1009);
        assert!(failure.terminal());

        let failure = read_failure(&WsError::ConnectionClosed);
        assert_eq!(failure.close_code, 1006);
        assert!(!failure.terminal());
    }

    #[test]
    fn malformed_envelopes_close_with_4004() {
        let mut session = Session::new(Vec::new());
        let failure = dispatch(&mut session, &[0xc1], 1_000).unwrap_err();
        assert_eq!(failure.close_code, 4004);
        assert!(!failure.reported);
    }

    #[test]
    fn unknown_types_are_reported_without_closing() {
        let mut session = Session::new(Vec::new());
        let envelope = rmpv::Value::Map(vec![
            (rmpv::Value::from("v"), rmpv::Value::from(1)),
            (rmpv::Value::from("type"), rmpv::Value::from("mystery")),
            (
                rmpv::Value::from("id"),
                rmpv::Value::from("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            ),
            (rmpv::Value::from("ts"), rmpv::Value::from(1_000)),
            (rmpv::Value::from("payload"), rmpv::Value::Map(Vec::new())),
        ]);
        let frame = gpp_core::encode_message_pack(&envelope).unwrap();
        assert!(matches!(
            dispatch(&mut session, &frame, 1_000).unwrap(),
            Dispatch::Continue
        ));
        let events = session.drain_events();
        assert!(matches!(
            events.last(),
            Some(Event::Error(error)) if error.code == "protocol.unknown_type"
        ));
    }
}
