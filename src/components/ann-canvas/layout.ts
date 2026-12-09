export interface AnnCanvasNode {
  id: string;
  parentId: string | null;
  depth: number;
  score: string | null;
  shift: number | null;
  rankingKey: number | null;
  state: "root" | "parent" | "current" | "visited" | "available" | "predicted" | "stale";
}

export interface AnnCanvasOptions {
  width: number;
  height: number;
  ascii: boolean;
  currentId: string | null;
}

export interface AnnCanvasLayout {
  rows: string[];
  rowEntries: Array<{ key: string; row: string }>;
  shown: number;
  hiddenSpace: number;
  hiddenDepth: number;
  maxDepth: number;
  positions: Map<string, { x: number; y: number }>;
  truncated: boolean;
}

interface PlacedNode {
  node: AnnCanvasNode;
  x: number;
  y: number;
  children: PlacedNode[];
}

const BRAILLE_DOTS = [
  [0x01, 0x08],
  [0x02, 0x10],
  [0x04, 0x20],
  [0x40, 0x80],
];

class CellCanvas {
  readonly width: number;
  readonly height: number;
  private readonly cells: Uint16Array;
  private readonly text: string[][];

  constructor(width: number, height: number) {
    this.width = width;
    this.height = height;
    this.cells = new Uint16Array(Math.max(0, width * height));
    this.text = Array.from({ length: height }, () => Array.from({ length: width }, () => " "));
  }

  private cellIndex(x: number, y: number): number {
    return y * this.width + x;
  }

  dot(x: number, y: number): void {
    if (x < 0 || y < 0) return;
    const cellX = Math.floor(x / 2);
    const cellY = Math.floor(y / 4);
    if (cellX >= this.width || cellY >= this.height) return;
    const bit = BRAILLE_DOTS[y % 4]?.[x % 2] ?? 0;
    const index = this.cellIndex(cellX, cellY);
    this.cells[index] = (this.cells[index] ?? 0) | bit;
  }

  line(x0: number, y0: number, x1: number, y1: number): void {
    let x = x0;
    let y = y0;
    const dx = Math.abs(x1 - x0);
    const dy = -Math.abs(y1 - y0);
    const sx = x0 < x1 ? 1 : -1;
    const sy = y0 < y1 ? 1 : -1;
    let error = dx + dy;
    while (true) {
      this.dot(x, y);
      if (x === x1 && y === y1) break;
      const doubled = 2 * error;
      if (doubled >= dy) {
        error += dy;
        x += sx;
      }
      if (doubled <= dx) {
        error += dx;
        y += sy;
      }
    }
  }

  glyph(x: number, y: number, value: string): void {
    if (x < 0 || y < 0 || x >= this.width || y >= this.height) return;
    const row = this.text[y];
    if (row === undefined) return;
    row[x] = value;
  }

  rows(): string[] {
    return Array.from({ length: this.height }, (_, y) => {
      let row = "";
      for (let x = 0; x < this.width; x += 1) {
        const overlay = this.text[y]?.[x] ?? " ";
        if (overlay !== " ") {
          row += overlay;
          continue;
        }
        const bits = this.cells[this.cellIndex(x, y)] ?? 0;
        row += bits === 0 ? " " : String.fromCodePoint(0x2800 + bits);
      }
      return row.replace(/\s+$/u, "");
    });
  }
}

function sortChildren(nodes: AnnCanvasNode[]): AnnCanvasNode[] {
  return [...nodes].sort((left, right) => {
    if (left.rankingKey !== null && right.rankingKey !== null) {
      if (left.rankingKey !== right.rankingKey) return left.rankingKey - right.rankingKey;
    } else if (left.rankingKey !== null) {
      return -1;
    } else if (right.rankingKey !== null) {
      return 1;
    }
    return 0;
  });
}

/**
 * Deterministic depth-first layout over provider-returned nodes only. Nodes that
 * do not fit the viewport are counted, never replaced with filler.
 */
