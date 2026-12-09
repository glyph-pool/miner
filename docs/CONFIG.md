# Configuration

Configuration is resolved at startup into an immutable config object. Every source is
validated before the TUI opens; invalid configuration exits with a single-line error and a
non-zero status instead of rendering a half-configured UI.

## Sources and precedence

Highest priority wins:

1. CLI flags
2. Environment variables
3. `config.toml`
4. Built-in defaults

The config file is `~/.config/glyph-pool/config.toml`, or
`$XDG_CONFIG_HOME/glyph-pool/config.toml` when `XDG_CONFIG_HOME` is set to an absolute path.
`--config <path>` replaces the default path. A missing default file is fine (defaults and
env apply). A missing or unreadable file explicitly passed with `--config` is an error, not
a silent fallback.

```sh
glyph-miner --api-url http://127.0.0.1:4000 \
            --ws-url ws://127.0.0.1:4000 \
            --scorer /opt/glyph/bin/libglyph_scorer.so \
            --channel beta
```

## Environment variables

| Variable | Default | Notes |
| --- | --- | --- |
| `GLYPH_POOL_API_URL` | `https://api.pool.glyphq.org` | Origin only; no path, credentials, query, or fragment |
| `GLYPH_POOL_WS_URL` | `wss://api.pool.glyphq.org` | Origin only; the miner appends `/gpp/v1` |
| `GLYPH_SCORER_PATH` | bundled | Explicit scorer shared-library path override |
| `GLYPH_SCORER_LIB` | unset | Authoritative scorer library override; no fallback if set |
| `GLYPH_RIG_ID` | unset | Secret Rig ID credential; persisted to the `0600` file |
| `GLYPH_MINER_CHANNEL` | `stable` | `stable`, `beta`, or `nightly` |
| `GLYPH_MINER_AUTO_UPDATE` | `notify` | `notify` or `off` |
| `GLYPH_MINER_MANIFEST_URL` | channel default | Override the release manifest URL |
| `GLYPH_MINER_RELEASES_BASE_URL` | GitHub Releases | Override the release base for manifests and the installer |
| `GLYPH_MINER_INSTALL_PATH` | compiled path | Override the self-update target |

`NO_COLOR` is honored as a standard environment hint and behaves like `theme =
"monochrome"` plus no ANSI color attributes. It is not a substitute for the config keys
below; CLI `--no-color` wins if both are present.

The Rig ID is the only secret accepted from the environment. It is never written to the
config file. See [`AUTH.md`](AUTH.md) for its storage, rotation, and failure codes.

## CLI flags

```text
glyph-miner [options]

  --config <path>              Config TOML path (default: XDG config path)
  --api-url <url>              Pool HTTP API origin
  --ws-url <url>               GPP/1 WebSocket origin; /gpp/v1 is appended
  --scorer <path>              Scorer shared-library path (default: bundled)
  --rig <id>                   Secret Rig ID credential (or GLYPH_RIG_ID)
  --theme <name>               graphite | monochrome | high-contrast
  --ascii                      ASCII-only borders, sparklines, and tree glyphs
  --no-color                   Disable ANSI color (same as theme monochrome)
  --reduced-motion             Freeze animated views; data-driven updates only
  --channel <name>             stable | beta | nightly
  --auto-update <mode>         notify | off
  --help                       Print usage and exit 0
  --version                    Print miner version and exit 0

glyph-miner update [--channel <name>] [--check] [--allow-downgrade] [--rollback] [--config <path>]
glyph-miner update --help
```

There are no password, token, cookie, or API-key flags; `--rig` is the single credential
flag required by the rig flow. The parser rejects any argument whose name starts with
`--password`, `--token`, or `--secret` with `config.secret_on_cli`. The removed
`--username` flag fails with a message pointing to `--rig`.

## Config file

```toml
# ~/.config/glyph-pool/config.toml
# Never place passwords, Rig IDs, session tokens, cookies, or API keys in this file.

api_url = "https://api.pool.glyphq.org"
ws_url = "wss://api.pool.glyphq.org"
# scorer_path = "/opt/glyph/bin/libglyph_scorer.so"  # omit for bundled resolution

theme = "graphite"
ascii = false
color = true
reduced_motion = false

channel = "stable"
auto_update = "notify"
```

### Keys and validation

| Key | Type | Default | Validation |
| --- | --- | --- | --- |
| `api_url` | string | `https://api.pool.glyphq.org` | HTTPS origin; loopback HTTP allowed |
| `ws_url` | string | `wss://api.pool.glyphq.org` | WSS origin without path; loopback WS allowed |
| `scorer_path` | string | omitted | Explicit shared-library path; omit the key for bundled resolution |
| `theme` | string | `graphite` | `graphite`, `monochrome`, `high-contrast` |
| `ascii` | bool | `false` | Forces ASCII glyph set |
| `color` | bool | `true` | `false` behaves like monochrome |
| `reduced_motion` | bool | `false` | No animated sparkline/tree redraws |
| `channel` | string | `stable` | `stable`, `beta`, `nightly` |
| `auto_update` | string | `notify` | `notify`, `off` |
| `rig_id` | — | — | Forbidden in the file; use `--rig`/`GLYPH_RIG_ID`/prompt |

