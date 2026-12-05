//! End-to-end test for the real miner binary.
//!
//! A local mock gateway hands out a task-bearing lease. The binary must
//! register, pull that lease, run the native bpp9000 root-child walk, and
//! submit exactly one candidate bound to the lease nonce. A second case proves
//! a live lease without task data fails closed instead of submitting.

use glyph_pool_miner::api::CandidateRequest;
use glyph_pool_miner::wal::PendingCandidates;
use serde_json::{Value, json};
use std::collections::VecDeque;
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
        Self::start_with_candidate_replies(lease_response, Vec::new())
    }

    /// Serve candidate submissions from `replies` in order, then fall back to
    /// an accepted verdict. Each reply is `(status line, body)`.
    fn start_with_candidate_replies(lease_response: Value, replies: Vec<(&str, Value)>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock gateway");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let address = listener.local_addr().expect("mock address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let replies: VecDeque<(String, Value)> = replies
            .into_iter()
            .map(|(status, body)| (status.to_string(), body))
            .collect();

        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let thread_replies = Arc::new(Mutex::new(replies));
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
                        let (status, body) = match request.path.as_str() {
                            "/v1/workers/register" => (
                                "200 OK".to_string(),
                                json!({
                                    "worker_id": WORKER_ID,
                                    "token": TOKEN,
                                }),
                            ),
                            "/v1/leases:pull" => ("200 OK".to_string(), lease_response.clone()),
                            "/v1/candidates" => thread_replies
                                .lock()
                                .unwrap()
                                .pop_front()
                                .unwrap_or_else(|| {
                                    (
                                        "200 OK".to_string(),
                                        json!({
                                            "candidate_id": "c_e2e",
                                            "status": "accepted",
                                        }),
                                    )
                                }),
                            path if path.starts_with("/v1/leases/")
                                && path.ends_with("/release") =>
                            {
                                ("200 OK".to_string(), json!({"status": "released"}))
                            }
                            _ => (
                                "404 Not Found".to_string(),
                                json!({"error": "unexpected path"}),
                            ),
                        };
                        thread_requests.lock().unwrap().push(request);
                        write_json(&mut stream, &status, &body);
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
    run_miner_with(gateway, state_dir, timeout, false, false, 1)
}

fn run_miner_with(
    gateway: &str,
    state_dir: &Path,
    timeout: Duration,
    demo: bool,
    websocket: bool,
    threads: u16,
) -> Run {
    run_miner_with_env(gateway, state_dir, timeout, demo, websocket, threads, &[])
}

fn run_miner_with_env(
    gateway: &str,
    state_dir: &Path,
    timeout: Duration,
    demo: bool,
    websocket: bool,
    threads: u16,
    env: &[(&str, &str)],
) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_glyph-pool-miner"));
    command.args([
        "--once",
        "--gateway",
        gateway,
        "--name",
        "e2e",
        "--threads",
        &threads.to_string(),
    ]);
    if demo {
        command.arg("--demo");
    }
    if !websocket {
        command.arg("--websocket=false");
    }
    command
        .env("GLYPH_POOL_STATE_DIR", state_dir)
        .env_remove("GLYPH_POOL_TOKEN")
        .env_remove("GLYPH_POOL_WORKER_ID")
        .env_remove("GLYPH_POOL_GATEWAY")
        // Smart-exit thresholds must not leak from the developer shell.
        .env_remove("GLYPH_POOL_EARLY_EXIT_FRACTION")
        .env_remove("GLYPH_POOL_REROOT_PROBE")
        .env_remove("GLYPH_POOL_LOCAL_ORACLE")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn glyph-pool-miner");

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