export function layoutAnnCanvas(
  nodes: AnnCanvasNode[],
  options: AnnCanvasOptions,
): AnnCanvasLayout {
  const width = Math.max(1, options.width);
  const height = Math.max(1, options.height);
  if (nodes.length === 0) {
    return {
      rows: Array.from({ length: height }, () => ""),
      rowEntries: Array.from({ length: height }, (_, index) => ({
        key: `ann-row-${index}`,
        row: "",
      })),
      shown: 0,
      hiddenSpace: 0,
      hiddenDepth: 0,
      maxDepth: 0,
      positions: new Map(),
      truncated: false,
    };
  }

  const byId = new Map(nodes.map((node) => [node.id, node]));
  const childrenByParent = new Map<string | null, AnnCanvasNode[]>();
  for (const node of nodes) {
    const parent = node.parentId !== null && byId.has(node.parentId) ? node.parentId : null;
    const list = childrenByParent.get(parent) ?? [];
    list.push(node);
    childrenByParent.set(parent, list);
  }
  for (const [parent, children] of childrenByParent) {
    childrenByParent.set(parent, sortChildren(children));
  }

  const currentNode = options.currentId === null ? null : (byId.get(options.currentId) ?? null);
  const path = new Set<string>();
  let walk = currentNode;
  const seen = new Set<string>();
  while (walk !== null && walk !== undefined && !seen.has(walk.id)) {
    seen.add(walk.id);
    path.add(walk.id);
    walk = walk.parentId === null ? null : (byId.get(walk.parentId) ?? null);
  }

  const roots = childrenByParent.get(null) ?? [];
  const root = roots[0] ?? null;
  const positions = new Map<string, { x: number; y: number }>();
  if (root === null) {
    return {
      rows: Array.from({ length: height }, () => ""),
      rowEntries: Array.from({ length: height }, (_, index) => ({
        key: `ann-row-${index}`,
        row: "",
      })),
      shown: 0,
      hiddenSpace: nodes.length,
      hiddenDepth: new Set(nodes.map((node) => node.depth)).size,
      maxDepth: Math.max(...nodes.map((node) => node.depth)),
      positions,
      truncated: true,
    };
  }

  let cursor = 1;
  const placed: PlacedNode[] = [];
  const place = (node: AnnCanvasNode, depth: number): PlacedNode | null => {
    if (depth > 64) return null;
    const children = (childrenByParent.get(node.id) ?? [])
      .map((child) => place(child, depth + 1))
      .filter((child): child is PlacedNode => child !== null);
    let x: number;
    if (children.length === 0) {
      x = cursor;
      cursor += 2;
    } else {
      const first = children[0]?.x ?? cursor;
      const last = children[children.length - 1]?.x ?? first;
      x = Math.floor((first + last) / 2);
    }
    const placedNode: PlacedNode = { node, x, y: depth * 2, children };
    placed.push(placedNode);
    return placedNode;
  };
  place(root, 0);

  const canvas = new CellCanvas(width, height);
  let shown = 0;
  let hiddenSpace = 0;
  let hiddenDepth = 0;
  const occupied = new Set<string>();
  const visibleIds = new Set<string>();

  for (const item of placed) {
    if (item.y < 0 || item.y >= height || item.x < 0 || item.x >= width) {
      hiddenSpace += 1;
      continue;
    }
    const key = `${item.x}:${item.y}`;
    if (occupied.has(key)) {
      hiddenSpace += 1;
      continue;
    }
    occupied.add(key);
    visibleIds.add(item.node.id);
    positions.set(item.node.id, { x: item.x, y: item.y });
    shown += 1;
  }
  for (const node of nodes) {
    if (!visibleIds.has(node.id)) {
      if (node.depth * 2 >= height) hiddenDepth += 1;
    }
  }

  for (const item of placed) {
    const from = positions.get(item.node.id);
    if (from === undefined) continue;
    for (const child of item.children) {
      const to = positions.get(child.node.id);
      if (to === undefined) continue;
      if (options.ascii) {
        const step = from.y + 1;
        if (step < to.y) canvas.glyph(from.x, step, "|");
      } else {
        canvas.line(from.x * 2 + 1, from.y * 4 + 3, to.x * 2 + 1, to.y * 4 + 1);
      }
    }
  }

  for (const [id, position] of positions) {
    const node = byId.get(id);
    if (node === undefined) continue;
    const isCurrent = id === options.currentId;
    const onPath = path.has(id);
    const marker = isCurrent
      ? options.ascii
        ? "@"
        : "◉"
      : node.state === "root"
        ? "O"
        : onPath
          ? options.ascii
            ? "#"
            : "█"
          : "o";
    canvas.glyph(position.x, position.y, marker);
  }

  const maxDepth = Math.max(...nodes.map((node) => node.depth));
  const rows = canvas.rows();
  return {
    rows,
    rowEntries: rows.map((row, index) => ({ key: `ann-row-${index}`, row })),
    shown,
    hiddenSpace,
    hiddenDepth,
    maxDepth,
    positions,
    truncated: shown < nodes.length,
  };
}
