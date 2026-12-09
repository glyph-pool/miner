# TUI design

The miner is a keyboard-driven terminal application rendered with OpenTUI React. It uses
the alternate screen, a single full-window layout, and no mouse interaction. All values are
live pool/sidecar data or explicit empty/stale placeholders; the UI never synthesizes
numbers, nodes, sparklines, or verdicts.

## Minimum terminal and grid

The supported minimum is **80 columns × 24 rows**. The window is divided into four fixed
rows plus a body:

```text
row  1         header            brand, epoch/phase, connection state
row  2         navigation        page tabs and keymap hint
rows 3..22     body              active page (20 rows at the minimum)
row  23        status bar        phase, inflight, credit, queue, scorer, clock
row  24        key hints         contextual global and page keys
```

- Width below 80 or height below 24 replaces the UI with the size gate. The previous page
  state is preserved; resizing back restores it without reconnecting.
- Above 80 columns the body centers on a maximum 120-column content area. Above 24 rows the
  body grows: tables show more rows, the ANN canvas gains dot rows, and blank space is
  added below content rather than stretching panels.
- Every bordered region uses hairline edges and corner-only frame caps (`┌ ┐ └ ┘`) with a
  label in the top-left. There are no heavy borders, filled title bars, or background
  washes. In ASCII mode, corners become `+`, lines `-`/`|`.
- The brand is graphite/monochrome. The header uses the terminal font in uppercase with
  letter spacing: `GLYPH POOL / MINER`. The terminal cannot load Space Grotesk/Geist, so
  the TUI approximates the brand with spacing, hairlines, and restrained ANSI colors; the
  logo is not redrawn in cell art.

### ASCII wireframe conventions

The wireframes below are 80×24 and use ASCII for portability. `<...>` marks a value that
comes from the session/provider/scorer at runtime, not sample data. `----` is a hairline
section rule; actual rendering uses box-drawing characters unless `--ascii` is set.

## Header, navigation, status

```text
 GLYPH POOL / MINER                    epoch <n>  <phase>          * live <ms>ms
 [1] dashboard  [2] mining  [3] ann  [4] payouts  [5] settings        ? keys
```

- Header left: `GLYPH POOL / MINER`; no logo art. Header center: epoch number and normalized
  phase when known, otherwise `epoch —`. Header right: connection glyph and RTT.
- Connection glyphs are text-bearing and never color-only: `* live`, `~ syncing`,
  `! degraded`, `x offline`, `? unknown`. A stalled session shows `x offline (retry <n>s)`.
- Navigation shows five page tabs; the active tab is inverse-video with brackets. Auth
  pages hide the tabs because there is no session to navigate.
- Status bar: `phase`, in-flight/cap, credited and pending score, bounded queue depth,
  scorer health, and clock offset. Missing values are `—`; they are never zero-filled.
- Hints change per page and omit any key not currently active. `? keys` always opens the
  full map.

### Global keybindings

| Key | Action |
| --- | --- |
| `1` … `5` | Go to dashboard, mining, ANN, payouts, settings |
| `[` / `]` | Previous/next page (wraps) |
| `g` then `d`/`m`/`a`/`p`/`s` | Mnemonic page jump; 750 ms leader timeout, `Esc` cancels |
| `Tab` / `Shift+Tab` | Move focus within the page (panels, fields, actions) |
| `r` | Refresh the active page from the pool (no socket reconnect) |
| `R` | Reconnect now / retry the failed subsystem shown in the banner |
| `?` | Open the keymap overlay |
| `Esc` | Close modal/overlay; cancel an edit; no effect at page root |
| `q` | Quit; confirmation only if shares are pending or settings are unsaved |
| `Ctrl+C` | Immediate quit, no confirmation, best-effort close |
| `g l` | Sign out (confirmation) or open login if signed out |

`q` and `Ctrl+C` always run the shutdown sequence: stop producing shares, close GPP/1,
shut down the scorer, restore the terminal. `Ctrl+C` is never trapped behind a modal.

## Pages

### Login

