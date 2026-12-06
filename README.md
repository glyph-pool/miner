# glyph-pool-miner

Worker client for the Glyph Pool Qubic mining pool. It registers with a pool
gateway, pulls leases, runs the bpp9000 walk through a native kernel, and submits
candidates.

The scorer is a C++20 library (`native/`) built from Rust with `cc`: a scalar
oracle plus an AVX2 tick kernel with runtime dispatch. There is no AVX-512 or
GPU engine in this milestone, and none is advertised on the CLI. It implements
the reference walk (root ANN derivation, mutation seeds, 1000 steps,
explore/exploit, rollback, `advanceShift`, parent-beats-parent gate) at the
production parameters (`P=1024`, `T=8928`, `W=8760`, shift cap 168). The
`random2` pool and the K12 permutation are the only vendored upstream pieces;
see `native/NOTICE.md`.

Without `--demo`, a lease that carries no task data is reported as
`not_configured`; no score is invented.

## Build

```sh
cargo build --release
# binary: target/release/glyph-pool-miner
```

Requires Rust 1.85+ (edition 2024) and a C++20 compiler (`c++`/`g++` on PATH).
The native library links the host C++ runtime; no external service or GPU
runtime is needed. TLS is rustls; no OpenSSL needed.

The scorer keeps one immutable 512 MiB `random2` pool per mining seed, shared
read-only by every engine scoring that seed. `--threads N` runs N nonce-walk
workers; each additional worker only adds its networks, targets and AVX scratch,
budgeted at ~64 MiB. `--threads` defaults to physical cores minus one (at least
1) when CPU mining is enabled. The miner refuses a worker count it cannot fit:
before allocating anything it requires `512 MiB + N * 64 MiB + 512 MiB` of
available memory (`MemAvailable`, further clamped by the cgroup limit when
readable) and exits with a clear error otherwise. On a platform where neither
source is readable, only `--threads 1` is accepted. `--threads` has no effect on
`--demo`, whose SHA-256 scorer is cheap and submits sequentially.

`--threads 2` therefore really walks two nonces at a time. CPU-only mining
selects the widest exact vector kernel the host supports (AVX-512, then AVX2,
then scalar). With GPUs in the plan the range is split by probable throughput,
so `--device both` does not leave the GPUs idle behind an even CPU share. The best admissible candidate is chosen deterministically by `(highest
shift, lowest error, lowest offset)`. The first engine build per lease reports the worker
count and pool size on stderr.

### CUDA (opt-in, `--features cuda`)

```sh
cargo build --release --features cuda
```

The build compiles the bpp9000 walk kernel to PTX with `nvcc -ptx` (compute_52
and compute_86 by default; `GLYPH_CUDA_ARCHS=75,86` overrides it) and embeds
it. The host resolves the CUDA driver API at runtime (`libcuda.so.1` on Linux,
`nvcuda.dll` on Windows), so the binary has no CUDA link dependency and starts,
mines and reports normally on hosts without any NVIDIA software. The CUDA
toolkit is needed to build, not to run: point `GLYPH_CUDA_NVCC` at `nvcc`, or
set `CUDA_PATH`/`CUDA_HOME`, or put `nvcc` on `PATH`.

Build with a toolkit **no newer than the oldest driver you support**: the driver
JITs the embedded PTX and rejects a newer PTX ISA (CUDA error 222). A HiveOS
rig on driver 550.xx therefore needs CUDA 12.4 or older to build; the binary
then runs on that driver and newer ones.

Device selection:

- `--device auto` (default): `both` when a usable GPU is present, otherwise CPU,
  with the reason reported in the startup `devices` event.
- `--device cpu|gpu|both`: explicit. `gpu`/`both` fail with an actionable error
  when CUDA is unusable; they never silently downgrade to CPU.
- `--gpu <index>`: repeatable; defaults to every device.

