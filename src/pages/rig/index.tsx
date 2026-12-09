import type { RigErrorInfo } from "../../lib/rig";
import type { Theme } from "../../theme";

export function RigPromptPage({
  theme,
  width,
  value,
  error,
  warning,
  saving,
  canCancel,
  storagePath,
  apiUrl,
}: {
  theme: Theme;
  width: number;
  value: string;
  error: RigErrorInfo | null;
  warning: string | null;
  saving: boolean;
  canCancel: boolean;
  storagePath: string;
  apiUrl: string;
}) {
  const mask = theme.ascii ? "*" : "•";
  const cursor = theme.ascii ? "_" : "▏";
  const masked = mask.repeat(Array.from(value).length);
  const rule = (theme.ascii ? "-" : "─").repeat(width);
  return (
    <box style={{ flexDirection: "column" }}>
      <text fg={theme.muted} wrapMode="none" truncate>
        {" RIG CREDENTIAL  ·  connect this miner with a Rig ID"}
      </text>
      <text fg={theme.border} wrapMode="none" truncate>
        {rule}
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
        {" create a rig at https://pool.glyphq.org/dashboard"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" then paste its Rig ID. no account or password is used."}
      </text>
      <text> </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" rig id"}
      </text>
      <text fg={theme.fg} wrapMode="none" truncate>
        {` > ${masked}${cursor}`}
      </text>
      <text> </text>
      <text fg={theme.muted} wrapMode="none" truncate>
        {saving
          ? " saving credential…"
          : canCancel
            ? " [enter] replace    [esc] cancel    [ctrl+v] paste"
            : " [enter] save    [ctrl+v] paste    [esc] clear field"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {` stored at ${storagePath} · mode 0600`}
      </text>
      <text> </text>
      {error !== null ? (
        <text fg={theme.boldFg} wrapMode="none" truncate>
          {` ! ${error.code}  ${error.message}`}
        </text>
      ) : warning !== null ? (
        <text fg={theme.boldFg} wrapMode="none" truncate>
          {` ! ${warning}`}
        </text>
      ) : (
        <text fg={theme.dim} wrapMode="none" truncate>
          {" local validation only; the pool checks the credential on connect"}
        </text>
      )}
      <text> </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {` api ${apiUrl}`}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" the Rig ID is never written to config, logs, or terminal output"}
      </text>
    </box>
  );
}
