import { useMemo } from "react";
import type { Theme } from "../../theme";
import { type AnnCanvasLayout, type AnnCanvasNode, layoutAnnCanvas } from "./layout";

export type { AnnCanvasLayout, AnnCanvasNode } from "./layout";

export interface AnnCanvasProps {
  theme: Theme;
  width: number;
  height: number;
  nodes: AnnCanvasNode[];
  currentId: string | null;
  layout?: AnnCanvasLayout;
}

export function AnnCanvas({
  theme,
  width,
  height,
  nodes,
  currentId,
  layout: provided,
}: AnnCanvasProps) {
  const computed: AnnCanvasLayout = useMemo(
    () => layoutAnnCanvas(nodes, { width, height, ascii: theme.ascii, currentId }),
    [nodes, width, height, theme.ascii, currentId],
  );
  const layout = provided ?? computed;
  if (nodes.length === 0) {
    return (
      <text fg={theme.dim} wrapMode="none" truncate>
        {" no tree yet — the pool has not supplied ANN nodes"}
      </text>
    );
  }
  return (
    <box style={{ flexDirection: "column", height }}>
      {layout.rowEntries.map((entry) => (
        <text key={entry.key} fg={theme.fg} wrapMode="none" truncate>
          {entry.row}
        </text>
      ))}
    </box>
  );
}
