import type { Theme } from "../theme";

export function Header({
  theme,
  connection,
  width,
}: {
  theme: Theme;
  connection: string;
  width: number;
}) {
  const brand = "GLYPH POOL / MINER";
  const right = `epoch —  ·  ${connection}`;
  const gap = Math.max(1, width - brand.length - right.length - 2);
  return (
    <box style={{ height: 1, flexDirection: "row", paddingLeft: 1, paddingRight: 1 }}>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {brand}
        <span fg={theme.dim}>{" ".repeat(gap)}</span>
        <span fg={theme.muted}>{right}</span>
      </text>
    </box>
  );
}
