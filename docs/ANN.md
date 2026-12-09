# ANN visualization

The ANN page renders the provider's colony tree and the current walk. It is a read-only,
sampled view: every node, edge, score, shift, phase, and hashrate sample comes from the pool
projection, the local sidecar, or the session store. The canvas never fabricates nodes to
fill space, never interpolates unseen children, and never displays a random or placeholder
tree.

Canonical scoring facts used by the view (see `scorer/docs/INTERFACE.md`):

- `shift` is the rolling-frame position, `0..168`; higher is better and wins first.
- `score` is the number of wrong outputs in the graded frame, `0..8760`; lower is better.
- `ranking_key = ((0xFFFF - shift) << 16) | score`; lower is better. The provider verdict
  remains authoritative; the local sidecar result is advisory.
- GPP/1 `job.parent.ann` is opaque provider data with a protocol bound of 1–4096 bytes. The
  miner never parses, resizes, re-encodes, or displays ANN bytes. The scorer's canonical
  parent ANN input is a separate, scorer-defined shape (34 816 bytes in the bpp9000
  interface); mapping job bytes to the scorer is an integration concern, and an
  incompatible shape surfaces as `invalid_ann`, never as TypeScript-side conversion.

## Data model

```text
AnnNode
  id            content-addressed node identity (short hash shown, full copyable)
  parentId      parent node id, or null for the root
  depth         0 at the root, +1 per level
  score         provider score (0..8760) or unknown
  shift         provider shift (0..168) or unknown
  rankingKey    provider ranking key or derived only when both fields are known
  childCount    provider-reported/observed child count; unknown is "?"
  state         root | parent | current | visited | available | predicted | stale
  source        provider | session-cache | local-advisory
```

- A node is drawn only if the pool returned it or it is the current walk node/ancestor.
  `state` is a view label, not an invented protocol value; `predicted` is used only for a
  node explicitly marked as such by the provider's tree/prediction data.
- `source` is always visible in the node detail. Provider score/shift are never overwritten
  by the local sidecar result; the sidecar is shown as a separate "local advisory" line.
- Missing fields render as `?`. They are not imputed from siblings, averages, or ranking
  keys.
- The root is the provider's root for the active job/epoch. A root hash change invalidates
  the old tree; the old canvas is shown as `stale` only until the new snapshot arrives.

## Layout

Depth is vertical; siblings are horizontal. The root sits on the first canvas row and each
depth adds two terminal rows at default zoom. This leaves room for braille edges and a node
mark without overlapping levels.

```text
 depth 0                         [root]
                                /      \
 depth 1                 [child]        [child]
                        /   |   \          \
 depth 2            [n]   [n]   [n]        [n]        legend:
                        \   |   /          /          score  dim (high) -> bright (low)
 depth 3                 [n] [n]       [n]           shift  v down  . same  ^ up
                             \        /              path   █ current walk
 depth 4                       [current]              hidden +N
```

- A parent is centered over its visible children when possible. Children are ordered by
  `rankingKey` ascending (best first) left to right; unknown keys sort after known keys and
  retain provider order.
- The path from the root to the current walk is drawn with a double-density braille line
  and reverse-video node marks. It is never inferred from "best score"; if the provider
  does not report a current node, no path is highlighted.
- Selection is independent of the walk. Arrow keys move selection; `Enter` pins detail.
- Deep trees: the viewport shows a depth window. A `+<n> deeper` marker sits at the bottom
  edge; panning/zooming fetches no new data on its own and never invents levels. If the pool
  supplies pagination/depth windows, the miner requests only the active path and visible
  window; otherwise it renders the bounded snapshot and marks it `partial`.
- Wide fan-out: children closer than three dot columns are merged into a band. The band
  shows `+<n>` and the best (lowest) ranking key in that bin; individual hidden nodes are
  counted, not drawn. The current path is never merged away.

## Canvas: braille and half blocks

The canvas is a cell buffer of `width × height` terminal cells. It is composed at two
resolutions:

1. **Braille edges and nodes.** Each cell holds a U+2800-based braille pattern with 2×4
   dots, giving twice the horizontal and four times the vertical resolution of the cell
   grid. Edges are plotted in dot space with a Bresenham line between parent and child
   anchors; nodes occupy a 2×2 dot block (selected/current nodes use a 3×3 block or a
   surrounding bracket). The cell's foreground color carries the score luminance; there is
   no background fill, so the terminal's default background is preserved.
