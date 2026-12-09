import type { AuthErrorInfo } from "../../lib/auth";
import type { Theme } from "../../theme";

export interface LoginForm {
  username: string;
  password: string;
  field: "username" | "password";
}

export function LoginPage({
  theme,
  width,
  form,
  error,
  submitting,
  keyringAvailable,
  apiUrl,
}: {
  theme: Theme;
  width: number;
  form: LoginForm;
  error: AuthErrorInfo | null;
  submitting: boolean;
  keyringAvailable: boolean | null;
  apiUrl: string;
}) {
  const keyring =
    keyringAvailable === null
      ? "unknown"
      : keyringAvailable
        ? "ok"
        : "unavailable · credentials file";
  const mask = theme.ascii ? "*" : "•";
  const usernameCursor = form.field === "username" ? (theme.ascii ? "_" : "▏") : "";
  const passwordCursor = form.field === "password" ? (theme.ascii ? "_" : "▏") : "";
  const maskedPassword = mask.repeat(Array.from(form.password).length);
  const retry =
    error !== null && error.retryAfterSeconds !== null
      ? ` (retry in ${error.retryAfterSeconds}s)`
      : "";
  const usernameMarker = form.field === "username" ? ">" : " ";
  const passwordMarker = form.field === "password" ? ">" : " ";

  return (
    <box style={{ flexDirection: "column" }}>
      <text fg={theme.muted} wrapMode="none" truncate>
        {" SIGN IN  ·  username + password"}
      </text>
      <text fg={theme.border} wrapMode="none" truncate>
        {(theme.ascii ? "-" : "─").repeat(width)}
      </text>
      <text> </text>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" GLYPH POOL"}
      </text>
      <text fg={theme.muted} wrapMode="none" truncate>
        {" community mining for qubic l1"}
      </text>
      <text> </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" username"}
      </text>
      <text fg={theme.fg} wrapMode="none" truncate>
        {` ${usernameMarker} ${form.username}${usernameCursor}`}
      </text>
      <text> </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" password"}
      </text>
      <text fg={theme.fg} wrapMode="none" truncate>
        {` ${passwordMarker} ${maskedPassword}${passwordCursor}`}
      </text>
      <text> </text>
      <text fg={theme.muted} wrapMode="none" truncate>
        {submitting
          ? " signing in…  the submit key is disabled until the pool answers"
          : " [enter] sign in    [tab] next field    [ctrl+v] paste"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" no account? create one at https://pool.glyphq.org"}
      </text>
      <text> </text>
      {error === null ? (
        <text fg={theme.dim} wrapMode="none" truncate>
          {" ready"}
        </text>
      ) : (
        <text fg={theme.boldFg} wrapMode="none" truncate>
          {` ! ${error.code}  ${error.message}${retry}`}
        </text>
      )}
      <text> </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {` keyring ${keyring}  ·  api ${apiUrl}`}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" secrets stay in the OS keyring, or a 0600 credentials file when it is unavailable"}
      </text>
    </box>
  );
}
