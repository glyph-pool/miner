import { useTerminalDimensions } from "@opentui/react";
import { useEffect, useMemo, useState } from "react";
import { AnnCanvas, type AnnCanvasNode } from "../../components/ann-canvas";
import { layoutAnnCanvas } from "../../components/ann-canvas/layout";
import { PageTitle, Rule } from "../../components/rule";
import type { MiningView } from "../../lib/mining/state";
import type { Theme } from "../../theme";

function annNodes(snapshot: MiningView): AnnCanvasNode[] {
  const root = snapshot.ann.root;
  const tree = snapshot.ann.tree;
  const nodes: AnnCanvasNode[] = [];
  const ids = new Set<string>();
  if (tree !== null) {
    for (const node of tree.nodes) {
      if (ids.has(node.id)) continue;
      ids.add(node.id);
      nodes.push({
        id: node.id,
        parentId: node.parentId ?? null,
        depth: node.depth,
        score: node.score ?? null,
        shift: node.shift ?? null,
        rankingKey: node.rankingKey ?? null,
        state: node.state ?? (node.parentId === null ? "root" : "available"),
      });
    }
  }
  if (root !== null && !ids.has(root.id)) {
    const hasRoot = nodes.some((node) => node.parentId === null);
    if (!hasRoot) {
      nodes.unshift({
        id: root.id,
        parentId: null,
        depth: 0,
        score: root.score,
        shift: root.shift,
        rankingKey: null,
        state: "root",
      });
    }
  }
  return nodes;
}

function phaseText(snapshot: MiningView, now: number): string {
  if (snapshot.epoch === null) return "phase —";
  const total = snapshot.epoch.endsAt - snapshot.epoch.startsAt;
  const elapsed = Math.min(Math.max(0, now - snapshot.epoch.startsAt), total);
  const percent = total <= 0 ? null : Math.floor((elapsed / total) * 100);
  return `${snapshot.epoch.phase} · epoch ${snapshot.epoch.epoch}${
    percent === null ? " · progress unknown" : ` · ${percent}%`
  }`;
}

export function AnnPage({
  theme,
  width,
  snapshot,
}: {
  theme: Theme;
  width: number;
  snapshot: MiningView;
}) {
  const { height: terminalHeight } = useTerminalDimensions();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer as unknown as number);
  }, []);

  const nodes = useMemo(() => annNodes(snapshot), [snapshot]);
  const canvasHeight = Math.max(4, Math.min(14, terminalHeight - 14));
  const currentId = snapshot.ann.tree?.currentId ?? null;
  const layout = useMemo(
    () => layoutAnnCanvas(nodes, { width, height: canvasHeight, ascii: theme.ascii, currentId }),
    [nodes, width, canvasHeight, theme.ascii, currentId],
  );
  const total = snapshot.ann.tree?.total;
  const visited = snapshot.ann.tree?.visited;
  const displayedTotal = total ?? nodes.length;
  const best = snapshot.worker.best;
  const error = snapshot.errors[0] ?? null;

  if (snapshot.job === null) {
    return (
      <box style={{ flexDirection: "column" }}>
        <PageTitle title="ANN COLONY" right="awaiting job" width={width} theme={theme} />
        <Rule width={width} theme={theme} />
        <text fg={theme.dim} wrapMode="none" truncate>
          {" tree        "}
          <span fg={theme.fg}>ANN unavailable until a job is assigned</span>
        </text>
        <text fg={theme.dim} wrapMode="none" truncate>
          {" connection  "}
          <span fg={theme.fg}>{snapshot.connection}</span>
        </text>
        <Rule width={width} theme={theme} />
        <text fg={theme.muted} wrapMode="none" truncate>
          {" no node, score, shift, or path is drawn without provider data"}
        </text>
      </box>
    );
  }

  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle
        title="ANN COLONY"
        right={snapshot.ann.tree === null ? "job parent ANN" : "provider tree"}
        width={width}
        theme={theme}
      />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" phase       "}
        <span fg={theme.fg}>{phaseText(snapshot, now)}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" walk        "}
        <span fg={theme.fg}>
          {currentId === null ? "walk unavailable (no provider tree current node)" : currentId}
        </span>
        {visited === undefined || total === undefined ? null : (
          <span fg={theme.muted}>{`  ${visited}/${total}`}</span>
        )}
        <span fg={theme.muted}>{`  shift ${
          best === null ? "—" : `${best.shift}/168`
        } (local advisory)`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" root        "}
        <span fg={theme.fg}>
          {snapshot.ann.root === null
            ? "—"
            : `${snapshot.ann.root.id} · error ${snapshot.ann.root.score} · shift ${snapshot.ann.root.shift ?? "—"}/168`}
        </span>
        <span fg={theme.muted}>{`  ANN ${snapshot.ann.annBytes} bytes`}</span>
      </text>
      <AnnCanvas
        theme={theme}
        width={width}
        height={canvasHeight}
        nodes={nodes}
        currentId={currentId}
        layout={layout}
      />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" sampled     "}
        <span fg={theme.fg}>{`${layout.shown}/${displayedTotal} nodes`}</span>
        {total === undefined ? <span fg={theme.muted}>{"  total unknown"}</span> : null}
        <span
          fg={theme.muted}
        >{`  depth ${layout.maxDepth}  hidden ${layout.hiddenSpace} (space) / ${layout.hiddenDepth} (depth)`}</span>
        {snapshot.ann.tree === null ? (
          <span fg={theme.muted}>{"  tree not supplied by pool"}</span>
        ) : snapshot.ann.tree.partial === true ? (
          <span fg={theme.muted}>{"  partial"}</span>
        ) : null}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" source      "}
        <span fg={theme.fg}>
          {snapshot.ann.tree === null
            ? "job.parent ANN (provider bytes, opaque)"
            : "provider tree projection + job.parent ANN"}
        </span>
      </text>
      {snapshot.scorer.state === "unavailable" ? (
        <text fg={theme.muted} wrapMode="none" truncate>
          {" scorer      "}
          <span fg={theme.fg}>down · local advisory unavailable</span>
        </text>
      ) : null}
      {error === null ? null : (
        <text fg={theme.boldFg} wrapMode="none" truncate>
          {` ! ${error.code}  ${error.message}`}
        </text>
      )}
    </box>
  );
}