2. **Half-block density.** Where many siblings collapse into a bin, the renderer uses
   `▀` (upper), `▄` (lower), or `█` for occupancy density, with the bin count in the legend
   or a `+N` label. Half blocks are not used for precise node positions; they never imply a
   node that was not returned.

Braille dot bit layout used by the renderer (dot coordinates within a cell):

```text
      x=0 x=1
 y=0   1   8
 y=1   2  16
 y=2   4  32
 y=3  64 128
```

The codepoint is `U+2800 + bits`. A line drawn on a dot that is already set is a no-op;
crossings are allowed. Edges are one dot wide, nodes two dots wide, so a node is always
distinguishable from a passing edge.

- At 80×24 the body canvas is approximately 60×9 cells (about 120×36 dots) with a 16-column
  legend. At larger sizes it grows before row spacing does.
- If the terminal/font cannot render braille (or `--ascii` is set), the renderer degrades to
  a half-block/ASCII grid: nodes `o`/`O`/`@`, edges `+ - | / \`, density `#`. The layout and
  sampling rules do not change.
- Colors are limited to the theme's grayscale ramp plus at most one accent. No gradients,
  no per-node rainbow. See [`TUI.md`](TUI.md) for contrast and reduced-motion rules.

## Score and shift encoding

Both fields are shown, but they answer different questions: shift says how far the walk
got, score says how clean the graded frame was.

**Score ramp.** For the visible scored nodes, compute the local range
`minScore..maxScore`. Since lower is better, quality is

```text
q = (maxScore - score) / (maxScore - minScore)     // 0 = worst visible, 1 = best visible
luminance = 234 + round(q * 21)                    // ANSI 256 grayscale 234..255
```

- If all visible scores are equal, every node uses the mid luminance (`q = 0.5`) and the
  legend says `scores equal`; the renderer does not invent spread.
- Nodes without a score use `?` and the default foreground, never the ramp.
- The legend explicitly labels direction: `dim = higher error`, `bright = lower error`.
  Color is redundant to the numeric detail and glyph density.
- Monochrome/`--ascii` maps quality quartiles to glyph density: `·` (worst), `o`, `O`, `@`
  (best). The same quartiles are available in high-contrast mode.

**Shift encoding.** Compare a node's shift to its parent:

| Delta | Mark | Meaning |
| --- | --- | --- |
| `> 0` | `^` / `▴` | Walk moved forward relative to parent |
| `= 0` | `.` / `·` | No shift gain |
| `< 0` | `v` / `▾` | Lower than parent (provider data; not silently clamped) |
| unknown | `?` | Shift missing or parent unknown |

Absolute shift is always in the node detail; the mark is a relative cue, not a verdict.
The current walk node also shows `shift <n>/168` so a high score cannot masquerade as a good
walk. Ranking is never computed locally for display ordering unless both fields are present;
provider order is preserved otherwise.

**Selection and path.** Selection uses corner brackets and a reverse-video label.
Current-path nodes use a solid marker (`█`) and the double braille line. Neither relies on
color alone. Hover is not required (keyboard only).

## Current walk and epoch progress

The walk summary is a single line above the canvas:

```text
phase [##########----------] <pct>%   walk <visited>/<total>   shift <n>
```

- `phase` is the normalized provider phase (`open`, `mining`, `closing`, `closed`, or an
  opaque provider value displayed verbatim). The progress bar is determinate only when the
  provider supplies both start and end times. Otherwise it renders an indeterminate bar
  and `unknown`, never a fabricated percentage.
- Walk progress is shown only when the provider reports visited/total. If only the current
  node is known, show `walk: <node>` and no fraction. Do not infer total leaves from the
  sampled canvas.
- The current node, path, visited count, and shift come from the tree/prediction
  projection. A local sidecar result may show a different advisory score/shift for the same
  node; display it on a separate `local` line and label it advisory.
- If the walk changes, the canvas re-centers only when "follow" is on. Follow is on by
  default on the ANN page until the user pans; panning turns it off and shows `follow off`
  in the footer.
- Reduced motion: no pulse, no animated path drawing, and no interpolation between walk
  positions. The path updates atomically with the data.

## Hashrate sparkline

- The sparkline is a ring buffer of the last 60 samples at a 1 s local aggregation window.
  It plots the same hashrate values reported to the pool; it does not estimate missing
  samples.
