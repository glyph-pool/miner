import { PageTitle, Rule } from "../../components/rule";
import type { Theme } from "../../theme";

export function MiningPage({ theme, width }: { theme: Theme; width: number }) {
  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle title="MINING" right="not connected" width={width} theme={theme} />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" job         "}
        <span fg={theme.fg}>awaiting assignment</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" session     "}
        <span fg={theme.fg}>not connected · GPP/1 not implemented in this slice</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" inflight    "}
        <span fg={theme.fg}>—</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" shares      "}
        <span fg={theme.fg}>—</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" hashrate    "}
        <span fg={theme.fg}>—</span>
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.muted} wrapMode="none" truncate>
        {" subsystem   mining session"}
      </text>
      <text fg={theme.muted} wrapMode="none" truncate>
        {" next        provider assignment, local re-score gate, share submission"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" note        no WebSocket, scorer sidecar, or share loop is installed"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" values      absent until the pool reports an active job"}
      </text>
    </box>
  );
}
