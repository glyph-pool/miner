# Scorer library

The miner does not implement bpp9000 or any scoring arithmetic in TypeScript. It loads the
native `libglyph_scorer` shared library with `bun:ffi` and calls the C ABI documented in
[`scorer/docs/FFI.md`](../../scorer/docs/FFI.md). There is no sidecar subprocess and no
scoring protocol between processes.

The ABI version is **2**. The library is CPU-only in this release; GPU is reserved and not
advertised. The miner still models device choice explicitly (see
[Device selection](#device-selection)) so a GPU build is a configuration change, not a
silent behavior change.

## Bundled install layout

A release installs two files beside each other:

```text
<prefix>/glyph-miner                 # Bun binary, mode 0755
<prefix>/libglyph_scorer.so          # Linux, mode 0755
<prefix>/libglyph_scorer.dylib       # macOS, mode 0755
```

The installer and updater download the platform-local scorer asset published by the
matching scorer release, verify its SHA-256, and rename it into `<prefix>` together with the
binary. The previous pair is kept as `<file>.rollback` for an explicit rollback.

The same release file is also available at the cache path
`$XDG_CACHE_HOME/glyph-pool/scorer/libglyph_scorer.{so,dylib}` (or
`~/.cache/glyph-pool/scorer/...` when `XDG_CACHE_HOME` is unset or relative). The loader
checks that cache after the executable directory; it is a fallback, not a copy the installer
requires.

## Resolution order

At load time the miner builds an ordered candidate list:

1. `GLYPH_SCORER_LIB` — authoritative when set; no fallback if it fails.
2. `scorer_path` in `config.toml`, `GLYPH_SCORER_PATH`, or `--scorer` — an explicit library
   path. Because it is explicit, it is tried before the automatic locations.
3. The directory containing the compiled binary (`process.execPath`), using
   `libglyph_scorer.so` on Linux and `libglyph_scorer.dylib` on macOS. This is the normal
   release path.
4. `$XDG_CACHE_HOME/glyph-pool/scorer/libglyph_scorer.{so,dylib}`.

Running from source (`bun src/cli.tsx`) skips candidate 3 because `process.execPath` is the
Bun runtime, not the miner. Set `GLYPH_SCORER_LIB` or `scorer_path` in that case.

Candidates are tried in order. The first library that exports the expected ABI wins; its
resolved path is shown in the Mining and Settings views. If every candidate fails, mining
does not start and the view shows `scorer.unavailable` with the attempted paths. The miner
never fabricates a score or silently falls back to a different scoring implementation.

## Device selection

The miner's device mode is resolved like every other setting: `--device` on the command
line, then `GLYPH_SCORER_DEVICE`, then `device` in `config.toml`, then the default `cpu`
(see [`CONFIG.md`](CONFIG.md)). The worker passes the mode to the library instead of
guessing from the host:

| Mode | Requested mask | Today |
| --- | --- | --- |
| `cpu` | `GLYPH_SCORER_BACKEND_CPU` (`1`) | Selected and used |
| `gpu` | `GLYPH_SCORER_BACKEND_GPU` (`2`) | `scorer.backend_unavailable` |
| `auto` | `CPU+GPU` (`3`) | `scorer.backend_unavailable` |

After loading and ABI verification, the worker calls
`glyph_scorer_select_backend(requested, &selected, error, error_len)` and requires a zero
return before `glyph_scorer_init`. A negative return (today
`GLYPH_SCORER_ERR_BACKEND_UNAVAILABLE = -13`) is reported as
`scorer.backend_unavailable`; the run does not start and no CPU work is substituted. The
Mining, Dashboard, and Settings views show the configured device, and the status bar shows
it beside scorer health. The ready state also reports the library's
`glyph_scorer_capabilities()` mask.

`auto` is deliberately a CPU|GPU request, not "try GPU then quietly use CPU". In a CPU-only
build that request fails closed, exactly like `gpu`. An operator who wants CPU work asks
for `cpu`.

### GPU kernel blocker

No GPU scoring kernel exists in this repository. `glyph_scorer_capabilities()` returns
`GLYPH_SCORER_BACKEND_CPU`, and `glyph_scorer_select_backend()` rejects any mask containing
the GPU bit with `GLYPH_SCORER_ERR_BACKEND_UNAVAILABLE`. A GPU helper that is not bit-exact
against the CPU paths must not be advertised.

A future GPU backend must meet this contract before the miner will report it available:

- **Hardware and driver:** an x86_64 or aarch64 host with a vendor-supported accelerator
  and a working CUDA (or OpenCL) runtime/driver that the scorer library can initialize at
  startup. A device that fails initialization is absent, not emulated.
- **Toolchain:** an explicit opt-in build (`GLYPH_SCORER_ENABLE_GPU=ON`) linking a real
  backend; the default build stays CPU-only and ships no GPU code.
- **Correctness:** byte-exact `score`, `shift`, `ranking_key`, `parent_error`, and
  `parent_shift` for every input, verified against the CPU scalar/AVX2/AVX-512 paths and the
  pinned epoch-243 fixture. No tolerance and no fallback that fabricates a score.
- **Failure semantics:** allocation, launch, and driver failures are typed negative scorer
  codes; a failed walk is rejected, never scored as zero.
- **Ownership and determinism:** caller-owned buffers at the ABI boundary, no retained host
  pointers, no floating point or nondeterministic reductions in the scoring path.

The interface is frozen in
[`scorer/docs/GPU.md`](../../scorer/docs/GPU.md) and
[`scorer/docs/FFI.md`](../../scorer/docs/FFI.md); the miner side needs no ABI change when
that backend lands.

## Verification

Before initializing a job the loader checks the loaded library:

- `glyph_scorer_abi_version()` must equal `2`; otherwise `scorer.abi_mismatch`.
- `glyph_scorer_cpu_backend()` must report `avx512`, `avx2`, or `scalar`; the selected
  backend and ABI are reported in the ready state and UI.
- Required symbols `glyph_scorer_version`, `glyph_scorer_init`,
  `glyph_score_with_parent` (or the legacy `glyph_score` root fallback), and
  `glyph_scorer_shutdown` must exist.
- `glyph_scorer_cpu_feature_mask()` is reported when present; it is diagnostic only.
- For a configured `gpu` or `auto` device, `glyph_scorer_select_backend()` must accept the
  requested mask. A CPU-only library rejects it with `scorer.backend_unavailable`.

The version string is printed as shipped, e.g. `glyph-scorer 0.1.0+g9f2c1a0b7d4e`. The
scorer release manifest records the same version, git SHA, ABI, and CPU dispatch note; the
updater refuses a manifest whose scorer ABI differs from the miner's expected ABI.

## Init and scoring

`glyph_scorer_init(mining_seed)` takes the provider epoch `spectrumDigest` (exactly 32
bytes), not the identity public key. It derives the random pool and installs the process
context used by `glyph_score_with_parent`. Initialization is CPU-bound (roughly seconds in
release builds) and runs in the dedicated Bun worker, not the UI thread.

The worker calls `glyph_score_with_parent` once per nonce with the task frames, parent ANN,
public key, nonce, anchor digest, and the provider threshold. The depth gate consumes both
the child rating and the parent re-rating; a parent sentinel
(`0xffff_ffff`) rejects the candidate. `glyph_score` is used only for a root parent when
`glyph_score_with_parent` is absent, and the miner refuses to score a non-root parent
without a parent rating.

The pool re-scores every accepted share; the local result is advisory and diagnostic. See
[`PROTOCOL.md`](PROTOCOL.md) for share submission and [`RELEASE.md`](RELEASE.md) for the
release contract.

## Failure behavior

- Missing library: `scorer.unavailable`; mining pauses.
- Requested GPU or auto device on a CPU-only library: `scorer.backend_unavailable`; mining
  does not start and the view shows the configured device and error message.
- ABI mismatch: `scorer.abi_mismatch`; mining pauses and the offending path is shown.
- Initialization or scoring failure: `scorer.init_failed` / a mapped negative scorer code;
  the worker reports it and stops the run.
- A crash or worker error terminates that worker; in-flight nonce ranges are retried from
  the snapshot on the next job start. The miner does not kill the TUI and does not submit
  unscored work.

The scorer library is trusted local code. There is no signature scheme yet; SHA-256 from
the release manifest and installer checksums are the current integrity check.
