# Terminal UI

The miner's interface is a native OpenTUI shell in Rust. It runs on the calling thread,
polls the mining supervisor on a 250 ms timer, and repaints from immutable snapshots. It does
not block on the network, the scorer, or a channel.

The shell uses one fixed dark palette (explicit RGB values) and Unicode geometric glyphs.
Appearance is not configurable. There is no animation loop: the only moving element is the
connection spinner while a session is resolving. Sparklines and gauges change only when a
new snapshot reports a new value.

## Terminal minimum and layout

The supported minimum is **80 columns × 24 rows**. Below either dimension the shell is
replaced by a size gate:

```text
◈ GLYPH POOL / MINER

terminal too small
79x23 · requires 80x24
resize to continue · ctrl+c quit
```

The previous page and state are kept while the gate is visible; resizing back restores the
same route without reconnecting.

At the minimum size the shell is:

```text
row  1        header      brand, breadcrumb, connection, epoch, UTC clock
rows 2..22    middle      16-column sidebar + content area
rows 3..22    body        active page (top padding row 2 is blank)
row  23       status      rig, connection, shares, scorer, errors
row  24       hints       global keys, then the newest error
```

- The sidebar is 16 columns wide, with a right border and one row of vertical padding,
  six route entries with a leading space, and `v<version>` / `<channel>` pinned at the
  bottom.
- The page body is `width - 18` cells wide (16 sidebar + 2 content padding) and
  `height - 4` cells tall. At 80×24 that is 62×20.
- There is no maximum content width and no centering on large terminals. Taller terminals
  reveal additional height-gated sections; wider terminals fit more content per row and
  enable the fourth dashboard/mining card at 76 content cells.
- Content that does not fit is clipped. There is no vertical or horizontal page scrolling.

A page always starts with a title row and a full-width rule. The title is the route name in
uppercase on the left and page context on the right.

## Routes

Six routes, in navigation order:

| Key | Label | Icon | Page title | Right-hand context |
| --- | --- | --- | --- | --- |
| `1` | dashboard | `▦` | `DASHBOARD` | `updated HH:MM:SS` or `updated —` |
| `2` | mining | `◆` | `MINING` | connection state, `paused by user`, or `no rig ID` |
| `3` | workers | `◇` | `WORKERS` | `rig · session · mode` |
| `4` | ann | `▧` | `ANN COLONY` | `provider tree`, `job parent ANN`, or `awaiting job` |
| `5` | payouts | `◉` | `PAYOUTS` | `epoch credit` |
| `6` | settings | `◍` | `SETTINGS` | `runtime · release` |

The header brand glyph is `◈`. Route icons are always accompanied by the text label; no
state is encoded by color or icon alone.

## Chrome

### Header

Left: `◈  GLYPH POOL / MINER  ›  <label>`, plus a `rig required` warning when no credential
is configured.

Right:

- a connection label (`? unknown`, `~ resolving`, `~ handshake`, `* live`, `~ syncing`,
  `! degraded`, `x offline`), with a spinning frame (`◐ ◓ ◑ ◒`) in place of the leading
  glyph while connecting, handshaking, or syncing;
- `Nms` round-trip time, only while `* live` and a sample exists;
- `epoch <n> · <phase>`, when known;
- `HH:MM:SSZ`, always UTC.

### Status bar

At 110 columns or wider the bar shows `rig`, `store` (credential source), `conn`, `epoch`,
`shares` as `<inflight>/<queued>q`, `credit`, `scorer` as `<device> <state>`, `clock` as a
signed offset, and `errors` (`ok` or a count). Below 110 columns only `rig`, `conn`,
`shares`, `scorer`, and `errors` are shown.

Missing values are `—`; the UI does not zero-fill or synthesize them. A queue-full flag is
highlighted on the shares field.

### Hints

The bottom row is constant across pages:

```text
1-6 pages · [ ] cycle · r refresh · R reconnect · ? keys · q quit
```

If the snapshot carries an error, the newest one is appended to the row. The row is clipped
at the terminal width rather than wrapped.

## Keyboard and mouse

| Input | Action |
| --- | --- |
| `1` … `6` | Go directly to a route |
| `[` / `]` | Previous / next route, wrapping |
| `Tab`, `→`, `↓` | Next route, wrapping |
| `Shift+Tab`, `←`, `↑` | Previous route, wrapping |
| `g` then `d`/`m`/`w`/`a`/`p`/`s` | Jump to the named route; 750 ms leader window, `Esc` cancels |
| `r` | Send `Refresh` on the existing session |
| `R` | Send `Reconnect` |
| `Space` | On Mining only: pause/resume local production |
| `?` | Open the key-map overlay |
| `Esc` | Close the key map or quit confirmation; cancel a pending leader key |
| `q` | Quit; asks for confirmation only while shares are in flight or queued |
| `Ctrl+C` | Quit immediately, without confirmation |

