import type { SessionView } from "../lib/auth/session";
import type { Theme } from "../theme";

export function StatusBar({
  theme,
  session,
  apiReachable,
}: {
  theme: Theme;
  session: SessionView;
  apiReachable: boolean | null;
}) {
  const sessionState =
    session.status === "signed-in"
      ? `valid · ${session.username ?? "—"}`
      : session.tokenSource === "none"
        ? "signed out"
        : "signed out · stored token unused";
  const api = apiReachable === null ? "—" : apiReachable ? "ok" : "down";

  return (
    <box style={{ height: 1, flexDirection: "row", paddingLeft: 1, paddingRight: 1 }}>
      <text fg={theme.muted} wrapMode="none" truncate>
        <span fg={theme.dim}>phase </span>—<span fg={theme.dim}> inflight </span>—
        <span fg={theme.dim}> credit </span>—<span fg={theme.dim}> queue </span>—
        <span fg={theme.dim}> session </span>
        {sessionState}
        <span fg={theme.dim}> api </span>
        {api}
      </text>
    </box>
  );
}
