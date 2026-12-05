# glyph-pool-miner

Worker client scaffold for the Glyph Pool Qubic mining pool. It registers with a
pool gateway, pulls leases, derives a placeholder score for each nonce in the
leased range, and submits candidates.

> **Not a real miner.** The score function is `demo_score`: a deterministic
> SHA-256 hash of `lease_id|nonce|task_hash` mapped to an integer in
> `1..=1_000_000`. The bpp9000 scorer and its FFI are **not implemented**. This
> client produces meaningless scores and must not be pointed at a production
> pool for rewards, or used to claim shares/seats. It exists to exercise the
> worker protocol end to end.

## Build

```sh
cargo build --release
# binary: target/release/glyph-pool-miner
```

Requires Rust 1.85+ (edition 2024). TLS is rustls; no OpenSSL needed.

## Run

Against a local platform gateway:

```sh
./target/release/glyph-pool-miner \
  --gateway http://127.0.0.1:8080 \
  --name demo-rig \
  --threads 2 \
  --once
```

`--once` performs a single lease pull cycle and exits. Without it the client
polls: after `204 No Content` it backs off from 2 s up to 30 s, and on work it
polls again immediately (100 ms pacing).

| Flag | Env | Default | Meaning |
|---|---|---|---|
| `--gateway URL` | `GLYPH_POOL_GATEWAY` | `https://pool.glyphq.org/api` | Gateway base URL |
| `--name NAME` | — | `$HOSTNAME` | Worker name sent at registration |
| `--threads N` | — | `1` | Local worker parallelism hint; the demo currently submits nonces sequentially |
| `--once` | — | off | One lease cycle, then exit |

| Env | Meaning |
|---|---|
| `GLYPH_POOL_GATEWAY` | Gateway base URL (same as `--gateway`) |
| `GLYPH_POOL_TOKEN` | Bearer token; overrides the stored token and is not written to disk. Requires `GLYPH_POOL_WORKER_ID` when no state file exists |
| `GLYPH_POOL_WORKER_ID` | Worker id override; used in lease/candidate requests and persisted with a new token |
| `GLYPH_POOL_STATE_DIR` | State directory override (default `$XDG_CONFIG_HOME/glyph-pool`, else `~/.config/glyph-pool`) |
| `RUST_LOG` | Tracing filter (default `info`); logs go to stderr |

### Credentials

On first start, with no token, the client calls
`POST /v1/workers/register` and stores `{worker_id, token, gateway}` at:

```
$GLYPH_POOL_STATE_DIR/miner.json
$XDG_CONFIG_HOME/glyph-pool/miner.json
$HOME/.config/glyph-pool/miner.json
```

(whichever applies first). The parent directory is created `0700` and
`miner.json` is written `0600` via an atomic rename. Restarts reuse the stored
token. A `401` triggers exactly one re-registration and retry per cycle; `5xx`
and `429` responses retry with exponential backoff.

## Gateway contract (v1 demo)

All bodies are JSON. `Authorization: Bearer <token>` is required on everything
except registration.

### Register

```sh
curl -sS -X POST http://127.0.0.1:8080/v1/workers/register \
  -H 'content-type: application/json' \
  -d '{"name":"demo-rig","version":"0.1.0"}'
# => 200 {"worker_id":"w_1","token":"wt_secret"}
```

### Pull leases

```sh
curl -sS -X POST http://127.0.0.1:8080/v1/leases:pull \
  -H 'authorization: Bearer wt_secret' \
  -H 'content-type: application/json' \
  -d '{"worker_id":"w_1","max_leases":1}'
# => 204 (no work)
# => 200 {"lease":{"lease_id":"l_1","identity":"<60-char id>","epoch":228,"anchor_tick":1000,"nonce_start":0,"nonce_count":8,"task_hash":"<hex>","expires_at_tick":1010}}
```

The client requests one lease per cycle. `nonce_count` defaults to `1` and is
capped at 1024. Candidate nonces are `nonce_start + i` for
`i in 0..nonce_count`. `epoch` and `anchor_tick` are echoed into metrics.

### Submit candidate

```sh
curl -sS -X POST http://127.0.0.1:8080/v1/candidates \
  -H 'authorization: Bearer wt_secret' \
  -H 'content-type: application/json' \
  -d '{"lease_id":"l_1","worker_id":"w_1","nonce":0,"score":217500,"payload_hash":"<64 hex>"}'
# => 200 {"candidate_id":"c_1","status":"accepted","reason":null}
# => 200 {"candidate_id":"c_2","status":"rejected","reason":"bar_not_met"}
```

Accepted status words are `accepted`, `ok`, `committed`, `scored`, `queued`,
and `pending`; an empty `2xx` body also counts as accepted. The demo sends
`payload_hash = hex(sha256("lease_id|nonce"))`.

### Score

```
demo_score(lease_id, nonce, task_hash) =
    u64be(sha256("lease_id|nonce|task_hash")[0..8]) % 1_000_000 + 1
```

Deterministic and bounded to `1..=1_000_000` (serialized as a JSON integer).
The payload hash is likewise a placeholder. Again: this is **not** bpp9000.

## Metrics

One JSON line per cycle is printed to stdout:

```json
{"epoch":228,"tick":1000,"leases":1,"submitted":8,"accepted":8,"rejected":0,"latency_ms":37}
```

`submitted` counts candidate attempts, `accepted`/`rejected` count gateway
answers, and `latency_ms` is the wall time of the whole pull+submit cycle.
Operational logs (registration, retries, shutdown) go to stderr. No Prometheus
server is started.

## systemd

`/etc/systemd/system/glyph-pool-miner.service`:

```ini
[Unit]
Description=Glyph Pool worker (demo scorer)
After=network-online.target
Wants=network-online.target

[Service]
User=glyph-pool
Group=glyph-pool
StateDirectory=glyph-pool
Environment=GLYPH_POOL_STATE_DIR=/var/lib/glyph-pool
Environment=GLYPH_POOL_GATEWAY=https://pool.example.org/api
Environment=RUST_LOG=info
ExecStart=/usr/local/bin/glyph-pool-miner --name %H --threads 4
Restart=on-failure
RestartSec=5
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=read-only
PrivateTmp=true

[Install]
WantedBy=multi-user.target
```

Provision the token with `systemctl edit` or a credentials file rather than
putting it on the command line. `StateDirectory=` creates `/var/lib/glyph-pool`
with the service user as owner.

## Security

- The bearer token grants access to the worker's lease and submit endpoints.
  Treat it like a password. It is stored `0600` and never logged; do not commit
  it, paste it in tickets, or put it in `ExecStart`.
- Prefer `GLYPH_POOL_TOKEN` from the environment/credential store for ephemeral
  deployments; env tokens are not persisted.
- If a token leaks, revoke it at the gateway. Deleting `miner.json` forces a
  fresh registration on the next start.
- The demo client only wastes its own CPU and can submit junk candidates. Do not
  give it production credentials while `demo_score` is in place.

## Tests

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

Coverage includes deterministic/bounded scoring, config round-trip and file
permissions, request/response deserialization, and an in-process mock gateway
that pins the three HTTP shapes above. It does not prove scoring correctness,
because there is no real scorer yet.
