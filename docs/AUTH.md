# Rig credentials

The miner has no account login, registration flow, username, password, email, or session
token. An operator creates a rig in the pool dashboard and receives a secret **Rig ID**. The
miner sends that one credential in the GPP/1 handshake.

## Resolution order

Highest priority wins:

1. `--rig <id>`
2. `GLYPH_RIG_ID`
3. the stored credential file
4. the first-run terminal prompt

A Rig ID from `--rig` or `GLYPH_RIG_ID` is validated during config resolution and then
written to the credential file, so later launches can use it without repeating the flag.
If the write fails, the miner prints a warning and continues for that run with the
credential only in memory.

The UI labels the source of the active credential as `cli`, `env`, `file`, or `memory`.
A credential entered at the prompt is labelled `memory` for the current run even though the
miner attempts to persist it.

`--rig` is visible in the process list. Prefer `GLYPH_RIG_ID` for automation, and prefer
the prompt or the stored file for interactive use.

## Local validation

The miner validates only the form of the value:

- surrounding whitespace is trimmed
- the result must be non-empty
- at most 4096 bytes
- no internal whitespace

There is no rig-validation HTTP request and no local verdict about whether the rig exists,
is active, or is authorized. The pool decides that when the GPP/1 session is established.
A rejected or revoked credential is surfaced as the pool's `auth.*` session error.

## Storage

| Item | Value |
| --- | --- |
| Path | `<home>/.config/glyph-pool/credentials` |
| Directory | created `0700` if missing |
| File | `0600` on Unix |
| Format | `{"rigId":"..."}` |
| Origin binding | none |

The path always uses `<home>/.config`; it does not follow `XDG_CONFIG_HOME`.

### Format

The miner writes a compact JSON object with one field:

```json
{"rigId":"rig_0123456789abcdef"}
```

`apiOrigin` is not written. A legacy file containing `{"apiOrigin":"...","rigId":"..."}`
is still read, but `apiOrigin` is ignored. Any other unknown field makes the record
malformed.

Reading follows these rules:

- A missing file returns no credential.
- A file with any group or world permission bit (`mode & 0o077 != 0`) is refused with
  `rig.permissions`; the miner exits instead of using it. The mode check is Unix-only.
- An unreadable, malformed, or empty-`rigId` file is ignored and the first-run prompt opens.
- The directory mode is not checked on read.

Writing uses a temporary file in the same directory, writes the JSON, sets `0600`, renames
over the target, and sets `0600` again. On Windows no permission bits are enforced.

### No origin binding

The stored credential is not tied to an API or WebSocket origin. The miner does not write
`apiOrigin` and does not compare any stored origin with the configured `api_url`/`ws_url`.
A credential file is used with whichever endpoint the current configuration selects; a
legacy `apiOrigin` field is accepted and ignored rather than enforced.

## First run

The prompt happens before the terminal UI opens, after config resolution, when no `--rig`,
`GLYPH_RIG_ID`, or stored credential is available.

```text
Rig ID:
```

- Input is read with hidden echo from the terminal.
- `Enter` submits; the value is trimmed and validated, then written to the credential file.
- If stdin is not a terminal, the miner exits with `rig.missing` instead of waiting:
  `a rig ID is required; set GLYPH_RIG_ID or run in a terminal to enter it`.
- If the write fails, the run continues with the credential in memory and reports the
  storage error as a warning.

There is no in-UI rig credential page. The UI starts only after a credential is resolved.

## Replacing and forgetting

There are no Replace or Forget controls in the TUI. Settings shows the masked Rig ID, its
source, and the credential file path; the Workers page shows the rotate/revoke guidance.

To **replace** a credential:

1. Create or rotate the rig in the pool dashboard.
2. Stop the miner.
3. Supply the new value with `--rig <id>` or `GLYPH_RIG_ID` (the miner rewrites the
   credential file), or overwrite `<home>/.config/glyph-pool/credentials` yourself with a
   `{"rigId":"..."}` document and mode `0600`.
4. Start the miner. The previous process keeps using its in-memory value until it exits;
   the new value is used on the next launch.

To **forget** the local credential, delete the credential file. The next launch prompts
again, or fails with `rig.missing` when stdin is not a terminal. Deleting the file does not
revoke anything on the pool.

To **revoke** a rig, remove or rotate it in the pool dashboard. The miner has no revoke
request and no expiry timer.

## Connecting

The Rig ID is sent only in the GPP/1 `hello` frame, as
`payload.auth.rigToken`. It is not placed in the WebSocket URL, query string, headers, or
logs. The session endpoint is `${ws_url}/gpp/v1`.

TLS certificate validation is required. Plain `ws://` is accepted only for loopback
development origins (`localhost`, `127.0.0.1`, `::1`). A GPP/1 resume token is separate: it
is scoped to the session, held in memory only, and is not a rig credential.

When the pool rejects the credential, the session closes and reports the pool's `auth.*`
error. The miner does not re-login automatically, does not substitute another credential,
and does not prompt from inside the running UI.

## Display and leakage

Only a masked form is ever rendered:

| Length | Display |
| --- | --- |
| 0 | `—` |
| 1–8 characters | one `•` per character |
| more than 8 | first 4 characters, `…`, last 4 characters |

The full Rig ID is held in memory for the `hello` frame and is never written to
`config.toml`, `.env`, the artifact cache, pending-share state, logs, crash output, or the
terminal. The credential file path and mode may be shown; the value may not.

## Failure codes

| Code | Cause | Behavior |
| --- | --- | --- |
| `config.secret_on_cli` | `--password`, `--token`, `--secret`, or `--bearer` argument | Exit 1 |
| `config.secret_forbidden` | Secret-bearing key in `config.toml` | Exit 1 |
| `config.invalid_rig` | `--rig`/`GLYPH_RIG_ID` empty after trim, over 4096 bytes, or containing whitespace | Exit 1 before the UI |
| `rig.missing` | Empty prompt value, unreadable prompt, or non-terminal stdin with no credential | Exit 1 |
| `rig.invalid` | Prompt value over 4096 bytes or containing whitespace | Exit 1; the prompt does not loop |
| `rig.permissions` | Credential file has group or world permission bits | Exit 1; the file is not used |
| `rig.storage` | Local write failed | Warning; the run continues in memory |
| `config.home_missing` | The user home directory cannot be resolved | Exit 1 |
| `auth.rig_token_missing` | No rig ID reached the GPP client | Session closes without connecting |
