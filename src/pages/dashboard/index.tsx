import { PageTitle, Rule } from "../../components/rule";
import type { AuthErrorInfo } from "../../lib/auth";
import type { SessionView } from "../../lib/auth/session";
import { tokenSourceLabel } from "../../lib/format";
import type { Theme } from "../../theme";

export function DashboardPage({
  theme,
  width,
  apiUrl,
  session,
  error,
}: {
  theme: Theme;
  width: number;
  apiUrl: string;
  session: SessionView;
  error: AuthErrorInfo | null;
}) {
  const expires = session.expiresAt === null ? "—" : session.expiresAt;
  const username = session.username ?? "—";
  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle title="DASHBOARD" right="updated —" width={width} theme={theme} />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" identity    "}
        <span fg={theme.fg}>{username}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" api         "}
        <span fg={theme.fg}>{apiUrl}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" session     "}
        <span fg={theme.fg}>{session.status === "signed-in" ? "valid" : "signed out"}</span>
        <span fg={theme.muted}>{`  expires ${expires}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" token       "}
        <span fg={theme.fg}>{tokenSourceLabel(session.tokenSource)}</span>
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" pool        "}
        <span fg={theme.fg}>not connected</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" gpp/1       "}
        <span fg={theme.fg}>not implemented in this slice</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" mining      "}
        <span fg={theme.fg}>no share production or scoring loop</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" ann         "}
        <span fg={theme.fg}>no provider tree snapshot</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" payouts     "}
        <span fg={theme.fg}>no provider ledger</span>
      </text>
      <Rule width={width} theme={theme} />
      {error === null ? (
        <text fg={theme.muted} wrapMode="none" truncate>
          {" next        authenticated GPP/1 session + provider assignment feed"}
        </text>
      ) : (
        <text fg={theme.boldFg} wrapMode="none" truncate>
          {` ! ${error.code}  ${error.message}`}
        </text>
      )}
      <text fg={theme.dim} wrapMode="none" truncate>
        {" note        hashrate, score, tree and credit stay absent until the pool sends them"}
      </text>
    </box>
  );
}
