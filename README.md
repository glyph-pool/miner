# Glyph Pool Miner

Terminal miner for the Glyph Pool Qubic mining pool. The miner is a Rust binary
using OpenTUI's native Rust renderer. It connects to the pool with a secret Rig
ID, speaks GPP/1 over WSS and MessagePack, and delegates scoring to the native
`libglyph_scorer` library through its C ABI.

There is no JavaScript runtime, no Bun, and no scorer worker script. Scoring
runs on a dedicated Rust thread inside the miner process.

**Platforms:** Linux x86_64 and Windows x86_64 only. No ARM or macOS builds.

## What it does

- Connects with a Rig ID created in the pool dashboard; no account login.
- GPP/1 handshake, capability negotiation, heartbeat, reconnect, resume,
  epoch/job/difficulty, share submission, verdicts, credit and hashrate.
- Fetches the task artifact over HTTPS, verifies its SHA-256, and decodes the
  targets before scoring.
- Loads the scorer library from an explicit path, beside the executable, or the
  cache. A missing library is a typed state, never a crash.
- One operations page: header, summary, hashrate (live, 30-minute line,
  CPU/GPU breakdown), shares, pool, per-device CPU/GPU cards, performance
  averages, and a bottom log. `Ctrl+K` opens every setting with its source.
- Checks stable, beta, and nightly releases; verifies both binary and scorer
  checksums; installs atomically and keeps a rollback pair.

## Requirements

- A terminal of at least 80 columns × 24 rows.
- Linux x86_64 with glibc 2.32+, or Windows 10 1809+ x64.
- The bundled scorer library beside the binary:
  `libglyph_scorer.so` on Linux, `libglyph_scorer.dll` on Windows.
- Network access to `https://api.pool.glyphq.org` and
  `wss://api.pool.glyphq.org/gpp/v1`.

## Install

The installer downloads the binary, the matching scorer library, and
`SHA256SUMS`, verifies both SHA-256 values, and replaces each file atomically.
It never invokes `sudo`.

Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/glyph-pool/miner/main/install.sh | sh
sh install.sh --channel beta
sh install.sh --version 0.2.10
sh install.sh --prefix /opt/glyph/bin
sh install.sh --dry-run
sh install.sh --rollback
```

Windows PowerShell:

```powershell
irm https://raw.githubusercontent.com/glyph-pool/miner/main/install.ps1 | iex
.\install.ps1 -Channel beta -Version 0.2.10
```

Linux installs `${PREFIX:-$HOME/.local/bin}/glyph-miner` and
`libglyph_scorer.so`; Windows installs to `%LOCALAPPDATA%\GlyphPool` by default.
The previous pair is kept as `<file>.rollback`.

## First run

Create a rig in the pool dashboard, then run the miner and paste the Rig ID into
the hidden prompt. The credential is stored at
`~/.config/glyph-pool/credentials` with mode `0600` on Unix.

```sh
glyph-miner
# automation; the value is visible to the process list
GLYPH_RIG_ID='<rig-id>' glyph-miner
```

`Ctrl+K` shows the masked Rig ID, storage path, release channel, scorer
backend/ABI, device, threads, lane, accounting mode, and update state. Press
`?` for the keymap. `q` quits; pending shares require confirmation.

## Build and test

Rust 1.88 or later is required. OpenTUI's native library is downloaded by the
pinned fetch script; it is not committed.

```sh
scripts/fetch-opentui.sh --platform linux-x64
cargo build --release --package glyph-miner
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
./target/release/glyph-miner --version
```

Windows CI builds on `windows-latest` with the MSVC target and the static
OpenTUI archive. The binary is self-contained; the scorer DLL is shipped beside
it.

## Commands

```text
glyph-miner [options]
glyph-miner update [--channel <name>] [--check] [--allow-downgrade] [--rollback]

  --config <path>          Config TOML path
  --api-url <url>          Pool HTTP API origin
  --ws-url <url>           GPP/1 WebSocket origin
  --scorer <path>          Scorer shared-library path
  --device <mode>          cpu | gpu | auto
  --rig <id>               Rig ID credential
  --accounting-mode <mode> solo | pplns
  --channel <name>         stable | beta | nightly
  --auto-update <mode>     notify | off
