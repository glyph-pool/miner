# Glyph Pool Miner

Terminal miner for the Glyph Pool Qubic mining pool, built with Bun and OpenTUI
(`@opentui/core` + `@opentui/react`). It connects to the pool with a secret Rig ID,
speaks GPP/1 over WSS + MessagePack, and delegates all scoring to the native
`libglyph_scorer` shared library.

**Status:** the miner runtime is implemented for the rig-credential, GPP/1, scoring, TUI and
release slices. There is no account login: a user creates a rig in the pool dashboard and enters
the Rig ID once. Implemented today:

- rig credential validation, `0600` storage, replacement and forget;
- GPP/1 WebSocket client: hello/welcome, version and capability negotiation, heartbeat,
  reconnect, resume, epoch/job/difficulty, share submission, verdicts, credit snapshots and
  hashrate reports;
- verified `glyph-task-v1` artifact download by content hash and the ANN/scorer worker over the
  ABI v2 shared library;
- live dashboard, mining and ANN pages, a read-only payouts page backed by the pool's
  `GET /v1/rig/ledger` snapshot, a live status bar, settings/update UI, pause/reconnect controls,
  and the checksum-verified installer/updater.

Remaining gaps:

- `src/components/progress` and `src/components/sparkline` are reserved directories with no
  implementation;
- no release tag has been published from this checkout, although the release workflow exists.

## Purpose

- Connect with a secret Rig ID created in the pool dashboard; no username, password,
  session token, or registration flow.
- Connect to the pool's GPP/1 WebSocket endpoint, negotiate version/capabilities, resume
  sessions, receive epoch phase and job pushes, and submit shares with idempotency keys.
- Render a multi-page TUI for dashboard, mining, ANN colony tree, payouts, and settings at
  a minimum 80×24 terminal.
- Load and supervise the `libglyph_scorer` native library; never implement scoring in the
  TypeScript hot path.
- Keep all mining lifecycle traffic going through the pool. The miner never contacts a
  Qubic node.
- Check for and install checksum-verified releases on stable, beta, and nightly channels.

## Requirements

- Bun `>= 1.4.0`
- A terminal of at least 80 columns × 24 rows
- A platform build: Linux x64, Linux arm64, or macOS arm64
- The bundled `libglyph_scorer` shared library beside the binary; for source runs, set
  `GLYPH_SCORER_LIB` or `scorer_path` to a release library
- Network access to `https://api.pool.glyphq.org` and `wss://api.pool.glyphq.org/gpp/v1`

## Install

The installer detects the platform, downloads the binary, the matching scorer library, and
`SHA256SUMS`, verifies both SHA-256 values, and replaces each installed file atomically
without `sudo`.

```sh
sh install.sh
sh install.sh --channel beta
sh install.sh --version 0.1.0
sh install.sh --prefix /opt/glyph/bin
sh install.sh --dry-run
```

It installs `${PREFIX:-$HOME/.local/bin}/glyph-miner` and
`${PREFIX:-$HOME/.local/bin}/libglyph_scorer.{so,dylib}`, keeping the previous pair as
`<file>.rollback` for `install.sh --rollback`, and prints PATH guidance when the directory
is not on `PATH`. Re-running is idempotent and preserves the config file and stored Rig ID.
See [`docs/RELEASE.md`](docs/RELEASE.md) for channels, the manifest, and pinned rollback.

## First run

Create a rig in the pool dashboard, then start the miner and paste the Rig ID into the
hidden field. The credential is stored at `~/.config/glyph-pool/credentials` with mode
`0600`; it is never written to the config file or logs.

```sh
glyph-miner
# or, for automation:
GLYPH_RIG_ID='<rig-id>' glyph-miner
```

Settings (`5`) shows the masked Rig ID, storage path, release channel, install path, and
update state. `e` replaces the Rig ID, `x` forgets the local copy, and `u` checks for an
update. The pool validates the credential on connect; the miner does not call a separate
rig-validation endpoint. See [`docs/AUTH.md`](docs/AUTH.md).

## Commands

```sh
bun install            # install dependencies, commit bun.lock
bun run dev            # run the TUI with watch mode
bun run start          # run the TUI
bun run typecheck      # tsc --noEmit
bun run test           # test suite
bun run lint           # biome check
bun run format         # biome check --write
bun run build:linux-x64
bun run build:linux-arm64
bun run build:darwin-arm64

glyph-miner --version
glyph-miner --help
glyph-miner update --check
glyph-miner update --channel beta
glyph-miner update --allow-downgrade
```

Build scripts compile `src/cli.tsx` into a standalone binary under `dist/` using
`bun build --compile`. The Linux x64 build was verified locally; the other targets require
their platform-specific OpenTUI native package.

## Configuration

Copy `.env.example` to `.env` for local development. CLI flags override environment
variables, which override `~/.config/glyph-pool/config.toml`, which overrides built-in
defaults.

