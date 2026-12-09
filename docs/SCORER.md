# scorer sidecar

The miner does not implement bpp9000 or any scoring arithmetic in TypeScript. It spawns the
native `glyph-scorer` binary as a stdio sidecar, performs framing and request correlation,
and treats the pool as the authority for credit. The sidecar is the only process that
scores, validates nonces, or interprets ANN task data. It is CPU-only: no network, no task
download, no credentials.

Canonical field names and the full schema live in `scorer/docs/SIDECAR.md` and
`scorer/docs/INTERFACE.md`. This document fixes the miner-side lifecycle and failure
behavior.

## Discovery and verification

Resolution order for the binary is the same as every other setting: CLI `--scorer`, then
`GLYPH_SCORER_PATH`, then `scorer_path` in `config.toml`, then `glyph-scorer` on `PATH`.
A value containing `/` is used as a path; a bare name is resolved with Bun's `which`
semantics. The resolved path is logged at debug level, never inferred from the current
directory.

At every spawn, before the protocol handshake:

1. Check the file exists, is executable, and is a regular file (no directory, socket, or
   shell wrapper invoked through `sh -c`). Spawn the binary directly with `Bun.spawn` and
   `stdin`/`stdout` pipes; stderr is captured separately.
2. Run `glyph-scorer --version` with a 2 s timeout. It must exit `0` and write exactly one
   stdout line:

   ```text
   glyph-scorer <semver>+g<git12>
   ```

   For example `glyph-scorer 0.3.1+g9f2c1a0b7d4e`. Parse the semver and the 12-hex-digit
   git suffix. A missing, malformed, or non-zero `--version` result is
   `scorer.version_unreadable`; mining does not start. `welcome.scorer_version` carries
   only `<semver>+g<git12>` without the executable name. The version is the build identity,
   not the sidecar protocol version (`schema` is the protocol version and is `1`).
3. If `scorer_sha256` is configured, hash the file at the resolved path with SHA-256 and
   compare it to the 64-hex value. Mismatch is `scorer.hash_mismatch` and is fatal for
   mining; the miner does not fall back to another copy. If no hash is configured, record
   the computed hash in the debug log and Settings, so operators can pin it later.
4. Spawn `glyph-scorer score --stdio`. `serve` is the HTTP mode and `healthcheck` is a
   one-shot check; neither is used by the TUI.

The version and hash are displayed in Settings along with the running pid and start time.
Re-verify version and hash on every respawn; an upgraded binary on disk during a session is
picked up only after a restart.

## Framing and handshake

- stdout is a stream of frames only. Each frame is a 4-byte little-endian `uint32` payload
  length followed by one MessagePack map. There are no newline delimiters, no NDJSON, and
  no concatenated maps. The maximum frame is 8 MiB (8 388 608 bytes); a larger length
  prefix is a fatal framing error. The sidecar buffers one full frame before decoding and
  writes each response frame atomically.
- stderr carries human-readable or structured logs only. The miner drains it continuously
  into a bounded ring buffer (256 lines) and mirrors it to the debug log when
  `--log-level=debug`; it is never written into the TUI frame area and is never parsed as
  protocol.
- The first miner frame is:

  ```jsonc
  {
    "schema": 1,
    "type": "hello",
    "protocol_version": 1,
    "client": { "name": "glyph-miner", "version": "0.0.0" },
    "capabilities": ["score", "score_batch", "validate_nonce"]
  }
  ```

- The sidecar replies with a `welcome` containing `protocol_version`, `scorer_version`,
  `algorithms`, `max_frame_bytes`, and its `capabilities`. The miner requires
  `protocol_version == 1` and `"bpp9000"` in `algorithms`; otherwise it reports
  `scorer.incompatible` and sends no scoring requests. The frame limit and capability
  intersection are immutable for that child process; unknown capabilities are ignored.