```

## Configuration

CLI flags override environment variables, which override
`~/.config/glyph-pool/config.toml`, which overrides defaults.

| Variable | Default | Purpose |
| --- | --- | --- |
| `GLYPH_POOL_API_URL` | `https://api.pool.glyphq.org` | Pool HTTP API origin |
| `GLYPH_POOL_WS_URL` | `wss://api.pool.glyphq.org` | GPP/1 WebSocket origin |
| `GLYPH_SCORER_LIB` | unset | Authoritative scorer path; no fallback |
| `GLYPH_SCORER_PATH` | bundled | Scorer path override |
| `GLYPH_SCORER_DEVICE` | `cpu` | `cpu`, `gpu`, or `auto`; GPU fails closed until a kernel ships |
| `GLYPH_RIG_ID` | unset | Secret Rig ID credential |
| `GLYPH_ACCOUNTING_MODE` | pool setting | `solo` or `pplns` |
| `GLYPH_MINER_CHANNEL` | `stable` | `stable`, `beta`, or `nightly` |
| `GLYPH_MINER_AUTO_UPDATE` | `notify` | `notify` or `off` |
| `GLYPH_MINER_MANIFEST_URL` | channel default | Hosted manifest override |
| `GLYPH_MINER_RELEASES_BASE_URL` | GitHub Releases | Release base override |
| `GLYPH_MINER_INSTALL_PATH` | current executable | Self-update target |

Never put Rig IDs, passwords, or session tokens in the TOML file, `.env`, or a
shell history. `--rig` exists for automation and exposes the value to the
process list. See [`docs/CONFIG.md`](docs/CONFIG.md) for validation and paths.

## Releases

`glyph-miner update` verifies the manifest, ABI, and both SHA-256 values,
downloads to temporary files, and installs both files. A checksum, ABI, or
download failure leaves the installed pair untouched. `--rollback` restores the
previous pair. Startup checks are notify-only.

Release assets are `glyph-miner-linux-x64`,
`glyph-miner-windows-x64.exe`, the matching scorer library, SPDX SBOMs,
`SHA256SUMS`, and `manifest.json`. See
[`docs/RELEASE.md`](docs/RELEASE.md).

## Boundaries

- The pool is the only party that talks to the mining provider and Qubic.
- The miner never contacts a provider or node directly.
- The scorer is local and advisory; the pool re-scores every share and the
  provider verdict is authoritative for credit.
- Task artifacts are content-addressed and verified before use.
- GPP/1 is defined in the `protocol` repository; this crate implements the
  wire contract from that spec and its fixtures.

## Layout

```text
crates/gpp-core      MessagePack, envelopes, payloads, IDs, artifact decode
crates/gpp-client    WebSocket session, resume, outbox
crates/glyph-scorer  C ABI loader, device selection, rating, nonce
crates/mining        runtime, scorer thread, snapshots, persistence
crates/config        CLI/env/TOML precedence, credentials
crates/update        manifest, channels, checksum, install/rollback
crates/ui            OpenTUI shell, widgets, pages
crates/glyph-miner   binary entrypoint
```

### Leases

One lease per GPU, never more than one lease for the same GPU.

- **GPU rigs:** run one command with no lane argument. The miner starts one
  worker per GPU automatically: each claims a free local GPU with an OS lock,
  pins `CUDA_VISIBLE_DEVICES`, and the pool assigns its lease lane. The parent
  keeps the TUI for its own GPU; the other workers are headless and stop with
  the parent. More workers than GPUs fails with `gpu.busy` instead of sharing a
  device.
- **CPU rigs:** one process, exactly one lease.
- `--lane` is only a local GPU-index override for unusual environments; it
  disables the automatic fan-out and is never sent to the pool.
