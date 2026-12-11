# Scorer library

The miner does not implement bpp9000 or any scoring arithmetic. It loads the native
`libglyph_scorer` shared library in-process through `libloading` and calls the C ABI
documented in [`scorer/docs/FFI.md`](../../scorer/docs/FFI.md). There is no sidecar
subprocess and no JavaScript runtime: `crates/glyph-scorer` owns the handle, and
`crates/mining` runs one dedicated OS thread (`scorer-<jobId>`) that owns the handle and the
candidate loop. The UI never calls the library and never blocks on a score.

The ABI version is **2**. The current library is CPU-only; GPU is a reserved backend bit,
not an advertised capability. Device choice is still explicit and fail-closed.

## ABI surface

```c
const char *glyph_scorer_version(void);
uint32_t glyph_scorer_abi_version(void);
const char *glyph_scorer_cpu_backend(void);
uint32_t glyph_scorer_cpu_feature_mask(void);           // optional, diagnostic
uint32_t glyph_scorer_capabilities(void);               // optional
int32_t glyph_scorer_select_backend(uint32_t requested, uint32_t *out_selected,
                                    char *error, size_t error_len);
int32_t glyph_scorer_init(const uint8_t *mining_seed, size_t seed_len,
                          char *error, size_t error_len);
int32_t glyph_score_with_parent(
    const uint8_t *targets, size_t targets_len, uint32_t shift_limit,
    const uint8_t *parent_ann, size_t parent_ann_len, uint32_t parent_shift,
    const uint8_t *public_key, const uint8_t *nonce,
    const uint8_t *anchor_digest, uint32_t threshold,
    uint32_t *out_score, uint32_t *out_shift, uint32_t *out_ranking,
    uint32_t *out_parent_error, uint32_t *out_parent_shift,
    char *error, size_t error_len);
int32_t glyph_score(/* same inputs, three outputs */, char *error, size_t error_len);
void glyph_scorer_shutdown(void);
```

Calls return `0` on success and a negative code on failure. The error buffer is 512 bytes
and is read up to its first NUL. `glyph_score_with_parent` is the normal path; `glyph_score`
is used only for a root parent when the parent-aware symbol is absent. All outputs are
caller-owned buffers; nothing is retained across calls except the context installed by
`glyph_scorer_init`.

### Library validation

`Scorer::load` tries each candidate path in order and accepts the first library that opens,
exports the required symbols, matches the pinned ABI, reports a known CPU backend, and
accepts the configured device.

- Required: `glyph_scorer_version`, `glyph_scorer_abi_version`,
  `glyph_scorer_cpu_backend`, `glyph_scorer_init`, and at least one of
  `glyph_score_with_parent` or `glyph_score`.
- `glyph_scorer_abi_version()` must return `2`; otherwise `scorer.abi_mismatch`.
- `glyph_scorer_cpu_backend()` must return `avx512`, `avx2`, or `scalar`; an empty or
  unknown value is `scorer.abi_mismatch`.
- `glyph_scorer_version()` must return a non-empty string; otherwise
  `scorer.version_unreadable`.
- `glyph_scorer_cpu_feature_mask()` and `glyph_scorer_capabilities()` are optional; when
  present their values are reported in the snapshot and Settings page.
- `glyph_scorer_shutdown` is optional, called once on drop and safe to call more than once.

If every candidate fails, the error is the last candidate's code when exactly one was
tried, otherwise `scorer.unavailable`, with every attempted path and failure in the message.

### Error codes

| Status | Miner code |
| --- | --- |
| `-1` | `scorer.invalid_argument` |
| `-2` | `scorer.no_context` |
| `-3` | `scorer.invalid_task` |
| `-4` | `scorer.task_hash_mismatch` |
| `-5` | `scorer.invalid_ann` |
| `-6` | `scorer.invalid_nonce` |
| `-7` | `scorer.invalid_parent_shift` |
| `-8` | `scorer.threshold_mismatch` |
| `-9` | `scorer.deadline_exceeded` |
| `-10` | `scorer.walk_timeout` |
| `-11` | `scorer.internal` |
| `-12` | `scorer.busy` |
| `-13` | `scorer.backend_unavailable` |
| other | `scorer.score_failed` |

## Resolution

The running binary passes an ordered candidate list built from:

1. `GLYPH_SCORER_LIB` — used verbatim when non-blank.
2. The resolved `scorer_path`: `--scorer`, `GLYPH_SCORER_PATH`, or `scorer_path` in
   `config.toml`.

