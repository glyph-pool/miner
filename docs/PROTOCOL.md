# GPP/1 client notes

This is the miner-side implementation contract for GPP/1. The normative specification is
the sibling `protocol` repository (`spec/`, JSON Schema, conformance fixtures). The miner
implements the wire contract; it does not depend on the spec repository at build or run
time.

## Crates and modules

| Crate | Modules | Role |
| --- | --- | --- |
| `crates/gpp-core` | `codec`, `message`, `ids`, `validate`, `error`, `artifact` | canonical MessagePack, envelopes, typed payloads, identifiers, task artifact decoding |
| `crates/gpp-client` | `wire`, `session`, `close` | WebSocket transport, handshake, heartbeat, resume, share outbox, reconnect |
| `crates/mining` | `engine`, `artifact`, `scorer`, `nonce`, `share_state`, `view` | artifact fetch/verification, scoring thread, durable pending shares, snapshots |

`gpp-core::Error` is the single typed failure used across subsystems: `code`, `message`,
`category` (`auth`, `protocol`, `pool`, `provider`, `scorer`, `config`, `transport`,
`internal`), `retryable`, and optional flat scalar details. Branch on `code`; messages are
human-readable and may change.

## Transport

- Endpoint: the configured `ws_url` origin plus `/gpp/v1`. `glyph-miner` appends the route
  exactly once, so `wss://api.pool.glyphq.org` becomes
  `wss://api.pool.glyphq.org/gpp/v1`; a value that already ends in `/gpp/v1` is unchanged.
  Trailing slashes are trimmed.
- The URL must be an origin: no path, query, fragment, or credentials. `wss` is required;
  `ws` is accepted only for a loopback host.
- The client offers the WebSocket subprotocol `gpp.v1`. If the server selects a different
  subprotocol the session ends with `protocol.version` and close code `4003`; an omitted
  selection is tolerated because `hello` also negotiates.
- One binary WebSocket frame carries exactly one MessagePack envelope. A text frame is a
  protocol violation. Frames above 262 144 bytes are rejected before decoding and close
  with `1009`.
- The client asks for no WebSocket compression extension. TLS uses rustls with WebPKI
  roots; there is no insecure switch.
- Control ping/pong belongs to the WebSocket library. Application `ping`/`pong` is a
  separate envelope: every application `ping` is answered with a `pong` carrying the same
  `nonce` and, when known, `serverTime`.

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

- `v` must be the integer `1`; anything else is `protocol.version`.
- `type` must be one of the 15 registered types; an unknown type on an inbound envelope is
  reported as `protocol.unknown_type` and does not close the session.
- `id` must be a canonical 26-character uppercase Crockford base32 ULID.
- `ts` is a `uint64` unix millisecond timestamp.
- `payload` must be a MessagePack map.
- There is no `reply_to`. Replies correlate by payload IDs (`shareId`, `jobId`); errors
  correlate by `error.payload.ref` when present.

The encoder emits shortest integer widths, string map keys sorted by UTF-8 bytes, `bin`
for bytes, and no floats, extension types, negative integers, duplicate keys, or trailing
bytes. The decoder runs a structural scan before `rmpv`, so decoder leniency cannot bypass
the profile:

| Limit | Value |
| --- | --- |
| Maximum frame | 262 144 bytes |
| Maximum nesting depth | 8 |
| Maximum map entries | 64 |
| Maximum array entries | 4096 |

Canvas-level limits: `PARENT_ANN_BYTES = 34_816`, `TASK_WINDOW_WIDTH = 8_760`, and
`MAX_TARGET_LENGTH = 65 536`.

`hello` and `welcome` carry canonical semver strings and `gpp/<name>-<version>` capability
tokens. Capabilities are capped at 32 entries. Timestamps and counters are `uint64`; share
nonces, thresholds, scores, and hashrates are decimal strings on the wire and in the JSON
projection, and the miner never parses them through a float. Digests and ANN bytes are
`bin`, never hex or base64. The scorer's 32-byte nonce is distinct from the GPP/1 share
nonce.

## Typed payloads

`decode_payload` deserializes a decoded payload into a typed struct; field validators run
during deserialization.

