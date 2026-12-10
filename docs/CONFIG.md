# Configuration

Configuration is resolved once, before the terminal UI opens, into an immutable `Config`
value. Each field keeps the source it came from (`cli`, `env`, `file`, or `default`), and the
Settings page displays that provenance. A configuration error is reported on stderr as
`glyph-miner: <code> <message>` with exit status 1; the UI never opens half configured.

`glyph-miner --help` and `glyph-miner --version` are handled before any file is read.

## Sources and precedence

Highest priority wins:

1. CLI flags
2. Environment variables
3. `config.toml`
4. Built-in defaults

The default config path is `$XDG_CONFIG_HOME/glyph-pool/config.toml` when
`XDG_CONFIG_HOME` is set to an absolute path, otherwise
`<home>/.config/glyph-pool/config.toml`.

- A missing default file is fine: defaults and environment values apply.
- A file passed with `--config` must exist; a missing path is `config.config_missing`.
- Any existing config file that cannot be read is `config.unreadable`.
- There is no include mechanism, no `${ENV}` expansion, and no `~/` expansion.
  `scorer_path` and `--config` are used verbatim; relative values resolve against the
  process working directory when they are opened.

The Rig ID file is separate from the config file and always lives at
`<home>/.config/glyph-pool/credentials`; it does not follow `XDG_CONFIG_HOME`. See
[`AUTH.md`](AUTH.md).

## CLI

```text
glyph-miner [options]

  --config <path>          Config TOML path (default: XDG config path)
  --api-url <url>          Pool HTTP API origin
  --ws-url <url>           GPP/1 WebSocket origin
  --scorer <path>          Scorer shared-library path
  --device <mode>          cpu | gpu | auto (default: cpu; gpu fails closed)
  --rig <id>               Rig ID credential (or GLYPH_RIG_ID)
  --accounting-mode <mode> solo | pplns (default: keep the pool's mode)
  --channel <name>         stable | beta | nightly (default: stable)
  --auto-update <mode>     notify | off (default: notify)
  --help                   Print usage and exit
  --version                Print version and exit

  glyph-miner update [--channel <name>] [--check] [--allow-downgrade] [--rollback]
```

- Both `--name value` and `--name=value` are accepted. `--name=` or a following token that
  starts with `--` is `config.missing_value`.
- A non-flag argument is `config.unknown_argument`; an unrecognized flag is
  `config.unknown_flag`.
- `--username` fails with `config.unknown_flag` and the message that username/password auth
  was removed and `--rig <id>` should be used.
- Any argument whose name starts with `--password`, `--token`, `--secret`, or `--bearer`
  fails with `config.secret_on_cli`. `--rig` is the only credential flag.
- `--device`, `--accounting-mode`, `--channel`, and `--auto-update` validate their values
  while parsing (`config.invalid_device`, `config.invalid_accounting_mode`,
  `config.invalid_channel`, `config.invalid_auto_update`).

## Environment variables