There are no page-level keys beyond these. Verdict tables are not selectable; there is no
copy, filter, zoom, pan, follow, or inline editor. `Space` on any other route does nothing.

Mouse input is limited to:

- a left click on a sidebar route to navigate;
- a left click on a Mining control (`pause`/`resume`, `reconnect`, `refresh`, `start`) to
  send that command.

No other element is clickable, and there is no wheel scrolling.

### Quit

`q` quits immediately unless `inflight + queued` shares are unresolved. In that case a modal
reports both counts, explains that quitting stops production and leaves unresolved shares
queued, and waits for `Enter` (quit) or `Esc` (keep mining). `Ctrl+C` always quits at once.

## Pages

All page values come from the latest `UiState`, projected from a mining snapshot. Nothing is
sampled, projected, or estimated by the page except the rolling display history described
below. Empty and unavailable states are explicit.

### Dashboard

Content, top to bottom:

1. Stat cards (5 rows each): `ASSIGNMENT` (connection label and endpoint), `HASHRATE`
   (pool report and window, with a history sparkline), `SHARES` (accepted count and
   submitted/rejected/pending detail; shown at 76 content columns or wider), and `SCORER`
   (device and state, with backend/version detail). At 80×24 the three-card layout is used.
2. Epoch progress gauge; job-deadline gauge; local-best score gauge at 38 content rows or
   taller.
3. `attempts/s` sparkline row, once at least two samples exist.
4. Identity and state rows: `rig` (masked, with assignment), `credential` and `epoch` at 30
   rows or taller, `job` (id and deadline, or `awaiting assignment`), `anchor` when a job
   exists, `task` (artifact state and scorer), `shares` (counters), `worker`, and
   `local best` at 30 rows or taller, plus `credit` and `session` at 38 rows or taller.
5. Verdict table at 30 rows or taller: newest five rows, columns `time`, `share`, `stage`,
   `status`, `reason`, `score`. With no verdicts the line reads
   `no verdicts in this session; values are never synthesized`.
6. Footer: the newest error, or a ready-state note that values are as received, or the
   connection state and whether it is reconnecting.

The hashrate sparkline keeps the last 48 snapshots in which the pool reported a parseable
hashrate; the `attempts/s` row keeps the last 48 local attempt-rate samples. History is
memory-only and resets when the miner restarts.

### Mining

`compact` means fewer than 30 content rows; `tall` means 40 or more.

1. Stat cards: `WORKER` (run state, attempts, rate, with rate sparkline), `HASHRATE`,
   `LOCAL BEST` (error, shift, nonce), and `SHARES` in the wide layout. The fourth card is
   shown when not compact and the content width is at least 76.
2. Progress:
   - compact: local-best score gauge and deadline gauge;
   - otherwise: epoch/phase gauge, score gauge, deadline gauge.
3. Job metadata when not compact: `rig`, `session`, and `epoch` rows. Then `job` (id, pool
   and network thresholds, issuance time), `parent` (tick/index, error, shift, ANN bytes),
   and `nonce` range; with no job, `job  awaiting assignment`. `task` shows artifact
   verification, targets, shift limit, and public-key availability; artifact errors add a
   warning row.
4. Live feed: `worker` and `local best` rows when not compact; `shares` counters; and at 40
   rows or taller `credit`, `feed` (`live`, `paused by user`, `paused (queue)`,
   `paused (scorer)`, plus queue/backpressure), and a `stop` reason when present.
5. Controls: `pause`/`resume`, `reconnect`, `refresh`, `start`; each is clickable and acts on
   the live session.
6. Verdict table at 32 rows or taller: newest 4 rows, or 8 when tall, columns `time`,
   `share`, `stage`, `status`, `reason`, `score`, `credit`. Empty state:
   `no share has been judged in this session`.
7. Footer: newest error, or `pool and scorer events only; no synthetic metrics`; plus a
   `reconnecting` line when that flag is set.

### Workers

`rig · session · mode` page:

- `rig` (masked), `credential` (the file path and `mode 0600` when file-backed, an
  environment/CLI source label, `memory only`, or not configured), `mode` (configured
  accounting mode or pool default);
- `session` with connection label and endpoint; `session id` and `latency` at 22 rows or
  taller;
- at 26 rows or taller, cards for `HASHRATE`, `ATTEMPTS`, and `ACCEPTED`;
- `worker` (state, elapsed, attempts, candidates); `best` (score, shift, nonce) at 28 rows
  or taller; `scorer` health and error;
- a `share acceptance` gauge, `shares` totals, pending/queued/inflight counts, a dropped
  or queue-full warning, and the last entry in the snapshot's verdict list;
- the oldest retained error, when any;
- rotate/revoke guidance: rotate the rig in the pool dashboard and replace the credential,
  or remove the rig and delete the local credential file. The Rig ID is never printed, and
  the device holds no wallet keys.

