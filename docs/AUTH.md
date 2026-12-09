# Rig credentials

The miner has no account login and no registration flow. A user creates a rig in the pool
dashboard and receives a secret **Rig ID**. The miner connects to the pool with that single
credential. There is no username, password, email, OTP, session token, or
session-expiry UI in the miner.

## Credential sources

Highest priority wins:

1. `--rig <id>` on the command line
2. `GLYPH_RIG_ID` in the environment
3. the stored credential file
4. the first-run rig prompt in the TUI

A Rig ID supplied by flag or environment is persisted after local validation so later
launches do not repeat it. If the file cannot be written, the miner continues for the
current run with an explicit `memory only` warning; it never falls back to a config file.

The value is validated locally only:

- non-empty after trimming surrounding whitespace
- 1–4096 bytes
- no internal whitespace

The miner does not call a rig-validation HTTP endpoint. The pool checks the credential
when the GPP/1 session is established. An invalid or revoked Rig ID surfaces as the pool's
GPP/1 `auth.*` error, not as a fabricated local verdict.

## Storage

| Item | Value |
| --- | --- |
| Path | `~/.config/glyph-pool/credentials` |
| Directory mode | `0700` |
| File mode | `0600` |
| Format | `{ "apiOrigin": "...", "rigId": "..." }` |
| Scope | the credential is ignored when the configured API origin differs |

Writes use a temporary file in the same directory followed by `rename`, then `chmod 0600`.
A credential file that is group- or world-readable is refused with `rig.permissions`
instead of being used. A malformed file is ignored and the rig prompt opens again.

The Rig ID is never written to `config.toml`, `.env`, logs, terminal output, or crash
reports. The TUI shows only a masked form such as `rig-…6789`. The full value is held in
memory for the GPP/1 `hello` frame and is not rendered.

The GPP/1 resume token is separate: it is scoped to a session, held in memory only,
single-use, and never treated as a rig credential.

## First run and rotation

- **First run** (no flag, environment value, or stored file): the TUI opens the rig prompt.
  The hidden field accepts typing and bracketed paste; `Enter` saves, `Esc` clears.
- **Replace** (Settings, `e`): opens the same hidden field. The old credential stays active
  until the new one is written successfully; a write failure leaves it unchanged.
- **Forget** (Settings, `x`, confirmation): removes only the local stored copy. It does not
  revoke the rig on the pool and does not contact the pool.
- **Pool-side rotation** happens in the dashboard. After rotating, use Replace in the miner
  to store the new Rig ID.

There is no expiry timer in the miner and no silent re-login. If the pool rejects the
credential, the GPP/1 layer reports `auth.*` and stops reconnecting with that credential;
the operator replaces the Rig ID from Settings.

## Connecting

The miner sends the opaque Rig ID in `hello.payload.auth.rigToken` and nowhere else. The
upgrade URL carries no credential. TLS certificate validation is required; plain `ws://`
is allowed only for loopback development origins. The pool/GPP gateway treats the value as
a rig credential, not a web session.

## Failure codes

| Code | Meaning | Behavior |
| --- | --- | --- |
| `rig.missing` | empty input | Stay on the prompt |
| `rig.invalid` | too long or contains whitespace | Stay on the prompt |
| `rig.permissions` | stored file is not `0600` | Refuse the file and show the warning |
| `rig.storage` | local write failed | Keep the previous credential; report the path |