fn demo_lease() -> Value {
    json!({
        "lease": {
            "lease_id": "lease-e2e-demo",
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

/// The reference fixture scores 6534 at shift 0. A floor of 6000 therefore
/// leaves every nonce inadmissible while the walk itself succeeds.
fn no_admissible_lease(nonce: &str) -> Value {
    let mut lease = task_lease(nonce);
    let task = lease["lease"]["task"].as_object_mut().expect("task object");
    task.insert("targets".to_string(), json!("0".repeat(8761)));
    task.insert("solution_threshold".to_string(), json!(6000));
    task.insert("shift_limit".to_string(), json!(1));
    lease["lease"]["lease_id"] = json!("lease-e2e-no-admissible");
    lease
}

/// A canonical plan for the fixture nonce: algo 1, L 2, mode 2, K 0.
fn plan(phase: &str, attempts: u32, reroot: bool) -> Value {
    json!({
        "phase": phase,
        "arm_l": 2,
        "arm_k": 0,
        "attempts": attempts,
        "reroot": reroot,
        "reason": "e2e_plateau",
    })
}

/// Parent lease whose children sit exactly at the parent shift cap, so no walk
/// can advance past the parent and the smart exit must fire.
fn parent_probe_lease(plan: Value, nonce_count: u64) -> Value {
    let nonce = lease_nonce();
    let mut lease = task_lease(&nonce);
    let task = lease["lease"]["task"].as_object_mut().expect("task object");
    task.insert("targets".to_string(), json!("1".repeat(TARGET_BITS)));
    task.insert("parent_ann".to_string(), json!("00".repeat(34_816)));
    task.insert("parent_shift".to_string(), json!(68));
    task.insert("shift_limit".to_string(), json!(68));
    task.insert("advance_threshold".to_string(), json!(1));
    task.insert("solution_threshold".to_string(), json!(2));
    task.insert("search_plan".to_string(), plan);
    lease["lease"]["lease_id"] = json!("lease-e2e-parent");
    lease["lease"]["nonce_count"] = json!(nonce_count);
    lease
}

#[test]
fn pending_candidate_is_replayed_before_pulling_new_work() {
    let gateway = MockGateway::start(demo_lease());
    let state_dir = tempfile::tempdir().expect("state dir");
    let candidate = CandidateRequest {
        lease_id: "lease-from-crash".to_string(),
        worker_id: WORKER_ID.to_string(),
        nonce: 3,
        score: 777,
        payload_hash: "42".repeat(32),
        nonce_hex: None,
        child_ann_hash: None,
    };
    let wal = PendingCandidates::open(state_dir.path()).expect("open WAL");
    wal.record(&candidate).expect("seed pending candidate");

    let run = run_miner_with(
        &gateway.url(),
        state_dir.path(),
        FAIL_CLOSED_TIMEOUT,
        true,
        false,
        1,
    );
    let requests = gateway.stop();

    assert!(
        run.status.success(),
        "WAL replay must not fail the run\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    let first_candidate = requests
        .iter()
        .position(|request| request.path == "/v1/candidates")
        .expect("a candidate was submitted");
    let first_pull = requests
        .iter()
        .position(|request| request.path == "/v1/leases:pull")
        .expect("a lease was pulled");
    assert!(
        first_candidate < first_pull,
        "the WAL candidate must be replayed before new work is pulled"
    );

    let candidates = by_path(&requests, "/v1/candidates");
    assert_eq!(candidates.len(), 2, "replay plus the new lease candidate");
    let replayed: Value =
        serde_json::from_slice(&candidates[0].body).expect("replayed candidate JSON");
    assert_eq!(replayed["lease_id"], "lease-from-crash");
    assert_eq!(replayed["nonce"], 3);
    assert_eq!(replayed["score"], 777);
    assert!(
        wal.pending().expect("read WAL").is_empty(),
        "the delivered candidate is cleared from the WAL"
    );

    let metrics: Value = run
        .stdout
        .lines()
        .find(|line| line.contains("\"submitted\""))
        .map(|line| serde_json::from_str(line).expect("metrics are JSON"))
        .expect("no metrics line in stdout");
    assert_eq!(metrics["candidates"].as_u64(), Some(1));
    assert_eq!(metrics["submitted"].as_u64(), Some(1));
}

fn crashed_candidate() -> CandidateRequest {
    CandidateRequest {
        lease_id: "lease-from-crash".to_string(),
        worker_id: WORKER_ID.to_string(),
        nonce: 3,
        score: 777,
        payload_hash: "42".repeat(32),
        nonce_hex: None,
        child_ann_hash: None,
    }
}

fn seed_pending(state_dir: &Path) -> PendingCandidates {
    let wal = PendingCandidates::open(state_dir).expect("open WAL");
    wal.record(&crashed_candidate()).expect("seed WAL");
    wal
}

#[test]
fn duplicate_replay_clears_the_pending_candidate() {
    let gateway = MockGateway::start_with_candidate_replies(
        demo_lease(),
        vec![(
            "200 OK",
            json!({
                "candidate_id": "c_duplicate",
                "status": "rejected",
                "reason": "duplicate_candidate",
            }),
        )],
    );
    let state_dir = tempfile::tempdir().expect("state dir");
    let wal = seed_pending(state_dir.path());

    let run = run_miner_with(
        &gateway.url(),
        state_dir.path(),
        FAIL_CLOSED_TIMEOUT,
        true,
        false,
        1,
    );
    let requests = gateway.stop();

    assert!(
        run.status.success(),
        "a duplicate verdict is terminal success\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        wal.pending().expect("read WAL").is_empty(),
        "the duplicate candidate is cleared from the WAL"
    );
    let retry: Value = run
        .stdout
        .lines()
        .find(|line| line.contains("\"pending_retry\""))
        .map(|line| serde_json::from_str(line).expect("retry summary is JSON"))
        .expect("no pending_retry event");
    assert_eq!(retry["duplicate"].as_u64(), Some(1));
    assert_eq!(retry["retained"].as_u64(), Some(0));
    assert_eq!(count_path(&requests, "/v1/candidates"), 2);
}

#[test]
fn pending_replay_reregisters_after_a_401() {
    let gateway = MockGateway::start_with_candidate_replies(
        demo_lease(),
        vec![
            ("401 Unauthorized", json!({"error": "unauthorized"})),
            (
                "200 OK",
                json!({"candidate_id": "c_retry", "status": "accepted"}),
            ),
        ],
    );
    let state_dir = tempfile::tempdir().expect("state dir");
    let wal = seed_pending(state_dir.path());

    let run = run_miner_with(
        &gateway.url(),
        state_dir.path(),
        FAIL_CLOSED_TIMEOUT,
        true,
        false,
        1,
    );
    let requests = gateway.stop();

    assert!(
        run.status.success(),
        "the replayed candidate succeeds after re-registration\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(
        count_path(&requests, "/v1/workers/register"),
        2,
        "the initial registration plus one after the 401"
    );
    assert_eq!(
        count_path(&requests, "/v1/candidates"),
        3,
        "WAL replay (401), replayed retry, then the new lease candidate"
    );
    assert!(
        wal.pending().expect("read WAL").is_empty(),
        "the accepted replay is cleared from the WAL"
    );
    let retry: Value = run
        .stdout
        .lines()
        .find(|line| line.contains("\"pending_retry\""))
        .map(|line| serde_json::from_str(line).expect("retry summary is JSON"))
        .expect("no pending_retry event");
    assert_eq!(retry["accepted"].as_u64(), Some(1));
    assert_eq!(retry["retained"].as_u64(), Some(0));
}

#[test]
fn falls_back_to_http_when_the_websocket_is_unreachable() {
    let gateway = MockGateway::start(demo_lease());
    let state_dir = tempfile::tempdir().expect("state dir");
    let run = run_miner_with(
        &gateway.url(),
        state_dir.path(),
        FAIL_CLOSED_TIMEOUT,
        true,
        true,
        1,
    );
    let requests = gateway.stop();

    assert!(
        run.status.success(),
        "HTTP fallback must complete the cycle\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stderr.contains("falling back to HTTP"),
        "expected one fallback warning\nstderr:\n{}",
        run.stderr
    );
    assert!(
        run.stderr.matches("falling back to HTTP").count() == 1,
        "the fallback warning must be logged exactly once\nstderr:\n{}",
        run.stderr
    );
    let attempted_ws = requests.iter().any(|request| request.path == "/ws/miner");
    assert!(attempted_ws, "the miner must try the WS path first");
    assert_eq!(
        count_path(&requests, "/v1/leases:pull"),
        1,
        "the lease is pulled over HTTP after the WS failure"
    );
    assert_eq!(
        count_path(&requests, "/v1/candidates"),
        1,
        "the candidate is submitted over HTTP"
    );
    let metrics: Value = run
        .stdout
        .lines()
        .find(|line| line.contains("\"submitted\""))
        .map(|line| serde_json::from_str(line).expect("metrics are JSON"))
        .expect("no metrics line in stdout");
    assert_eq!(metrics["accepted"].as_u64(), Some(1));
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
        let is_release =
            request.path.starts_with("/v1/leases/") && request.path.ends_with("/release");
        assert!(
            matches!(
                request.path.as_str(),
                "/v1/workers/register" | "/v1/leases:pull" | "/v1/candidates"
            ) || is_release,
            "unexpected request to {}",
            request.path
        );
    }
    assert_eq!(count_path(&requests, "/v1/workers/register"), 1);
    assert_eq!(
        release_count(&requests),
        1,
        "a completed scan releases the lease exactly once"
    );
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

/// A completed scan that finds no admissible nonce is a successful cycle.
#[test]
fn no_admissible_scan_exits_zero() {
    let nonce = lease_nonce();
    let gateway = MockGateway::start(no_admissible_lease(&nonce));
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
        "no admissible candidate must still exit 0\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stdout.contains("\"status\":\"no_admissible\""),
        "expected a no_admissible status line:\n{}",
        run.stdout
    );
    assert_eq!(
        count_path(&requests, "/v1/candidates"),
        0,
        "no candidate is submitted below the floor"
    );
    assert_eq!(
        release_count(&requests),
        1,
        "a lease with no admissible candidate is released exactly once"
    );
    let metrics: Value = run
        .stdout
        .lines()
        .find(|line| line.contains("\"submitted\""))
        .map(|line| serde_json::from_str(line).expect("metrics are JSON"))
        .expect("no metrics line in stdout");
    assert_eq!(metrics["candidates"].as_u64(), Some(0));
    assert_eq!(metrics["submitted"].as_u64(), Some(0));
}

/// Two real engines must produce the exact same deterministic candidate as
/// one worker. Ignored by default: each engine reserves a 512 MiB pool.
#[test]
#[ignore = "allocates two 512 MiB bpp9000 engines; run with --ignored on a 2 GiB+ host"]
fn two_workers_produce_the_same_candidate() {
    let nonce = lease_nonce();
    let gateway = MockGateway::start(task_lease(&nonce));
    let state_dir = tempfile::tempdir().expect("state dir");
    let run = run_miner_with(
        &gateway.url(),
        state_dir.path(),
        WALK_TIMEOUT,
        false,
        false,
        2,
    );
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
    let candidates = by_path(&requests, "/v1/candidates");
    assert_eq!(candidates.len(), 1, "exactly one best candidate submitted");
    let candidate: Value = serde_json::from_slice(&candidates[0].body).expect("candidate is JSON");
    assert_eq!(candidate["score"].as_u64(), Some(6534));
    assert_eq!(candidate["child_ann_hash"].as_str(), Some("12b72029"));
    assert_eq!(candidate["nonce_hex"].as_str(), Some(nonce.as_str()));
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
    assert_eq!(
        release_count(&requests),
        1,
        "a not_configured lease is released instead of being held until its TTL"
    );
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

fn release_count(requests: &[Recorded]) -> usize {
    requests
        .iter()
        .filter(|request| {
            request.path.starts_with("/v1/leases/") && request.path.ends_with("/release")
        })
        .count()
}

fn find_event(stdout: &str, event: &str) -> Option<Value> {
    stdout.lines().find_map(|line| {
        let value: Value = serde_json::from_str(line).ok()?;
        (value["event"] == event).then_some(value)
    })
}

/// A parent lease with no candidate that can beat it must stop at the
/// configured fraction, report the per-attempt metrics and release once.
#[test]
fn parent_lease_exits_early_and_releases_once() {
    let gateway = MockGateway::start(parent_probe_lease(plan("tune", 3, false), 2));
    let state_dir = tempfile::tempdir().expect("state dir");
    let run = run_miner_with_env(
        &gateway.url(),
        state_dir.path(),
        WALK_TIMEOUT,
        false,
        false,
        1,
        &[("GLYPH_POOL_EARLY_EXIT_FRACTION", "0.5")],
    );
    let requests = gateway.stop();

    assert!(
        !run.timed_out,
        "miner exceeded {WALK_TIMEOUT:?}\nstderr:\n{}",
        run.stderr
    );
    assert!(
        run.status.success(),
        "an early abort is a normal cycle\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(
        release_count(&requests),
        1,
        "the aborted lease is released exactly once"
    );
    let attempt = find_event(&run.stdout, "lease_attempt")
        .unwrap_or_else(|| panic!("no lease_attempt event:\n{}", run.stdout));
    assert_eq!(attempt["phase"], "tune");
    assert_eq!(attempt["arm_l"].as_u64(), Some(2));
    assert_eq!(attempt["arm_k"].as_u64(), Some(0));
    assert_eq!(attempt["exit"], "early_exit");
    assert_eq!(attempt["walks"].as_u64(), Some(1), "{attempt}");
    assert_eq!(attempt["remaining"].as_u64(), Some(1), "{attempt}");
    assert!(attempt["best_error"].is_u64(), "{attempt}");
}

/// A reroot lease only probes: one nonce, then release, leaving the remaining
/// range to the pool's next task.
#[test]
fn reroot_probe_releases_without_stale_work() {
    let gateway = MockGateway::start(parent_probe_lease(plan("reroot", 6, true), 4));
    let state_dir = tempfile::tempdir().expect("state dir");
    let run = run_miner_with_env(
        &gateway.url(),
        state_dir.path(),
        WALK_TIMEOUT,
        false,
        false,
        1,
        &[
            ("GLYPH_POOL_EARLY_EXIT_FRACTION", "0.9"),
            ("GLYPH_POOL_REROOT_PROBE", "1"),
        ],
    );
    let requests = gateway.stop();

    assert!(
        !run.timed_out,
        "miner exceeded {WALK_TIMEOUT:?}\nstderr:\n{}",
        run.stderr
    );
    assert!(
        run.status.success(),
        "a failed reroot probe is a normal cycle\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(release_count(&requests), 1, "reroot releases exactly once");
    let attempt = find_event(&run.stdout, "lease_attempt")
        .unwrap_or_else(|| panic!("no lease_attempt event:\n{}", run.stdout));
    assert_eq!(attempt["phase"], "reroot");
    assert_eq!(attempt["reroot"], true);
    assert_eq!(attempt["exit"], "reroot_probe");
    assert_eq!(attempt["walks"].as_u64(), Some(1), "{attempt}");
    assert_eq!(attempt["remaining"].as_u64(), Some(3), "{attempt}");
}

/// A submission error is not a reason to hold the lease: every terminal path
/// releases, and `--once` reports the work failure.
#[test]
fn submission_error_still_releases_the_lease() {
    let gateway = MockGateway::start_with_candidate_replies(
        demo_lease(),
        vec![
            ("500 Internal Server Error", json!({"error": "boom"})),
            ("500 Internal Server Error", json!({"error": "boom"})),
            ("500 Internal Server Error", json!({"error": "boom"})),
        ],
    );
    let state_dir = tempfile::tempdir().expect("state dir");
    let run = run_miner_with_env(
        &gateway.url(),
        state_dir.path(),
        FAIL_CLOSED_TIMEOUT,
        true,
        false,
        1,
        &[],
    );
    let requests = gateway.stop();

    assert!(
        !run.timed_out,
        "miner exceeded {FAIL_CLOSED_TIMEOUT:?}\nstderr:\n{}",
        run.stderr
    );
    assert!(
        !run.status.success(),
        "a failed submission is a work failure\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(
        release_count(&requests),
        1,
        "the lease is released even when submission fails"
    );
    assert_eq!(
        count_path(&requests, "/v1/candidates"),
        3,
        "the retrying submission still made three attempts"
    );
}