Unknown keys are errors, not warnings, so a typo cannot silently downgrade a setting. Type
mismatches and out-of-range values report the key and line. The TOML parser is `smol-toml`;
the resolved object is validated with `zod` in `src/lib/config`.

Path values accept a leading `~/` and are expanded against the current user's home
directory. Relative paths in the config file are resolved against the config file's
directory. `scorer_path` is a shared-library path, not a `PATH` lookup; omit the key to use
bundled resolution (`GLYPH_SCORER_LIB`, executable directory, then XDG cache). A bare name
is passed to the dynamic loader as-is and normally fails with `scorer.unavailable`.

### URL rules

- `api_url` and `ws_url` must be origins: scheme + host + optional port. A path other than
  `/`, query, fragment, username, or password is rejected with `config.url_not_origin`.
- `api_url` must be `https`, and `ws_url` must be `wss`. Plain `http`/`ws` is accepted only
  for `localhost`, `127.0.0.1`, or `::1` so local pool development works without TLS.
- Trailing slashes are ignored. The effective GPP/1 endpoint is always
  `${ws_url}/gpp/v1`; version selection stays in one place.
- Redirects from the API to another origin are not followed for authenticated requests.
- Config file ownership: if the file is group- or world-writable, the miner refuses to load
  it with `config.permissions`. This prevents another local user from redirecting the
  miner's pool endpoint.

### Forbidden secret fields

Keys named `password`, `token`, `cookie`, `api_key`, `secret`, `session_token`, `rig`, `rig_id`,
or `rigid` in the config file are rejected with
`config.secret_forbidden`. There is no secret interpolation, no `${ENV}` expansion, and no
config include mechanism.

## Paths and state

| Purpose | Path | Permissions |
| --- | --- | --- |
| Config | `$XDG_CONFIG_HOME/glyph-pool/config.toml` | `0600`, user-owned |
| Rig credential | `~/.config/glyph-pool/credentials` | `0600` file, `0700` directory |
| Update staging | same directory as the installed binary | temporary, `0600` then final mode |
| Scorer library | beside the binary: `libglyph_scorer.so` / `.dylib` | `0755`, existing mode preserved |
| Update/rollback | `<file>.rollback` beside each installed file | previous binary/library pair |
| Scorer cache | `$XDG_CACHE_HOME/glyph-pool/scorer/libglyph_scorer.{so,dylib}` | runtime fallback, not required |

The rig credential JSON is `{ "apiOrigin": "...", "rigId": "..." }`, written through a
temporary file and atomic rename. A group/world-readable file is refused. The full Rig ID
is never stored in the config, `.env`, cache, state, logs, or terminal output.

When `XDG_CONFIG_HOME` is unset or not absolute, the default is `~/.config`. The update
staging file is removed on success or failure; the installed binary is only replaced after
SHA-256 verification.

## Precedence example

```toml
# config.toml
channel = "beta"
auto_update = "off"
theme = "graphite"
```

```sh
GLYPH_POOL_API_URL=http://127.0.0.1:4000 \
GLYPH_MINER_CHANNEL=nightly \
glyph-miner --theme high-contrast --rig "$RIG_ID"
```

Resolved values:

| Key | Source | Value |
| --- | --- | --- |
| `api_url` | environment | `http://127.0.0.1:4000` |
| `ws_url` | default | `wss://api.pool.glyphq.org` |
| `theme` | CLI | `high-contrast` |
| `channel` | environment | `nightly` |
| `auto_update` | config file | `off` |
| `rig_id` | CLI | persisted to the `0600` credential file |

## Startup validation order

1. Parse CLI; reject unknown flags and secret-bearing flags.
2. Load and parse TOML if present; reject unknown keys and forbidden secrets.
3. Apply environment values over file values, then CLI values over environment values.
4. Validate the merged object with the schema, including URL origin/TLS, channel,
   auto-update, and Rig ID length/whitespace.
5. Resolve paths and check the config file's ownership/permissions.
6. Load the Rig ID from CLI/env, then the `0600` credential file; if none exists, open the
   rig prompt. A file write failure keeps the current run in memory with a warning.
7. Start mining; the scorer worker resolves the library candidates and reports version,
   ABI, and CPU backend. A missing or ABI-mismatched library is an explicit
   `scorer.unavailable` / `scorer.abi_mismatch`, never a fabricated score.
8. Start the TUI. If `auto_update = "notify"`, run one notify-only manifest check; never
   download or install without `glyph-miner update`.