Whitespace-only and empty paths are ignored. Because the release installs the library
beside the binary but this build does not add that directory automatically, point
`GLYPH_SCORER_LIB` or `scorer_path` at the installed file. The `glyph-scorer` crate also
exports helpers that construct a beside-the-executable and XDG-cache candidate list
(`scorer_library_candidates`, `scorer_cache_library_path`), but the binary does not call
them.

A missing library is a typed state, never a crash and never a fabricated score. The Mining
page shows the configured device, load state, resolved path, version, ABI, backend, feature
mask, and capabilities.

## Device selection

The device mode resolves like any other setting: `--device`, then `GLYPH_SCORER_DEVICE`,
then `device` in `config.toml`, then `cpu`. The mode becomes a requested backend mask:

| Mode | Requested mask | Today |
| --- | --- | --- |
| `cpu` | `GLYPH_SCORER_BACKEND_CPU` (`1`) | selected and used |
| `gpu` | `GLYPH_SCORER_BACKEND_GPU` (`2`) | `scorer.backend_unavailable` |
| `auto` | `CPU|GPU` (`3`) | `scorer.backend_unavailable` |

When `glyph_scorer_select_backend` is exported, a non-zero return is reported with its
mapped code, and a returned mask that is zero or differs from the request is
`scorer.backend_unavailable`. When the symbol is absent, only an unambiguous CPU request is
accepted; `gpu` and `auto` fail closed. There is no silent CPU substitution, no host
probing, and no "try GPU, then fall back" behavior. A library that advertises CPU but not
GPU rejects `gpu` and `auto`.

The scorer reports `scorer.backend_unavailable` before initialization, so a rejected device
never starts the mining loop.

## Initialization

`glyph_scorer_init(mining_seed)` takes the provider epoch `spectrumDigest` from the decoded
task artifact — exactly 32 bytes, not the job `seed` and not the identity public key. It
derives the random pool and installs the process context used by the scoring call. A job
whose artifact carries no mining seed does not start the scorer thread.

Initialization is CPU-bound and runs on the scorer thread after the UI has already
published `ScorerState::Loading`. On failure the state becomes `Unavailable` with the
typed code (`scorer.init_failed` for a non-zero init status) and mining does not start.

## Scoring input

For each job the engine builds one `ScoreInput`:

| Field | Source |
| --- | --- |
| `targets`, `shift_limit` | decoded task artifact |
| `parent_ann` | `job.parent.ann`, exactly 34 816 bytes, passed verbatim |
| `parent_shift` | `job.parent.shift`, required and at most 168; the virtual root uses `0` when the field is absent |
| `parent_is_root` | `job.parent.tick == 0 && job.parent.index == 0xffff_ffff` |
| `public_key` | artifact `publicKey`, else the job `seed` |
| `anchor_digest` | `job.anchor.digest` |
| `threshold` | `job.thresholds.pool` parsed as an unsigned integer |
| `nonce` | the generated 32-byte candidate nonce |

