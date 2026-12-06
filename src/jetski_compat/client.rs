//! Single provider WebSocket session.
//!
//! The provider runs auth synchronously and then a read loop over the same
//! socket. This client keeps that shape: callers send a request and pull the
//! next typed server frame. Liveness follows the recovered defaults: ping every
//! 30 s and fail the session after 90 s without an inbound frame.
//!
//! No endpoint or token is baked in; [`JetskiSession::connect`] uses exactly
//! the URL it is given.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

use crate::jetski_compat::cadence::{
    SOLUTION_ACK_TIMEOUT, WS_CONNECT_TIMEOUT, WS_PING, WS_READ_DEADLINE,
};
use crate::jetski_compat::protocol::{
    AntTunnelRequest, AntTunnelResponse, AuthenticateRequest, AuthenticateResponse,
    KeepAliveRequest, ServerMessage, SolutionSubmitRequest, SolutionSubmitResponse, TaskRequest,
    WorkerRequest, decode_server_message,
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub struct JetskiSession {
    socket: Socket,
    pending: VecDeque<ServerMessage>,
    read_deadline: Duration,
    ping_every: Duration,
    next_ping: Instant,
    last_read: Instant,
}

impl JetskiSession {
    /// Dial a provider WebSocket. `url` must be the complete `ws`/`wss` URL.
    pub async fn connect(url: &str) -> Result<Self> {
        let (socket, _) = tokio::time::timeout(WS_CONNECT_TIMEOUT, connect_async(url))
            .await
            .map_err(|_| anyhow::anyhow!("websocket connect timed out"))?
            .context("websocket connect failed")?;
        let now = Instant::now();
        Ok(Self {
            socket,
            pending: VecDeque::new(),
            read_deadline: WS_READ_DEADLINE,
            ping_every: WS_PING,
            next_ping: now + WS_PING,
            last_read: now,
        })
    }

    /// Override the recovered liveness timers (tests and local tooling).
    pub fn with_liveness(mut self, ping_every: Duration, read_deadline: Duration) -> Self {
        self.ping_every = ping_every;
        self.read_deadline = read_deadline;
        self.next_ping = Instant::now() + ping_every;
        self
    }

    pub async fn send_message<T: Serialize>(&mut self, message: &T) -> Result<()> {
        let text = serde_json::to_string(message).context("encode provider message")?;
        self.socket
            .send(Message::Text(text.into()))
            .await
            .context("websocket send failed")
    }

    /// Read the next server frame, handling pings and the read deadline.
    async fn next_frame(&mut self) -> Result<String> {
        loop {
            let now = Instant::now();
            if now.saturating_duration_since(self.last_read) >= self.read_deadline {
                bail!("websocket read deadline expired");
            }
            if now >= self.next_ping {
                self.socket
                    .send(Message::Ping(Vec::new().into()))
                    .await
                    .context("websocket ping failed")?;
                self.next_ping = now + self.ping_every;
            }
            let until_ping = self.next_ping.saturating_duration_since(now);
            let until_deadline = self
                .read_deadline
                .saturating_sub(now.saturating_duration_since(self.last_read));
            let wait = until_ping.min(until_deadline);
            if wait.is_zero() {
                continue;
            }
            let message = match tokio::time::timeout(wait, self.socket.next()).await {
                Err(_) => continue,
                Ok(None) => bail!("websocket closed by provider"),
                Ok(Some(Err(error))) => return Err(error).context("websocket read failed"),
                Ok(Some(Ok(message))) => message,
            };
            match message {
                Message::Text(text) => {
                    self.last_read = Instant::now();
                    return Ok(text.to_string());
                }
                Message::Binary(bytes) => {
                    self.last_read = Instant::now();
                    return String::from_utf8(bytes.to_vec())
                        .context("binary websocket frame is not UTF-8 JSON");
                }
                Message::Ping(payload) => {
                    self.socket
                        .send(Message::Pong(payload))
                        .await
                        .context("websocket pong failed")?;
                    self.last_read = Instant::now();
                }
                Message::Pong(_) => {
                    self.last_read = Instant::now();
                }
                Message::Close(_) => bail!("websocket closed by provider"),
                Message::Frame(_) => {}
            }
        }
    }

    /// Pull the next typed frame, including previously deferred ones.
    pub async fn next_server_message(&mut self) -> Result<ServerMessage> {
        if let Some(message) = self.pending.pop_front() {
            return Ok(message);
        }
        let text = self.next_frame().await?;
        decode_server_message(text.as_bytes()).context("decode provider frame")
    }

    /// Send authenticate and wait for the type-2 response. Frames received
    /// before the response are deferred, not dropped.
    pub async fn authenticate(
        &mut self,
        request: &AuthenticateRequest,
    ) -> Result<AuthenticateResponse> {
        self.send_message(request).await?;
        loop {
            match self.next_server_message().await? {
                ServerMessage::Authenticate(response) => return Ok(response),
                ServerMessage::Ignored(_) => {}
                other => self.pending.push_back(other),
            }
        }
    }

    pub async fn request_task(&mut self) -> Result<()> {
        self.send_message(&TaskRequest::new()).await
    }

    pub async fn request_workers(&mut self, request: &WorkerRequest) -> Result<()> {
        self.send_message(request).await
    }

    pub async fn keep_alive(&mut self, report: &KeepAliveRequest) -> Result<()> {
        self.send_message(report).await
    }

    pub async fn send_ant_tunnel(&mut self, request: &AntTunnelRequest) -> Result<()> {
        self.send_message(request).await
    }

    /// Send a non-ANT solution. The recovered client does not wait for a type-12
    /// acknowledgement when `Ant` is absent.
    pub async fn send_solution(&mut self, request: &SolutionSubmitRequest) -> Result<()> {
        if request.ant.is_some() {
            bail!("ANT solutions must use submit_ant_solution");
        }
        self.send_message(request).await
    }

    /// Send an ANT solution and wait up to the recovered 60 s for the matching
    /// type-12 response. Other frames are deferred for the next reads.
    pub async fn submit_ant_solution(
        &mut self,
        request: &SolutionSubmitRequest,
    ) -> Result<SolutionSubmitResponse> {
        let submission_id = request
            .ant
            .as_ref()
            .map(|receipt| receipt.submission_id.trim())
            .filter(|id| !id.is_empty())
            .context("ANT solution is missing a submission id")?
            .to_string();
        self.send_message(request).await?;
        let deadline = Instant::now() + SOLUTION_ACK_TIMEOUT;
        let mut deferred = VecDeque::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                bail!("timed out waiting for solution submission ack");
            }
            let message = tokio::time::timeout(remaining, self.next_server_message())
                .await
                .map_err(|_| anyhow::anyhow!("timed out waiting for solution submission ack"))??;
            match message {
                ServerMessage::Solution(response) if response.submission_id == submission_id => {
                    for message in deferred.into_iter().rev() {
                        self.pending.push_front(message);
                    }
                    return Ok(response);
                }
                other => deferred.push_back(other),
            }
        }
    }

    /// Wait for one ANT tunnel response while deferring other frame types.
    pub async fn next_ant_tunnel(&mut self) -> Result<AntTunnelResponse> {
        let mut deferred = VecDeque::new();
        loop {
            match self.next_server_message().await? {
                ServerMessage::AntTunnel(response) => {
                    for message in deferred.into_iter().rev() {
                        self.pending.push_front(message);
                    }
                    return Ok(response);
                }
                other => deferred.push_back(other),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jetski_compat::protocol::{
        AntSolutionReceipt, AntTrainerConfig, TaskResponse, message_type,
    };
    use crate::jetski_compat::task::{base64_encode, format_created_date};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    async fn read_json(socket: &mut WebSocketStream<TcpStream>) -> Value {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Binary(bytes) => return serde_json::from_slice(&bytes).unwrap(),
                Message::Ping(payload) => {
                    socket.send(Message::Pong(payload)).await.unwrap();
                }
                Message::Pong(_) => {}
                Message::Close(_) => panic!("client closed unexpectedly"),
                Message::Frame(_) => {}
            }
        }
    }

    async fn send_json(socket: &mut WebSocketStream<TcpStream>, value: Value) {
        socket
            .send(Message::Text(value.to_string().into()))
            .await
            .unwrap();
    }

    fn task_response() -> TaskResponse {
        TaskResponse {
            epoch: 242,
            public_key: base64_encode(&[0x22; 32]),
            identity: "ID".into(),
            miner_hash: "miner-hash".into(),
            amount_of_threads: Some(8),
            max_keep_duration: 120,
            random_mining_seed: "11".repeat(32),
            message_version: 0,
            message_type: message_type::TASK_RESPONSE,
        }
    }

    #[tokio::test]
    async fn mock_provider_round_trips_every_schema() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();

            let auth = read_json(&mut socket).await;
            assert_eq!(auth["MessageType"], 1);
            assert_eq!(auth["MessageVersion"], 0);
            assert_eq!(auth["Token"], "test-token");
            assert_eq!(auth["DeviceId"], "dev");
            assert_eq!(auth["TrainerType"], 3);
            assert_eq!(auth["Capabilities"][0], "ant-pool-tunnel-v1");
            send_json(
                &mut socket,
                json!({
                    "Success": true,
                    "Message": "",
                    "IsLiveConnection": true,
                    "MinimumClientVersion": "4.0",
                    "InstanceIndex": 0,
                    "MessageVersion": 0,
                    "MessageType": 2
                }),
            )
            .await;

            let task_request = read_json(&mut socket).await;
            assert_eq!(task_request["MessageType"], 9);
            assert_eq!(task_request["MessageVersion"], 0);

            let worker_request = read_json(&mut socket).await;
            assert_eq!(worker_request["MessageType"], 13);
            assert_eq!(worker_request["TrainerTypes"]["gpu"], "hash");

            let report = read_json(&mut socket).await;
            assert_eq!(report["MessageType"], 5);
            assert_eq!(report["DeviceId"], "dev");
            assert_eq!(report["Wallet"], "wallet");
            assert_eq!(report["Hashrates"]["gpu"], 42);

            send_json(&mut socket, serde_json::to_value(task_response()).unwrap()).await;
            send_json(
                &mut socket,
                json!({
                    "IsEmpty": false,
                    "Seed": "ab".repeat(32),
                    "StartTick": 10,
                    "EndTick": 20,
                    "Created": "2026-12-06T00:00:00.0000000Z",
                    "MessageVersion": 0,
                    "MessageType": 7
                }),
            )
            .await;
            send_json(
                &mut socket,
                json!({
                    "TrainerType": 3,
                    "ServiceFlag": true,
                    "Flags": ["LINUX"],
                    "Hash": "hash",
                    "CallScheme": null,
                    "IsCompressed": false,
                    "IsUrl": true,
                    "Data": "https://example.invalid/pkg",
                    "Epoch": 242,
                    "Threshold": 7,
                    "RandomSeed": "00",
                    "Ant": {"Transport": "pool-tunnel-v1", "ProtocolVersion": 1},
                    "MessageVersion": 0,
                    "MessageType": 14
                }),
            )
            .await;

            let submit = read_json(&mut socket).await;
            assert_eq!(submit["MessageType"], 11);
            assert_eq!(submit["LocalCreatedDate"], "2026-12-06T00:00:00.1234567Z");
            assert_eq!(submit["Epoch"], 242);
            assert_eq!(submit["PublicKey"], base64_encode(&[0x22; 32]));
            assert_eq!(submit["Solution"], base64_encode(&[0x33; 32]));
            assert_eq!(submit["RandomMiningSeed"], base64_encode(&[0x11; 32]));
            assert_eq!(submit["Score"], 99);
            assert!(submit.get("IterationsPerSeoncForScorePoint").is_some());
            assert!(submit.get("IterationsPerSecondForScorePoint").is_none());
            assert_eq!(submit["Ant"]["submissionId"], "sub-1");
            send_json(
                &mut socket,
                json!({
                    "SubmissionId": "sub-1",
                    "Accepted": true,
                    "Message": "",
                    "MessageVersion": 0,
                    "MessageType": 12
                }),
            )
            .await;

            let tunnel = read_json(&mut socket).await;
            assert_eq!(tunnel["MessageType"], 15);
            assert_eq!(tunnel["StreamId"], "stream-1");
            assert_eq!(tunnel["RequestId"], 7);
            assert_eq!(tunnel["Payload"]["type"], "hello");
            send_json(
                &mut socket,
                json!({
                    "StreamId": "stream-1",
                    "RequestId": 7,
                    "Event": "message",
                    "HelloRequestId": 7,
                    "Payloads": [
                        {"type": "hello_ack", "workRefreshProtocolVersion": 1},
                        {"type": "work", "work": {"leaseId": "lease-1"}, "revision": 2}
                    ],
                    "MessageVersion": 0,
                    "MessageType": 16
                }),
            )
            .await;
        });

        let url = format!("ws://{address}/ws");
        let mut client = JetskiSession::connect(&url).await.unwrap();
        let mut auth = AuthenticateRequest::new("test-token", "dev", "linux", 3, "4.5", "rig");
        auth.capabilities = crate::jetski_compat::AUTH_CAPABILITIES
            .iter()
            .map(|capability| (*capability).to_string())
            .collect();
        let response = client.authenticate(&auth).await.unwrap();
        assert!(response.success);
        assert!(response.is_live_connection);
        assert_eq!(response.instance_index, 0);

        client.request_task().await.unwrap();
        let mut workers = std::collections::BTreeMap::new();
        workers.insert("gpu".to_string(), "hash".to_string());
        client
            .request_workers(&WorkerRequest::new(workers))
            .await
            .unwrap();
        let mut report = KeepAliveRequest::new("dev", "wallet");
        report.hashrates.insert("gpu".into(), 42);
        client.keep_alive(&report).await.unwrap();

        let task = match client.next_server_message().await.unwrap() {
            ServerMessage::TaskResponse(task) => task,
            other => panic!("expected task, got {other:?}"),
        };
        assert_eq!(task.epoch, 242);
        assert_eq!(task.amount_of_threads, Some(8));
        let stream = match client.next_server_message().await.unwrap() {
            ServerMessage::TaskStream(stream) => stream,
            other => panic!("expected stream, got {other:?}"),
        };
        assert_eq!(stream.start_tick, 10);
        assert_eq!(stream.end_tick, 20);
        let worker = match client.next_server_message().await.unwrap() {
            ServerMessage::Worker(worker) => worker,
            other => panic!("expected worker, got {other:?}"),
        };
        assert_eq!(worker.trainer_type, 3);
        assert_eq!(
            worker.ant,
            Some(AntTrainerConfig {
                transport: "pool-tunnel-v1".into(),
                protocol_version: 1
            })
        );

        let task = task_response();
        let request = SolutionSubmitRequest::new(
            format_created_date(std::time::UNIX_EPOCH + Duration::new(1_796_515_200, 123_456_700)),
            "dev",
            task.epoch,
            task.public_key,
            base64_encode(&[0x33; 32]),
            base64_encode(&[0x11; 32]),
            99,
            Some(AntSolutionReceipt {
                submission_id: "sub-1".into(),
            }),
        );
        let ack = client.submit_ant_solution(&request).await.unwrap();
        assert!(ack.accepted);
        assert_eq!(ack.submission_id, "sub-1");

        client
            .send_ant_tunnel(&AntTunnelRequest::new(
                "stream-1",
                7,
                Some(json!({"type": "hello"})),
            ))
            .await
            .unwrap();
        let tunnel = client.next_ant_tunnel().await.unwrap();
        assert_eq!(tunnel.event, "message");
        assert_eq!(tunnel.hello_request_id, 7);
        assert_eq!(tunnel.payloads.len(), 2);
        assert_eq!(tunnel.payloads[1]["work"]["leaseId"], "lease-1");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn auth_rejection_is_returned_and_unknown_frames_are_skipped() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            let auth = read_json(&mut socket).await;
            assert_eq!(auth["MessageType"], 1);
            send_json(&mut socket, json!({"MessageVersion": 0, "MessageType": 8})).await;
            send_json(
                &mut socket,
                json!({
                    "Success": false,
                    "Message": "pool rejected auth",
                    "IsLiveConnection": false,
                    "MinimumClientVersion": "4.5",
                    "InstanceIndex": 0,
                    "MessageVersion": 0,
                    "MessageType": 2
                }),
            )
            .await;
        });

        let mut client = JetskiSession::connect(&format!("ws://{address}/ws"))
            .await
            .unwrap();
        let response = client
            .authenticate(&AuthenticateRequest::new(
                "tok", "dev", "linux", 1, "4.5", "rig",
            ))
            .await
            .unwrap();
        assert!(!response.success);
        assert_eq!(response.message, "pool rejected auth");
        server.await.unwrap();
    }
}
