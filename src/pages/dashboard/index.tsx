import { PageTitle, Rule } from "../../components/rule";
import type { RigView } from "../../lib/rig";
import type { Theme } from "../../theme";

export function DashboardPage({
  theme,
  width,
  apiUrl,
  rig,
}: {
  theme: Theme;
  width: number;
  apiUrl: string;
  rig: RigView;
}) {
  const store = rig.source === "file" ? "0600 credentials file" : rig.source;
  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle title="DASHBOARD" right="updated —" width={width} theme={theme} />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" rig         "}
        <span fg={theme.fg}>{rig.maskedRigId}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" api         "}
        <span fg={theme.fg}>{apiUrl}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" credential  "}
        <span fg={theme.fg}>{store}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" storage     "}
        <span fg={theme.muted}>{rig.storagePath}</span>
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
      <text fg={theme.muted} wrapMode="none" truncate>
        {" next        GPP/1 connection with the stored Rig ID + provider assignment feed"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" note        hashrate, score, tree and credit stay absent until the pool sends them"}
      </text>
    </box>
  );
}
