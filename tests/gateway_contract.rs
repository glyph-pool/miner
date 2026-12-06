//! Contract test against a tiny in-process HTTP gateway.
//!
//! This pins the JSON shapes documented in README.md: registration, lease pull
//! (including 204), and candidate submission.

use glyph_pool_miner::api::{
    Api, CandidateRequest, PullResult, RegisterCapabilities, SubmitOutcome,
};
use glyph_pool_miner::score::demo_payload_hash;
use serde_json::Value;
use std::collections::HashMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn read_request(stream: &mut TcpStream) -> (String, HashMap<String, String>, Vec<u8>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0, "connection closed before headers");
        buf.extend_from_slice(&chunk[..read]);
    };

    let headers_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = headers_text.split("\r\n");
    let request_line = lines.next().unwrap().to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let content_length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);

    let body_start = header_end + 4;
    while buf.len() < body_start + content_length {
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0, "connection closed before body");
        buf.extend_from_slice(&chunk[..read]);
    }
    (
        request_line,
        headers,
        buf[body_start..body_start + content_length].to_vec(),
    )
}

async fn respond(stream: &mut TcpStream, status: &str, body: Option<&str>) {
    let body = body.unwrap_or("");
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
}

#[tokio::test]
async fn registers_pulls_and_submits_against_documented_contract() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        // 1. Registration.
        let (mut stream, _) = listener.accept().await.unwrap();
        let (request_line, headers, body) = read_request(&mut stream).await;
        assert!(request_line.starts_with("POST /v1/workers/register "));
        assert_eq!(
            headers.get("content-type").map(String::as_str),
            Some("application/json")
        );
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["name"], "rig-1");
        assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(json["device_mode"], "cpu");
        assert_eq!(json["cpu_threads"], 8);
        assert_eq!(json["gpu_count"], 0);
        assert_eq!(json["engine"], "bpp9000");
        assert_eq!(json["variant"], "avx2");
        respond(
            &mut stream,
            "200 OK",
            Some(r#"{"worker_id":"w_1","token":"test-token"}"#),
        )
        .await;

        // 2. Lease pull.
        let (mut stream, _) = listener.accept().await.unwrap();
        let (request_line, headers, body) = read_request(&mut stream).await;
        assert!(request_line.starts_with("POST /v1/leases:pull "));
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer test-token")
        );
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["worker_id"], "w_1");
        assert_eq!(json["max_leases"], 1);
        assert!(json.get("threads").is_none());
        assert!(json.get("want").is_none());
        respond(
            &mut stream,
            "200 OK",
            Some(
                r#"{"lease":{"lease_id":"lease-1","identity":"ID-1","epoch":228,"anchor_tick":1000,"nonce_start":5,"nonce_count":2,"task_hash":"abc123","expires_at_tick":1010}}"#,
            ),
        )
        .await;

        // 3. Candidate submission.
        let (mut stream, _) = listener.accept().await.unwrap();
        let (request_line, headers, body) = read_request(&mut stream).await;
        assert!(request_line.starts_with("POST /v1/candidates "));
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer test-token")
        );
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["lease_id"], "lease-1");
        assert_eq!(json["worker_id"], "w_1");
        assert_eq!(json["nonce"], 5);
        assert!(
            json["score"].is_u64(),
            "candidate score must be a JSON integer: {json}"
        );
        let score = json["score"].as_u64().unwrap();
        assert!((1..=1_000_000).contains(&score));
        assert_eq!(json["payload_hash"], demo_payload_hash("lease-1", 5));
        assert!(json.get("task_hash").is_none());
        respond(
            &mut stream,
            "200 OK",
            Some(r#"{"candidate_id":"c_1","status":"accepted"}"#),
        )
        .await;

        // 4. Empty pull returns 204 No Content.
        let (mut stream, _) = listener.accept().await.unwrap();
        let (request_line, _, _) = read_request(&mut stream).await;
        assert!(request_line.starts_with("POST /v1/leases:pull "));
        respond(&mut stream, "204 No Content", None).await;
    });

    let api = Api::new(format!("http://{address}")).unwrap();

    let registration = api
        .register(
            "rig-1",
            RegisterCapabilities {
                device_mode: "cpu",
                cpu_threads: 8,
                gpu_count: 0,
                engine: "bpp9000",
                variant: "avx2",
            },
        )
        .await
        .unwrap();
    assert_eq!(registration.worker_id, "w_1");
    assert_eq!(registration.token, "test-token");

    let pulled = api.pull("test-token", "w_1", 1).await.unwrap();
    let lease = match pulled {
        PullResult::Lease(lease) => lease,
        other => panic!("expected a lease, got {other:?}"),
    };
    assert_eq!(lease.lease_id, "lease-1");
    assert_eq!(lease.identity, "ID-1");
    assert_eq!(lease.anchor_tick, 1000);
    assert_eq!(lease.nonce_start, 5);
    assert_eq!(lease.nonce_count, 2);
    assert_eq!(lease.epoch, 228);

    let candidate = CandidateRequest {
        lease_id: lease.lease_id.clone(),
        worker_id: "w_1".to_string(),
        nonce: lease.nonce_start,
        score: glyph_pool_miner::score::demo_score(
            &lease.lease_id,
            lease.nonce_start,
            &lease.task_hash,
        ),
        payload_hash: demo_payload_hash(&lease.lease_id, lease.nonce_start),
        nonce_hex: None,
        child_ann_hash: None,
    };
    let outcome = api
        .submit_candidate("test-token", &candidate)
        .await
        .unwrap();
    assert_eq!(outcome, SubmitOutcome::Accepted);

    assert_eq!(
        api.pull("test-token", "w_1", 1).await.unwrap(),
        PullResult::NoLease
    );

    server.await.unwrap();
}