Shown when there is no session, the token was rejected/expired, or the user signed out.
The nav row is replaced by an auth label. The password is always masked; the token never
appears on screen. Errors show a stable code plus a redacted message; the form remains
usable on retryable failures.

```text
 GLYPH POOL / MINER                                                     v0.0.0
 sign in  ·  username + password                                       ? keys
 sign in
 ------------------------------------------------------------------------------
  GLYPH POOL
  community mining for qubic l1

  username
  +----------------------------------------------------------------------------+
  | <username>                                                                 |
  +----------------------------------------------------------------------------+
  password
  +----------------------------------------------------------------------------+
  | ********                                                                   |
  +----------------------------------------------------------------------------+
  [ enter ] sign in        [ tab ] next field        [ ctrl+v ] paste

  no account? create one at https://pool.glyphq.org

  ! <auth code>  <redacted message>
  keyring <ok|unavailable>  ·  api <url>  ·  ws <url>/gpp/v1
 ------------------------------------------------------------------------------
 status  <signing in|idle|error>                              api <ok|down>
 tab next  enter submit  ? keys  ctrl+c quit
```

- `Tab`/`Shift+Tab`: username ↔ password. `Enter`: submit from either field. `Ctrl+V`
  pastes into the focused field; pasted passwords stay masked. `Esc` clears an error
  banner, then clears the focused field.
- Submit disables while the request is in flight and shows `signing in…`; it re-enables on
  failure. `auth.rate_limited` shows the retry window and disables submit.
- The keyring/API line is diagnostic: `keyring unavailable` means the token uses the `0600`
  credentials-file fallback; `api down` means the last reachability probe failed.
- Signup is not implemented in the TUI. The link points at the web app; the synthetic
  `.invalid` email policy is documented in [`AUTH.md`](AUTH.md).

### Dashboard

The default page after login. It answers: who am I, what epoch/job is active, is work
flowing, and what did the pool/provider last say. It never displays projected earnings as
confirmed.

```text
 GLYPH POOL / MINER                    epoch <n>  <phase>          * live <ms>ms
 [1] dashboard  [2] mining  [3] ann  [4] payouts  [5] settings        ? keys
 DASHBOARD                                                   updated <hh:mm:ss>
 ------------------------------------------------------------------------------
 identity  <username>              assignment  <claimed|pending|released>
 epoch     <n> / <phase>           progress    [##########----------] <pct>%
 job       <jobId>                 deadline    <hh:mm:ss> (<n>s)
 anchor    <tick>                  parent      shift <n>  ann <n> bytes
 task      <taskId>                artifact    <verified|cached|fetching>
 ------------------------------------------------------------------------------
 hashrate  <rate> H/s   avg <rate>   peak <rate>   window <n>s
           <sparkline>
 ------------------------------------------------------------------------------
 inflight  <n>/<cap>          pending <score>  credited <score>  queue <n>
 shares    accepted <n>   provider final <n>   duplicate <n>
 session   <sessionId>   uptime <time>   rtt <ms>   resume <yes|no>
 ------------------------------------------------------------------------------
 verdicts
 <hh:mm:ss>  <shareId>  <stage>  <status>  <reason>
 <hh:mm:ss>  <shareId>  <stage>  <status>  <reason>
 <hh:mm:ss>  <shareId>  <stage>  <status>  <reason>
 no verdicts in this session; values are never synthesized
 status  <phase>  inflight <n>/<cap>  queue <n>  scorer <ok|down>  clock +<n>ms
 [ ] pages  tab focus  r refresh  R reconnect  ? keys  q quit
```

- `Enter` on a verdict row opens the full verdict (share id, stage, code, retry hint) in a
  modal. `r` refreshes context/epoch/job via HTTP; it does not invent a new job.
- With no active job: job/task fields show `awaiting assignment`, progress is
  indeterminate, and mining controls are disabled.
- If the socket is down but a snapshot exists, the page stays visible with a stale banner
  and `updated <age> ago`; shares/accepted counts are not incremented optimistically.
- At ≥100 columns, identity/epoch and hashrate/credit become side-by-side cards; the
  content order and labels do not change.

