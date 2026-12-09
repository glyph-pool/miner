import type { Theme } from "../theme";

export function Rule({ width, theme }: { width: number; theme: Theme }) {
  const glyph = theme.ascii ? "-" : "─";
  return (
    <text fg={theme.border} wrapMode="none" truncate>
      {glyph.repeat(Math.max(0, width))}
    </text>
  );
}

export function PageTitle({
  title,
  right,
  width,
  theme,
}: {
  title: string;
  right: string;
  width: number;
  theme: Theme;
}) {
  const left = ` ${title}`;
  const gap = Math.max(1, width - left.length - right.length);
  return (
    <text fg={theme.fg} wrapMode="none" truncate>
      <span fg={theme.boldFg}>{left}</span>
      <span fg={theme.dim}>{" ".repeat(gap)}</span>
      <span fg={theme.muted}>{right}</span>
    </text>
  );
}
