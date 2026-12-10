# GPP/1 client notes

This is the miner-side implementation contract for GPP/1. The normative specification is
the `protocol` repository (`spec/00`–`08`, JSON Schema, conformance fixtures). The miner
consumes that specification as documentation and test vectors only: **there is no npm
protocol package, no `package.json` in `protocol`, and no runtime dependency on the spec
repository**.

## Transport

- Endpoint: `${GLYPH_POOL_WS_URL}/gpp/v1`. `GLYPH_POOL_WS_URL` is an origin without a path
  (`wss://api.pool.glyphq.org`); the version path is appended by the client and never
  configured separately. Loopback `ws://127.0.0.1:4000/gpp/v1` is the only cleartext
  exception.
- Offer the WebSocket subprotocol `gpp.v1`; accept it only if the server selects it. A
  different selected subprotocol is a version error: close and report, do not continue.
  Omitting the subprotocol selection is tolerated in v1 because `hello` also negotiates.
- TLS 1.2+ with certificate validation is mandatory. Never disable certificate checks for a
  configurable "insecure" mode; loopback cleartext is the only development path.
- One binary WebSocket data frame carries exactly one MessagePack envelope. Text frames are
  a protocol violation. Never concatenate envelopes or split one across WebSocket messages.
  Enforce the 262 144-byte limit while reassembling fragments, before allocating.
- Do not negotiate `permessage-deflate`. MessagePack is already compact; compression is an
  amplification vector.
- Control ping/pong is handled by the WebSocket library. Application `ping`/`pong` is a
  separate envelope; answer every application `ping` with a `pong` carrying the same
  `nonce`. The miner sends its own `ping` at most once per second, and ideally only when
  measuring RTT, never as a keepalive replacement.

## Envelope and MessagePack profile

Every envelope has exactly five fields:

```jsonc
{
  "v": 1,
  "type": "job",
  "id": "01JAV3XB1K6N8P2Q4R7S9T3V5W",
  "ts": 1765278000123,
  "payload": {}
}
```

- `v` is the integer major; anything other than `1` is `VERSION_UNSUPPORTED`.
- `type` is the registry string; `id` is a ULID (26-character Crockford base32); `ts` is
  unix milliseconds, `uint64`.
- There is no `reply_to`. Correlate replies by payload IDs (`shareId`, `jobId`) and errors
  by `error.payload.ref` where present.
- MessagePack profile: nil, bool, integer, string, binary, array, map only. Floats,
  extension types, non-string keys, duplicate keys, and nil for an absent optional field
  are protocol violations. Bytes use `bin`, never hex/base64. Envelope nesting is at most
  8, maps at most 64 entries, arrays at most 4096 entries.
- `msgpackr` is used with record/extension features disabled (`useRecords: false`, no ext
  types). Decode to `unknown`, then validate with `zod` and a recursive guard that rejects
  floats, extension markers, non-string keys, and trailing bytes. Do not trust
  `msgpackr`'s permissive decoding as schema validation.
- Integer fields that may exceed 2^53 (timestamps, counters, `share.nonce`, nonce ranges)
  are carried as decimal strings in the JSON projection and as `uint64` on the wire; decode
  them without precision loss. Digests and ANN are `bin`, never hex/base64. The scorer
  request's own nonce field is `bin(32)` and is unrelated to the GPP/1 share nonce.
- Reject envelopes over the per-type limits (`hello`/`welcome` 8 KiB, `job` 256 KiB,
  `share` 128 KiB, `verdict`/`hashrate` 8 KiB, and so on) before dispatch.

The client keeps a strict decoder in `src/lib/protocol`: frame → unverified map → schema
validation → typed message. A decode failure closes with `4004 PROTOCOL_VIOLATION` and
never reaches React state.

## Handshake

```text
TLS + WSS upgrade → hello → welcome → epoch / job / difficulty → ready → shares
```