Page keys: `Enter` verdict detail, `j/k` move verdict selection, `g/G` first/last,
`r` refresh, `y` copy selected share id (OSC 52, best effort with a confirmation message).

### Mining

Focus on the active job and the share pipeline. The page is read/write only in the sense of
pause/resume of local production; it never edits provider state.

```text
 GLYPH POOL / MINER                    epoch <n>  <phase>          * live <ms>ms
 [1] dashboard  [2] mining  [3] ann  [4] payouts  [5] settings        ? keys
 MINING                                                        <active|paused>
 ------------------------------------------------------------------------------
 job       <jobId>                anchor <tick>      epoch <n> <phase>
 deadline  <hh:mm:ss> (<n>s)      difficulty <decimal>  targets <n>
 parent    ann <n> bytes  shift <n>   artifact <verified|cached|fetching>
 task      <taskId>  hash <short>     nonce range <start>..<end>
 ------------------------------------------------------------------------------
 inflight  <n>/<cap>             queue <n>/<max>      rate <n>/s
 hashrate  <rate> H/s   avg <rate>     stale <n>   rejected <n>
           <sparkline>
 ------------------------------------------------------------------------------
 shares
 <hh:mm:ss>  <shareId>  <queued|sent|final>  <status>  score <n>  shift <n>
 <hh:mm:ss>  <shareId>  <queued|sent|final>  <status>  score <n>  shift <n>
 <hh:mm:ss>  <shareId>  <queued|sent|final>  <status>  score <n>  shift <n>
 <hh:mm:ss>  <shareId>  <queued|sent|final>  <status>  score <n>  shift <n>
 <hh:mm:ss>  <shareId>  <queued|sent|final>  <status>  score <n>  shift <n>
 <hh:mm:ss>  <shareId>  <queued|sent|final>  <status>  score <n>  shift <n>
 ------------------------------------------------------------------------------
 feed <live|paused>  backpressure <none|retry <n>ms>  scorer <ok|down>
 status  <phase>  inflight <n>/<cap>  queue <n>/<max>  scorer <ok|down>
 space pause  j/k scroll  f follow  y copy  r refresh  ? keys  q quit
```

- `Space` pauses/resumes local share production. Pausing does not cancel in-flight shares or
  the provider assignment; the status shows `paused by user`.
- `j/k` scrolls the share feed; `f` toggles follow (newest at bottom). `y` copies the
  selected share id. `Enter` opens share detail: idempotency key, job/nonce, local score,
  pool stage, provider stage, duplicate flag, retry hint.
- The inflight line is the authoritative in-flight allowance (`maxInflightShares`); `queue`
  is local and bounded.
  If the queue is full, the page shows `! queue full — submission paused`, not a silent
  drop.
- When the scorer is down, `feed` becomes `paused (scorer)` and new candidates are not
  produced. Existing in-flight shares still resolve.
- Job cancelled/expired: the share list is retained for the session with a `cancelled` or
  `expired` badge; no new shares are produced.
- No active job: body shows `awaiting assignment` and the key hints remain available.

### ANN

The colony-tree visualization. The detailed rendering contract is in
[`ANN.md`](ANN.md). At 80×24 the canvas shares the body with a compact legend, walk
summary, and hashrate sparkline.

```text
 GLYPH POOL / MINER                    epoch <n>  <phase>          * live <ms>ms
 [1] dashboard  [2] mining  [3] ann  [4] payouts  [5] settings        ? keys
 ANN COLONY                                            epoch <n>  <phase>
 phase [##########----------] <pct>%    walk <visited>/<total>    shift <n>
 ------------------------------------------------------------------------------
 +----------------------------------------------------------+  score dim->bright
 |                      o root <hash>                       |  shift  v . ^
 |           o-----------+-----------o                     |  depth  0
 |      o----+----o           o----+----o                  |  1
 |   o--+--o   o--+--o     o--+--o   o--+--o               |  2
 |         o------ current walk ------o                    |  3
 |   o--+--o   o--+--o     o--+--o   o--+--o               |  4
 |      o----+----o           o----+----o                  |  5
 +----------------------------------------------------------+  score dim->bright
 sampled <shown>/<total> nodes   depth <d>   hidden <n>   age <n>s
 walk  <node>  score <n>  shift <n>  parent shift <n>
 hashrate <rate> H/s  <sparkline>   redraw <n>fps  motion <on|reduced>
 selected <node>  children <n>  sampled score <n>  shift <n>
 no tree yet: awaiting the provider's root/parent ANN
 note  provider scores are authoritative; the local sidecar is advisory
 legend  path double line · selected [ ] · hidden +n · depth window <d>
 source  <provider snapshot|partial>   refreshed <hh:mm:ss>   stale <yes|no>
 status  <phase>  walk <v>/<t>  sampled <s>/<t>  scorer <ok|down>
 arrow pan  +/- zoom  0 reset  f fit  space follow  s stats  ? keys  q quit
```

