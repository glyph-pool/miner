//! Authenticated WebSocket transport for the miner gateway.
//!
//! The HTTP endpoints remain the fallback. Frames are JSON envelopes:
//! `lease_request -> lease|no_lease|error`, `candidate -> verdict|error`.

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use glyph_pool_protocol::proto::{self, ErrorCode, envelope::Body as ProtoBody};
use reqwest::Url;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
use tracing::debug;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A blocked (not refused) handshake must still fail fast enough to fall back
/// to HTTP instead of stalling the miner.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A request may include a verifier round trip; match the HTTP client timeout.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(90);

pub struct WsClient {
    socket: Socket,
}

impl WsClient {
    pub async fn connect(gateway: &str, token: &str) -> Result<Self> {
        let url = websocket_url(gateway)?;
        let mut request = url
            .as_str()
            .into_client_request()
            .context("invalid websocket URL")?;
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {token}")
                .parse()
                .context("invalid bearer header")?,
        );
        let (socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(request))
            .await
            .map_err(|_| anyhow::anyhow!("websocket connect timed out"))?
            .context("websocket connect failed")?;
        Ok(Self { socket })
    }

    async fn request(&mut self, frame: Value) -> Result<Value> {
        self.socket
            .send(Message::Text(frame.to_string().into()))
            .await
            .context("websocket send failed")?;
        loop {
            let message = tokio::time::timeout(Duration::from_secs(90), self.socket.next())
                .await
                .map_err(|_| anyhow::anyhow!("websocket response timed out"))?
                .context("websocket closed")?
                .context("websocket error")?;
            match message {
                Message::Text(text) => {
                    let value: Value =
                        serde_json::from_str(&text).context("invalid websocket frame")?;
                    match value.get("type").and_then(serde_json::Value::as_str) {
                        Some("welcome") | Some("pong") => continue,
                        Some("error") => {
                            let code = value
                                .get("error")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("websocket_error");
                            bail!("websocket error: {code}");
                        }
                        Some(_) => return Ok(value),
                        None => continue,
                    }
                }
                Message::Binary(bytes) => {
                    let value: Value =
                        serde_json::from_slice(&bytes).context("invalid websocket frame")?;
                    return Ok(value);
                }
                Message::Ping(bytes) => {
                    self.socket
                        .send(Message::Pong(bytes))
                        .await
                        .context("websocket pong failed")?;
                }
                Message::Pong(_) => {}
                Message::Close(_) => bail!("websocket closed by gateway"),
                Message::Frame(_) => {}
            }
        }
    }

    pub async fn pull(&mut self, max_leases: usize) -> Result<Value> {
        let value = self
            .request(json!({"type": "lease_request", "max_leases": max_leases}))
            .await?;
        debug!(kind = %value.get("type").and_then(serde_json::Value::as_str).unwrap_or("unknown"), "websocket lease frame");
        Ok(value)
    }

    pub async fn submit(&mut self, candidate: Value) -> Result<Value> {
        let value = self
            .request(json!({"type": "candidate", "candidate": candidate}))
            .await?;
        if let Some(verdict) = value.get("verdict") {
            return Ok(verdict.clone());
        }
        Ok(value)
    }
}

/// Authenticated protobuf-over-WebSocket client for `/v1/stream`.
///
/// The gateway sends `welcome` first; `pull` and `submit` then exchange one
/// envelope each. JSON bodies inside the envelope are the same documents as
/// the HTTP fallback.
pub struct BinaryWsClient {
    socket: Socket,
    next_seq: u64,
}