1. The pool has 10 s to receive `hello`. Send it immediately after the upgrade.
2. `hello.payload`:

   | Field | Client value |
   | --- | --- |
   | `protocolVersion` | `"1.0.0"` (semver; major must match the pool) |
   | `client.name` | `"glyph-tui"` |
   | `client.version` | miner build version, `0.1.0` for this release |
   | `client.platform` | `linux`, `macos`, `windows`, or `other` |
   | `client.arch` | `x86_64`, `aarch64`, or `other` |
   | `capabilities` | `gpp/resume-1`, `gpp/two-stage-verdict-1`, `gpp/hashrate-1`, `gpp/credit-1`, `gpp/stats-1` |
   | `auth.rigToken` | opaque Rig ID credential stored at `~/.config/glyph-pool/credentials` (0600) |
   | `accountingMode` | optional `solo` or `pplns`; sent only when configured, and applied to this rig before `welcome` |
   | `resume.token` | previous `welcome.resumeToken`, only if it was granted |

3. The Rig ID appears **only** at `hello.payload.auth.rigToken`. It is never in the upgrade
   URL, query, an HTTP header, a subprotocol, a job field, or an artifact URL.
4. `welcome.payload` supplies `sessionId`, negotiated `protocolVersion`, granted
   `capabilities`, `serverTime`, `heartbeat { intervalMs, timeoutMs }`, optional
   `resumeToken`, `resumed`, and `limits { maxFrameBytes, maxInflightShares,
   shareDeadlineGraceMs }`. The live pool may also include runtime-only `rigId`
   and `userId` identification fields; they are not in the canonical schema or
   fixtures and must be ignored, not treated as protocol errors.
5. Verify the negotiated major is still `1` and does not exceed the client minor. Grant
   only the intersection of requested and returned capabilities; never assume a capability
   the pool did not echo.
6. After `welcome`, accept `epoch`, active `job`, and current `difficulty` in that order.
   `share` MUST NOT be sent before `welcome` and an active `job`; `hashrate` MUST NOT be
   sent before `welcome`. The miner stops producing shares outside the `mining` phase.

A second `hello` on the same connection is prohibited; renegotiation means reconnecting.
Auth and version failures happen before `welcome` and end with `error` + `close` +
WebSocket Close using the registered codes.

## Session state machine

```text
idle → resolving → connecting → handshaking → ready
                    ↑               │            │
                    └── backoff ────┘            ├─ job updates (stream)
                                                 ├─ submitting shares
                                                 └─ degraded → reconnecting
```

- `ready` requires `welcome` plus an active job. A session can be authenticated but jobless
  during phase transitions; render "awaiting assignment", not a fake job.
- The app keeps the last provider state in a read-only store. When the socket drops, the
  UI switches to a stale/offline mode with a last-update timestamp; it never marks queued
  shares as accepted.
- The socket implementation must respect `bufferedAmount` and a bounded send queue. The
  send path is asynchronous; the React UI never awaits a WebSocket write.

## Epoch, jobs, difficulty

- `epoch` carries the provider epoch number and normalized phase `open`, `mining`,
  `closing`, or `closed`; treat unknown phases as opaque and display them.
- `job` carries a ULID `jobId`, anchor, parent ANN as raw `bin` bytes (exactly 34,816
  bytes), a task descriptor with hashes and an HTTPS artifact URL, immutable thresholds, a nonce range,
  and a deadline. Announcements never inline task artifacts.
- A `job_cancel` invalidates the job immediately. Stop producing shares for it; queued
  shares for a cancelled/expired job are dropped with a visible reason, not submitted.
- `difficulty` applies to subsequent jobs only. Thresholds on an active job never change
  mid-job.
- Epoch phase progress is derived only from provider timestamps. If start/end are absent,
  render an indeterminate phase indicator rather than inventing a percentage.