- `Space` toggles following the current walk; without a walk it is disabled. `f` fits the
  visible tree, `0` resets pan/zoom. `s` toggles the selected-node stats strip.
- The canvas is read-only. Selection moves with arrow keys; `Enter` pins the selected node
  detail, `Esc` clears selection.
- If data is stale, a `! stale <age>s` label replaces `age`; if only a partial sample is
  available, the footer says `sampled <shown>/<total>` and never implies completeness.
- Reduced motion freezes continuous redraw and animations but keeps navigation and value
  updates on data changes.

### Payouts

A read-only view of the provider's payout ledger and balances. The miner does not construct
or sign payouts. All amounts are decimal strings from the provider; the page never sums
them into a local balance.

```text
 GLYPH POOL / MINER                    epoch <n>  <phase>          * live <ms>ms
 [1] dashboard  [2] mining  [3] ann  [4] payouts  [5] settings        ? keys
 PAYOUTS                                                       provider ledger
 ------------------------------------------------------------------------------
 balance    <decimal> <unit>     pending <decimal>     paid <decimal>
 address    <truncated>          last payout <time>    status <state>
 ------------------------------------------------------------------------------
 epoch     amount          state              reference
 <n>       <decimal>       <pending|paid>     <tx/ref>
 <n>       <decimal>       <pending|paid>     <tx/ref>
 <n>       <decimal>       <pending|paid>     <tx/ref>
 <n>       <decimal>       <pending|paid>     <tx/ref>
 <n>       <decimal>       <pending|paid>     <tx/ref>
 <n>       <decimal>       <pending|paid>     <tx/ref>
 <n>       <decimal>       <pending|paid>     <tx/ref>
 <n>       <decimal>       <pending|paid>     <tx/ref>
 <n>       <decimal>       <pending|paid>     <tx/ref>
 <n>       <decimal>       <pending|paid>     <tx/ref>
 ------------------------------------------------------------------------------
 <n> entries  ·  page <page>/<pages>  ·  updated <hh:mm:ss>
 amounts are decimal strings from the provider; no local conversion
 ledger rows are read-only; the miner never constructs payouts
 status  ledger <synced|stale>  updated <hh:mm:ss>  offline <no|yes>
 j/k scroll  g/G top/bottom  y copy reference  r refresh  ? keys  q quit
```

- Empty ledger: a single explicit line `no payouts recorded for this account`; no zero
  rows.
- `y` copies the full reference/address; the truncated display never becomes the copied
  value. A copy failure is reported in the status bar.
- Pagination is provider-driven. If the provider does not support paging, the page shows
  `latest <n> entries` and disables page navigation.
- Offline mode shows the last fetched ledger with a stale banner and a `!` marker on every
  amount; it never marks a pending payout as paid.

Page keys: `j/k` move, `g/G` top/bottom, `Enter` detail, `y` copy, `r` refresh.

### Settings

A form over the immutable startup config plus runtime-only actions. Editing changes only
the current process unless `s` saves a supported key to `config.toml`; secrets are never
editable here.