The lease nonce range is split across CPU workers and the selected GPUs. Each
GPU walks its share in one kernel launch (one block per nonce, 512 threads per
block, bit-exact integer arithmetic). A GPU-produced candidate is submitted only
after the scalar oracle reproduces its score, shift and full ANN; a mismatch
aborts the lease instead of submitting. Scan progress events report the device
(`cpu`/`gpu`), worker index, offset, walks and walks/s.

Parity and throughput tools (built only with `--features cuda`; any score,
shift or ANN mismatch exits non-zero):

```sh
# Replay golden vectors and compare with the CSV expectations, plus the scalar
# oracle for the first rows/chains. Batched per kernel launch.
cargo run --release --features cuda -- gpu-bench \
  --testdata ../research/src/core/test/data --all --oracle 2

# Synthetic canonical walks across all GPUs.
cargo run --release --features cuda -- gpu-bench \
  --testdata ../research/src/core/test/data --rows 1 --oracle 0 \
  --walks 512 --rounds 2 --gpus all

# Explicit nonces on one device (compared with the scalar oracle by default).
cargo run --release --features cuda -- gpu-search \
  --seed <hex> --pubkey <hex> --nonce <hex> --gpu 0

# Scan lease exports end to end on the GPU; admissible candidates are verified
# against the scalar oracle before they are reported. --lease is repeatable.
cargo run --release --features cuda -- gpu-search \
  --lease scan_input.json --gpu 0 --verify-samples 0
```

`scripts/gpu-test.sh` runs the parity tests and skips cleanly when `nvcc` or a
visible GPU is absent, so CPU-only CI stays green.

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
polls again immediately (100 ms pacing). A `--once` run exits `0` for "no lease"
and for a completed scan that produced no admissible candidate; it exits
non-zero for unusable task data (`not_configured`), transport or engine work
failures, and an undeliverable candidate replayed from the WAL.

### Terminal console

When worker mode runs on an interactive terminal it opens a Ratatui console:
lease and scan telemetry on the left, the real 1024-neuron ANN in the center,
and the recent activity feed on the right. `--tui` forces it and `--no-tui`
keeps headless JSON for HiveOS, CI, or pipes. The console is never used for a
subcommand. In console mode tracing goes to `GLYPH_POOL_LOG_FILE`
(default `/tmp/glyph-pool-miner.log`), not stderr. Press `q` or Ctrl-C to exit;
the terminal is restored before the process exits.

### Transport

Registration always uses HTTP. Lease pulls and candidate submissions use the
authenticated WebSocket first by default:

```
https://pool.glyphq.org/api  ->  wss://pool.glyphq.org/api/ws/miner
```

If the WSS handshake (bounded at 10 s) or a WebSocket request fails, the miner
logs exactly one `websocket transport failed; falling back to HTTP for this
process` warning and serves that process's remaining pulls and submissions over
HTTP. It does not retry WebSocket until restart. `--websocket=false` selects
HTTP immediately.
Falling back after a partially delivered candidate is safe: the WAL is replayed
and the gateway's `duplicate_candidate` reply is treated as delivered.

Add `--demo` to run the old SHA-256 demo scorer against the protocol:

```sh
./target/release/glyph-pool-miner --gateway http://127.0.0.1:8080 --demo --once
```

Without task data in the lease the client prints one line and submits nothing:

```json
{"status":"not_configured","lease_id":"l_1","reason":"lease carries no task data (mining_seed, public_key, nonce, targets)"}
```

| Flag | Env | Default | Meaning |
|---|---|---|---|
| `--gateway URL` | `GLYPH_POOL_GATEWAY` | `https://pool.glyphq.org/api` | Gateway base URL |
| `--name NAME` | — | `$HOSTNAME` | Worker name sent at registration |
| `--threads N` | — | physical cores - 1 | Live nonce-walk workers; shared seed pool plus ~64 MiB each, rejected when memory is insufficient |
| `--once` | — | off | One lease cycle, then exit |
| `--demo` | — | off | Use the SHA-256 demo scorer instead of the bpp9000 kernel |
| `--tui` | — | auto on a TTY | Force the terminal console |
| `--no-tui` | — | off | Force headless JSON (HiveOS/CI) |

