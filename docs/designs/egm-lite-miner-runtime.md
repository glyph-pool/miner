# EGM Lite — miner runtime completion

Status: checklist executed in this change set (assignment-approved scope).

Scope: `miner/src` excluding `src/lib/update/**`, `install.sh`, release scripts.
Historical runtime design. The TUI described below was removed; see
`docs/LOGGING.md`. Contracts: `docs/PROTOCOL.md`, `docs/SCORER.md`, `docs/ANN.md`,
`protocol/spec/03-messages.md`, `protocol/spec/04-jobs-shares.md`.

## Checklist

1. **Connection state surfaced**
   - [x] Header shows epoch/phase plus connection glyph and RTT from `MiningView`.
   - [x] Status bar shows phase, inflight/cap, credit, queue, scorer, clock offset.
   - [x] `R` reconnects, `r` refreshes latency/session state (no fake job fetch).

2. **Share submission and resume**
   - [x] Pending share entries persist to a `0700` dir / `0600` file before the frame is written.
   - [x] Restored and reconnected entries resend the same `shareId` and envelope id/timestamp.
   - [x] Final verdicts and cancelled/expired jobs remove persisted entries.
   - [x] Queued shares never send under a different job; they are dropped with a reason.
   - [x] `bufferedAmount` backpressure delays sends instead of unbounded buffering.

3. **Job/artifact handling**
   - [x] Jobs/epoch/difficulty before `welcome` are a protocol violation.
   - [x] An epoch change releases a stale job and drops its queued shares.
   - [x] An unchanged job replayed after resume re-arms the session and flushes the queue.
   - [x] `artifact.hash_mismatch` drops the job and never starts a scorer.
   - [x] Cancelled/expired jobs drop queued shares and stop the worker.

4. **Scorer worker integration**
   - [x] Pause/resume stops and restarts production without cancelling in-flight shares.
   - [x] Hashrate reports use real worker attempts over a measured window and only when granted.

5. **Page states** (real values only, absent stays `—`)
   - [x] Dashboard renders job, task, worker, credit, verdicts, session, stale/offline state.
   - [x] Mining shows paused feed, queue-full alarm, dropped count, last hashrate report.
   - [x] Payouts states the pool-ledger dependency explicitly (rig-scoped ledger absent).

## Evidence

- Baseline `bun test`: 99 pass. Final: 125 pass across 13 files. `tsc --noEmit` and
  `biome check .`: clean. `bun run test` now uses the Bun runner (the vitest command could
  not provide `Bun.serve`/`Bun.write` to the suite).
- New focused tests: queue round-trip/mode; corrupt file; restore+resend; resumed reconnect
  resend; job-cancel drop; pause/resume without releasing the job.
- Not changed: `src/lib/update/**`, install/release files. No fabricated score, credit, tree,
  hashrate, or payout values.
- Deferred gaps are listed in the task result (no rig-scoped ledger API; GPP/1 has no
  client job-request message; sparkline/ANN pan-zoom components still absent).
