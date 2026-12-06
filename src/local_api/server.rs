//! QLI local HTTP API server (`LocalApiService`).
//!
//! Recovers the route table, status codes, body limits and query validation of
//! `LocalApiService.cs` without depending on the pool WebSocket: routes that
//! need a pool round trip go through [`LocalApiBackend`], and the server keeps
//! the recovered 30 s submit / 10 s status timeouts around those calls.
//!
//! The socket is loopback-only on an OS-assigned port and publishes
//! `tmp/qli-local-api.json` with the base URL, PID and start time.

use super::dto::{
    AddressInfoResponse, FreshAnchorResponse, LocalAnchor, LocalAnchorList, LocalApiError,
    LocalComplaintReceipt, LocalMiningContext, LocalMiningSeed, LocalTreeChain,
    LocalTreeSubmitBody, LocalTreeSubmitResponse, LocalTreeSubmitResult, PoolTreeTemplatePayload,
    TaskDataResponse, TreeStatusResponse, TreeSubmitResponse, utc_now_rfc3339,
};
use crate::qli_compat::cadence;
use serde::Serialize;
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

/// One POST accepts at most this many chains (`LocalApiService` limit).
pub const MAX_CHAINS: usize = 32;
/// One POST body accepts at most 1 MiB.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Read cap for one request (allows the route to report the 1 MiB limit).
const TRANSPORT_MAX_BODY: usize = 2 * 1024 * 1024;
/// Maximum request head size.
const MAX_HEADER_BYTES: usize = 16 * 1024;
/// Pool trainer flag that starts the local API when `EnableLocalApi` is unset.
pub const LOCALAPI_FLAG: &str = "LOCALAPI";
/// Discovery file a runner reads under `tmp/`.
pub const DISCOVERY_FILE: &str = "qli-local-api.json";

/// A request the server forwards to its backend (pool bridge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalApiRequest {
    Context,
    Seed,
    FreshAnchor,
    Anchors,
    TaskData {
        anchor_tick: u32,
    },
    AddressInfo {
        pubkey: String,
    },
    SubmitTree {
        chains: Vec<LocalTreeChain>,
    },
    Complaint {
        template_id: Option<String>,
        pubkey: String,
        elapsed_seconds: Option<i32>,
    },
    AssignedTemplates,
    TemplateById {
        id: String,
    },
    TreeStatus {
        job_id: String,
    },
}

/// Reply from the pool bridge for [`LocalApiRequest`].
#[derive(Debug, Clone, PartialEq)]
pub enum LocalApiReply {
    Context(LocalMiningContext),
    Seed(LocalMiningSeed),
    FreshAnchor(Option<FreshAnchorResponse>),
    Anchors {
        epoch: i32,
        anchors: Vec<LocalAnchor>,
    },
    TaskData(Option<TaskDataResponse>),
    AddressInfo(Option<AddressInfoResponse>),
    SubmitTree(Option<TreeSubmitResponse>),
    Complaint(Result<LocalComplaintReceipt, (u16, String)>),
    AssignedTemplates {
        templates: Vec<PoolTreeTemplatePayload>,
        authorized: Vec<String>,
    },
    Template {
        template: Option<Box<PoolTreeTemplatePayload>>,
        authorized: Vec<String>,
    },
    TreeStatus(Option<TreeStatusResponse>),
    Error {
        status: u16,
        message: String,
    },
}

pub type LocalApiFuture<'a> = Pin<Box<dyn Future<Output = LocalApiReply> + Send + 'a>>;

/// Pool bridge the server talks to. Implementations perform the WebSocket
/// round trip (and any caching) with the recovered timeouts.
pub trait LocalApiBackend: Send + Sync + 'static {
    fn is_ready(&self) -> bool;
    fn call(&self, request: LocalApiRequest) -> LocalApiFuture<'_>;
}

/// Recovered local API timeouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalApiTimeouts {
    /// Pool status/lookup timeout (`StatusTimeout`).
    pub status: Duration,
    /// Chain submission timeout (`SubmitTimeout`).
    pub submit: Duration,
}

impl Default for LocalApiTimeouts {
    fn default() -> Self {
        Self {
            status: cadence::LOCAL_STATUS,
            submit: cadence::LOCAL_SUBMIT,
        }
    }
}

/// Whether the local API should start (`ShouldRun`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enablement {
    /// Explicitly disabled; a pool flag cannot override it.
    Disabled,
    /// Run now (explicit `true` or a trainer with the `LOCALAPI` flag).
    Enabled,
    /// No local setting and no flag yet; start when a worker carries the flag.
    AwaitPoolFlag,
}

/// Recovered `EnableLocalApi` precedence.
pub fn enablement(configured: Option<bool>, pool_flag: bool) -> Enablement {
    match configured {
        Some(false) => Enablement::Disabled,
        Some(true) => Enablement::Enabled,
        None if pool_flag => Enablement::Enabled,
        None => Enablement::AwaitPoolFlag,
    }
}

/// Publish `tmp/qli-local-api.json` and return its path.
pub fn publish_discovery(
    directory: &Path,
    port: u16,
    pid: u32,
    started_utc: &str,
) -> io::Result<PathBuf> {
    std::fs::create_dir_all(directory)?;
    let path = directory.join(DISCOVERY_FILE);
    let contents = format!(
        "{{\"baseUrl\":\"http://127.0.0.1:{port}\",\"pid\":{pid},\"startedUtc\":\"{started_utc}\"}}"
    );
    std::fs::write(&path, contents)?;
    Ok(path)
}

/// Publish the discovery file for a running server using `SystemTime::now()`.
pub fn publish_discovery_now(directory: &Path, port: u16) -> io::Result<PathBuf> {
    publish_discovery(directory, port, std::process::id(), &utc_now_rfc3339())
}

/// Loopback HTTP server for [`LocalApiBackend`].
pub struct LocalApiServer<B: LocalApiBackend> {
    listener: TcpListener,
    backend: Arc<B>,
    timeouts: LocalApiTimeouts,
    started_utc: String,
}