- Every request and reply map carries `"schema": 1`; every request carries a miner-chosen
  `request_id` (a ULID), echoed verbatim. Responses arriving after a timeout are discarded
  and logged at debug; ids are never reused.
- The startup deadline for the first `welcome` is 10 s. Exceeding it is a failed spawn, not
  a hung TUI: the child is killed and the restart policy applies.
- A second `hello` after `welcome`, a non-`hello` first frame, a truncated frame, or a
  malformed frame that prevents resynchronization is a protocol failure and is treated as
  a crash.

## Scoring requests

A score request carries the HTTP `/v1/score` fields plus the sidecar envelope:

```jsonc
{
  "schema": 1,
  "type": "score",
  "request_id": "01JB7…",
  "algorithm": "bpp9000",
  "task": {
    "task_id": "…",
    "task_hash": "<bin(32)>",
    "epoch": 1234,
    "mining_seed": "<bin(32)>",
    "anchor_tick_digest": "<bin(32)>",
    "targets": "<bin(8856)>"
  },
  "parent": { "ann": "<bin(34816)>", "shift": 37 },
  "public_key": "<bin(32)>",
  "nonce": "<bin(32)>",
  "deadline_ms": 2000
}
```

- `task_id`, `task_hash`, `epoch`, `mining_seed`, `anchor_tick_digest`, and `targets` form
  the task descriptor. Byte fields are MessagePack `bin`, never hex or base64. The
  descriptor hash is recomputed by the scorer; a mismatch is `task_hash_mismatch`.
- `parent.ann` is the parent ANN input required by the scorer's canonical bpp9000 layout
  (the scorer contract specifies 34 816 bytes); `parent.shift` is `0..168`. GPP/1
  `job.parent.ann` is opaque provider data bounded to 1–4096 bytes, and the miner must not
  parse, resize, or re-encode it. If the received parent bytes are not accepted by the
  scorer, the request returns `invalid_ann`; the miner reports `scorer.invalid_ann` and
  pauses instead of converting ANN in TypeScript. `public_key` and `nonce` are exactly 32
  bytes.
- `deadline_ms` is optional, `1..30000`; the miner derives it from the job's remaining TTL,
  capped at 2 s. The sidecar abandons the walk and returns `deadline_exceeded` rather than
  blocking the UI.
- The request never contains the session bearer, pool URL, provider URL, artifact URL, or
  any secret. The sidecar receives only the scoring inputs.

A success reply is:

```jsonc
{
  "schema": 1,
  "type": "result",
  "request_id": "01JB7…",
  "result": {
    "schema": 1,
    "request_id": "01JB7…",
    "task_id": "…",
    "status": "scored",
    "score": 812,
    "shift": 41,
    "ranking_key": 1052684
  }
}
```

`result` is exactly the `/v1/score` response body. `status` is `scored`, `invalid_nonce`,
`task_hash_mismatch`, `invalid_task`, `invalid_ann`, `invalid_parent_shift`,
`deadline_exceeded`, or `internal`. `score`, `shift`, and `ranking_key` are present only
when `status` is `scored`; a non-success status is a normal result for that nonce, not a
transport error. `error` inside the result carries `code` and `message` when not scored.

A protocol-level failure reply is:

```jsonc
{
  "schema": 1,
  "type": "error",
  "request_id": "01JB7…",
  "error": { "code": "invalid_ann", "message": "..." }
}
```

That envelope is only for malformed frames, an unsupported `type`, missing required
fields, or protocol violations. It does not kill the process unless framing is broken. The
miner surfaces the code in the scorer log and fails the request; it never retries a
deterministic validation failure automatically.

`score_batch` takes `requests` (1..64 self-contained score request maps, each with its own
unique `request_id`) and returns `results` in input order. `validate_nonce` takes `nonce`,
`mode` (`standalone` or `ant`), and, for `ant`, `max_mutations` (at most 1000); it returns
`valid`, `algorithm`, optional `changes_per_step`/`mutation_budget`, and a stable `reason`.
The miner uses these only when both sides negotiated the capability. It keeps at most four
requests in flight and a bounded pending queue of 16; older unsubmitted work is dropped with
a visible counter rather than growing memory without bound. The sidecar processes requests
sequentially in arrival order, so the miner must match replies by `request_id`, not by
arrival order.