| Type | Required shape and validations |
| --- | --- |
| `hello` | `protocolVersion` semver; `client { name, version, platform, arch }`; `capabilities`; `auth { rigToken }`; optional `accountingMode` (`solo`/`pplns`); optional `resume { token }` |
| `welcome` | `sessionId` ULID; `protocolVersion`; granted `capabilities`; `serverTime`; `heartbeat`; optional `resumeToken`; `resumed`; `limits`; optional runtime-only `rigId`/`userId` |
| `epoch` | `epoch` uint64; `phase` 1–32 bytes; `startsAt`; `endsAt > startsAt` |
| `job` | ULID `jobId`; `epoch`; `issuedAt`; `deadline > issuedAt`; `anchor { tick, digest[32] }`; `seed[32]`; `parent { tick, index, score, shift?, ann[34816] }`; `task`; `thresholds`; `nonce { min, max }`; `algorithm { id: "bpp9000", version }` |
| `job_cancel` | ULID `jobId`; `reason` one of `replaced`, `expired`, `epoch_closed`, `draining`; optional ULID `replacementJobId` |
| `difficulty` | positive decimal `pool` and `network`; `effectiveFrom` |
| `share` | UUIDv7 `shareId`; ULID `jobId`; decimal `nonce`; `solution[32]`; optional inline `hashrate { hashesPerSecond }` |
| `verdict` | UUIDv7 `shareId`; `status` `accepted`/`rejected`/`stale`; `stage` `pool`/`provider`; `final`; optional decimals and shift; `reasonCode` required unless accepted; `duplicate`; optional `credit` |
| `hashrate` | `sampledAt`; `windowMs` 1 000–3 600 000; decimal-fraction `hashesPerSecond`; at most 16 unique devices with 1–64 byte ids |
| `credit` | `epoch`; `acceptedShares`; decimal `creditedScore` and `pendingScore`; `unit: "score"` |
| `stats` | display-only map; `poolHashrate` decimal fraction, `minersOnline` uint64, `epochProgress` 0–1 |
| `ping` / `pong` | `nonce` uint64; `pong.serverTime` optional |
| `close` | `code` uint16; `reason` 1–256 bytes; `retryable` |
| `error` | payload map with `code`, `message`, `retryable`, optional `ref`, optional `retryAfterMs` |

`hello.client.platform` and `hello.client.arch` must use the protocol's canonical tokens;
the miner sends `linux` or `windows` with `x86_64`, and `other` for an unsupported host.
`client.name` is the fixed `glyph-tui`. `auth.rigToken` is 1–4096 bytes; decoding also
accepts a legacy `auth.bearer` field. `welcome.limits.maxFrameBytes`
must equal 262 144, `maxInflightShares` is 1–64, and `shareDeadlineGraceMs` is at most
30 000. `welcome.heartbeat.intervalMs` is 5 000–60 000, `timeoutMs` is 10 000–180 000, and
`timeoutMs` must be at least twice `intervalMs`.

The Rig ID appears only at `hello.payload.auth.rigToken`. It is never sent in the upgrade
URL, query, headers, subprotocol, job, or artifact URL.

## Session state machine

```text
Connecting -> Handshaking -> Unassigned -> Ready
                    |             |          |
                    +---------- Degraded <----+
                                  |
                                Closed
```

- `Ready` requires `welcome` plus an active job. `Unassigned` is authenticated but jobless;
  the UI renders "awaiting assignment", never a fake job.
- The client sends `hello` immediately after the upgrade and gives the pool 10 seconds to
  send `welcome`; otherwise the session fails with `transport.handshake_timeout` and close
  code `4006`.
- `welcome` must negotiate protocol major 1, minor 0. The client grants only the
  intersection of requested and returned capabilities. Requested capabilities are
  `gpp/resume-1`, `gpp/two-stage-verdict-1`, `gpp/hashrate-1`, `gpp/credit-1`, and
  `gpp/stats-1`.
- A second `hello` on the same connection is prohibited; renegotiation means reconnecting.
- Inbound `epoch`, `job`, and `difficulty` before `welcome` are protocol violations
  (`4004`). So is a job whose `epoch` differs from the current epoch.
- A repeated `job` with the same `jobId` must be byte-identical in its payload; changed
  fields under the same id are a violation. A new `jobId` replaces the active job and drops
  queued shares for other jobs.
- `epoch` with a different epoch number clears the active job and its shares. A
  `job_cancel` for the active job does the same. `difficulty` applies to subsequent jobs.
- The UI keeps the last snapshot when the socket drops, marks the session degraded, and
  never marks queued shares as accepted.

## Heartbeat and clock