impl<B: LocalApiBackend> LocalApiServer<B> {
    /// Bind `127.0.0.1:0` (the OS-assigned port the client uses).
    pub async fn bind(backend: Arc<B>) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        Ok(Self {
            listener,
            backend,
            timeouts: LocalApiTimeouts::default(),
            started_utc: utc_now_rfc3339(),
        })
    }

    pub fn port(&self) -> io::Result<u16> {
        Ok(self.listener.local_addr()?.port())
    }

    pub fn base_url(&self) -> io::Result<String> {
        Ok(format!("http://127.0.0.1:{}", self.port()?))
    }

    pub fn started_utc(&self) -> &str {
        &self.started_utc
    }

    pub fn with_timeouts(mut self, timeouts: LocalApiTimeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    pub fn publish_discovery(&self, directory: &Path) -> io::Result<PathBuf> {
        publish_discovery(
            directory,
            self.port()?,
            std::process::id(),
            self.started_utc(),
        )
    }

    /// Accept until the listener fails or the task is cancelled.
    pub async fn serve(self) -> io::Result<()> {
        loop {
            let (stream, _) = self.listener.accept().await?;
            let backend = Arc::clone(&self.backend);
            let timeouts = self.timeouts;
            tokio::spawn(async move {
                let _ = handle_connection(stream, backend, timeouts).await;
            });
        }
    }
}

#[derive(Debug)]
struct HttpRequest {
    method: String,
    path: String,
    query: String,
    body: Vec<u8>,
}

#[derive(Debug)]
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
    headers: Vec<(&'static str, String)>,
}

impl HttpResponse {
    fn json<T: Serialize>(status: u16, value: &T) -> Self {
        let body = serde_json::to_vec(value)
            .unwrap_or_else(|_| br#"{"error":"the request could not be handled"}"#.to_vec());
        Self {
            status,
            body,
            headers: Vec::new(),
        }
    }

    fn error(status: u16, message: impl Into<String>) -> Self {
        Self::json(
            status,
            &LocalApiError {
                error: message.into(),
            },
        )
    }

    fn with_header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

async fn handle_connection<B: LocalApiBackend>(
    mut stream: TcpStream,
    backend: Arc<B>,
    timeouts: LocalApiTimeouts,
) -> io::Result<()> {
    let request = match timeout(Duration::from_secs(30), read_http_request(&mut stream)).await {
        Err(_) => {
            write_response(&mut stream, HttpResponse::error(408, "request timed out")).await?;
            return Ok(());
        }
        Ok(Ok(request)) => request,
        Ok(Err(error)) => {
            write_response(&mut stream, HttpResponse::error(400, error.to_string())).await?;
            return Ok(());
        }
    };
    let response = dispatch(request, backend.as_ref(), timeouts).await;
    write_response(&mut stream, response).await
}

async fn read_http_request(stream: &mut TcpStream) -> io::Result<HttpRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(position) = find_header_end(&buffer) {
            break position;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request headers too large",
            ));
        }
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before headers",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    };

    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?
        .to_ascii_uppercase();
    let target = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing target"))?;
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let (raw_path, query) = match target.split_once('?') {
        Some((path, query)) => (path, query.to_string()),
        None => (target, String::new()),
    };
    let path = percent_decode(raw_path, false);

    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        read_chunked_body(stream, &mut buffer, head_end + 4).await?
    } else {
        let content_length = headers
            .get("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        if content_length > TRANSPORT_MAX_BODY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the submission is larger than the 1024 KB the pool accepts in one message — send fewer chains per batch",
            ));
        }
        let body_start = head_end + 4;
        while buffer.len() < body_start + content_length {
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed before body",
                ));
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        buffer[body_start..body_start + content_length].to_vec()
    };

    Ok(HttpRequest {
        method,
        path,
        query,
        body,
    })
}

async fn read_chunked_body(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
    mut offset: usize,
) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let line_end = loop {
            if let Some(relative) = buffer[offset..]
                .windows(2)
                .position(|window| window == b"\r\n")
            {
                break offset + relative;
            }
            if buffer.len() > TRANSPORT_MAX_BODY + MAX_HEADER_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "chunked request too large",
                ));
            }
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed in chunk header",
                ));
            }
            buffer.extend_from_slice(&chunk[..read]);
        };
        let header = String::from_utf8_lossy(&buffer[offset..line_end]);
        let size_text = header.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))?;
        offset = line_end + 2;
        if size == 0 {
            return Ok(body);
        }
        if body.len() + size > TRANSPORT_MAX_BODY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunked request too large",
            ));
        }
        while buffer.len() < offset + size + 2 {
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed in chunk body",
                ));
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        body.extend_from_slice(&buffer[offset..offset + size]);
        offset += size + 2;
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn write_response(stream: &mut TcpStream, response: HttpResponse) -> io::Result<()> {
    let reason = reason_phrase(response.status);
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        reason,
        response.body.len()
    );
    for (name, value) in &response.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&response.body).await?;
    stream.flush().await
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        404 => "Not Found",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

