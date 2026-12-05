//! End-to-end test for the real miner binary.
//!
//! A local mock gateway hands out a task-bearing lease. The binary must
//! register, pull that lease, run the native bpp9000 root-child walk, and
//! submit exactly one candidate bound to the lease nonce. A second case proves
//! a live lease without task data fails closed instead of submitting.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const WORKER_ID: &str = "w_e2e";
const TOKEN: &str = "token-e2e";
const LEASE_ID: &str = "lease-e2e-1";
const TARGET_BITS: usize = 8828;
const WALK_TIMEOUT: Duration = Duration::from_secs(240);
const FAIL_CLOSED_TIMEOUT: Duration = Duration::from_secs(30);

/// A request captured by the mock gateway.
#[derive(Debug)]
struct Recorded {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// One-shot in-process HTTP gateway. It serves registration, one lease pull and
/// candidate submissions until `stop` is called, recording every request.
struct MockGateway {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<Recorded>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockGateway {
    fn start(lease_response: Value) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock gateway");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let address = listener.local_addr().expect("mock address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(30)))
                            .expect("read timeout");
                        let Some(request) = read_request(&mut stream) else {
                            continue;
                        };
                        let response = match request.path.as_str() {
                            "/v1/workers/register" => json!({
                                "worker_id": WORKER_ID,
                                "token": TOKEN,
                            }),
                            "/v1/leases:pull" => lease_response.clone(),
                            "/v1/candidates" => json!({
                                "candidate_id": "c_e2e",
                                "status": "accepted",
                            }),
                            _ => json!({"error": "unexpected path"}),
                        };
                        let (status, body) = if request.path.starts_with("/v1/") {
                            ("200 OK", response)
                        } else {
                            ("404 Not Found", response)
                        };
                        thread_requests.lock().unwrap().push(request);
                        write_json(&mut stream, status, &body);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            address,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Stop the server and return every request it saw.
    fn stop(mut self) -> Vec<Recorded> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            handle.join().expect("mock gateway thread");
        }
        Arc::try_unwrap(self.requests)
            .expect("sole request owner")
            .into_inner()
            .expect("request lock")
    }
}

struct Run {
    status: ExitStatus,
    timed_out: bool,
    stdout: String,
    stderr: String,
}

fn run_miner(gateway: &str, state_dir: &Path, timeout: Duration) -> Run {
    let mut child = Command::new(env!("CARGO_BIN_EXE_glyph-pool-miner"))
        .args([
            "--once",
            "--gateway",
            gateway,
            "--name",
            "e2e",
            "--websocket=false",
        ])
        .env("GLYPH_POOL_STATE_DIR", state_dir)
        .env_remove("GLYPH_POOL_TOKEN")
        .env_remove("GLYPH_POOL_WORKER_ID")
        .env_remove("GLYPH_POOL_GATEWAY")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn glyph-pool-miner");

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait().expect("wait for miner") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                timed_out = true;
                let _ = child.kill();
                break child.wait().expect("reap killed miner");
            }
            None => thread::sleep(Duration::from_millis(50)),
        }
    };

    let mut stdout = String::new();
    let mut stderr = String::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_string(&mut stdout)
        .expect("read stdout");
    child
        .stderr
        .take()
        .expect("piped stderr")
        .read_to_string(&mut stderr)
        .expect("read stderr");

    Run {
        status,
        timed_out,
        stdout,
        stderr,
    }
}

/// Canonical ant-child nonce: algo 1, L 2, mode 2, K 0.
fn lease_nonce() -> String {
    let mut nonce = [0u8; 32];
    nonce[0] = 1;
    nonce[1] = 0x22;
    hex::encode(nonce)
}

fn task_lease(nonce: &str) -> Value {
    json!({
        "lease": {
            "lease_id": LEASE_ID,
            "identity": "ID-e2e",
            "epoch": 228,
            "anchor_tick": 1000,
            "nonce_start": 0,
            "nonce_count": 1,
            "task_hash": "ab".repeat(32),
            "expires_at_tick": 1010,
            "task": {
                "mining_seed": "22".repeat(32),
                "public_key": "33".repeat(32),
                "nonce": nonce,
                "anchor": "11".repeat(32),
                "targets": "0".repeat(TARGET_BITS),
                "advance_threshold": 3504,
                "population_threshold": 1024,
                "solution_threshold": 8000,
                "shift_limit": 68,
            },
        },
    })
}

fn empty_lease() -> Value {
    json!({
        "lease": {
            "lease_id": "lease-e2e-empty",
            "identity": "ID-e2e",
            "epoch": 228,
            "anchor_tick": 1000,
            "nonce_start": 0,
            "nonce_count": 1,
            "task_hash": "ab".repeat(32),
            "expires_at_tick": 1010,
        },
    })
}