After `welcome`, the client sends an application `ping` when
`heartbeat.intervalMs` has elapsed since the last ping, and times out when no inbound
traffic has arrived for `heartbeat.timeoutMs`. A pong measures RTT and, when `serverTime`
is present, estimates the offset as
`serverTime - localReceiveTime + rtt/2`. Latency and offset are published to the UI. The
miner warns but never rejects a session for clock skew alone.

## Shares and idempotency

- A candidate is submitted only after the local scoring gate passes. The miner generates a
  UUIDv7 `shareId` and a ULID message id for the first send.
- When a pending-share store is configured (the binary uses
  `$XDG_STATE_HOME/glyph-pool/pending-shares.json`, or
  `~/.local/state/glyph-pool/pending-shares.json`), the record is persisted at mode `0600`
  in a `0700` directory before the frame is written. A share that cannot be persisted is
  not sent.
- The outbox stores the encoded frame bytes. Retries resend the exact same envelope; the
  id, nonce, and solution never change. The pool deduplicates by `shareId` and may answer
  with `duplicate: true`.
- In-flight shares are capped by `welcome.limits.maxInflightShares` (default 8, minimum 1).
  The outbox holds at most 4 096 unresolved shares; a full outbox rejects further
  submissions with `pool.queue_full` and surfaces the alarm. A full command channel to the
  GPP client stops the scoring worker and reports the same code.
- Submission requires `Ready`, mining phase, an active job for the current epoch, a
  receipt time within the job deadline plus `shareDeadlineGraceMs` (default 2 000 ms), and
  a matching `jobId`. Otherwise the share is rejected locally with `pool.no_job`,
  `pool.phase_closed`, `pool.stale_job`, or `pool.deadline_passed`.
- Queued shares for a replaced job, cancelled job, changed epoch, or passed deadline are
  dropped, and the drop is visible in the state.
- A server `error` carrying `ref` for a queued share releases the in-flight slot when
  `retryable` is false. When `retryable` is true the share is requeued and flushed after
  `retryAfterMs` (at least 50 ms; default 250 ms). The server's `retryable` flag controls
  this; a per-share `BACKPRESSURE` or `RATE_LIMITED` rejection is the expected retryable
  case.
- A final verdict releases the in-flight slot; a provisional (`final: false`) verdict does
  not. Verdicts are deduplicated by `shareId`; counts distinguish accepted, rejected,
  stale, provider-pending, and duplicate results.
- The inline `share.hashrate` field is accepted but this client does not attach it. The
  separate `hashrate` message is sent only when `gpp/hashrate-1` was granted.

## Hashrate, credit, stats

- Hashrate reports are produced every 5 seconds while the scorer is running and the
  capability was granted. The first tick records a baseline; a report requires at least one
  second and a non-zero attempt delta. `hashesPerSecond` is formatted with one decimal and
  at least one decimal digit, the window is capped at 3 600 000 ms, and the device list is
  empty. There is no zero-filling or invented sample.
- `credit` is a per-epoch snapshot, not a delta. The latest snapshot replaces earlier ones.
  Pending score is never displayed as earned credit.
- `stats` is parsed but not stored by the mining runtime; it never blocks mining.
- Decimal fields remain strings end to end; the UI never parses them into floats for
  display decisions.

## Resume and reconnect

- The latest `resumeToken` is kept in memory only. It is sent as `hello.payload.resume.token`
  on the next connection; an accepted token is never reused within the same handshake.
- A resumed `welcome` has `resumed: true`, a new token, and may replay verdicts and
  current `epoch`/`job`/`difficulty`. Replay is at-least-once and deduplicated.
- `RESUME_UNKNOWN` (`4008`) and `SESSION_EXPIRED` (`4012`) request a fresh `hello` with no
  resume object. The token is not persisted across process restarts.
- Backoff is base 1 s, factor 2, capped at 60 s, with full jitter (`random fraction`), and
  never shorter than the server's `reconnectAfterMs`. It resets once a session reaches
  `Unassigned` or `Ready`.
- Terminal close codes stop the reconnect loop and leave the session `Closed` with
  `retryable: false`; server `close` payloads and protocol failures carry the reason and
  typed code. `RESUME_UNKNOWN` and `SESSION_EXPIRED` reconnect with a fresh `hello`;
  heartbeat timeout, draining, provider unavailable, overloaded, rate limiting, and unknown
  codes retry with backoff.