async fn dispatch<B: LocalApiBackend>(
    request: HttpRequest,
    backend: &B,
    timeouts: LocalApiTimeouts,
) -> HttpResponse {
    let HttpRequest {
        method,
        path,
        query,
        body,
    } = request;
    let path = path.trim_end_matches('/');
    let method = method.as_str();
    let query = query.as_str();

    if method == "GET" && path.eq_ignore_ascii_case("/api/v1/mining/context") {
        return forward(backend, LocalApiRequest::Context, timeouts.status).await;
    }
    if method == "GET" && path.eq_ignore_ascii_case("/api/v1/mining/seed") {
        return match call_backend(backend, LocalApiRequest::Seed, timeouts.status).await {
            LocalApiReply::Seed(seed) => match seed.mining_seed.as_deref() {
                Some(value) if value.len() == 64 => HttpResponse::json(200, &seed),
                _ => HttpResponse::json(503, &seed),
            },
            reply => reply_to_http(reply),
        };
    }
    if method == "GET" && path.eq_ignore_ascii_case("/api/v1/mining/anchor/fresh") {
        return match call_backend(backend, LocalApiRequest::FreshAnchor, timeouts.status).await {
            LocalApiReply::FreshAnchor(Some(anchor)) if anchor.digest.len() == 64 => {
                HttpResponse::json(200, &anchor)
            }
            LocalApiReply::FreshAnchor(Some(_)) => {
                HttpResponse::error(503, "the pool has no anchor yet")
            }
            LocalApiReply::FreshAnchor(None) => HttpResponse::error(
                503,
                "the pool did not answer in time and no registered anchor is known yet — ask again shortly",
            ),
            reply => reply_to_http(reply),
        };
    }
    if method == "GET" && path.eq_ignore_ascii_case("/api/v1/mining/anchors") {
        return match call_backend(backend, LocalApiRequest::Anchors, timeouts.status).await {
            LocalApiReply::Anchors { epoch, mut anchors } => {
                anchors.sort_by_key(|anchor| std::cmp::Reverse(anchor.tick));
                HttpResponse::json(200, &LocalAnchorList { epoch, anchors })
            }
            reply => reply_to_http(reply),
        };
    }
    if method == "GET" && path.eq_ignore_ascii_case("/api/v1/mining/taskdata") {
        let Some(anchor_tick) =
            query_param(query, "anchorTick").and_then(|value| value.parse::<u32>().ok())
        else {
            return HttpResponse::error(400, "missing or malformed anchorTick query parameter");
        };
        return match call_backend(
            backend,
            LocalApiRequest::TaskData { anchor_tick },
            timeouts.status,
        )
        .await
        {
            LocalApiReply::TaskData(Some(data)) if data.pending => {
                HttpResponse::json(202, &data).with_header("Retry-After", "1")
            }
            LocalApiReply::TaskData(Some(data)) => HttpResponse::json(200, &data),
            LocalApiReply::TaskData(None) => {
                HttpResponse::error(504, "the pool did not answer in time — ask again shortly")
            }
            reply => reply_to_http(reply),
        };
    }
    if method == "GET" {
        if let Some(pubkey) = strip_path_prefix(path, "/api/v1/addresses/") {
            return match call_backend(
                backend,
                LocalApiRequest::AddressInfo {
                    pubkey: pubkey.to_string(),
                },
                timeouts.status,
            )
            .await
            {
                LocalApiReply::AddressInfo(Some(info)) => HttpResponse::json(200, &info),
                LocalApiReply::AddressInfo(None) => {
                    HttpResponse::error(504, "the pool did not answer in time — ask again shortly")
                }
                reply => reply_to_http(reply),
            };
        }
    }
    if method == "POST" && path.eq_ignore_ascii_case("/api/v1/tree") {
        return submit_tree(body, backend, timeouts).await;
    }
    if method == "POST"
        && path.len() > "/api/v1/tree/template/".len() + "/complaint".len()
        && path
            .get(.."/api/v1/tree/template/".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("/api/v1/tree/template/"))
        && path
            .get(path.len() - "/complaint".len()..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("/complaint"))
    {
        return template_complaint(path, query, backend, timeouts).await;
    }
    if method == "GET" && path.eq_ignore_ascii_case("/api/v1/tree/templates") {
        return assigned_templates(query, backend, timeouts).await;
    }
    if method == "GET" {
        if let Some(id) = strip_path_prefix(path, "/api/v1/tree/template/") {
            return template_by_id(id, backend, timeouts).await;
        }
    }
    if method == "GET" {
        if let Some(job_id) = strip_path_prefix(path, "/api/v1/tree/") {
            if !job_id.is_empty() {
                return match call_backend(
                    backend,
                    LocalApiRequest::TreeStatus {
                        job_id: job_id.to_string(),
                    },
                    timeouts.status,
                )
                .await
                {
                    LocalApiReply::TreeStatus(Some(status)) => HttpResponse::json(200, &status),
                    LocalApiReply::TreeStatus(None) => HttpResponse::error(
                        504,
                        "the pool did not answer in time — ask again shortly",
                    ),
                    reply => reply_to_http(reply),
                };
            }
        }
    }
    HttpResponse::error(404, format!("no route for {method} {path}"))
}

async fn submit_tree<B: LocalApiBackend>(
    body: Vec<u8>,
    backend: &B,
    timeouts: LocalApiTimeouts,
) -> HttpResponse {
    let raw_len = body.len();
    let text = String::from_utf8_lossy(&body);
    let body: LocalTreeSubmitBody = match serde_json::from_str(&text) {
        Ok(body) => body,
        Err(error) => {
            return HttpResponse::error(
                400,
                format!("the body is not a valid submission: {error}"),
            );
        }
    };
    let submitted = body.effective();
    if submitted.is_empty() {
        return HttpResponse::error(400, "no chains in the submission");
    }
    if !backend.is_ready() {
        return HttpResponse::error(
            503,
            "the client is not connected to the pool yet — retry once it has authenticated",
        );
    }
    if submitted.len() > MAX_CHAINS {
        return HttpResponse::error(
            413,
            format!(
                "{} chains in one submission; the limit is {MAX_CHAINS} — send them in batches",
                submitted.len()
            ),
        );
    }
    if raw_len > MAX_BODY_BYTES {
        return HttpResponse::error(
            413,
            "the submission is larger than the 1024 KB the pool accepts in one message — send fewer chains per batch",
        );
    }

    let metadata: Vec<(String, usize)> = submitted
        .iter()
        .map(|chain| {
            (
                chain.pubkey.clone(),
                chain.nonces.as_ref().map(Vec::len).unwrap_or(0),
            )
        })
        .collect();
    let reply = call_backend(
        backend,
        LocalApiRequest::SubmitTree { chains: submitted },
        timeouts.submit,
    )
    .await;
    match reply {
        LocalApiReply::SubmitTree(Some(response)) => {
            let jobs: Vec<LocalTreeSubmitResult> = response
                .results
                .iter()
                .map(|result| {
                    let (pubkey, nodes) = usize::try_from(result.index)
                        .ok()
                        .and_then(|index| metadata.get(index))
                        .cloned()
                        .unwrap_or_else(|| (String::new(), 0));
                    LocalTreeSubmitResult {
                        index: result.index,
                        pubkey,
                        ok: result.accepted,
                        pending: result.pending,
                        message: result.message.clone(),
                        job_id: result.job_id.clone(),
                        ticket: result.ticket.clone(),
                        register_on_chain: result.register_on_chain,
                        nodes: nodes.min(i32::MAX as usize) as i32,
                    }
                })
                .collect();
            let accepted = jobs.iter().filter(|job| job.ok).count() as i32;
            let rejected = jobs.len() as i32 - accepted;
            HttpResponse::json(
                200,
                &LocalTreeSubmitResponse {
                    accepted,
                    rejected,
                    jobs,
                },
            )
        }
        LocalApiReply::SubmitTree(None) => HttpResponse::error(
            504,
            "the pool did not answer in time — the chain was not refused; check its status shortly",
        ),
        reply => reply_to_http(reply),
    }
}