The ABI call refuses empty targets or parent ANN (`scorer.invalid_input`), a parent shift
above 168 or above `shiftLimit` (`scorer.invalid_parent_shift`), and a threshold that does
not fit `uint32` (`scorer.threshold`). Results are checked before use: the score must fit
16 bits (the algorithm's domain is `0..8760`), the child shift must fit a byte, and a
non-sentinel parent shift must be at most 168; otherwise `scorer.invalid_result`.

The pool threshold is the provider's maximum allowed error count. The local result is
advisory: the pool re-scores every accepted share and the provider verdict is authoritative
for credit.

## Candidate gate

A candidate is submitted only if it passes every rule below, in order:

1. `shift <= shift_limit`; otherwise `shift_above_limit`.
2. `shift > 0 || score <= threshold`; otherwise `score_below_floor`. This is the frame-0
   error floor.
3. For the virtual root, accept here. For any other parent, both parent ratings must be
   present; otherwise `parent_rating_unavailable`.
4. A parent error equal to core's sentinel `0xffff_ffff` is rejected, never repaired:
   `parent_rating_unavailable`.
5. The re-rated parent shift must equal the job's `parentShift`; otherwise
   `parent_shift_mismatch`. This is a fatal scorer error in the mining loop, because the
   library and job disagree about the task frame.
6. Beat the parent: a higher child shift wins; at equal shift the child score must be
   strictly lower. Otherwise `parent_not_beaten`.

The best local candidate is tracked independently: higher shift first, then lower score; a
tie keeps the first candidate. `ranking` is the library's decimal string and is displayed
but not used for the depth comparison.

## Nonces

The engine searches the job's inclusive numeric nonce range, starting at `job.nonce.min`
and stopping at `job.nonce.max`. Each search index produces one 32-byte bpp9000 ant-mode
nonce and a decimal string for the share payload:

```text
byte 0   = 1                      algorithm bpp9000
byte 1   = (2 << 4) | l            wiring mode 2, l in 1..=10
byte 2   = k                       mutation count, 0..=255
bytes 3..31                        free OS entropy
```

`l` is drawn uniformly from 1..=10 and `k` from 0..=255 using rejection sampling over OS
entropy. The numeric index is incremented with overflow checking; the loop stops when the
range is exhausted. The `share.nonce` field is the decimal index, while `solution` is the
32-byte nonce, so a resend of the same candidate is byte-identical.

When the job carries `walk`, the sampler uses the job's arms and salt instead:

```text
byte 0   = 1                      algorithm bpp9000
byte 1   = (2 << 4) | l            l from the selected arm, 1..=10
byte 2   = k                       k from the selected arm, 0..=255
bytes 3..8                         zero
bytes 8..16                        fresh 64-bit counter, little-endian
bytes 16..24                       job walk salt, little-endian
bytes 24..32                       zero
```

The arm is chosen in proportion to its positive integer weight. A root cut walk
(`walk.cut` + `walk.cutSteps`) asks the native scorer's `glyph_scorer_craft` for counters
whose opening steps rewire every listed slot (`cut:S:slots`); those counters replace the
fresh counter. A missing craft symbol, a deadline, or an empty search falls back to fresh
entropy and retries later, so the miner keeps producing valid shares even when the cut
search cannot run. `share.nonce` remains the in-range numeric hint; dedup is by
`(jobId, sha256(solution))`.

Jobs without `walk` keep the legacy uniform sampler above unchanged.

## Scoring loop

`spawn_scorer` starts one OS thread per job. The thread:

1. loads the library and selects the backend;
2. sends `Initializing`, initializes the context, then sends `Ready` with library metadata;
3. validates the nonce range (`min <= max`);
4. loops: generate a nonce, call the scorer, apply the gate, and publish each accepted
   candidate;
5. emits progress every 250 ms with attempts, elapsed time, candidates, best candidate, and
   the next numeric nonce;
6. stops on a stop flag, range exhaustion, a fatal scorer error, or a closed event channel.

Progress events use `try_send` and are dropped when the bounded event channel is full;
candidate, ready, unavailable, fatal, and stopped events use a blocking send. The runtime
never touches the library handle.

Every accepted candidate becomes a share: the mining runtime assigns a fresh UUIDv7
`shareId` and ULID message id, persists the pending record when the store is configured,
then hands the share to the GPP/1 client. The client applies the protocol-level in-flight
cap and may queue it; see [`PROTOCOL.md`](PROTOCOL.md).

## Failure behavior

| Condition | Result |
| --- | --- |
| No candidate path | `scorer.library_missing`; scorer `Unavailable`, mining does not start |
| Every path fails to load | `scorer.unavailable` (or the single candidate's code) |
| Missing symbol or ABI not 2 | `scorer.abi_mismatch` |
| Unknown or missing CPU backend | `scorer.abi_mismatch` |
| Version string empty | `scorer.version_unreadable` |
| Requested GPU/auto on a CPU-only library | `scorer.backend_unavailable` |
| Init status non-zero | `scorer.init_failed` |
| Scoring call non-zero | mapped scorer code; worker stops with a fatal state |
| Parent shift disagreement | `scorer.parent_shift_mismatch`; worker stops |
| Thread exits | worker state `Stopped`, reason `scorer thread exited`; the miner keeps running |

A fatal scorer failure stops the worker but never submits an unscored candidate. On the
next job or reconnect the worker is restarted from the current nonce position when one is
available.

## Verification

```sh
cargo test -p glyph-scorer
cargo test -p glyph-scorer --test scorer
```

The tests cover device mask mapping and exact-name parsing, the candidate gate and
best-candidate rule, nonce construction and range walking, library candidate precedence and
cache naming, and the typed error for a missing library. They require no release artifact
or installed scorer library.

## Integrity and licensing

The scorer library is trusted local code. There is no signature scheme; the release
manifest SHA-256, the installer's `SHA256SUMS` check, and the updater's pre-install
checksum are the current integrity controls. The miner is Apache-2.0; the scorer
repository's own code is Apache-2.0, while its vendored `qubic/core` kernels retain the
upstream source-available anti-military license. The miner redistributes only the compiled
library and does not relicense it.