| Code | Name | Retry | Fresh hello | Terminal |
| --- | --- | --- | --- | --- |
| 1000 | NORMAL | no | no | yes |
| 1001 | GOING_AWAY | yes | no | no |
| 1003 | UNSUPPORTED_DATA | no | no | yes |
| 1009 | FRAME_TOO_LARGE | no | no | yes |
| 1013 | TRY_AGAIN_LATER | yes | no | no |
| 4000 | AUTH_REQUIRED | no | no | yes |
| 4001 | AUTH_INVALID | no | no | yes |
| 4002 | AUTH_EXPIRED | no | no | yes |
| 4003 | VERSION_UNSUPPORTED | no | no | yes |
| 4004 | PROTOCOL_VIOLATION | no | no | yes |
| 4005 | RATE_LIMITED | yes | no | no |
| 4006 | HEARTBEAT_TIMEOUT | yes | no | no |
| 4007 | SESSION_REPLACED | no | no | yes |
| 4008 | RESUME_UNKNOWN | yes | yes | no |
| 4009 | SERVER_DRAINING | yes | no | no |
| 4010 | PROVIDER_UNAVAILABLE | yes | no | no |
| 4011 | SERVER_OVERLOADED | yes | no | no |
| 4012 | SESSION_EXPIRED | yes | yes | no |

Unknown codes are retryable and non-terminal; `1006` (abnormal closure) is treated the same
way.

## Close procedure

When the miner quits deliberately it sends a `close` envelope with code `1000` and reason
`miner shutdown`, then a WebSocket Close frame with the same code, and closes the socket.
On a server `close` envelope the client stops new application messages and echoes the Close
frame. Branch on the numeric code, never on message text.

## Task artifacts

- `job.task` is a descriptor: `topologyHash`, `dataHash`, `artifactSha256`, `sizeBytes`, and
  `artifactUrl`. Task bytes are never inlined in a job or share.
- Fetch only credential-free `https` URLs, with at most three redirects and a 30-second
  timeout. Every redirect target is re-validated as HTTPS without credentials.
- The declared `Content-Length` must not exceed `sizeBytes`. The body is read with the
  declared size as its cap.
- Verify the downloaded length equals `sizeBytes` and SHA-256 equals `artifactSha256`
  before decoding. On mismatch, discard the bytes, report `artifact.hash_mismatch`, and do
  not score the job.
- Cache only by `artifactSha256` under `$XDG_CACHE_HOME/glyph-pool/artifacts/<sha256>` (or
  `~/.cache/glyph-pool/artifacts/<sha256>`). Every cached read is re-verified; a stale or
  corrupt file is deleted and refetched. Writes are atomic and mode `0600`.
- Decoding accepts a JSON map, a MessagePack map, or raw trit bytes. `targets` may be
  `bin`, a trit string (`0`–`2`, length at least 8 760), canonical base64, or an array of
  trits. Fewer than 8 760 trits, more than 65 536, or any non-trit byte is
  `artifact.invalid`. `shiftLimit` defaults to `len(targets) - 8 760` and must be at most
  168. Optional `publicKey`, `spectrumDigest`/`miningSeed` (32 bytes), and `epoch` are read
  from the map or its `identity`/`context` records. The decoded `shiftLimit`, targets, and
  mining seed feed the scorer.
- Fatal artifact failures (`artifact.hash_mismatch`, `artifact.invalid`,
  `artifact.targets_length`, `artifact.size_mismatch`) stop the job; retryable fetch
  failures are reported without inventing a tree or score.

## Fixture conformance

`crates/gpp-core/tests/fixtures.rs` validates the published vectors directly:

```sh
cargo test -p gpp-core --test fixtures
```

The test reads `../../../protocol/fixtures` relative to `crates/gpp-core`, so the
`protocol` checkout must sit beside `miner`. For every JSON fixture and every message it:

1. decodes the hex MessagePack into an `Envelope`;
2. checks `v`, `type`, `id`, and `ts`;
3. compares the payload's JSON projection (binary as base64, maps as objects) with the
   fixture's canonical projection;
4. decodes the payload into its typed struct;
5. re-encodes the envelope and requires byte-for-byte equality with the fixture;
6. requires at least 20 checked messages.

Additional vectors assert that the production-length job fixture carries a 34 816-byte
parent ANN, parent shift `4`, 32-byte seed and anchor digest, and a 1 048 576-byte artifact,
and that the profile rejects floats, duplicate keys, negative integers, extension types,
trailing bytes, oversized frames, and empty frames.

These fixtures are test inputs only. There is no protocol package dependency, workspace
dependency, or git submodule; the canonical schemas remain authoritative in `protocol`.