```text
 GLYPH POOL / MINER                    epoch <n>  <phase>          * live <ms>ms
 [1] dashboard  [2] mining  [3] ann  [4] payouts  [5] settings        ? keys
 SETTINGS                                                       unsaved <yes|no>
 ------------------------------------------------------------------------------
 connection   api <url>            ws <url>/gpp/v1
 identity     <username>           session <valid|expired|none>
 scorer       <path>               version <semver+gsha>
              sha256 <short>       status <running|paused|down>
 display      theme <name>         ascii <on|off>  reduced motion <on|off>
 protocol     version <negotiated> capabilities <n>  resume <yes|no>
 cache        artifacts <size>/2 GiB   state <path>
 logging      level <level>         file <path|off>
 ------------------------------------------------------------------------------
 [ sign out ]  [ rotate session ]  [ restart scorer ]  [ clear artifact cache ]
 ------------------------------------------------------------------------------
 detail  <selected setting help or validation message>
 ------------------------------------------------------------------------------
 config       <path>              state <path>
 cache        <size>/2 GiB        logs <path|off>
 auth         keyring <ok|unavailable>   session expires <time>
 secrets      Bun.secrets, else ~/.config/glyph-pool/credentials (0600); never in this file or logs
 changes      URL changes require a reconnect; display changes apply now
 status  config <path>  session <valid|expired>  scorer <ok|down>  clock +<n>ms
 j/k move  enter edit/toggle  s save  esc revert  R retry  ? keys  q quit
```

- Fields: API/WS URL and scorer path are editable but require a reconnect; theme/ascii/
  reduced motion apply immediately; log level/file applies to the next run; cache size and
  path are display-only.
- `Enter` on `sign out`/`rotate session` opens the auth flow; both require confirmation.
  `restart scorer` runs the sidecar shutdown/restart path; `clear artifact cache` removes
  verified artifacts after confirmation (it does not remove state or secrets).
- `s` saves only the allowlisted non-secret keys and reports the path; validation failures
  remain in the detail line with the key name. `Esc` reverts unsaved edits.
- API/WS URL changes are not applied mid-session; the page marks `reconnect required`.
- The scorer build/hash is display-only unless the operator restarts with a new binary;
  see [`SCORER.md`](SCORER.md).

Page keys: `j/k` move, `Enter` edit/toggle, `s` save, `Esc` revert field then page,
`R` retry scorer/reconnect.

## Error and offline states

Errors are rendered in three layers:

1. **Header/status**: connection glyph and phase.
2. **Page banner**: one line under the page title with code, short message, and a retry
   action/time. The page content stays visible but marked stale where applicable.
3. **Modal**: only for errors requiring a decision (auth expired, terminal too small is
   not a modal; it is a full-screen gate).

Offline banner:

```text
 ! offline · pool unreachable · retry <n>s (attempt <n>/<max>) · stale <age>
```

- `R` triggers an immediate retry and resets the countdown. Auth errors do not count down;
  they show `sign in required`.
- Cached values are marked with `(stale)`, the header shows `x offline`, and the status bar
  shows `queue <n>` from the persisted bounded queue. Queued shares are never displayed as
  accepted.
- A partial provider outage that still permits sessions shows `! provider degraded`; jobs
  may freeze while the session stays live. The UI says `awaiting assignment` rather than
  showing an expired job as current.
- A protocol version/capability failure shows a non-retrying modal with the negotiated vs
  required versions and an "upgrade miner" message.
- Artifact hash mismatch shows `artifact.hash_mismatch` with the expected/actual short
  hash, drops the job, and requests a fresh job; it never scores an unverified artifact.
- Sidecar failure shows `scorer down` in the status bar, pauses production, and keeps the
  page navigable. The scorer log is available from Settings.

Terminal gate:

```text
 GLYPH POOL / MINER

 terminal too small
 current <w>x<h> · required 80x24
 resize to continue · q quit
```

The gate does not clear session state or queue data. It replaces the whole window,
including header/nav, until the size is sufficient.

Generic modal (confirmations and detail):

```text
 +----------------------------------------------------------------------------+
 | <title>                                                                    |
 |                                                                            |
 | <body: one to six wrapped lines, no secrets>                               |
 |                                                                            |
 | [ enter ] confirm        [ esc ] cancel                                    |
 +----------------------------------------------------------------------------+
```