### ANN

The colony-tree projection is read-only and deterministic. It draws only nodes supplied by
the pool.

- With no job and no ANN state, the page states
  `ANN unavailable until a job is assigned` and that no node, score, shift, or path is drawn
  without provider data.
- Otherwise: `phase` (epoch and percent), `walk` (current node and visited/total), and `root`
  (id, error, shift) rows.
- The canvas height is `clamp(content height - 16, 4, 14)` rows. Nodes are laid out
  depth-first; siblings sort by `ranking_key` when both have one, with missing keys last.
  Each depth occupies two rows and each leaf two columns. A node is one character:
  `O` root, `◉` current walk node, `█` an ancestor of the current node, `o` any other node.
  Edges are drawn as braille dot lines between provider parent and child.
- Below the canvas: `sampled` dimensions (`width x height cells`, shown/total nodes, depth,
  `partial` when the provider flagged it, and hidden space/depth counts), ANN byte count and
  supplied node count, the current/root node detail, the source (`provider tree projection +
  job.parent ANN` or `job parent ANN (provider bytes, opaque)`), and the legend.
- When the tree is truncated, hidden counts are reported; nodes are never invented to fill
  the canvas.

There is no pan, zoom, selection, fit, follow, or node stats mode. Those keys are not
handled.

### Payouts

A read-only view of the pool-issued epoch credit. It makes no HTTP requests and constructs
no payouts.

- Epoch line with phase and time remaining, plus an epoch-window gauge; with no epoch,
  `no epoch yet · the pool assigns the credit window after the handshake`.
- Credit: `accepted shares`, `pending score`, and `credited score` cards at 24 rows or
  taller, followed by a credit line. With no credit, an explicit
  `awaiting the pool's credit message` state and a note that credit appears only after the
  pool accepts a share for the epoch.
- Ledger state derived from the connection: credited, synced with no credit yet, syncing,
  unassigned, degraded, stale (last credit retained), or unavailable. It also shows the
  last update time, the epoch window in Unix seconds, and session share counters.
- Recent final verdicts with a credit value at 30 rows or taller (up to four).
- Invariants: credit and scores are pool-issued; the device holds no wallet, private key, or
  payout authority; decimals are pool-issued and `r` refreshes.

### Settings

Configuration provenance, not an editor:

- release version, channel with its source, and `update check` on/off with its source;
- resolved values with `[cli]`, `[env]`, `[file]`, or `[default]`: `api`, optional live
  `session` endpoint at 22 rows or taller, `device`, `scorer` path (the literal UI label
  `bundled beside the executable` appears when no path is configured), backend/ABI/version
  when loaded, `mode`, and the config path with the count of file-sourced values;
- a warning that GPU scoring is not implemented and `gpu`/`auto` fail closed;
- identity: masked `rig` with source, `storage` path with `mode 0600`, and a note that the
  Rig ID is masked and never logged;
- scorer state and error;
- the key map, packed into columns, with an overflow note pointing at `?`;
- the oldest retained error.

Settings does not offer credential replacement or forgetting, account login, or a mode
editor.

## Display widgets

### Stat cards

Five rows high with a rounded border: icon and uppercase label, value with muted detail, and
an optional one-row sparkline. Cards in a row share the available width equally, with a
minimum of 16 cells; a card with no history keeps its height.

### Sparklines

One row of block bars (`▁▂▃▄▅▆▇█`), newest sample at the right edge. Up to 48 samples are
kept per series. The visible window scales to its largest finite sample; non-finite or
non-positive values render the lowest bar. With no samples the row renders `—`. Sparklines
appear on the dashboard hashrate card, the dashboard `attempts/s` row, and the mining
`WORKER` card.

### Gauges

One row: `label [████░░░░] 50%`. The label column is half the width, clamped to 4–22 cells;
the track is capped at 48 cells. Filled cells are `█`, empty cells `░`. An unknown ratio
renders a `—` percentage and an empty track instead of guessing. Workers uses a share
acceptance gauge; Payouts uses an epoch window gauge; Dashboard and Mining use epoch, job
deadline, and local-best score gauges.

### Tables and rules

Verdict tables use fixed column widths, uppercase muted headers, a rule beneath the header,
and `—` for a missing cell. Section rules span the page width. Every value is clipped with
`…` rather than wrapped.

## Data rules

- Every number, node, verdict, and connection state is projected from a mining snapshot or
  the resolved config. The UI has no sample data and does not estimate earnings, hashrate,
  score, credit, or ANN contents.
- Missing values are `—` or an explicit waiting line. They are not zero-filled.
- Sparkline and gauge history is display-only, bounded, and lost on restart.
- The rig credential is never rendered; only the masked value and the credential file path
  are shown.
- The only animated element is the connection spinner while a connection attempt or resync
  is pending. No continuous animation runs, so there is nothing else to freeze or disable.
