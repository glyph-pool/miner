# Configuration

Configuration is resolved once at startup into an immutable config object. Every source is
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
env apply). A missing or unreadable file explicitly passed with `--config` is an error, not a
silent fallback.

```sh
glyph-miner --api-url http://127.0.0.1:4000 \
            --ws-url ws://127.0.0.1:4000 \
            --scorer /opt/glyph/bin/glyph-scorer
```

The three miner-specific environment variables are:

| Variable | Default | Notes |
| --- | --- | --- |
| `GLYPH_POOL_API_URL` | `https://api.pool.glyphq.org` | Origin only; no path, credentials, query, or fragment |
| `GLYPH_POOL_WS_URL` | `wss://api.pool.glyphq.org` | Origin only; the miner appends `/gpp/v1` |
| `GLYPH_SCORER_PATH` | `glyph-scorer` | Absolute path or a name resolved on `PATH` |

`NO_COLOR` is honored as a standard environment hint and behaves like `theme =
"monochrome"` plus no ANSI color attributes. It is not a substitute for the config keys
below; CLI `--no-color` wins if both are present.

## CLI flags

```text
glyph-miner [options]

  --config <path>              Config TOML path (default: XDG config path)
  --api-url <url>              Pool HTTP API origin
  --ws-url <url>               GPP/1 WebSocket origin; /gpp/v1 is appended
  --scorer <path>              glyph-scorer binary or PATH name
  --scorer-sha256 <hex>        Optional expected SHA-256 of the scorer binary
  --username <name>            Prefill the login username; never a credential
  --theme <name>               graphite | monochrome | high-contrast
  --ascii                      ASCII-only borders, sparklines, and tree glyphs
  --no-color                   Disable ANSI color (same as theme monochrome)
  --reduced-motion             Freeze animated views; data-driven updates only
  --log-level <level>          error | warn | info | debug
  --log-file <path>            Append diagnostic logs to a file; empty disables
  --artifact-cache-dir <path>  Verified task-artifact cache directory
  --max-share-queue <n>        Bounded share queue size, 1..65536
  --help                       Print usage and exit 0
  --version                    Print miner version and exit 0
```

There are intentionally no password, token, session-cookie, or API-key flags. The parser
rejects any argument whose name starts with `--password`, `--token`, `--secret`, or
`--bearer` with `config.secret_on_cli`; secrets belong in `Bun.secrets` or the `0600`
fallback credentials file only (see
[`AUTH.md`](AUTH.md)).

## Config file

```toml
# ~/.config/glyph-pool/config.toml
# Never place passwords, bearer tokens, cookies, or API keys in this file.

api_url = "https://api.pool.glyphq.org"
ws_url = "wss://api.pool.glyphq.org"
scorer_path = "glyph-scorer"
# scorer_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

username = "miner.name"
theme = "graphite"
ascii = false
color = true
reduced_motion = false

log_level = "info"
log_file = ""

artifact_cache_dir = "~/.cache/glyph-pool/artifacts"
max_share_queue = 4096
```

### Keys and validation

| Key | Type | Default | Validation |
| --- | --- | --- | --- |
| `api_url` | string | `https://api.pool.glyphq.org` | HTTPS origin; loopback HTTP allowed |
| `ws_url` | string | `wss://api.pool.glyphq.org` | WSS origin without path; loopback WS allowed |
| `scorer_path` | string | `glyph-scorer` | Non-empty; executable check at startup |
| `scorer_sha256` | string, optional | unset | Exactly 64 lowercase hex characters |
| `username` | string, optional | unset | 1..64 bytes; display/prefill only |
| `theme` | string | `graphite` | `graphite`, `monochrome`, `high-contrast` |
| `ascii` | bool | `false` | Forces ASCII glyph set |
| `color` | bool | `true` | `false` behaves like monochrome |
| `reduced_motion` | bool | `false` | No animated sparkline/tree redraws |
| `log_level` | string | `info` | `error`, `warn`, `info`, `debug` |
| `log_file` | string | `""` | Empty disables file logging; parent must exist |
| `artifact_cache_dir` | string | XDG cache + `/glyph-pool/artifacts` | Absolute after `~` expansion |
| `max_share_queue` | integer | `4096` | 1..65536 |

