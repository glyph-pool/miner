import type { MiningView } from "../lib/mining/state";
import type { RigView } from "../lib/rig";
import type { Theme } from "../theme";

export function StatusBar({
  theme,
  rig,
  snapshot,
}: {
  theme: Theme;
  rig: RigView;
  snapshot: MiningView;
}) {
  const store =
    rig.source === "file" ? "file 0600" : rig.source === "memory" ? "memory only" : "not stored";
  const phase = snapshot.epoch?.phase ?? "—";
  const inflight = `${snapshot.shares.inflight}/${snapshot.maxInflightShares ?? "—"}`;
  const credit = snapshot.credit?.creditedScore ?? "—";
  const pending = snapshot.credit?.pendingScore ?? "—";
  const scorer =
    snapshot.scorer.state === "ready"
      ? "ok"
      : snapshot.scorer.state === "loading"
        ? "loading"
        : "down";
  const offset =
    snapshot.serverOffsetMs === null
      ? "—"
      : `${snapshot.serverOffsetMs >= 0 ? "+" : ""}${Math.round(snapshot.serverOffsetMs)}ms`;
  return (
    <box style={{ height: 1, flexDirection: "row", paddingLeft: 1, paddingRight: 1 }}>
      <text fg={theme.muted} wrapMode="none" truncate>
        <span fg={theme.dim}>rig </span>
        {rig.maskedRigId}
        <span fg={theme.dim}> store </span>
        {store}
        <span fg={theme.dim}> phase </span>
        {phase}
        <span fg={theme.dim}> inflight </span>
        {inflight}
        <span fg={theme.dim}> credit </span>
        {credit}
        <span fg={theme.dim}> pending </span>
        {pending}
        <span fg={theme.dim}> queue </span>
        {snapshot.shares.queued}
        <span fg={theme.dim}> scorer </span>
        {`${snapshot.scorer.device} ${scorer}`}
        <span fg={theme.dim}> clock </span>
        {offset}
      </text>
    </box>
  );
}