async fn template_complaint<B: LocalApiBackend>(
    path: &str,
    query: &str,
    backend: &B,
    timeouts: LocalApiTimeouts,
) -> HttpResponse {
    let segment = path
        .get("/api/v1/tree/template/".len()..path.len() - "/complaint".len())
        .unwrap_or("");
    let template_id = is_guid(segment).then(|| segment.to_string());

    let Some(pubkey) = query_param(query, "pubkey") else {
        return HttpResponse::error(400, "pubkey query parameter is required (64 hex chars)");
    };
    let mut pubkey = pubkey.trim().to_string();
    if pubkey.len() >= 2 && pubkey[..2].eq_ignore_ascii_case("0x") {
        pubkey = pubkey[2..].to_string();
    }
    if pubkey.len() != 64 {
        return HttpResponse::error(400, "pubkey must be 64 hex chars (32 bytes)");
    }
    let pubkey = pubkey.to_ascii_uppercase();
    let elapsed_seconds = query_param(query, "elapsedSeconds")
        .and_then(|value| value.parse::<i32>().ok())
        .filter(|value| *value >= 0);

    if !backend.is_ready() {
        return HttpResponse::error(
            503,
            "client is not connected to the pool yet — retry shortly",
        );
    }
    match call_backend(
        backend,
        LocalApiRequest::Complaint {
            template_id,
            pubkey,
            elapsed_seconds,
        },
        timeouts.status,
    )
    .await
    {
        LocalApiReply::Complaint(Ok(receipt)) => HttpResponse::json(200, &receipt),
        LocalApiReply::Complaint(Err((status, message))) => HttpResponse::error(status, message),
        LocalApiReply::Error { status, message } => HttpResponse::error(status, message),
        _ => HttpResponse::error(500, "forwarding the complaint failed — see client logs"),
    }
}

async fn assigned_templates<B: LocalApiBackend>(
    query: &str,
    backend: &B,
    timeouts: LocalApiTimeouts,
) -> HttpResponse {
    let reply = call_backend(backend, LocalApiRequest::AssignedTemplates, timeouts.status).await;
    let (templates, authorized) = match reply {
        LocalApiReply::AssignedTemplates {
            templates,
            authorized,
        } => (templates, authorized),
        other => return reply_to_http(other),
    };
    let authorized: Vec<String> = authorized
        .into_iter()
        .map(|key| key.to_ascii_uppercase())
        .collect();
    let want_epoch = query_param(query, "epoch").and_then(|value| value.parse::<i32>().ok());
    let want_pubkey = query_param(query, "pubkey").map(|value| value.to_ascii_uppercase());
    let limit = query_param(query, "limit")
        .and_then(|value| value.parse::<usize>().ok())
        .map(|value| value.clamp(1, 2000))
        .unwrap_or(500);

    if let Some(pubkey) = want_pubkey.as_ref() {
        if !authorized.is_empty() && !authorized.iter().any(|key| key == pubkey) {
            return HttpResponse::json(200, &Vec::<PoolTreeTemplatePayload>::new());
        }
    }
    let filtered: Vec<PoolTreeTemplatePayload> = templates
        .into_iter()
        .filter(|template| want_epoch.is_none_or(|epoch| template.epoch == epoch))
        .filter(|template| match want_pubkey.as_ref() {
            Some(pubkey) => template.pubkey_hex.eq_ignore_ascii_case(pubkey),
            None => {
                authorized.is_empty()
                    || authorized
                        .iter()
                        .any(|key| template.pubkey_hex.eq_ignore_ascii_case(key))
            }
        })
        .take(limit)
        .collect();
    HttpResponse::json(200, &filtered)
}

async fn template_by_id<B: LocalApiBackend>(
    id: &str,
    backend: &B,
    timeouts: LocalApiTimeouts,
) -> HttpResponse {
    if !is_guid(id) {
        return HttpResponse::error(400, "template id must be a GUID");
    }
    match call_backend(
        backend,
        LocalApiRequest::TemplateById { id: id.to_string() },
        timeouts.status,
    )
    .await
    {
        LocalApiReply::Template { template: None, .. } => HttpResponse::error(
            404,
            "no cached template with this id — the pool has not assigned it to this client",
        ),
        LocalApiReply::Template {
            template: Some(template),
            authorized,
        } => {
            let allowed = authorized.is_empty()
                || template.pubkey_hex.is_empty()
                || authorized
                    .iter()
                    .any(|key| template.pubkey_hex.eq_ignore_ascii_case(key));
            if allowed {
                HttpResponse::json(200, &template)
            } else {
                HttpResponse::error(
                    404,
                    "template exists but belongs to a pubkey this client is no longer authorised to mine",
                )
            }
        }
        reply => reply_to_http(reply),
    }
}

async fn forward<B: LocalApiBackend>(
    backend: &B,
    request: LocalApiRequest,
    deadline: Duration,
) -> HttpResponse {
    reply_to_http(call_backend(backend, request, deadline).await)
}

async fn call_backend<B: LocalApiBackend>(
    backend: &B,
    request: LocalApiRequest,
    deadline: Duration,
) -> LocalApiReply {
    let is_submit = matches!(request, LocalApiRequest::SubmitTree { .. });
    match timeout(deadline, backend.call(request)).await {
        Ok(reply) => reply,
        Err(_) if is_submit => LocalApiReply::Error {
            status: 504,
            message:
                "the pool did not answer in time — the chain was not refused; check its status shortly"
                    .to_string(),
        },
        Err(_) => LocalApiReply::Error {
            status: 504,
            message: "the pool did not answer in time — ask again shortly".to_string(),
        },
    }
}