Unknown keys are errors, not warnings, so a typo cannot silently downgrade a setting. Type
mismatches, out-of-range values, and invalid URLs report the key and line. The TOML parser is
`smol-toml`; the resolved object is validated with `zod` in `src/lib/config`.

Path values accept a leading `~/` and are expanded against the current user's home
directory. Relative paths in the config file are resolved against the config file's
directory; relative `--artifact-cache-dir` and `--log-file` values are resolved against the
process working directory. `scorer_path` without a slash is a `PATH` lookup and is not
made absolute by the miner.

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
  miner's auth endpoint.

### Forbidden secret fields

Keys named `password`, `token`, `bearer`, `cookie`, `set-auth-token`, `api_key`,
`secret`, or `session_token` in the config file are rejected with
`config.secret_forbidden`. There is no secret interpolation, no `${ENV}` expansion, and no
config include mechanism.

## Paths and state

| Purpose | Path | Permissions |
| --- | --- | --- |
| Config | `$XDG_CONFIG_HOME/glyph-pool/config.toml` | `0600`, user-owned |
| Verified artifacts | `$XDG_CACHE_HOME/glyph-pool/artifacts/<sha256>` | `0700` dirs, `0600` files |
| Bounded share queue and cached read-only snapshots | `$XDG_STATE_HOME/glyph-pool/` | `0700` dir, `0600` files |
| Session token | `Bun.secrets`, service `glyph-pool-miner`, name `session`; fallback `~/.config/glyph-pool/credentials` | OS keyring, else `0600` file |
| Optional log file | `log_file` / `--log-file` | `0600`, user-owned |

When `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, or `XDG_STATE_HOME` is unset or not absolute,
the defaults are `~/.config`, `~/.cache`, and `~/.local/state`. Cache and state directories
are created lazily. The artifact cache is content-addressed and pruned to the newest 2 GiB
by last access; partially written files are written to a temporary name and atomically
renamed only after the SHA-256 matches.

The bounded share queue and cached read-only snapshots contain no credentials. They are
scoped to the API origin and username, and are cleared on logout or when a different user
signs in. The bearer token is only in `Bun.secrets` or the `0600` fallback credentials
file.

## Precedence example

```toml
# config.toml
api_url = "https://api.pool.glyphq.org"
scorer_path = "/usr/local/bin/glyph-scorer"
theme = "graphite"
```

```sh
GLYPH_POOL_API_URL=http://127.0.0.1:4000 \
GLYPH_SCORER_PATH=/opt/scorer/bin/glyph-scorer \
glyph-miner --theme high-contrast
```

Resolved values:

| Key | Source | Value |
| --- | --- | --- |
| `api_url` | environment | `http://127.0.0.1:4000` |
| `ws_url` | default | `wss://api.pool.glyphq.org` |
| `scorer_path` | environment | `/opt/scorer/bin/glyph-scorer` |
| `theme` | CLI | `high-contrast` |
| `max_share_queue` | default | `4096` |

## Startup validation order

1. Parse CLI; reject unknown flags and secret-bearing flags.
2. Load and parse TOML if present; reject unknown keys and forbidden secrets.
3. Apply environment values over file values, then CLI values over environment values.
4. Validate the merged object with the schema, including URL origin/TLS and ranges.
5. Resolve paths and check the config file's ownership/permissions.
6. Check the scorer path is executable and, if `scorer_sha256` is set, compare the file hash.
7. Open `Bun.secrets`, then the fallback credentials file, and load the session (failure is
a warning, not fatal).
8. Start the TUI; runtime failures (DNS, TLS, scorer crash) render as recoverable states.