impl BinaryWsClient {
    pub async fn connect(gateway: &str, token: &str) -> Result<Self> {
        let url = stream_url(gateway)?;
        let mut request = url
            .as_str()
            .into_client_request()
            .context("invalid websocket URL")?;
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {token}")
                .parse()
                .context("invalid bearer header")?,
        );
        request.headers_mut().insert(
            "sec-websocket-protocol",
            proto::SUBPROTOCOL
                .parse()
                .context("invalid subprotocol header")?,
        );
        let (socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(request))
            .await
            .map_err(|_| anyhow::anyhow!("binary websocket connect timed out"))?
            .context("binary websocket connect failed")?;
        let mut client = Self {
            socket,
            next_seq: 0,
        };
        let welcome = client.read_envelope(CONNECT_TIMEOUT).await?;
        match welcome.body {
            Some(ProtoBody::Welcome(welcome))
                if welcome.proto == proto::PROTO_VERSION
                    && welcome.min_supported <= proto::PROTO_VERSION => {}
            Some(ProtoBody::Welcome(welcome)) => bail!(
                "unsupported binary protocol {} (minimum {})",
                welcome.proto,
                welcome.min_supported
            ),
            Some(ProtoBody::Error(error)) => bail!(
                "binary websocket rejected: {} ({})",
                ErrorCode::from_wire(error.code).as_str(),
                error.message
            ),
            _ => bail!("binary websocket did not send welcome"),
        }
        Ok(client)
    }

    async fn send(&mut self, body: ProtoBody) -> Result<()> {
        self.next_seq = self.next_seq.wrapping_add(1);
        let bytes = proto::Envelope::new(self.next_seq, body)
            .encode_frame()
            .context("encode binary websocket frame")?;
        self.socket
            .send(Message::Binary(bytes.into()))
            .await
            .context("binary websocket send failed")
    }

    async fn read_envelope(&mut self, timeout: Duration) -> Result<proto::Envelope> {
        loop {
            let message = tokio::time::timeout(timeout, self.socket.next())
                .await
                .map_err(|_| anyhow::anyhow!("binary websocket response timed out"))?
                .context("binary websocket closed")?
                .context("binary websocket error")?;
            match message {
                Message::Binary(bytes) => {
                    return proto::Envelope::decode_frame(&bytes)
                        .context("invalid binary websocket frame");
                }
                Message::Text(_) => bail!("unexpected text frame on binary websocket"),
                Message::Ping(bytes) => {
                    self.socket
                        .send(Message::Pong(bytes))
                        .await
                        .context("binary websocket pong failed")?;
                }
                Message::Pong(_) => {}
                Message::Close(_) => bail!("binary websocket closed by gateway"),
                Message::Frame(_) => {}
            }
        }
    }

    async fn request(&mut self, body: ProtoBody) -> Result<proto::Envelope> {
        self.send(body).await?;
        loop {
            let envelope = self.read_envelope(RESPONSE_TIMEOUT).await?;
            envelope.validate_proto()?;
            match envelope.body {
                Some(ProtoBody::Welcome(_)) | Some(ProtoBody::Pong(_)) => continue,
                Some(ProtoBody::Error(error)) => bail!(
                    "binary websocket error: {} ({})",
                    ErrorCode::from_wire(error.code).as_str(),
                    error.message
                ),
                Some(_) => return Ok(envelope),
                None => bail!("binary websocket frame has no body"),
            }
        }
    }

    /// Request work. `Ok(None)` means the gateway answered `no_lease`.
    pub async fn pull(&mut self, max_leases: usize) -> Result<Option<Value>> {
        let want = u32::try_from(max_leases).unwrap_or(u32::MAX);
        let envelope = self
            .request(ProtoBody::LeaseRequest(proto::LeaseRequest {
                want,
                max_cpu_ms: 0,
                epoch: 0,
            }))
            .await?;
        match envelope.body {
            Some(ProtoBody::LeaseGrant(grant)) => {
                let lease = serde_json::from_slice(&grant.lease_json)
                    .context("invalid lease_json in lease grant")?;
                Ok(Some(lease))
            }
            Some(ProtoBody::NoLease(_)) => Ok(None),
            other => bail!("unexpected binary lease frame: {other:?}"),
        }
    }

    /// Submit one candidate and return the raw verdict JSON value.
    pub async fn submit(&mut self, candidate: &Value) -> Result<Value> {
        let candidate_json =
            serde_json::to_vec(candidate).context("encode candidate for binary websocket")?;
        let envelope = self
            .request(ProtoBody::Submit(proto::Submit { candidate_json }))
            .await?;
        match envelope.body {
            Some(ProtoBody::Verdict(verdict)) => serde_json::from_slice(&verdict.verdict_json)
                .context("invalid verdict_json in verdict"),
            other => bail!("unexpected binary verdict frame: {other:?}"),
        }
    }
}

fn websocket_url(gateway: &str) -> Result<Url> {
    let gateway = gateway.trim_end_matches('/');
    let ws = if let Some(rest) = gateway.strip_prefix("https://") {
        format!("wss://{rest}/ws/miner")
    } else if let Some(rest) = gateway.strip_prefix("http://") {
        format!("ws://{rest}/ws/miner")
    } else {
        bail!("gateway must be an http(s) URL");
    };
    Url::parse(&ws).context("invalid websocket URL")
}

fn stream_url(gateway: &str) -> Result<Url> {
    let gateway = gateway.trim_end_matches('/');
    let ws = if let Some(rest) = gateway.strip_prefix("https://") {
        format!("wss://{rest}/v1/stream")
    } else if let Some(rest) = gateway.strip_prefix("http://") {
        format!("ws://{rest}/v1/stream")
    } else {
        bail!("gateway must be an http(s) URL");
    };
    Url::parse(&ws).context("invalid binary websocket URL")
}

#[cfg(test)]
mod tests {
    use super::{BinaryWsClient, stream_url, websocket_url};

