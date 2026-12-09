import { PageTitle, Rule } from "../../components/rule";
import type { SessionView } from "../../lib/auth/session";
import type { ResolvedConfig } from "../../lib/config";
import { configSourceLabel, tokenSourceLabel, yesNo } from "../../lib/format";
import type { Theme } from "../../theme";

function ConfigRow({
  theme,
  label,
  value,
  source,
}: {
  theme: Theme;
  label: string;
  value: string;
  source: string;
}) {
  return (
    <text fg={theme.dim} wrapMode="none" truncate>
      {` ${label.padEnd(11)}`}
      <span fg={theme.fg}>{value}</span>
      <span fg={theme.dim}>{`  [${configSourceLabel(source)}]`}</span>
    </text>
  );
}

export function SettingsPage({
  theme,
  width,
  config,
  session,
  notice,
}: {
  theme: Theme;
  width: number;
  config: ResolvedConfig;
  session: SessionView;
  notice: string | null;
}) {
  const keyring =
    session.keyringAvailable === null
      ? "unknown"
      : session.keyringAvailable
        ? "ok"
        : "unavailable · using credentials file";
  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle title="SETTINGS" right="runtime view" width={width} theme={theme} />
      <Rule width={width} theme={theme} />
      <ConfigRow theme={theme} label="api" value={config.apiUrl} source={config.sources.apiUrl} />
      <ConfigRow theme={theme} label="ws" value={config.wsUrl} source={config.sources.wsUrl} />
      <ConfigRow
        theme={theme}
        label="scorer"
        value={config.scorerPath}
        source={config.sources.scorerPath}
      />
      <ConfigRow theme={theme} label="theme" value={config.theme} source={config.sources.theme} />
      <ConfigRow
        theme={theme}
        label="ascii"
        value={yesNo(config.ascii)}
        source={config.sources.ascii}
      />
      <ConfigRow
        theme={theme}
        label="color"
        value={yesNo(config.color)}
        source={config.sources.color}
      />
      <ConfigRow
        theme={theme}
        label="reduced"
        value={yesNo(config.reducedMotion)}
        source={config.sources.reducedMotion}
      />
      <ConfigRow
        theme={theme}
        label="username"
        value={config.username.length > 0 ? config.username : "—"}
        source={config.sources.username}
      />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" session     "}
        <span fg={theme.fg}>{session.status === "signed-in" ? "valid" : "signed out"}</span>
        <span fg={theme.muted}>
          {session.expiresAt === null ? "  expires —" : `  expires ${session.expiresAt}`}
        </span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" token       "}
        <span fg={theme.fg}>{tokenSourceLabel(session.tokenSource)}</span>
        <span fg={theme.muted}>{`  keyring ${keyring}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" config      "}
        <span fg={theme.fg}>{config.configPath}</span>
        <span fg={theme.muted}>{config.configFileLoaded ? "  loaded" : "  not present"}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" precedence  cli > env > config.toml > default"}
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" [L] sign out"}
      </text>
      <text fg={notice === null ? theme.dim : theme.muted} wrapMode="none" truncate>
        {notice === null
          ? " signing out clears the stored token; ctrl+c quits without signing out"
          : ` ${notice}`}
      </text>
    </box>
  );
}