Modals trap focus in the visible control set, `Esc` cancels unless destructive confirmation
is already in progress, and `Ctrl+C` still quits. Error modals include a stable code and a
redacted message; stack traces and tokens are never shown.

## Accessibility and reduced motion

- **No color-only meaning.** Every state has text or a glyph: `* live`, `! warning`,
  `x error`, `? unknown`, `^`/`v` shift, `+` focus. Color is redundant.
- **Contrast and theme.** `graphite` uses terminal default foreground/background plus ANSI
  256 hairlines; it never assumes a light or dark background. `monochrome` disables all
  color attributes; `high-contrast` uses bold/default foreground and avoids dim text.
  `NO_COLOR` forces monochrome. Logos and scores never rely on a hue ramp alone.
- **ASCII fallback.** `--ascii` maps `┌┐└┘─│├┤┬┴┼` to `+`, `-`, `|`, sparkline bars to
  `_.-\` characters, and braille/block cells to `.#*`. Tree edges become `+ | - / \`.
- **Reduced motion.** `--reduced-motion` or `reduced_motion = true` freezes cursor blink
  usage, sparkline animation, ANN redraws, and progress interpolation. Sparklines update
  only when a new sample has arrived; the ANN redraws on data, selection, or resize only.
  Progress bars may still change on genuine events; they do not animate between values.
- **Focus.** Focused panels get corner brackets and a `>` marker in addition to any color;
  inactive panels use plain hairlines. Focus order is visual order. Dialogs trap focus.
- **Keyboard only.** Every action is available without a mouse. No hover-only hints.
  `Ctrl+C` always quits, even in a modal. Paste is supported; pasted passwords remain
  masked.
- **Screen readers and copy.** The app avoids running spinners and repeated full-screen
  redraws; the status bar is concise and textual. `y` copies identifiers/references via
  OSC 52 where the terminal supports it, with a visible success/failure message. A
  `--plain` log view is not required for v1; diagnostics go to the configured log file.
- **Resize.** Any SIGWINCH triggers a re-layout; the minimum gate is applied before
  rendering and never leaves partially drawn borders. Text wraps at word boundaries; no
  horizontal scrolling for prose. Tables truncate identifiers in the middle with a
  copyable full value.
- **Not color-blind unsafe.** The score ramp has a labeled direction (`dim`/`bright`) and
  the shift scale has signs and text; selecting a node shows numeric score/shift.

## Component contract

The scaffold reserves components under `src/components/`:

| Component | Responsibility |
| --- | --- |
| `header` | Brand, epoch/phase, connection glyph/RTT; no page data |
| `nav` | Page tabs, active indicator, global keymap hint |
| `status-bar` | Phase, in-flight/cap, credit, queue, scorer health, clock offset |
| `progress` | Determinate/indeterminate bar with label and optional percent |
| `sparkline` | Fixed-length sample ring, min/max labels, empty/stale state |
| `ann-canvas` | Braille/half-block tree viewport, pan/zoom/selection, sampling labels |
| `keymap` | Overlay with global + current-page bindings, grouped by scope |
| `modal` | Focus-trapped confirmation/detail/error surface with wrapped text |
| pages | Compose the above from the read-only store; no direct HTTP/WS calls |

Pages receive store selectors and dispatch intents; network and scorer lifecycles live in
`src/lib`. This keeps the render path pure and keeps secrets out of component state.

## Rules against fake data

- A value is rendered only after it arrives from auth, the pool/provider projection, or the
  sidecar. Absent values are `—`, `awaiting <thing>`, or an explicit empty-state line.
- Progress is determinate only when start/end (or equivalent provider values) are known.
  Otherwise it is indeterminate and labeled `unknown`.
- Sparklines draw only real samples. With fewer than two samples, show `no samples yet`;
  never pad with zeros.
- The ANN canvas draws only nodes returned by the tree/prediction API. Hidden/decimated
  nodes are reported as counts; they are not invented to fill the viewport.
- Counts, balances, payouts, and verdicts are never calculated locally beyond simple
  session counters derived from observed messages. Provider values are authoritative.
- Wireframe placeholders in this document are design notation, not fixture data.