## Where the sidecar sits

```text
GPP/1 job ──► artifact fetch + SHA-256 verify ──► decoded task ──┐
                                                                  ▼
                                                     glyph-scorer (stdio sidecar)
                                                                  │ ScoreResult
                                                                  ▼
                                                   share submit (pool re-scores)
```

- The pool re-scores every accepted share with its own scorer; the provider verdict is
  authoritative for credit. The local sidecar result is advisory and diagnostic.
- Mining pauses when the sidecar is not healthy. The miner does not silently submit
  unscored work or move scoring into the UI process. Shares already submitted remain in the
  verdict queue and are unaffected by a sidecar restart.
- Local results are kept only long enough to correlate with the verdict. They are not a
  ledger and are never displayed as earnings.

## Crash and restart

The sidecar is a single child process, not a pool of workers. The miner:

1. Marks every in-flight `request_id` as failed with `scorer.crashed`, pauses mining, and
   keeps the job and artifact cache.
2. Closes pipes and reaps the child. If it does not exit after SIGTERM within 1 s, sends
   SIGKILL. It never leaves an orphan process group.
3. Respawns with capped exponential backoff: 500 ms, 1 s, 2 s, 4 s, 8 s, then 8 s, each
   with ±20 % jitter. The backoff resets after 60 s of healthy operation.
4. After six failed spawns within five minutes, stops automatic respawns and shows
   `scorer.unavailable` until the operator presses `R` on Settings/Mining or restarts the
   miner. A tight respawn loop is a bug, not a recovery strategy.
5. Does **not** respawn automatically after exit code `2` (protocol or configuration
   error); that requires operator action. Exit code `1` and unexpected termination use the
   normal backoff path.
6. Repeats version/hash verification, spawns `score --stdio`, and performs a fresh
   `hello`/`welcome`. There is no attempt to reuse the old process's state.

A killed child, EOF, a short read, a frame shorter than its length prefix, or an oversized
frame all count as a crash. Sidecar stderr is preserved in the ring buffer and shown in
Settings under "scorer log". The TUI remains responsive throughout; panic/exit is only for
unrecoverable TUI errors, not scorer failures.

## Clean shutdown

On logout-with-quit, `q`, or `Ctrl+C`, the miner closes GPP/1 first (best effort), then
sends the sidecar:

```jsonc
{ "schema": 1, "type": "shutdown", "request_id": "01JB7…" }
```

It waits up to 1 s for a result frame containing `{"bye": true}`, then for exit `0`;
otherwise it sends SIGTERM, waits 1 s, and sends SIGKILL. Shutdown never blocks longer than
3 s total. Closing stdin is also a graceful shutdown signal for the sidecar. A hard terminal
close triggers the same cleanup through the process exit hook.

## Task and artifact cache

- Job artifacts are fetched out of band over HTTPS, verified against the descriptor's
  SHA-256 and byte length, and stored at
  `$XDG_CACHE_HOME/glyph-pool/artifacts/<sha256>` with `0600` files. A hash mismatch deletes
  the temporary file and reports `artifact.hash_mismatch`; the job is not scored.
- The decoded task descriptor is cached in memory keyed by `task_hash`, with a small LRU
  (32 entries). The sidecar is the source of truth for scoring state; the miner does not
  persist a sidecar result cache across restarts. The sidecar derives the random pool from
  `mining_seed` itself; the pool is never downloaded or cached by the miner.
- The disk cache is pruned to the newest 2 GiB by last access. Cache entries are
  content-addressed, so a re-fetch is always safe and verifiable.
- Artifacts are never inlined into GPP/1 job frames and are never fetched from the provider
  directly; the descriptor URLs come from the pool.
