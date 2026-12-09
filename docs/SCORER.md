# Scorer library

The miner does not implement bpp9000 or any scoring arithmetic in TypeScript. It loads the
native `libglyph_scorer` shared library with `bun:ffi` and calls the C ABI documented in
[`scorer/docs/FFI.md`](../../scorer/docs/FFI.md). There is no sidecar subprocess and no
scoring protocol between processes.

The ABI version is **2**. The library is CPU-only in this release; GPU is reserved and not
advertised.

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

## Verification

Before initializing a job the loader checks the loaded library:

- `glyph_scorer_abi_version()` must equal `2`; otherwise `scorer.abi_mismatch`.
- `glyph_scorer_cpu_backend()` must report `avx512`, `avx2`, or `scalar`; the selected
  backend and ABI are reported in the ready state and UI.
- Required symbols `glyph_scorer_version`, `glyph_scorer_init`,
  `glyph_score_with_parent` (or the root-only `glyph_score` fallback), and
  `glyph_scorer_shutdown` must exist.
- `glyph_scorer_cpu_feature_mask()` is reported when present; it is diagnostic only.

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
- ABI mismatch: `scorer.abi_mismatch`; mining pauses and the offending path is shown.
- Initialization or scoring failure: `scorer.init_failed` / a mapped negative scorer code;
  the worker reports it and stops the run.
- A crash or worker error terminates that worker; in-flight nonce ranges are retried from
  the snapshot on the next job start. The miner does not kill the TUI and does not submit
  unscored work.

The scorer library is trusted local code. There is no signature scheme yet; SHA-256 from
the release manifest and installer checksums are the current integrity check.