- Store `serverTime` and `pong.serverTime` to estimate clock offset
  (`offset ≈ serverTime − localReceiveTime + RTT/2`). Warn at `|offset| > 30s`; never reject
  a session for skew alone. Job deadlines are evaluated by the pool's receipt clock.

## Task artifacts

- `job.task` is a descriptor: `topologyHash`, `dataHash`, `artifactSha256`, `sizeBytes`, and
  an `artifactUrl`. Task bytes are never inlined in a job or in a share.
- Fetch only `https://` URLs, with at most three redirects, no credentials/cookies, a
  bounded timeout, and a byte cap derived from `sizeBytes`. Do not follow a redirect to a
  different origin with an authenticated context; artifact requests carry no rig credential.
- Verify the downloaded length equals `sizeBytes` and the SHA-256 equals
  `artifactSha256` before decoding or scoring. On mismatch, discard the temporary file,
  report `ARTIFACT_HASH_MISMATCH`, and do not submit shares for that job until a verified
  artifact is available.
- Cache only by `artifactSha256` under `$XDG_CACHE_HOME/glyph-pool/artifacts/<sha256>`;
  never cache by URL. A URL may change while the content address remains stable.
- Task artifacts come from the pool's descriptor only. The miner never asks the provider
  for task data and never uses a Qubic node as a fallback.

## Shares and idempotency

- Generate a UUIDv7 `shareId` before the first send. The id is the idempotency key; the
  `(jobId, sha256(solution))` pair is unique on the pool. Persist the bounded queue entry (shareId,
  jobId, nonce, solution, attempt count) with `0600` state permissions **before** writing
  the frame.
- Retries resend the exact same envelope and payload bytes. Never regenerate the id,
  mutate the nonce, or create a second share for the same candidate after a timeout.
- The pool may return the stored verdict with `duplicate: true`; treat it as the same
  share. Deduplicate verdicts by `shareId` plus `final` plus `stage`.
- In-flight shares are capped by `welcome.limits.maxInflightShares` (default 8). Count
  outstanding shares locally and never exceed that cap; it is the only send allowance.
  `credit` is epoch accounting, not a quota or reservation system. Do not exceed the cap
  while waiting for verdicts.
- A `BACKPRESSURE` error is per share, retryable, and carries `retryAfterMs`; honor it.
  `RATE_LIMITED` is retryable after backoff; repeated abuse escalates and can close the
  session. Never busy-loop share sends.
- The `share` payload may carry its optional inline `hashrate` field regardless of
  capabilities. Send the separate `hashrate` message only when `gpp/hashrate-1` is granted;
  without it, never send that message. Never invent a sample to keep the sparkline
  populated.
- Verdicts are two-stage only when `gpp/two-stage-verdict-1` is granted: a provisional
  `stage: "pool"`, `final: false` verdict may arrive first, then `stage: "provider"`,
  `final: true`. The provider stage is authoritative for credit, but a provider acceptance is only
  made final after its on-chain commit or an epoch-close reconciliation; until then the share stays
  pending. Without the capability, expect exactly one final verdict per share.
- The pool re-scores every accepted share; the provider verdict is authoritative. The local
  scorer result is advisory and never presented as credit. The TUI process never performs
  scoring; candidate evaluation/validation goes through the dedicated Bun worker calling
  the native `libglyph_scorer` shared library described in [`SCORER.md`](SCORER.md).

The pending-share queue is bounded (`max_share_queue`, default 4096). When full, pause
submission and surface the alarm; never silently drop the oldest unsubmitted share without
a counter and an operator-visible warning.

## Hashrate, credit, and stats

- `hashrate` is sent only when `gpp/hashrate-1` is granted, with `sampledAt`, `windowMs`
  (1000–3600000), `hashesPerSecond`, and an optional bounded `devices` list. Never report
  invented values; if no samples exist, omit the report.