#[test]
fn real_binary_mines_task_lease_end_to_end() {
    let nonce = lease_nonce();
    let gateway = MockGateway::start(task_lease(&nonce));
    let state_dir = tempfile::tempdir().expect("state dir");
    let run = run_miner(&gateway.url(), state_dir.path(), WALK_TIMEOUT);
    let requests = gateway.stop();

    assert!(
        !run.timed_out,
        "miner exceeded {WALK_TIMEOUT:?}\nstderr:\n{}",
        run.stderr
    );
    assert!(
        run.status.success(),
        "miner exited {:?}\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    assert!(
        !run.stdout.contains("not_configured") && !run.stderr.contains("not_configured"),
        "task-bearing lease must not report not_configured\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );

    // Every request the miner made reached this mock; nothing was written
    // upstream, and the protocol exchange is the documented one.
    for request in &requests {
        assert_eq!(request.method, "POST");
        assert!(
            matches!(
                request.path.as_str(),
                "/v1/workers/register" | "/v1/leases:pull" | "/v1/candidates"
            ),
            "unexpected request to {}",
            request.path
        );
    }
    assert_eq!(count_path(&requests, "/v1/workers/register"), 1);
    let pulls: Vec<&Recorded> = by_path(&requests, "/v1/leases:pull");
    assert_eq!(pulls.len(), 1, "exactly one lease pull");
    assert_eq!(
        pulls[0].header("authorization"),
        Some(&format!("Bearer {TOKEN}")[..])
    );

    let candidates = by_path(&requests, "/v1/candidates");
    assert_eq!(candidates.len(), 1, "exactly one candidate submitted");
    assert_eq!(
        candidates[0].header("authorization"),
        Some(&format!("Bearer {TOKEN}")[..])
    );
    let candidate: Value = serde_json::from_slice(&candidates[0].body).expect("candidate is JSON");
    assert_eq!(candidate["lease_id"], LEASE_ID);
    assert_eq!(candidate["worker_id"], WORKER_ID);
    assert_eq!(candidate["nonce"].as_u64(), Some(0));

    let score = candidate["score"]
        .as_u64()
        .unwrap_or_else(|| panic!("score must be a JSON integer: {candidate}"));
    assert_eq!(score, 6534, "deterministic fixture score: {candidate}");
    assert_eq!(
        candidate["nonce_hex"].as_str(),
        Some(nonce.as_str()),
        "candidate carries the lease nonce"
    );
    let child_ann_hash = candidate["child_ann_hash"]
        .as_str()
        .unwrap_or_else(|| panic!("child_ann_hash missing: {candidate}"));
    assert_eq!(
        child_ann_hash, "12b72029",
        "reference little-endian childAnnHash: {child_ann_hash}"
    );
    let payload_hash = candidate["payload_hash"]
        .as_str()
        .unwrap_or_else(|| panic!("payload_hash missing: {candidate}"));
    assert!(
        is_hex(payload_hash, 64),
        "payload_hash must be 64 hex chars: {payload_hash}"
    );

    let metrics: Value = run
        .stdout
        .lines()
        .find(|line| line.contains("\"submitted\""))
        .map(|line| serde_json::from_str(line).expect("metrics are JSON"))
        .unwrap_or_else(|| panic!("no metrics line in stdout:\n{}", run.stdout));
    assert_eq!(metrics["leases"].as_u64(), Some(1));
    assert_eq!(metrics["submitted"].as_u64(), Some(1));
    assert_eq!(metrics["accepted"].as_u64(), Some(1));
}

#[test]
fn task_less_live_lease_fails_closed() {
    let gateway = MockGateway::start(empty_lease());
    let state_dir = tempfile::tempdir().expect("state dir");
    let run = run_miner(&gateway.url(), state_dir.path(), FAIL_CLOSED_TIMEOUT);
    let requests = gateway.stop();

    assert!(
        !run.timed_out,
        "miner exceeded {FAIL_CLOSED_TIMEOUT:?}\nstderr:\n{}",
        run.stderr
    );
    assert!(
        !run.status.success(),
        "a task-less live lease must exit non-zero\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stdout.contains("not_configured"),
        "expected a not_configured report:\n{}",
        run.stdout
    );
    assert_eq!(
        count_path(&requests, "/v1/candidates"),
        0,
        "must not submit a candidate without task data"
    );
    assert_eq!(count_path(&requests, "/v1/leases:pull"), 1);
}

fn by_path<'a>(requests: &'a [Recorded], path: &str) -> Vec<&'a Recorded> {
    requests
        .iter()
        .filter(|request| request.path == path)
        .collect()
}

fn count_path(requests: &[Recorded], path: &str) -> usize {
    requests
        .iter()
        .filter(|request| request.path == path)
        .count()
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

fn read_request(stream: &mut TcpStream) -> Option<Recorded> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(position) = find_header_end(&buf) {
            break position;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(read) => buf.extend_from_slice(&chunk[..read]),
            Err(_) => return None,
        }
    };

    let headers_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = headers_text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let content_length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);

    let body_start = header_end + 4;
    while buf.len() < body_start + content_length {
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(read) => buf.extend_from_slice(&chunk[..read]),
            Err(_) => return None,
        }
    }

    Some(Recorded {
        method,
        path,
        headers,
        body: buf[body_start..body_start + content_length].to_vec(),
    })
}

fn write_json(stream: &mut TcpStream, status: &str, body: &Value) {
    let body = body.to_string();
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.shutdown(Shutdown::Both);
}