    #[test]
    fn maps_http_and_https() {
        assert_eq!(
            websocket_url("https://pool.example/api").unwrap().as_str(),
            "wss://pool.example/api/ws/miner"
        );
        assert_eq!(
            websocket_url("http://127.0.0.1:8080/").unwrap().as_str(),
            "ws://127.0.0.1:8080/ws/miner"
        );
    }

    #[test]
    fn public_gateway_uses_the_authenticated_ws_path() {
        assert_eq!(
            websocket_url("https://pool.glyphq.org/api")
                .unwrap()
                .as_str(),
            "wss://pool.glyphq.org/api/ws/miner"
        );
        assert_eq!(
            websocket_url("https://pool.glyphq.org/api/")
                .unwrap()
                .as_str(),
            "wss://pool.glyphq.org/api/ws/miner"
        );
    }

    #[test]
    fn maps_the_binary_stream_path() {
        assert_eq!(
            stream_url("https://pool.glyphq.org/api").unwrap().as_str(),
            "wss://pool.glyphq.org/api/v1/stream"
        );
        assert_eq!(
            stream_url("http://127.0.0.1:8080/").unwrap().as_str(),
            "ws://127.0.0.1:8080/v1/stream"
        );
    }

    #[tokio::test]
    async fn binary_client_round_trips_pull_and_submit() {
        use futures_util::{SinkExt, StreamExt};
        use glyph_pool_protocol::proto::{self, envelope::Body as ProtoBody};
        use serde_json::{Value, json};
        use tokio::net::TcpListener;
        use tokio_tungstenite::{
            accept_hdr_async,
            tungstenite::{
                Message,
                handshake::server::{Request, Response},
            },
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_hdr_async(stream, |_: &Request, mut response: Response| {
                response.headers_mut().insert(
                    "sec-websocket-protocol",
                    proto::SUBPROTOCOL.parse().unwrap(),
                );
                Ok(response)
            })
            .await
            .unwrap();
            let welcome = proto::Envelope::new(
                0,
                ProtoBody::Welcome(proto::Welcome {
                    proto: proto::PROTO_VERSION,
                    min_supported: proto::MIN_SUPPORTED_PROTO,
                }),
            );
            socket
                .send(Message::Binary(welcome.encode_frame().unwrap().into()))
                .await
                .unwrap();

            let request = match socket.next().await.unwrap().unwrap() {
                Message::Binary(bytes) => proto::Envelope::decode_frame(&bytes).unwrap(),
                other => panic!("expected binary lease request, got {other:?}"),
            };
            assert!(matches!(
                request.body,
                Some(ProtoBody::LeaseRequest(proto::LeaseRequest { want: 3, .. }))
            ));
            let lease = json!({
                "lease_id": "l_ws_1",
                "identity": "ID",
                "epoch": 242,
                "anchor_tick": 7,
                "nonce_start": 10,
                "nonce_count": 5,
                "task_hash": "ab".repeat(32),
                "expires_at_tick": 120
            });
            let grant = proto::Envelope::new(
                1,
                ProtoBody::LeaseGrant(proto::LeaseGrant {
                    lease_json: serde_json::to_vec(&lease).unwrap(),
                }),
            );
            socket
                .send(Message::Binary(grant.encode_frame().unwrap().into()))
                .await
                .unwrap();

            let submitted = match socket.next().await.unwrap().unwrap() {
                Message::Binary(bytes) => proto::Envelope::decode_frame(&bytes).unwrap(),
                other => panic!("expected binary submit, got {other:?}"),
            };
            let candidate: Value = match submitted.body {
                Some(ProtoBody::Submit(submit)) => {
                    serde_json::from_slice(&submit.candidate_json).unwrap()
                }
                other => panic!("expected submit, got {other:?}"),
            };
            assert_eq!(candidate["nonce"], 17);
            let verdict = json!({
                "candidate_id": "c_ws_1",
                "status": "accepted",
                "reason": null
            });
            let reply = proto::Envelope::new(
                2,
                ProtoBody::Verdict(proto::Verdict {
                    verdict_json: serde_json::to_vec(&verdict).unwrap(),
                }),
            );
            socket
                .send(Message::Binary(reply.encode_frame().unwrap().into()))
                .await
                .unwrap();
        });

        let gateway = format!("http://{addr}");
        let mut client = BinaryWsClient::connect(&gateway, "wk_test").await.unwrap();
        let lease = client.pull(3).await.unwrap().expect("lease");
        assert_eq!(lease["lease_id"], "l_ws_1");
        let verdict = client
            .submit(&json!({"lease_id": "l_ws_1", "nonce": 17}))
            .await
            .unwrap();
        assert_eq!(verdict["status"], "accepted");
        server.await.unwrap();
    }
}