| Variable | Resolved field | Accepted values |
| --- | --- | --- |
| `GLYPH_POOL_API_URL` | `api_url` | Origin URL (see [URL rules](#url-rules)) |
| `GLYPH_POOL_WS_URL` | `ws_url` | Origin URL (see [URL rules](#url-rules)) |
| `GLYPH_SCORER_PATH` | `scorer_path` | Shared-library path; an empty value is treated as unset |
| `GLYPH_SCORER_DEVICE` | `device` | `cpu`, `gpu`, `auto` |
| `GLYPH_RIG_ID` | `rig_id` | Rig ID credential |
| `GLYPH_ACCOUNTING_MODE` | `accounting_mode` | `solo`, `pplns` |
| `GLYPH_MINER_CHANNEL` | `channel` | `stable`, `beta`, `nightly` |
| `GLYPH_MINER_AUTO_UPDATE` | `update_check` | `notify` means enabled, `off` means disabled |

`GLYPH_SCORER_LIB` is not part of config resolution. It is a runtime scorer-library
candidate handled by the mining start-up (see [Scorer library](#scorer-library)).

Path resolution uses these environment variables:

| Variable | Effect |
| --- | --- |
| `XDG_CONFIG_HOME` | Default config directory, only when absolute |
| `XDG_CACHE_HOME` | Artifact cache base, only when absolute |
| `XDG_STATE_HOME` | Pending-share state base, only when absolute |

The update subcommand additionally reads `GLYPH_MINER_MANIFEST_URL`,
`GLYPH_MINER_RELEASES_BASE_URL`, and `GLYPH_MINER_INSTALL_PATH`; see
[Update command](#update-command).

## Config file

```toml
# <home>/.config/glyph-pool/config.toml
# Never place a Rig ID, password, session token, cookie, or API key in this file.

api_url = "https://api.pool.glyphq.org"
ws_url = "wss://api.pool.glyphq.org"
# scorer_path = "/opt/glyph/bin/libglyph_scorer.so"
# device = "cpu"           # cpu | gpu | auto
# accounting_mode = "pplns" # solo | pplns; omit to keep the pool's mode
channel = "stable"
auto_update = "notify"
```

| Key | Type | Default | Validation |
| --- | --- | --- | --- |
| `api_url` | string | `https://api.pool.glyphq.org` | HTTPS origin; plain HTTP only for loopback |
| `ws_url` | string | `wss://api.pool.glyphq.org` | WSS origin; plain WS only for loopback |
| `scorer_path` | string | unset | Non-empty path; omit to use environment or no library |
| `device` | string | `cpu` | `cpu`, `gpu`, or `auto` |
| `accounting_mode` | string | unset | `solo` or `pplns`; unset sends no mode |
| `channel` | string | `stable` | `stable`, `beta`, or `nightly` |
| `auto_update` | string | `notify` | `notify` or `off` |

- Malformed TOML is `config.toml_invalid` with the file path and parser message.
- Unknown keys and wrong value types are `config.invalid`, so a typo cannot silently
  downgrade a setting.
- An invalid `device`, `accounting_mode`, `channel`, or `auto_update` value is also
  `config.invalid` with the key named.
- An empty `scorer_path` is `config.invalid`.
- The file is read, not rewritten, during a normal run; no file mode is enforced on it.

### Forbidden secret fields

These top-level keys are rejected with `config.secret_forbidden` before the typed parse:
`password`, `token`, `bearer`, `cookie`, `set-auth-token`, `api_key`, `secret`,
`session_token`, `rig`, `rig_id`.

There is no config-file path for a Rig ID. Use `--rig`, `GLYPH_RIG_ID`, the credential
file, or the first-run prompt.

### Rig ID validation

A Rig ID supplied by `--rig` or `GLYPH_RIG_ID` is trimmed, must be non-empty, must be at
most 4096 bytes, and must contain no internal whitespace. Failures are
`config.invalid_rig`. File-supplied Rig IDs follow the separate rules in
[`AUTH.md`](AUTH.md).

## URL rules

`api_url` and `ws_url` are reduced to an origin: `scheme://host[:port]`.

- `config.url_invalid_api` / `config.url_invalid_ws`: the value is not a parseable URL.
- `config.url_not_origin_api` / `config.url_not_origin_ws`: a path other than `/`, a query,
  a fragment, a username, or a password is present.
- `config.url_insecure_api`: `api_url` is not `https`. Plain `http` is accepted only for
  `localhost`, `127.0.0.1`, `::1`, or `[::1]`.
- `config.url_insecure_ws`: `ws_url` is not `wss`. Plain `ws` is accepted only for the same
  loopback hosts.
- Trailing slashes and default ports are dropped; the canonical origin is what the config
  object and UI carry.
- The effective GPP/1 endpoint is `${ws_url}/gpp/v1`. The WebSocket client appends the route
  once, so it does not duplicate an existing `/gpp/v1`.

The API origin is validated and displayed in the UI. The mining session itself is GPP/1 over
`ws_url`; task artifacts are fetched from the provider-supplied HTTPS URL, not from
`api_url`.

## Accounting mode

`--accounting-mode`, `GLYPH_ACCOUNTING_MODE`, or `accounting_mode` sets an optional mode.
When set, it is sent as `accountingMode` in the GPP/1 `hello` frame so the pool applies it to
this rig. When unset, no field is sent and the pool keeps its stored mode. Accepted values
are exactly `solo` and `pplns`.

## Device selection

`device` is passed to the scorer library instead of being inferred from the host.

| Mode | Requested backend |
| --- | --- |
| `cpu` | CPU only |
| `gpu` | GPU only |
| `auto` | CPU and GPU |

GPU scoring is not implemented in the current scorer. `gpu` and `auto` therefore fail closed
with `scorer.backend_unavailable`; CPU work is never substituted silently.

## Scorer library

The miner builds an ordered candidate list at mining start-up:

1. `GLYPH_SCORER_LIB`, when set to a non-blank value.
2. The resolved `scorer_path` from `--scorer`, `GLYPH_SCORER_PATH`, or `config.toml`
   (CLI over environment over file).

Both may be present; the environment override is tried first and the configured path is
still tried if it fails. Empty and whitespace-only values are treated as unset. No directory
is scanned implicitly: there is no executable-directory or XDG-cache fallback in the miner
start-up. If the list is empty the scorer reports `scorer.library_missing`.

Candidates are tried in order. The first library that loads, exports the required symbols,
and reports ABI version 2 wins. If none loads, the scorer reports `scorer.unavailable`,
`scorer.abi_mismatch`, or the specific device error (`scorer.backend_unavailable`) with the
attempted paths. The resolved path is shown in Settings and Mining.

## Update command

```text
glyph-miner update [options]

  --channel <name>     stable | beta | nightly (default: config channel)
  --check              Check for an update without downloading
  --allow-downgrade    Allow installing an older release
  --rollback           Restore the binary and scorer library from the previous update
  --config <path>      Config TOML path (default: XDG config path)
  --help               Print usage and exit
  --version            Print installed version and exit
```

- `--channel` wins; otherwise the channel is resolved through the normal CLI > env > file >
  default chain (`GLYPH_MINER_CHANNEL`, then `channel`, then `stable`).
- `--config` uses the same path rules as the main command and loads the TOML (so a missing
  explicit file is `config.config_missing`).
- `--rollback` runs before config loading and restores the previous `<binary>` and
  `<library>` pair kept as `<file>.rollback`.
- `--check` prints the available update, the up-to-date result, or the downgrade hint; it
  never installs. Installing an older release without `--allow-downgrade` fails with
  `update.downgrade_refused`.
- Without `--check`, the updater verifies the manifest, the scorer ABI, and both SHA-256
  values, stages both files beside the installed binary/library, renames them into place,
  and preserves their existing modes. A failure after the first rename restores the previous
  pair.
- `GLYPH_MINER_MANIFEST_URL` overrides the manifest URL; it must be a secure URL.
- `GLYPH_MINER_RELEASES_BASE_URL` changes the GitHub Releases base used for
  `<base>/latest/download/manifest.json` (stable) or
  `<base>/download/<channel>/manifest.json`.
- `GLYPH_MINER_INSTALL_PATH` overrides the installed binary path used as the update target.

`auto_update` is resolved and displayed in Settings, but this build does not run a release
check at startup. Updates are checked or installed only through `glyph-miner update`.

## Paths and state

| Purpose | Path | Permissions |
| --- | --- | --- |
| Config | `$XDG_CONFIG_HOME/glyph-pool/config.toml` or `<home>/.config/glyph-pool/config.toml` | Read only; no mode check |
| Rig credential | `<home>/.config/glyph-pool/credentials` | `0600` file; directory created `0700` |
| Pending shares | `$XDG_STATE_HOME/glyph-pool/pending-shares.json` or `<home>/.local/state/glyph-pool/pending-shares.json` | `0600` file; directory restricted `0700` |
| Artifact cache | `$XDG_CACHE_HOME/glyph-pool/artifacts` or `<home>/.cache/glyph-pool/artifacts` | Cached files written `0600` |
| Update target | Installed binary, with the scorer library beside it | Existing modes preserved |
| Update rollback | `<binary>.rollback` and `<library>.rollback` beside each file | Previous pair's modes |

`XDG_STATE_HOME` and `XDG_CACHE_HOME` apply only when absolute. Pending shares store only
unresolved share records in a bounded JSON file; a corrupt or oversized file is treated as
empty. The mining start-up always supplies an artifact cache directory and a pending-share
path.

## Precedence example

```toml
# config.toml
channel = "beta"
auto_update = "off"
device = "gpu"
```

```sh
GLYPH_POOL_API_URL=http://127.0.0.1:4000 \
GLYPH_MINER_CHANNEL=nightly \
GLYPH_SCORER_DEVICE=auto \
glyph-miner --device cpu --channel beta --rig "$RIG_ID"
```

Resolved values:

| Field | Source | Value |
| --- | --- | --- |
| `api_url` | environment | `http://127.0.0.1:4000` |
| `ws_url` | default | `wss://api.pool.glyphq.org` |
| `channel` | CLI | `beta` |
| `auto_update` | file | `off` |
| `device` | CLI | `cpu` |
| `rig_id` | CLI | Used for the session and written to the credential file |

## Startup sequence

1. `--help` / `--version` print and exit 0; the `update` subcommand is dispatched first.
2. Parse the CLI. Unknown, secret-bearing, and malformed arguments fail.
3. Resolve the config path, read the TOML if present, then apply environment and CLI values.
4. Normalize and validate URLs, the Rig ID, device, accounting mode, channel, and
   auto-update.
5. Resolve the Rig ID from CLI, environment, or the credential file; if none is available,
   prompt on the terminal. See [`AUTH.md`](AUTH.md).
6. Start the mining supervisor, which resolves the scorer candidate list, loads the library,
   selects the configured device, and reports its version, ABI, capabilities, and backend.
7. Open the OpenTUI shell. Missing values remain explicit (`—`, `awaiting assignment`,
   `scorer unavailable`); the UI does not fabricate state.
8. On quit, send `Stop`: stop producing shares, close GPP/1, stop the scorer, restore the
   terminal.
