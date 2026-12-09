import { describe, expect, it } from "vitest";
import type { AnnCanvasNode } from "../src/components/ann-canvas/layout";
import { layoutAnnCanvas } from "../src/components/ann-canvas/layout";

const root: AnnCanvasNode = {
  id: "root",
  parentId: null,
  depth: 0,
  score: "42",
  shift: 0,
  rankingKey: 100,
  state: "root",
};

const children: AnnCanvasNode[] = [
  {
    id: "child-b",
    parentId: "root",
    depth: 1,
    score: "10",
    shift: 5,
    rankingKey: 200,
    state: "available",
  },
  {
    id: "child-a",
    parentId: "root",
    depth: 1,
    score: "20",
    shift: 3,
    rankingKey: 150,
    state: "available",
  },
];

describe("ANN canvas layout", () => {
  it("places provider nodes deterministically by depth and ranking key", () => {
    const first = layoutAnnCanvas([root, ...children], {
      width: 30,
      height: 8,
      ascii: false,
      currentId: "child-a",
    });
    const second = layoutAnnCanvas([root, ...children], {
      width: 30,
      height: 8,
      ascii: false,
      currentId: "child-a",
    });
    expect(first.rows).toEqual(second.rows);
    expect(first.positions.get("root")).toEqual({ x: 2, y: 0 });
    expect(first.positions.get("child-a")?.x).toBeLessThan(
      first.positions.get("child-b")?.x ?? Number.POSITIVE_INFINITY,
    );
    expect(first.shown).toBe(3);
    expect(first.hiddenSpace).toBe(0);
  });

  it("does not invent nodes for an empty tree", () => {
    const layout = layoutAnnCanvas([], { width: 30, height: 6, ascii: true, currentId: null });
    expect(layout.shown).toBe(0);
    expect(layout.rows.every((row) => row.length === 0)).toBe(true);
    expect(layout.positions.size).toBe(0);
  });

  it("counts nodes that do not fit instead of drawing filler", () => {
    const deep = Array.from(
      { length: 8 },
      (_, index): AnnCanvasNode => ({
        id: `n${index}`,
        parentId: index === 0 ? null : `n${index - 1}`,
        depth: index,
        score: String(index),
        shift: index,
        rankingKey: index,
        state: index === 0 ? "root" : "available",
      }),
    );
    const layout = layoutAnnCanvas(deep, { width: 20, height: 5, ascii: true, currentId: null });
    expect(layout.shown).toBe(3);
    expect(layout.hiddenSpace).toBe(5);
    expect(layout.truncated).toBe(true);
  });

  it("marks the provider-reported current path, not the best score", () => {
    const layout = layoutAnnCanvas([root, ...children], {
      width: 30,
      height: 8,
      ascii: true,
      currentId: "child-b",
    });
    const rootRow = layout.rows[0] ?? "";
    const currentRow = layout.rows[2] ?? "";
    expect(rootRow).toContain("O");
    expect(currentRow).toContain("@");
    expect(currentRow).not.toContain("#");
  });
});
