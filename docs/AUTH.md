# Authentication

The miner authenticates against the pool's better-auth 1.7.x username/password flow and
uses the resulting bearer token for HTTP and GPP/1. There are no cookies, no browser
session, and no OAuth. The password is used only for the sign-in request and is never
persisted.

## Sign-in flow

The TUI uses better-auth's username plugin `signIn.username` flow over HTTP. There are no
cookies, no browser session, and no OAuth.

1. Resolve the auth base from `GLYPH_POOL_API_URL`: `new URL("/api/auth", apiUrl)`. The
   default API origin is `https://api.pool.glyphq.org`, so the username endpoint is
   `https://api.pool.glyphq.org/api/auth/sign-in/username`.
2. Send `POST /sign-in/username` with `Content-Type: application/json` and:

   ```json
   {
     "username": "miner.name",
     "password": "…",
     "rememberMe": true
   }
   ```

3. Require a `2xx` response and read the `set-auth-token` response header. better-auth's
   bearer plugin emits the session token there. The TUI deliberately does not fall back to
   `Set-Cookie` or a token in the response body; if the header is absent, the login fails
   with `auth.token_missing` and the operator must check that the pool has the bearer plugin
   enabled.
4. Validate the token with `GET /api/auth/get-session` and
   `Authorization: Bearer <token>`. A `200` with a session and the expected username
   completes login. A `401` clears the token and returns to the login page.
5. Persist the token with `Bun.secrets`; when the OS keyring is unavailable, use the
   `0600` credentials-file fallback described below. Then open the GPP/1 connection.

The login form accepts `Tab`/`Shift+Tab` between the username and password fields,
`Enter` to submit, and shows the server's error code and message. Password characters are
always masked; the password is never written to logs, telemetry, or the config file. The
TUI only rejects empty fields locally and leaves username/password policy to the pool.

### Username-only accounts and synthetic email

better-auth requires an email field even when the username plugin is enabled. The pool
creates username-only accounts with the synthetic address:

```text
<username>@id.glyph-pool.invalid
```

`.invalid` is a reserved TLD, so the address can never receive mail. The pool must mark the
address verified at signup and must not send verification or password-reset email to it.
Account recovery for these accounts is an operator/admin action, not a self-service email
flow. Usernames are normalized by the pool; the TUI submits exactly what the user typed and
displays the canonical username returned by `get-session`.

### Turnstile and the TUI

Cloudflare Turnstile protects the web auth forms, but it cannot be solved from a terminal.
The pool must not require a Turnstile token for bearer-based CLI sign-in; per-IP rate limits,
account lockout, and the normal password checks still apply. If the pool nevertheless
returns `403` with a captcha error, the TUI reports `auth.captcha_required` and does not
retry, because retrying cannot succeed without a browser.

## Token storage

Use `Bun.secrets` with a stable service/name pair. The stored value is JSON so a token is
bound to the API origin and username it was issued for. If the keyring is unavailable, the
same JSON is written to `~/.config/glyph-pool/credentials` with mode `0600`.

```ts
const service = "glyph-pool-miner";
const name = "session";

await Bun.secrets.set({
  service,
  name,
  value: JSON.stringify({ apiOrigin, username, token, expiresAt }),
});

const stored = await Bun.secrets.get({ service, name });
```

Rules:

- Never write the token to the config file, `.env`, CLI arguments, cache files, terminal
  output, or crash reports. `--log-level=debug` must redact `Authorization`,
  `set-auth-token`, and `hello.payload.auth`.
- If the configured API origin differs from the stored `apiOrigin`, do not send the token.
  Keep it unused, prompt for login, and replace it after a successful sign-in.
- If `Bun.secrets` is unavailable (for example a Linux host without a Secret Service), fall
  back to `~/.config/glyph-pool/credentials`. Create the directory with mode `0700` and the
  file with mode `0600`, write it atomically, and never place the token anywhere else. A
  successful keyring write removes the fallback file so there is only one stored copy.
- If both the keyring and the fallback file are unwritable, keep the session in memory for
  the current run and report a storage warning; never write the token to the config file.
- The GPP/1 resume token is separate from the session token. It is scoped to a session, kept
  in memory only (single-use, five-minute lifetime), and never accepted as an auth
  credential.

## Using the token

- HTTP: `Authorization: Bearer <token>` on every pool API request. Never put the token in a
  query string.
- WebSocket: connect to `${GLYPH_POOL_WS_URL}/gpp/v1` and send it only inside the first
  `hello` frame at `payload.auth.bearer`. The upgrade URL carries no token. TLS certificate
  validation is required; plain `ws://` is allowed only for loopback development origins.
- Do not use cookies, `Sec-WebSocket-Protocol` smuggling, or URL userinfo.
- A `401` on HTTP or an `auth.*` `error`/`close` on GPP/1 means the session is no longer
  valid. Stop reconnecting, clear the secret, and show the login page with the username
  prefilled.

## Session validation and expiry

At startup, if a stored token exists, call `get-session` before connecting to GPP/1:

- `200`: continue with the returned session. If `expiresAt` is within five minutes, show a
  re-login prompt but keep the current session usable until it actually expires.
- `401`: delete the secret, show login, and explain that the session expired.
- Network/DNS/TLS failure: do not delete the token. Enter offline mode with cached
  read-only data, keep the token for the next connection attempt, and never treat cached
  data as live.

## Logout

1. Send `POST /api/auth/sign-out` with the bearer token, with a short (3 s) timeout.
2. Delete the `Bun.secrets` entry and the fallback credentials file regardless of the revoke result.
3. Close the GPP/1 connection with a normal close and clear in-memory credentials,
   decoded job data, and the in-memory resume token.
4. If the revoke request failed, report `auth.local_signout` and note that the server-side
   session will expire on its own; do not claim the session was revoked.

Logout is available from Settings (`s` then `sign out`), the login page, and the quit
confirmation when the user chooses "sign out and quit". `Ctrl+C` is immediate quit and does
not sign out.

## Rotation

Rotation is re-authentication, not token refresh:

1. Prompt for the password again (the username is prefilled and read-only).
2. Sign in to obtain a new session token and validate it with `get-session`.
3. Best-effort `sign-out` with the old token to revoke the previous session.
4. Replace the `Bun.secrets` value (or fallback file) atomically with the new token and expiry.
5. If revocation failed, keep the new token and report `auth.old_session_not_revoked`; the
   old session still expires on its own.

If any step before the replacement fails, keep the old session and token unchanged. Never
run two rotations concurrently.

## Failure codes surfaced by the TUI

| Code | Meaning | Behavior |
| --- | --- | --- |
| `auth.invalid_credentials` | Username or password rejected | Stay on login, focus password, allow retry |
| `auth.rate_limited` | Too many attempts | Show retry window from `Retry-After`; disable submit |
| `auth.token_missing` | No `set-auth-token` header | Operator error; do not retry automatically |
| `auth.captcha_required` | Captcha enforced for this endpoint | Explain the browser requirement; no retry loop |
| `auth.session_expired` | Stored session rejected | Clear secret, prefill username |
| `auth.local_signout` | Remote revoke failed during logout | Local credentials are gone; report only |
| `auth.old_session_not_revoked` | Rotation revoke failed | New token active; old session expires naturally |
| `auth.keyring_unavailable` | `Bun.secrets` unavailable | Session stored in the `0600` credentials file, visible warning |
| `auth.network` | DNS/TLS/connect failure | Keep token, offer retry, offline mode |

The password field is cleared after every attempt, successful or not. The token is never
included in an error object; errors carry the HTTP status, a code, and a redacted message.