| Variable | Default | Purpose |
| --- | --- | --- |
| `GLYPH_POOL_API_URL` | `https://api.pool.glyphq.org` | Pool HTTP API base |
| `GLYPH_POOL_WS_URL` | `wss://api.pool.glyphq.org` | GPP/1 WebSocket origin |
| `GLYPH_SCORER_PATH` | bundled | Explicit scorer shared-library path override |
| `GLYPH_SCORER_LIB` | unset | Authoritative scorer library override (no fallback) |
| `GLYPH_SCORER_DEVICE` | `cpu` | `cpu`, `gpu`, or `auto`; GPU/auto fail closed until a GPU kernel ships |
| `GLYPH_RIG_ID` | unset | Secret Rig ID credential |
| `GLYPH_MINER_CHANNEL` | `stable` | `stable`, `beta`, or `nightly` |
| `GLYPH_MINER_AUTO_UPDATE` | `notify` | `notify` or `off` |
| `GLYPH_MINER_MANIFEST_URL` | channel default | Override the release manifest URL |
| `GLYPH_MINER_RELEASES_BASE_URL` | GitHub Releases | Override the release base for manifests and the installer |
| `GLYPH_MINER_INSTALL_PATH` | compiled path | Override the self-update target |

Passwords, Rig IDs, and resume tokens never belong in `.env`, the TOML file, or CLI
arguments; `--rig` exists for automation but exposes the value to the process list. See
[`docs/CONFIG.md`](docs/CONFIG.md) for the full key list and precedence rules.

## Releases and updates

`glyph-miner update` verifies the manifest and both SHA-256 values, downloads the binary and
scorer library to temporary files, and installs both while preserving their modes. A
checksum, ABI, or download failure leaves the installed pair untouched; the previous pair
is available through `glyph-miner update --rollback`. Startup checks are notify-only.

See [`docs/RELEASE.md`](docs/RELEASE.md) for channels, the manifest schema, the release
workflow, and pinned rollback. The workflow is implemented; no release tag exists yet.

## Protocol and scoring boundaries

- No npm protocol package exists or is used. GPP/1 codecs and schemas live in
  `src/lib/protocol`, derived from the canonical spec and conformance fixtures in the
  `protocol` repository.
- Every submitted share is re-scored by the pool; the provider verdict is authoritative for
  credit. The local score is advisory and diagnostic.
- Task artifacts are fetched out of band over HTTPS by SHA-256 content address and verified before
  use. The current pool serves them from Postgres via `GET /v1/tasks/:sha256`; R2 is a target.
  They are never inlined into job frames.
- The miner never contacts the provider or a Qubic node directly. All mining lifecycle
  traffic goes through the pool.

## Layout

```text
miner/
├── .github/workflows/
│   ├── ci.yml               # org reusable Bun CI caller
│   └── release.yml          # native release builds, SHA256SUMS, manifest.json
├── docs/
│   ├── ANN.md          # colony tree visualization design
│   ├── AUTH.md         # Rig ID creation, storage, rotation
│   ├── CONFIG.md       # CLI/env/TOML precedence and keys
│   ├── PROTOCOL.md     # GPP/1 client implementation notes
│   ├── RELEASE.md      # channels, manifest, installer, updater, rollback
│   ├── SCORER.md       # scorer shared-library loading, ABI, resolution
│   └── TUI.md          # navigation, 80×24 layout, wireframes, states
├── install.sh          # no-sudo, checksum-verified installer
├── src/
│   ├── pages/          # rig prompt, dashboard, mining, ann, payouts, settings
│   ├── components/     # header, nav, status-bar, ann-canvas, keymap, modal,
│   │                   # rule, update banner; progress/ and sparkline/ are reserved
│   ├── lib/
│   │   ├── rig/        # Rig ID validation, 0600 storage, manager
│   │   ├── mining/     # session runtime, controller/state, nonce loop, share queue
│   │   ├── protocol/   # GPP/1 client, codec, messages, artifact, task
│   │   ├── scorer/     # FFI ABI, rating, worker protocol and worker
│   │   ├── update/     # manifest, channels, semver, checksum, atomic replace
│   │   ├── api/        # placeholder; the miner uses GPP/1, not a REST client
│   │   ├── config/, store/, format/
│   │   └── version.ts  # package.json is the version source
│   └── theme/          # palette, glyphs, layout tokens
├── test/               # config, rig credential, release/update tests
├── .env.example        # non-secret local configuration
├── biome.jsonc
├── commitlint.config.mjs
├── lefthook.yml        # pre-commit biome + typecheck, commit-msg commitlint
├── tsconfig.json
├── Dockerfile          # reproducible compile stage
└── package.json
```

## Docker

The `Dockerfile` pins a Bun version, installs with `--frozen-lockfile`, compiles a
self-contained binary, and copies only that binary and CA certificates into a non-root
runtime image. It is a reproducible compile stage, not a production deployment recipe for
a TUI; run it with an attached TTY.

## License

Apache-2.0. See [`LICENSE`](LICENSE).
