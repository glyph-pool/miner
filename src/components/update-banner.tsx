import type { Channel } from "../lib/update";
import type { Theme } from "../theme";

export function UpdateBanner({
  theme,
  width,
  version,
  channel,
}: {
  theme: Theme;
  width: number;
  version: string;
  channel: Channel;
}) {
  const left = ` ! update ${version} available (${channel})`;
  const right = "run glyph-miner update";
  const gap = Math.max(1, width - left.length - right.length);
  return (
    <box style={{ height: 1, flexDirection: "row", paddingLeft: 1, paddingRight: 1 }}>
      <text fg={theme.muted} wrapMode="none" truncate>
        <span fg={theme.boldFg}>{left}</span>
        <span fg={theme.dim}>{" ".repeat(gap)}</span>
        <span fg={theme.dim}>{right}</span>
      </text>
    </box>
  );
}