| Env | Meaning |
|---|---|
| `GLYPH_POOL_GATEWAY` | Gateway base URL (same as `--gateway`) |
| `GLYPH_POOL_TOKEN` | Bearer token; overrides the stored token and is not written to disk. Requires `GLYPH_POOL_WORKER_ID` when no state file exists |
| `GLYPH_POOL_WORKER_ID` | Worker id override; used in lease/candidate requests and persisted with a new token |
| `GLYPH_POOL_STATE_DIR` | State directory override (default `$XDG_CONFIG_HOME/glyph-pool`, else `~/.config/glyph-pool`) |
| `RUST_LOG` | Tracing filter (default `info`); logs go to stderr or the TUI log file |
| `GLYPH_POOL_LOG_FILE` | TUI-mode tracing file (default `/tmp/glyph-pool-miner.log`) |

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

The same state directory holds `pending-candidates/` (`0700`, entries `0600`).
A candidate is written there, atomically, before its POST and removed only on
acceptance or a terminal rejection. On startup the miner replays every pending
entry once, before pulling new work, and treats the gateway's
`duplicate_candidate` answer as delivered. This makes a crash between scoring
and submission recoverable without inventing a second candidate id; the
gateway stays idempotent on `(lease_id, nonce)`.

## Gateway contract (v1 demo)

All bodies are JSON. `Authorization: Bearer <token>` is required on everything
except registration.

### Register

```sh
curl -sS -X POST http://127.0.0.1:8080/v1/workers/register \
  -H 'content-type: application/json' \
  -d '{"name":"demo-rig","version":"0.1.0","device_mode":"both","cpu_threads":8,"gpu_count":1,"engine":"bpp9000","variant":"cuda"}'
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
capped at 1024. `epoch` and `anchor_tick` are echoed into metrics.

A lease may carry the task payload the kernel needs:

```json
"task": {
  "mining_seed": "<64 hex>",
  "public_key": "<64 hex>",
  "nonce": "<64 hex>",
  "anchor": "<64 hex, optional>",
  "targets": "<8928 bytes as hex>",
  "shift_limit": 168
}
```

`mining_seed` must match the epoch, `nonce` must be canonical (algo 1, L 1-10,
mode 2), and `targets` must hold at least 8928 samples. An ant-child lease also
needs a parent network, which the current schema does not carry; those leases
report `not_configured` rather than guess.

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

The bpp9000 walk is defined by the reference `score_bpp9000.h`: a 1024-neuron
ternary network, three neighbours per neuron, a 27-entry LUT per neuron, and
1000 mutation steps of `L` wiring changes, exploring for `K` steps and then
exploiting, with one-step rollback. `advanceShift` slides the graded 8760-hour
frame while the error stays at or below 3504, up to shift 168. A submitted
candidate carries `score = error` (a JSON integer) and
`payload_hash = hex(K12(best_ANN))`.

With `--demo`, the client instead uses:

```
demo_score(lease_id, nonce, task_hash) =
    u64be(sha256("lease_id|nonce|task_hash")[0..8]) % 1_000_000 + 1
```

That is deterministic placeholder data for the protocol only, never bpp9000.

## Reference vectors

`selfcheck` replays the upstream golden CSVs and fails on any mismatch:

```sh
# one standalone row (default)
./target/release/glyph-pool-miner selfcheck

# every standalone row, one engine
./target/release/glyph-pool-miner selfcheck --all --engine scalar

# one ant chain, every depth, including the child ANN digest
./target/release/glyph-pool-miner selfcheck \
  --vectors ../research/src/core/test/data/gt_ant_production.csv --chain 11 --engine avx2
