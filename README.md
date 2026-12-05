# abysspool-miner

Worker client scaffold for the AbyssPool Qubic mining pool. It registers with a
pool gateway, pulls leases, derives a placeholder score for each nonce in the
leased range, and submits candidates.

> **Not a real miner.** The score function is `demo_score`: a deterministic
> SHA-256 hash of `lease_id|nonce|task_hash` mapped into `[0, 1)`. The bpp9000
> scorer and its FFI are **not implemented**. This client produces meaningless
> scores and must not be pointed at a production pool for rewards, or used to
> claim shares/seats. It exists to exercise the worker protocol end to end.

## Build

```sh
cargo build --release
# binary: target/release/abysspool-miner
```

Requires Rust 1.85+ (edition 2024). TLS is rustls; no OpenSSL needed.

## Run

Against a local platform gateway:

```sh
./target/release/abysspool-miner \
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
| `--gateway URL` | `ABYSSPOOL_GATEWAY` | `https://pool.glyphq.org/api` | Gateway base URL |
| `--name NAME` | — | `$HOSTNAME` | Worker name sent at registration |
| `--threads N` | — | `1` | Requested thread count sent in `want`/`threads`; demo submissions are sequential |
| `--once` | — | off | One lease cycle, then exit |

| Env | Meaning |
|---|---|
| `ABYSSPOOL_GATEWAY` | Gateway base URL (same as `--gateway`) |
| `ABYSSPOOL_TOKEN` | Bearer token; overrides the stored token and is not written to disk |
| `ABYSSPOOL_WORKER_ID` | Worker id override; requested at registration when no token exists |
| `ABYSSPOOL_STATE_DIR` | State directory override (default `$XDG_CONFIG_HOME/abysspool`, else `~/.config/abysspool`) |
| `RUST_LOG` | Tracing filter (default `info`); logs go to stderr |

### Credentials

On first start, with no token, the client calls
`POST /v1/workers/register` and stores `{worker_id, token, gateway}` at:

```
$ABYSSPOOL_STATE_DIR/miner.json
$XDG_CONFIG_HOME/abysspool/miner.json
$HOME/.config/abysspool/miner.json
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

An optional `worker_id` field is sent when `ABYSSPOOL_WORKER_ID` (or a stored
id) is present.

### Pull leases

```sh
curl -sS -X POST http://127.0.0.1:8080/v1/leases:pull \
  -H 'authorization: Bearer wt_secret' \
  -H 'content-type: application/json' \
  -d '{"threads":1,"want":1}'
# => 204 (no work)
# => 200 {"leases":[{"lease_id":"l_1","task_hash":"<hex>","nonce_count":8,"epoch":228,"tick":1000}]}
```

A single lease object or `{"lease": {...}}` is also accepted, but the canonical
shape is `{"leases":[...]}`. `nonce_count` defaults to `1`; the client caps it at
1024 per lease. `epoch`/`tick` are echoed into metrics.

### Submit candidate

```sh
curl -sS -X POST http://127.0.0.1:8080/v1/candidates \
  -H 'authorization: Bearer wt_secret' \
  -H 'content-type: application/json' \
  -d '{"lease_id":"l_1","nonce":0,"score":0.42,"task_hash":"<hex>"}'
# => 200 {"accepted":true}
# => 200 {"accepted":false,"reason":"bar_not_met"}
```

`{"status":"accepted"}` / `{"status":false}` are also understood. An empty `2xx`
body counts as accepted.

### Score

```
demo_score(lease_id, nonce, task_hash) =
    u64be(sha256("lease_id|nonce|task_hash")[0..8]) >> 11
    / 2^53
```

Deterministic, finite, and in `[0, 1)`. Again: this is **not** bpp9000.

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

`/etc/systemd/system/abysspool-miner.service`:

```ini
[Unit]
Description=AbyssPool worker (demo scorer)
After=network-online.target
Wants=network-online.target

[Service]
User=abysspool
Group=abysspool
StateDirectory=abysspool
Environment=ABYSSPOOL_STATE_DIR=/var/lib/abysspool
Environment=ABYSSPOOL_GATEWAY=https://pool.example.org/api
Environment=RUST_LOG=info
ExecStart=/usr/local/bin/abysspool-miner --name %H --threads 4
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
putting it on the command line. `StateDirectory=` creates `/var/lib/abysspool`
with the service user as owner.

## Security

- The bearer token grants access to the worker's lease and submit endpoints.
  Treat it like a password. It is stored `0600` and never logged; do not commit
  it, paste it in tickets, or put it in `ExecStart`.
- Prefer `ABYSSPOOL_TOKEN` from the environment/credential store for ephemeral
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