fn reply_to_http(reply: LocalApiReply) -> HttpResponse {
    match reply {
        LocalApiReply::Context(context) => HttpResponse::json(200, &context),
        LocalApiReply::Seed(seed) => HttpResponse::json(200, &seed),
        LocalApiReply::FreshAnchor(Some(anchor)) => HttpResponse::json(200, &anchor),
        LocalApiReply::FreshAnchor(None) => {
            HttpResponse::error(504, "the pool did not answer in time — ask again shortly")
        }
        LocalApiReply::Anchors { epoch, mut anchors } => {
            anchors.sort_by_key(|anchor| std::cmp::Reverse(anchor.tick));
            HttpResponse::json(200, &LocalAnchorList { epoch, anchors })
        }
        LocalApiReply::TaskData(Some(data)) => HttpResponse::json(200, &data),
        LocalApiReply::TaskData(None) => {
            HttpResponse::error(504, "the pool did not answer in time — ask again shortly")
        }
        LocalApiReply::AddressInfo(Some(info)) => HttpResponse::json(200, &info),
        LocalApiReply::AddressInfo(None) => {
            HttpResponse::error(504, "the pool did not answer in time — ask again shortly")
        }
        LocalApiReply::SubmitTree(Some(_)) => {
            HttpResponse::error(500, "the request could not be handled")
        }
        LocalApiReply::SubmitTree(None) => HttpResponse::error(
            504,
            "the pool did not answer in time — the chain was not refused; check its status shortly",
        ),
        LocalApiReply::Complaint(Ok(receipt)) => HttpResponse::json(200, &receipt),
        LocalApiReply::Complaint(Err((status, message))) => HttpResponse::error(status, message),
        LocalApiReply::AssignedTemplates { .. } | LocalApiReply::Template { .. } => {
            HttpResponse::error(500, "the request could not be handled")
        }
        LocalApiReply::TreeStatus(Some(status)) => HttpResponse::json(200, &status),
        LocalApiReply::TreeStatus(None) => {
            HttpResponse::error(504, "the pool did not answer in time — ask again shortly")
        }
        LocalApiReply::Error { status, message } => HttpResponse::error(status, message),
    }
}

fn strip_path_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if path.len() < prefix.len() {
        return None;
    }
    path.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &path[prefix.len()..])
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query
        .trim_start_matches('?')
        .split('&')
        .filter(|pair| !pair.is_empty())
        .find_map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            if name.eq_ignore_ascii_case(key) {
                Some(percent_decode(value, true))
            } else {
                None
            }
        })
}