- Rendering uses `▁▂▃▄▅▆▇█` with the current, min, and max labels. At widths below 60 the
  samples are averaged in adjacent bins (never zero-filled); `--ascii` uses `_.-\` levels.
- With no samples, show `no hashrate samples yet`; with one sample, show a single bar and
  no min/max trend. Gaps are shown as a break, not as zero.
- The sparkline shares the ANN page footer; it updates on new reports even when the tree is
  static. Reduced motion updates only on new samples, with no transition.

## Sampling and decimation

The provider tree can be much larger than the terminal. The renderer builds a deterministic
visible set; the same snapshot and viewport always produce the same picture.

1. **Mandatory nodes.** Root, all ancestors/current-walk path, selected node, and the
   selected node's immediate parent/children that were returned.
2. **Per-depth quota.** For each depth in the viewport, take the best-ranked nodes
   (ascending `rankingKey`, unknown last, provider order preserved) up to the column budget.
3. **Parents and structure.** Add parents needed to connect visible nodes. Never leave an
   edge dangling; a truncated subtree ends in a `+N` marker.
4. **Breadth fill.** Fill remaining capacity breadth-first by depth and rank until the
   node cap is reached.

Capacity is bounded by the canvas, not the provider: `cap = min(2000, max(200,
cells × 4))`. Nodes hidden by the cap or by column collision are counted per depth. The
footer always states:

```text
sampled <shown>/<total> nodes   depth <d>   hidden <n>   age <n>s
```

- `total` is shown only when the provider reports it; otherwise `total unknown`.
- `partial` is displayed when the pool supplied a bounded snapshot/window. A partial view
  is never labeled complete.
- Hidden counts are maintained separately for "not returned by the pool" and "returned but
  decimated for space"; the footer can show both (`hidden <n> (space) / <m> (source)`).
- Decimation is spatial: one terminal column bin holds at most one node mark and one edge
  bundle. Aggregated bins show the best rank and the count; the current path is exempt and
  always occupies its own column.
- Zoom (`+`/`-`) changes dot spacing and the depth window, not the data. Panning beyond the
  returned tree shows an edge marker (`< more >`) and does not request nodes directly from
  the provider; any additional window must come through the pool.
- Sampling never adds filler nodes, placeholder hashes, or synthetic scores. Empty states
  are explicit: `no tree yet`, `partial snapshot`, `stale`.

## Redraw and performance

- Layout is computed when the tree snapshot, viewport size, zoom/pan, or selection changes;
  it is not recomputed on every tick.
- Normal redraw budget is 10 fps; reduced motion is event-driven (data/selection/resize
  only), effectively 0–1 fps. The canvas is diffed cell-by-cell and only dirty cells are
  written.
- Edge plotting is O(visible edges); node lookup is a map by id. The visible set and layout
  are memoized per snapshot/viewport key.
- Tree snapshots are capped in the store (2 000 visible nodes, 8 000 retained); older
  snapshots are dropped, not merged into the new tree. ANN bytes are retained only for the
  active job/parent and are never copied into React state for each node.
- A resize cancels the current layout and re-runs it at the new cell grid; partial frames
  are never presented as complete.

## Error and empty states

| Condition | Rendering |
| --- | --- |
| No authenticated/job context | `ANN unavailable until a job is assigned`; no canvas |
| Provider tree not yet fetched | Empty canvas grid, `awaiting tree`, no nodes |
| Fetch failed | Banner with `pool.*`/`provider.*` code, cached stale tree dimmed if present |
| Stale snapshot | Tree remains, `! stale <age>s`, all scores marked stale |
| Partial snapshot | Footer `partial`, hidden counts, no completeness claim |
| Current walk unknown | No path highlight; `walk unavailable` |
| Score/shift missing | `?` node, not ramp-colored, detail shows missing field |
| Scorer unavailable | Tree still renders (provider data), local advisory line `scorer down` |
| Hash mismatch artifact | No tree for that job; `artifact.hash_mismatch`; request a fresh job |

## Rules against fake data

- Every node is provider-returned or the current/ancestor node. No decorative tree, no
  seeded demo nodes, no random jitter.
- Scores/shifts are displayed exactly as received (or `?`). Local normalization is visual
  only and labeled; it never changes the numeric value.
- Hidden/decimated nodes are reported as counts. The renderer never invents children to
  make a level look balanced.
- The walk path is provider-reported; it is not derived from the "best" node on screen.
- Epoch progress is determinate only with provider times. Hashrate has no zero-filling.
- Empty, partial, and stale states are explicit text; a blank canvas is not presented as a
  valid empty tree unless the provider returned an empty tree.
