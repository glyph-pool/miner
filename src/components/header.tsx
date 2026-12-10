import { connectionLabel, type MiningView } from "../lib/mining/state";
import type { GppState } from "../lib/protocol";
import type { Theme } from "../theme";

export function Header({
  theme,
  width,
  epoch,
  connection,
  rttMs,
}: {
  theme: Theme;
  width: number;
  epoch: MiningView["epoch"];
  connection: GppState;
  rttMs: number | null;
}) {
  const brand = "GLYPH POOL / MINER";
  const center = epoch === null ? "epoch —" : `epoch ${epoch.epoch}  ${epoch.phase}`;
  const rtt = connection === "ready" && rttMs !== null ? `  ${Math.round(rttMs)}ms` : "";
  const right = `${connectionLabel(connection)}${rtt}`;
  const gap = Math.max(1, width - brand.length - center.length - right.length - 2);
  return (
    <box style={{ height: 1, flexDirection: "row", paddingLeft: 1, paddingRight: 1 }}>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {brand}
        <span fg={theme.dim}>{" ".repeat(gap)}</span>
        <span fg={theme.muted}>{center}</span>
        <span fg={theme.muted}>{`  ${right}`}</span>
      </text>
    </box>
  );
}
