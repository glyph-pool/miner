# Glyph Pool Miner

Terminal miner for the Glyph Pool Qubic mining pool, built with Bun and OpenTUI
(`@opentui/core` + `@opentui/react`). It speaks GPP/1 over WSS + MessagePack, keeps a
persistent session with the pool, and delegates all scoring to the native `glyph-scorer`
stdio sidecar.

**Status:** the local auth vertical slice is implemented. The TUI signs in with username and
password against the pool, validates the better-auth bearer session, stores the token in
`Bun.secrets`, and falls back to `~/.config/glyph-pool/credentials` with mode `0600` when no
OS keyring is available. The authenticated shell has dashboard, mining, ANN, payouts, and
settings pages; mining, protocol, scoring, and ledger features remain unimplemented and show
explicit empty states.

## Purpose

- Authenticate with the pool using username/password via better-auth and a bearer token
  stored in `Bun.secrets`.
- Connect to the pool's GPP/1 WebSocket endpoint, negotiate version/capabilities, resume
  sessions, receive epoch phase and job pushes, and submit shares with idempotency keys.
- Render a multi-page TUI for login, dashboard, mining, ANN colony tree, payouts, and
  settings at a minimum 80×24 terminal.
- Spawn and supervise `glyph-scorer` as a stdio sidecar; never implement scoring in the
  TypeScript hot path.
- Keep all mining lifecycle traffic going through the pool. The miner never contacts a
  Qubic node.

## Requirements

- Bun `>= 1.4.0`
- A terminal of at least 80 columns × 24 rows
- `glyph-scorer` on `PATH`, or configured via `GLYPH_SCORER_PATH` / config / CLI
- Network access to `https://api.pool.glyphq.org` and `wss://api.pool.glyphq.org/gpp/v1`

## Commands

```sh
bun install            # install dependencies, commit bun.lock
bun run dev            # run the TUI with watch mode
bun run start          # run the TUI
bun run typecheck      # tsc --noEmit
bun run test           # vitest (passes with no tests in the scaffold)
bun run lint           # biome check
bun run format         # biome check --write
bun run build:linux-x64
bun run build:linux-arm64
bun run build:darwin-arm64
```

Build scripts compile `src/cli.tsx` into a standalone binary under `dist/` using
`bun build --compile`. The Linux x64 build was verified locally; the other targets require
their platform-specific OpenTUI native package.

## Layout

```text
miner/
├── .github/workflows/ci.yml   # org reusable Bun CI caller
├── docs/
│   ├── ANN.md          # colony tree visualization design
│   ├── AUTH.md         # better-auth login, token storage, rotation
│   ├── CONFIG.md       # CLI/env/TOML precedence and keys
│   ├── PROTOCOL.md     # GPP/1 client implementation notes
│   ├── SCORER.md       # glyph-scorer sidecar lifecycle
│   └── TUI.md          # navigation, 80×24 layout, wireframes, states
├── src/
│   ├── pages/          # login, dashboard, mining, ann, payouts, settings
│   ├── components/     # header, nav, status-bar, progress, sparkline, ann-canvas,
│   │                   # keymap, modal
│   ├── lib/            # api, auth, config, protocol, store, format, secrets
│   └── theme/          # palette, glyphs, layout tokens
├── .env.example        # non-secret local configuration
├── biome.jsonc
├── commitlint.config.mjs
├── lefthook.yml        # pre-commit biome + typecheck, commit-msg commitlint
├── tsconfig.json
├── Dockerfile          # reproducible compile stage
└── package.json
```

The scaffold uses `.gitkeep` files so the directory contract is visible before code lands.

## Configuration

Copy `.env.example` to `.env` for local development. The three environment variables are:

| Variable | Default | Purpose |
| --- | --- | --- |
| `GLYPH_POOL_API_URL` | `https://api.pool.glyphq.org` | Pool HTTP API base |
| `GLYPH_POOL_WS_URL` | `wss://api.pool.glyphq.org` (miner appends `/gpp/v1`) | GPP/1 WebSocket endpoint |
| `GLYPH_SCORER_PATH` | `glyph-scorer` | Native scorer binary or `PATH` name |

CLI flags override environment variables, which override
`~/.config/glyph-pool/config.toml`, which overrides built-in defaults. Passwords and bearer
tokens never belong in `.env`, the TOML file, or CLI arguments. See
[`docs/CONFIG.md`](docs/CONFIG.md) for the full key list and precedence rules.

## Protocol and scoring boundaries

- No npm protocol package exists or is used. GPP/1 codecs and schemas live in
  `src/lib/protocol`, derived from the canonical spec and conformance fixtures in the
  `protocol` repository.
- Every accepted share is re-scored by the pool; the provider verdict is authoritative for
  credit. The local sidecar score is advisory and diagnostic.
- Task artifacts are fetched out of band over HTTPS/R2 by SHA-256 content address and
  verified before use. They are never inlined into job frames.
- The miner never contacts the provider or a Qubic node directly. All mining lifecycle
  traffic goes through the pool; the provider API is used by the pool, not the miner.

## Docker

The `Dockerfile` pins a Bun version, installs with `--frozen-lockfile`, compiles a
self-contained binary, and copies only that binary and CA certificates into a non-root
runtime image. It is a reproducible compile stage, not a production deployment recipe for
a TUI; run it with an attached TTY. The Docker build stage compiles the real
`src/cli.tsx` entrypoint.

## License

Apache-2.0. See [`LICENSE`](LICENSE).