```

Pass `--testdata DIR` (or `GLYPH_POOL_TESTDATA`) when the vectors are not in the
research tree. The Qiner copies of `gt_production.csv`/`gt_ant_production.csv`
predate the canonical nonce rules; the core test data (`shift`, `childAnnHash`,
canonical nonces) is the current vector set. Run the full corpus with:

```sh
./target/release/glyph-pool-miner selfcheck --all --rows 10000
./target/release/glyph-pool-miner selfcheck --all --rows 10000 \
  --vectors ../research/src/core/test/data/gt_ant_production.csv
```

Ant rows also gate on `childAnnHash`, the first four bytes of `K12(best_ANN)`
read as a little-endian `u32` (the CSV stores that value's hex). A walk that
reaches the right `(shift, error)` with different network bytes fails.

Every gate the kernel applies is a runtime parameter: `--advance-threshold`,
`--population`, `--solution-threshold` and `--shift-limit`. The defaults are the
reference production values (`3504`, `1024`, `4350`, `168`). The kernel refuses
to start when the population does not match its compiled layout or the
thresholds are inconsistent, rather than silently substituting a default. The
same values must arrive with a live lease (see the `task` object above).

Both commands hash the vector file and report coverage, duration and checksum:

```json
{"check":"selfcheck","dataset":"standalone","vectors_sha256":"...","rows":97,"checked":97,"mismatches":0,"ok":true,"wall_ms":...}
```

`bench` measures walks/sec, ns per neuron tick and peak RSS:

```sh
./target/release/glyph-pool-miner bench --engine both --walks 1 --row 0
```

It prints one JSON line per engine. None of these numbers is a promise: run it
on the target host. On the reference host (Ryzen 5 6600HS, Zen 3) the AVX2
gather kernel measured slower than the scalar oracle (14.1 s vs 11.3 s per
walk, 1275 vs 1017 ns/tick, ~531 MiB peak RSS for one engine), so `auto`
selects the scalar oracle; pass `--engine avx2` to exercise the vector kernel.

## Metrics

One JSON line per cycle is printed to stdout after the cycle:

```json
{"epoch":228,"tick":1000,"leases":1,"candidates":1,"submitted":1,"accepted":1,"rejected":0,"latency_ms":1180}
```

`candidates` counts admissible candidates the scan produced, `submitted` counts
candidate POST attempts, `accepted`/`rejected` count terminal gateway answers
(a `duplicate_candidate` replay counts as accepted), and `latency_ms` is the
wall time of the whole pull+score+submit cycle.

Long scans also print a progress line every 64 nonces (not per worker), so a
1024-nonce lease yields at most 16 of them:

```json
{"event":"scan_progress","lease_id":"l_1","offset":127,"workers":1,"walks":128,"best_shift":3,"best_error":4210,"elapsed_ms":1180,"walks_per_sec":108.47}
```

`offset` is the nonce just completed, `best_shift`/`best_error` are the best
walk seen so far (null before the first valid walk), and `walks_per_sec` is the
aggregate scan rate. A startup WAL replay prints one
`{"event":"pending_retry",...}` line. Per-lease outcomes (`no_admissible`,
`not_configured`) remain one-line JSON status objects. Operational logs
(registration, retries, shutdown) go to stderr; no Prometheus server is
started.

## systemd

`/etc/systemd/system/glyph-pool-miner.service`:

```ini
[Unit]
Description=Glyph Pool worker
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
- `--demo` submits placeholder scores; never give it production credentials.
- A lease task payload is public mining data, but the gateway bearer token is
  not.

## Tests

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

Coverage includes the canonical-nonce predicate, integer score serialization,
K12 root ANN digest vectors, config round-trip and file permissions, WAL
round-trip/clear/corruption handling, progress-event formatting, `--once` exit
classification, worker-memory preflight, request/response deserialization, and
an in-process mock gateway that pins the HTTP shapes above. The live-binary
suite also proves WAL replay happens before a lease pull, duplicate and `401`
replays are terminal, an unreachable WebSocket falls back to HTTP exactly once,
and a scan with no admissible nonce still exits `0`. `tests/golden.rs` replays
one standalone row and one ant chain depth against the reference CSVs (skipped
when the vectors are absent); `selfcheck` replays the full set.
