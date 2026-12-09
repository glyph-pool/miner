import type { RigView } from "../lib/rig";
import type { Theme } from "../theme";

export function StatusBar({ theme, rig }: { theme: Theme; rig: RigView }) {
  const store =
    rig.source === "file" ? "file 0600" : rig.source === "memory" ? "memory only" : "not stored";
  return (
    <box style={{ height: 1, flexDirection: "row", paddingLeft: 1, paddingRight: 1 }}>
      <text fg={theme.muted} wrapMode="none" truncate>
        <span fg={theme.dim}>rig </span>
        {rig.maskedRigId}
        <span fg={theme.dim}> store </span>
        {store}
        <span fg={theme.dim}> phase </span>—<span fg={theme.dim}> inflight </span>—
        <span fg={theme.dim}> credit </span>—<span fg={theme.dim}> queue </span>—
        <span fg={theme.dim}> pool </span>not connected
      </text>
    </box>
  );
}
