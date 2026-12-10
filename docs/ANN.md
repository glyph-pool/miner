# ANN view

The ANN page (`ANN COLONY`, navigation `4` or `g a`) is a read-only terminal projection of
the active job's parent ANN and, when supplied, a provider tree. It never invents nodes,
scores, shifts, paths, or children: every node and root field comes from the job or a
provider tree, the byte count comes from the job, and the walk suffix comes from the local
best candidate. The phase line comes from the current GPP/1 epoch and the newest error from
the session error ring.

The canonical scoring facts used for display:

- `shift` is the rolling-frame position, `0..=168`; higher is better.
- `score` is the number of wrong outputs in the graded frame, `0..=8760`; lower is better.
- GPP/1 `job.parent.ann` is the canonical 34 816-byte parent network. The ANN page treats
  the bytes as opaque and shows their count; it never parses, resizes, re-encodes, or
  renders them.
- The provider verdict is authoritative; a local score/shift is labeled advisory.

## Data actually available

`crates/mining` publishes an `AnnView` in the immutable snapshot:

```text
AnnView
  state       None | Ready
  tree        Option<Arc<AnnTreeView>>       provider-supplied nodes
  root        Option<AnnRootView>            id, parent_id, depth, score, shift
  ann_bytes   length of job.parent.ann
```

At `begin_job` the runtime always builds a root from the job:

- `root.id` is `"<parent.tick>:<parent.index>"`.
- `root.score` is `job.parent.score` (a decimal string).
- `root.shift` is `job.parent.shift` when it is at most 168; a non-root parent without a
  shift leaves it unknown, and the virtual root defaults to `0`.
- `ann_bytes` is `job.parent.ann.len()`.

The runtime sets `tree` to `None` and never populates it in this build. The UI and snapshot
types have a complete provider-tree path (`AnnTreeView`, `AnnNodeView`, `current_id`,
`visited`, `total`, `partial`, `child_count`), and the page renders it if it is ever
supplied, but no current code fills it. As shipped, the page is a root-only projection of
the job's parent ANN.

A job is cleared on `job_cancel`, an epoch change, or a fatal artifact failure (hash,
target, or size failure). The snapshot then has no job and an empty `AnnView`, and the page
shows the awaiting-job state. Reaching the job deadline stops the scoring worker but keeps
the job and its ANN view until the pool replaces or cancels it.

## Page layout

Top to bottom:

1. `ANN COLONY` title with the subtitle `job parent ANN` when no tree is present, or
   `provider tree` when a tree is present.
2. A rule.
3. `phase` — `phase · epoch <n>` plus ` · <pct>%` when the epoch has
   `endsAt > startsAt`, otherwise ` · progress unknown`. The percentage is computed from
   local wall-clock time against the provider timestamps and floored; there is no
   interpolation or animation. With no epoch it shows `—`.
4. `walk` — `<currentId>  <visited>/<total>` when the tree supplies both, else
   `walk unavailable`. Shipped behavior is always `walk unavailable`. The suffix shows the
   local best candidate's shift as `shift <n>/168 (local advisory)`.
5. `root` — `<tick>:<index> · error <score> · shift <n>/168`, omitting whichever field is
   unknown. With no root it shows `—`.
6. The canvas.
7. `sampled` — `<width>x<height> cells · <shown>/<total> nodes · depth <max>` plus
   ` · partial` when the tree is partial; the suffix reports `hidden <space>/<depth>`.
8. `ann` — `<ann_bytes> bytes · <n> supplied nodes`.
9. `node` — the current node, else the root, else the first parentless node: id, depth,
   score, shift, and the tree node's child count when present.
10. `source` — `provider tree projection + job.parent ANN` when a tree exists, otherwise
    `job.parent ANN (provider bytes, opaque)`.
11. `legend` — `O root · ◉ current · █ walk · o node · braille edge`, or the ASCII variant.
12. The newest error code/message when the error ring is non-empty.

The canvas height is the body height minus 16 rows, clamped to 4–14 rows.

## Canvas

Nodes are placed by a deterministic depth-first layout:

- The root is the first parentless node in the supplied set, after siblings are sorted by
  `ranking_key` ascending; unknown keys sort after known keys and keep provider order.
  Nodes whose parent id is not in the set are treated as roots.
- A node sits at `y = depth * 2`; a parent is centered over its placed children, otherwise
  it takes the next free column.
- Nodes outside the viewport, exceeding depth 64, or colliding on the same cell are not
  drawn and are counted as hidden.
- Edges connect visible parent/child pairs only. They are drawn as braille dots with a
  Bresenham line, or as a vertical `|` when the ASCII flag is set.
- Markers overwrite edges: `O` root, `◉` current walk node, `█` other ancestor on the walk
  path, `o` any other node. ASCII uses `@` for current and `#` for the path.
- Rows are rendered left to right and trailing blanks are trimmed.

The current-walk highlight exists only when `tree.current_id` is present, so the shipped
root-only view has no walk path. There is no selection cursor, pan, zoom, follow mode,
hover, or pinned detail; the only interactions are the global page-navigation and quit
keys. The canvas is redrawn only from the latest snapshot and has no transitions.

The `Theme::ascii` flag switches connectors and markers; the shipped UI always constructs
`Theme::dark()`, whose `ascii` flag is false. Braille is therefore the default rendering.
Colors come from the theme's normal foreground; nodes are not color-coded by score.

## Determinism and empty states

The same snapshot and terminal size always produce the same rows. Duplicate node ids are
dropped; a root is synthesized only when the tree lacks any parentless node and does not
already contain `root_id`.

| Condition | Rendering |
| --- | --- |
| No job and `AnnState::None` | `ANN unavailable until a job is assigned`, connection line, and the rule that no node/score/path is drawn without provider data |
| Job present, root available | Root line plus one `O` marker at the top-left of the canvas, dimensions, byte count, detail, and legend |
| No supplied nodes beyond the root | The canvas shows only the root marker; `nodes` counts the synthesized root |
| Tree supplied | Full layout; off-screen or colliding nodes reported in `hidden <space>/<depth>` |
| Missing score/shift | `—` in the detail lines; the node is not given a substitute value |
| Newest error | Error line under the legend |
| Scorer unavailable | The ANN page still renders the job parent ANN; the scorer state is shown on Mining/Settings, not here |

The page displays no hashrate sparkline, epoch bar chart, tree legend counts beyond the
lines above, or animated walk. Nothing is zero-filled: unknown is rendered as `—` or
`unknown`, never as `0`, and a truncated view is explicitly counted.