fn percent_decode(value: &str, plus_as_space: bool) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = &value[index + 1..index + 3];
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    index += 3;
                    continue;
                }
                out.push(b'%');
                index += 1;
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `Guid.TryParse` for the canonical `8-4-4-4-12` form used in URLs.
fn is_guid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_api::dto::{BaseMessage, TreeStatusNode, TreeSubmitResult, message_type};
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FakeBackend {
        ready: AtomicBool,
        requests: Mutex<Vec<LocalApiRequest>>,
        replies: Mutex<VecDeque<LocalApiReply>>,
        delay: Option<Duration>,
    }

    impl FakeBackend {
        fn new(replies: Vec<LocalApiReply>) -> Arc<Self> {
            Arc::new(Self {
                ready: AtomicBool::new(true),
                requests: Mutex::new(Vec::new()),
                replies: Mutex::new(replies.into()),
                delay: None,
            })
        }

        fn delayed(self: Arc<Self>, delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                ready: AtomicBool::new(self.ready.load(Ordering::Relaxed)),
                requests: Mutex::new(Vec::new()),
                replies: Mutex::new(self.replies.lock().unwrap().clone()),
                delay: Some(delay),
            })
        }

        fn requests(&self) -> Vec<LocalApiRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl LocalApiBackend for FakeBackend {
        fn is_ready(&self) -> bool {
            self.ready.load(Ordering::Relaxed)
        }

        fn call(&self, request: LocalApiRequest) -> LocalApiFuture<'_> {
            self.requests.lock().unwrap().push(request);
            let reply = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(LocalApiReply::Error {
                    status: 500,
                    message: "no fake reply".into(),
                });
            let delay = self.delay;
            Box::pin(async move {
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                reply
            })
        }
    }

    struct TestServer {
        port: u16,
        backend: Arc<FakeBackend>,
        task: tokio::task::JoinHandle<io::Result<()>>,
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn start(replies: Vec<LocalApiReply>) -> TestServer {
        start_with(FakeBackend::new(replies), LocalApiTimeouts::default()).await
    }

    async fn start_with(backend: Arc<FakeBackend>, timeouts: LocalApiTimeouts) -> TestServer {
        let server = LocalApiServer::bind(Arc::clone(&backend))
            .await
            .unwrap()
            .with_timeouts(timeouts);
        let port = server.port().unwrap();
        let task = tokio::spawn(server.serve());
        TestServer {
            port,
            backend,
            task,
        }
    }

    async fn http(
        port: u16,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> (u16, HashMap<String, String>, serde_json::Value) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        let body = body.unwrap_or("");
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response);
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        let value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
        (status, headers, value)
    }

    fn sample_chain(pubkey: &str, nonces: usize) -> LocalTreeChain {
        LocalTreeChain {
            pubkey: pubkey.into(),
            nonces: Some(
                (0..nonces)
                    .map(|index| format!("{index:02X}").repeat(32))
                    .collect(),
            ),
            mining_seed: "AB".repeat(32),
            anchor_tick_digest: "CD".repeat(32),
            anchor_tick: 1,
            final_score: 10,
            max_depth: 2,
            ..LocalTreeChain::default()
        }
    }

    #[test]
    fn enablement_matches_should_run() {
        assert_eq!(enablement(Some(false), true), Enablement::Disabled);
        assert_eq!(enablement(Some(true), false), Enablement::Enabled);
        assert_eq!(enablement(None, true), Enablement::Enabled);
        assert_eq!(enablement(None, false), Enablement::AwaitPoolFlag);
    }

    #[test]
    fn discovery_file_is_the_recovered_shape() {
        let directory = tempfile::tempdir().unwrap();
        let path =
            publish_discovery(directory.path(), 12345, 99, "2026-01-02T03:04:05.0000000Z").unwrap();
        assert_eq!(path.file_name().unwrap(), DISCOVERY_FILE);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"baseUrl\":\"http://127.0.0.1:12345\",\"pid\":99,\"startedUtc\":\"2026-01-02T03:04:05.0000000Z\"}"
        );
    }

    #[test]
    fn guid_validation_is_strict() {
        assert!(is_guid("01234567-89ab-cdef-0123-456789abcdef"));
        assert!(!is_guid("0123456789abcdef0123456789abcdef"));
        assert!(!is_guid("01234567-89ab-cdef-0123-456789abcde"));
        assert!(!is_guid("01234567-89ab-cdef-0123-456789abcdeg"));
    }

    #[tokio::test]
    async fn context_route_serializes_camel_case() {
        let context = LocalMiningContext {
            epoch: 242,
            public_key: Some("AA".into()),
            mining_seed: Some("BB".into()),
            anchor_tick_digest: Some("CC".into()),
            anchor_tick: 5,
            k: 10,
            l: 1,
            connected: true,
            server_time_utc: "2026-01-01T00:00:00.0000000Z".into(),
            public_keys: Some(vec!["AA".into()]),
        };
        let server = start(vec![LocalApiReply::Context(context)]).await;
        let (status, headers, value) =
            http(server.port, "GET", "/api/v1/mining/context", None).await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(value["epoch"], 242);
        assert_eq!(value["miningSeed"], "BB");
        assert_eq!(value["k"], 10);
        assert_eq!(value["publicKeys"][0], "AA");
        assert!(matches!(
            server.backend.requests()[0],
            LocalApiRequest::Context
        ));

        let (status, _, value) =
            http(server.port, "POST", "/api/v1/mining/context", Some("{}")).await;
        assert_eq!(status, 404);
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("no route for POST")
        );
    }

    #[tokio::test]
    async fn seed_returns_503_with_the_seed_body_until_ready() {
        let server = start(vec![
            LocalApiReply::Seed(LocalMiningSeed {
                epoch: 242,
                mining_seed: None,
                connected: false,
            }),
            LocalApiReply::Seed(LocalMiningSeed {
                epoch: 242,
                mining_seed: Some("AB".repeat(32)),
                connected: true,
            }),
        ])
        .await;
        let (status, _, value) = http(server.port, "GET", "/api/v1/mining/seed", None).await;
        assert_eq!(status, 503);
        assert_eq!(value["miningSeed"], serde_json::Value::Null);
        assert_eq!(value["connected"], false);

        let (status, _, value) = http(server.port, "GET", "/api/v1/mining/seed", None).await;
        assert_eq!(status, 200);
        assert_eq!(value["miningSeed"].as_str().unwrap().len(), 64);
    }

    #[tokio::test]
    async fn fresh_anchor_and_anchor_list() {
        let mut fresh = FreshAnchorResponse::new();
        fresh.epoch = 242;
        fresh.tick = 9;
        fresh.digest = "DD".repeat(32);
        fresh.age_seconds = 2;
        fresh.registered = true;
        let server = start(vec![
            LocalApiReply::FreshAnchor(Some(fresh)),
            LocalApiReply::FreshAnchor(None),
            LocalApiReply::Anchors {
                epoch: 242,
                anchors: vec![
                    LocalAnchor {
                        tick: 3,
                        digest: "03".into(),
                        ..LocalAnchor::default()
                    },
                    LocalAnchor {
                        tick: 8,
                        digest: "08".into(),
                        ..LocalAnchor::default()
                    },
                ],
            },
        ])
        .await;

        let (status, _, value) =
            http(server.port, "GET", "/api/v1/mining/anchor/fresh", None).await;
        assert_eq!(status, 200);
        assert_eq!(value["digest"].as_str().unwrap().len(), 64);
        assert_eq!(value["messageType"], message_type::FRESH_ANCHOR_RESPONSE);
        assert_eq!(value["ageSeconds"], 2);
        assert_eq!(value["registered"], true);

        let (status, _, value) =
            http(server.port, "GET", "/api/v1/mining/anchor/fresh", None).await;
        assert_eq!(status, 503);
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("did not answer in time")
        );

        let (status, _, value) = http(server.port, "GET", "/api/v1/mining/anchors", None).await;
        assert_eq!(status, 200);
        assert_eq!(value["anchors"][0]["tick"], 8);
        assert_eq!(value["anchors"][1]["tick"], 3);
    }

    #[tokio::test]
    async fn taskdata_validates_query_and_handles_pending() {
        let server = start(vec![
            LocalApiReply::TaskData(Some(TaskDataResponse {
                anchor_tick: 4,
                pending: true,
                ..TaskDataResponse::new()
            })),
            LocalApiReply::TaskData(None),
        ])
        .await;

        let (status, _, value) = http(server.port, "GET", "/api/v1/mining/taskdata", None).await;
        assert_eq!(status, 400);
        assert!(value["error"].as_str().unwrap().contains("anchorTick"));

        let (status, headers, value) = http(
            server.port,
            "GET",
            "/api/v1/mining/taskdata?anchortick=4",
            None,
        )
        .await;
        assert_eq!(status, 202);
        assert_eq!(headers["retry-after"], "1");
        assert_eq!(value["pending"], true);
        assert_eq!(value["messageType"], message_type::TASK_DATA_RESPONSE);

        let (status, _, value) = http(
            server.port,
            "GET",
            "/api/v1/mining/taskdata?anchorTick=4",
            None,
        )
        .await;
        assert_eq!(status, 504);
        assert!(value["error"].as_str().unwrap().contains("did not answer"));

        match &server.backend.requests()[0] {
            LocalApiRequest::TaskData { anchor_tick } => assert_eq!(*anchor_tick, 4),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn address_route_forwards_the_pubkey() {
        let mut info = AddressInfoResponse::new();
        info.pubkey = "AA".into();
        info.target_reached = true;
        let server = start(vec![LocalApiReply::AddressInfo(Some(info))]).await;
        let (status, _, value) = http(server.port, "GET", "/api/v1/addresses/AA", None).await;
        assert_eq!(status, 200);
        assert_eq!(value["targetReached"], true);
        assert_eq!(value["messageType"], message_type::ADDRESS_INFO_RESPONSE);
        match &server.backend.requests()[0] {
            LocalApiRequest::AddressInfo { pubkey } => assert_eq!(pubkey, "AA"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn tree_submission_maps_results_and_enforces_limits() {
        let mut response = TreeSubmitResponse::new();
        response.results = vec![
            TreeSubmitResult {
                index: 0,
                accepted: true,
                job_id: Some("job-1".into()),
                ..TreeSubmitResult::default()
            },
            TreeSubmitResult {
                index: 1,
                accepted: false,
                message: "bar not met".into(),
                ..TreeSubmitResult::default()
            },
        ];
        let server = start(vec![LocalApiReply::SubmitTree(Some(response))]).await;
        let body = serde_json::json!({
            "solutions": [sample_chain("AA", 2), sample_chain("BB", 1)]
        })
        .to_string();
        let (status, _, value) = http(server.port, "POST", "/api/v1/tree", Some(&body)).await;
        assert_eq!(status, 200);
        assert_eq!(value["accepted"], 1);
        assert_eq!(value["rejected"], 1);
        assert_eq!(value["jobs"][0]["pubkey"], "AA");
        assert_eq!(value["jobs"][0]["nodes"], 2);
        assert_eq!(value["jobs"][0]["jobId"], "job-1");
        assert_eq!(value["jobs"][1]["message"], "bar not met");
        match &server.backend.requests()[0] {
            LocalApiRequest::SubmitTree { chains } => assert_eq!(chains.len(), 2),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn tree_submission_errors_follow_recovered_order() {
        let server = start(Vec::new()).await;
        server.backend.ready.store(false, Ordering::Relaxed);
        let too_many = serde_json::json!({
            "chains": (0..33).map(|_| sample_chain("AA", 1)).collect::<Vec<_>>()
        })
        .to_string();
        let (status, _, _) = http(server.port, "POST", "/api/v1/tree", Some(&too_many)).await;
        assert_eq!(status, 503);

        server.backend.ready.store(true, Ordering::Relaxed);
        let (status, _, value) = http(server.port, "POST", "/api/v1/tree", Some("not json")).await;
        assert_eq!(status, 400);
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("not a valid submission")
        );

        let (status, _, value) = http(
            server.port,
            "POST",
            "/api/v1/tree",
            Some(r#"{"chains":[]}"#),
        )
        .await;
        assert_eq!(status, 400);
        assert!(value["error"].as_str().unwrap().contains("no chains"));

        let (status, _, value) = http(server.port, "POST", "/api/v1/tree", Some(&too_many)).await;
        assert_eq!(status, 413);
        assert!(value["error"].as_str().unwrap().contains("limit is 32"));

        let mut padded = serde_json::json!({
            "chains": [sample_chain("AA", 1)]
        })
        .to_string();
        padded.push_str(&" ".repeat(MAX_BODY_BYTES));
        let (status, _, value) = http(server.port, "POST", "/api/v1/tree", Some(&padded)).await;
        assert_eq!(status, 413);
        assert!(value["error"].as_str().unwrap().contains("1024 KB"));
    }

    #[tokio::test]
    async fn complaint_validates_pubkey_and_forwards_a_parsed_guid() {
        let server = start(vec![
            LocalApiReply::Complaint(Ok(LocalComplaintReceipt {
                template_id: "01234567-89ab-cdef-0123-456789abcdef".into(),
                pubkey: "AA".repeat(32),
                elapsed_seconds: Some(5),
                queued: true,
            })),
            LocalApiReply::Complaint(Ok(LocalComplaintReceipt::default())),
        ])
        .await;
        let id = "01234567-89ab-cdef-0123-456789abcdef";

        let (status, _, value) = http(
            server.port,
            "POST",
            &format!("/api/v1/tree/template/{id}/complaint"),
            Some(""),
        )
        .await;
        assert_eq!(status, 400);
        assert!(value["error"].as_str().unwrap().contains("pubkey"));

        let (status, _, _) = http(
            server.port,
            "POST",
            &format!("/api/v1/tree/template/{id}/complaint?pubkey=00"),
            Some(""),
        )
        .await;
        assert_eq!(status, 400);

        let (status, _, value) = http(
            server.port,
            "POST",
            &format!(
                "/api/v1/tree/template/{id}/complaint?pubkey=0x{}&elapsedSeconds=5",
                "aa".repeat(32)
            ),
            Some(""),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(value["queued"], true);
        match &server.backend.requests()[0] {
            LocalApiRequest::Complaint {
                template_id,
                pubkey,
                elapsed_seconds,
            } => {
                assert_eq!(template_id.as_deref(), Some(id));
                assert_eq!(pubkey, &"AA".repeat(32));
                assert_eq!(*elapsed_seconds, Some(5));
            }
            other => panic!("unexpected {other:?}"),
        }

        // A non-GUID segment falls back to the assigned template.
        let (_, _, _) = http(
            server.port,
            "POST",
            &format!(
                "/api/v1/tree/template/not-a-guid/complaint?pubkey={}",
                "AA".repeat(32)
            ),
            Some(""),
        )
        .await;
        match &server.backend.requests()[1] {
            LocalApiRequest::Complaint { template_id, .. } => {
                assert_eq!(template_id, &None);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn assigned_templates_filter_by_epoch_pubkey_and_authority() {
        let template = |id: &str, pubkey: &str, epoch: i32| PoolTreeTemplatePayload {
            id: id.into(),
            pubkey_hex: pubkey.into(),
            epoch,
            ..PoolTreeTemplatePayload::default()
        };
        let first_reply = LocalApiReply::AssignedTemplates {
            templates: vec![
                template("01234567-89ab-cdef-0123-456789abcdef", "AA", 1),
                template("11234567-89ab-cdef-0123-456789abcdef", "BB", 2),
            ],
            authorized: vec!["AA".into()],
        };
        let server = start(vec![first_reply.clone(), first_reply]).await;

        let (_, _, value) = http(server.port, "GET", "/api/v1/tree/templates", None).await;
        assert_eq!(value.as_array().unwrap().len(), 1);
        assert_eq!(value[0]["pubkeyHex"], "AA");

        let (_, _, value) =
            http(server.port, "GET", "/api/v1/tree/templates?pubkey=BB", None).await;
        assert_eq!(value, serde_json::json!([]));

        // A pubkey filter still applies when no authority list is known.
        let server2 = start(vec![LocalApiReply::AssignedTemplates {
            templates: vec![
                template("01234567-89ab-cdef-0123-456789abcdef", "AA", 1),
                template("11234567-89ab-cdef-0123-456789abcdef", "BB", 2),
            ],
            authorized: Vec::new(),
        }])
        .await;
        let (_, _, value) = http(
            server2.port,
            "GET",
            "/api/v1/tree/templates?epoch=2&limit=1",
            None,
        )
        .await;
        assert_eq!(value.as_array().unwrap().len(), 1);
        assert_eq!(value[0]["pubkeyHex"], "BB");
    }

    #[tokio::test]
    async fn template_by_id_validates_guid_and_authority() {
        let id = "01234567-89ab-cdef-0123-456789abcdef";
        let template = PoolTreeTemplatePayload {
            id: id.into(),
            pubkey_hex: "AA".into(),
            ..PoolTreeTemplatePayload::default()
        };
        let server = start(vec![
            LocalApiReply::Template {
                template: Some(Box::new(template.clone())),
                authorized: vec!["AA".into()],
            },
            LocalApiReply::Template {
                template: Some(Box::new(template.clone())),
                authorized: vec!["BB".into()],
            },
            LocalApiReply::Template {
                template: None,
                authorized: Vec::new(),
            },
        ])
        .await;

        let (status, _, value) = http(server.port, "GET", "/api/v1/tree/template/nope", None).await;
        assert_eq!(status, 400);
        assert!(value["error"].as_str().unwrap().contains("GUID"));

        let (status, _, value) = http(
            server.port,
            "GET",
            &format!("/api/v1/tree/template/{id}"),
            None,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(value["id"], id);

        let (status, _, value) = http(
            server.port,
            "GET",
            &format!("/api/v1/tree/template/{id}"),
            None,
        )
        .await;
        assert_eq!(status, 404);
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("no longer authorised")
        );

        let (status, _, value) = http(
            server.port,
            "GET",
            &format!("/api/v1/tree/template/{id}"),
            None,
        )
        .await;
        assert_eq!(status, 404);
        assert!(
            value["error"]
                .as_str()
                .unwrap()
                .contains("no cached template")
        );
    }

    #[tokio::test]
    async fn tree_status_route_and_timeout() {
        let mut status = TreeStatusResponse::new();
        status.job_id = "job".into();
        status.state = "pending".into();
        status.nodes = Some(vec![TreeStatusNode {
            index: 0,
            nonce: Some("AA".into()),
            state: Some("queued".into()),
            result_node_id: None,
        }]);
        let server = start(vec![LocalApiReply::TreeStatus(Some(status))]).await;
        let (code, _, value) = http(server.port, "GET", "/api/v1/tree/job", None).await;
        assert_eq!(code, 200);
        assert_eq!(value["jobId"], "job");
        assert_eq!(value["messageType"], message_type::TREE_STATUS_RESPONSE);
        assert_eq!(value["nodes"][0]["nonce"], "AA");

        let backend = FakeBackend::new(vec![LocalApiReply::TreeStatus(None)])
            .delayed(Duration::from_millis(200));
        let server = start_with(
            backend,
            LocalApiTimeouts {
                status: Duration::from_millis(10),
                submit: Duration::from_millis(10),
            },
        )
        .await;
        let (code, _, value) = http(server.port, "GET", "/api/v1/tree/job", None).await;
        assert_eq!(code, 504);
        assert!(value["error"].as_str().unwrap().contains("did not answer"));
    }

    #[tokio::test]
    async fn unknown_routes_are_404_and_do_not_panic() {
        let server = start(Vec::new()).await;
        let (status, _, value) = http(server.port, "GET", "/api/v1/nope", None).await;
        assert_eq!(status, 404);
        assert_eq!(value["error"], "no route for GET /api/v1/nope");
    }

    #[tokio::test]
    async fn chunked_submission_bodies_are_accepted() {
        let server = start(Vec::new()).await;
        let body = r#"{"chains":[{"pubkey":"AA","nonces":["00"]}]}"#;
        let chunks = [&body[..10], &body[10..]];
        let mut request = String::from(
            "POST /api/v1/tree HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        for chunk in chunks {
            request.push_str(&format!("{:x}\r\n{chunk}\r\n", chunk.len()));
        }
        request.push_str("0\r\n\r\n");

        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port))
            .await
            .unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response);
        // The backend has no reply, so the route reaches the bridge and
        // returns its fake 500 — not a body parsing error.
        assert!(text.starts_with("HTTP/1.1 500"), "{text}");
    }

    #[test]
    fn query_and_guid_helpers() {
        assert_eq!(
            query_param("?anchorTick=4&pubkey=aa%20bb", "anchortick").as_deref(),
            Some("4")
        );
        assert_eq!(
            query_param("x=1&PUBKEY=aa+bb", "pubkey").as_deref(),
            Some("aa bb")
        );
        assert_eq!(query_param("", "x"), None);
        assert!(is_guid("01234567-89ab-cdef-0123-456789abcdef"));
        assert!(!is_guid("0123456789abcdef0123456789abcdef"));
        assert!(!is_guid("01234567-89ab-cdef-0123-456789abcde"));
        assert_eq!(percent_decode("%41%42", false), "AB");
        assert_eq!(percent_decode("%ZZ", false), "%ZZ");
    }

    // Guards against accidental duplicate base fields on pool messages.
    #[test]
    fn base_message_is_flattened() {
        let value = serde_json::to_value(TreeStatusResponse {
            base: BaseMessage::new(message_type::TREE_STATUS_RESPONSE),
            ..TreeStatusResponse::default()
        })
        .unwrap();
        assert_eq!(value["messageVersion"], 0);
        assert_eq!(value["messageType"], 50);
    }
}