- `credit` is sent only when `gpp/credit-1` is granted and is a per-epoch snapshot, not a
  delta: `acceptedShares`, `creditedScore`, `pendingScore`, `unit: "score"`. The latest
  snapshot replaces earlier ones. Pending score is not final and is never displayed as
  earned credit. Credit is a protocol accounting unit, not an on-chain balance or a payout
  promise.
- `stats` is optional and display-only (`minersOnline`, `poolHashrate`, accepted/rejected
  totals, `updatedAt`). Missing stats never blocks mining.
- All decimal quantities (scores, thresholds, hashrates, amounts) arrive as strings in the
  JSON projection; preserve them as decimal strings in the store to avoid float drift. Do
  not parse them into `number` for display decisions.

## Resume and reconnect

- On a successful handshake with `gpp/resume-1`, keep the latest `resumeToken` in memory
  only. It is single-use, bound to the authenticated rig and client identity, and valid
  for five minutes after the previous connection closes. Never reuse an accepted token and
  never persist it across process restarts.
- On reconnect, send `hello.payload.resume.token`. A resumed `welcome` has
  `resumed: true`, a new token, and replays unacknowledged verdicts plus current
  `epoch`/`job`/`difficulty` at least once. Replay is at-least-once; deduplicate.
- `RESUME_UNKNOWN` (`4008`) is not an auth failure: discard the token and reconnect with a
  fresh `hello` that has no `resume` object. Never send a resume token after a fresh
  handshake.
- Resume does not replay shares. Resend unresolved shares with their original `shareId`;
  the pool returns the stored verdict with `duplicate: true` instead of scoring twice.
- Backoff: base 1 s, factor 2, cap 60 s, full jitter; honor `reconnectAfterMs` as a lower
  bound. Reset after a stable session. Auth (`4000`–`4002`), version (`4003`), protocol
  violation (`4004`), and session replaced (`4007`) are terminal for the current token or
  client; do not retry them blindly. `RESUME_UNKNOWN` retries fresh; heartbeat, draining,
  provider unavailable, overloaded, and session-expired codes retry with backoff.
- `4012 SESSION_EXPIRED` means a fresh `hello` is allowed; reconnect with the same Rig ID.
  Only an `auth.*` rejection should send the operator to Settings to replace the credential.

## Close procedure

When the miner closes deliberately (quit or forget rig), send a `close` envelope with a
registered code, then a WebSocket Close frame with the same numeric code, wait up to 2 s
for the peer's Close, then abort. On receiving a `close` envelope, stop new application
messages and echo the Close frame. The registered codes include `1000`, `1001`, `1003`,
`1009`, `1013`, `4000`–`4012`; branch on the numeric code, never on message text.

## Errors

- Every rejection has a stable code, a retryability signal, and where applicable
  `retryAfterMs`; branch on `code` only. Messages are human-readable and unstable.
- Local error categories: `transport.*` (DNS/TLS/socket), `protocol.*` (decode, version,
  capability), `auth.*` (rig credential), `pool.*` (server errors), `provider.*` (upstream
  outage), `scorer.*` (library/worker), `artifact.*` (fetch/hash), `ui.*` (terminal size, render).
- A fatal protocol error (`4004`) is surfaced with diagnostics and does not reconnect in a
  loop. Provider unavailability (`4010`) and pool overload (`4011`) are retryable with
  backoff; the UI keeps cached data and shows the retry time.
- Error payloads are bounded and redacted. Never attach the Rig ID, raw ANN bytes, or
  task targets to a displayed or logged error.

## No protocol package

Codecs, schemas, and message types live under `src/lib/protocol/` in this repository. The
canonical JSON Schema and MessagePack fixtures from the `protocol` repository are copied
into `test/fixtures/gpp1/` (with the spec commit recorded) for conformance tests; they are
not installed as a dependency and the miner does not import anything from `protocol/`.
Updating the spec means updating the local schemas and copied vectors in one reviewed
change. Do not add a protocol npm package, workspace dependency, or git submodule.
