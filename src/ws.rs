//! Authenticated WebSocket transport for the miner gateway.
//!
//! The HTTP endpoints remain the fallback. Frames are JSON envelopes:
//! `lease_request -> lease|no_lease|error`, `candidate -> verdict|error`.

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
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

#[cfg(test)]
mod tests {
    use super::websocket_url;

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
}
