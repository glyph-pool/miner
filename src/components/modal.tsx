import { Rule } from "../components/rule";
import type { PageId } from "../lib/store/routing";
import type { Theme } from "../theme";

const PAGE_KEYS: Record<PageId, string> = {
  dashboard: "r refresh latency · R reconnect",
  mining: "space pause/resume production · r refresh · R reconnect",
  ann: "r refresh · R reconnect",
  payouts: "r refresh",
  settings: "u check updates · e replace rig · x forget rig",
};

export function HelpOverlay({
  theme,
  width,
  page,
  hasRig,
}: {
  theme: Theme;
  width: number;
  page: PageId;
  hasRig: boolean;
}) {
  const lines: Array<{ id: string; text: string }> = hasRig
    ? [
        { id: "global", text: " GLOBAL" },
        { id: "jump", text: "  1-5          jump to dashboard, mining, ann, payouts, settings" },
        { id: "cycle", text: "  [ / ]        previous/next page (wraps)" },
        { id: "leader", text: "  g then d/m/a/p/s  jump to a page (750ms)" },
        { id: "refresh", text: "  r            refresh latency/session data" },
        { id: "reconnect", text: "  R            reconnect now" },
        { id: "pause", text: "  space        pause/resume production on mining" },
        { id: "tab", text: "  tab          next page; shift+tab previous page" },
        { id: "help", text: "  ?            close this key map" },
        { id: "quit", text: "  q            quit; ctrl+c quits immediately" },
        { id: "blank-1", text: "" },
        { id: "settings", text: " SETTINGS" },
        { id: "update", text: "  u            check for a miner update (no silent install)" },
        { id: "replace", text: "  e            replace the stored Rig ID" },
        { id: "forget", text: "  x            forget the stored Rig ID (confirmation)" },
        { id: "blank-2", text: "" },
        { id: "page", text: ` PAGE  ${page}` },
        { id: "page-keys", text: `  ${PAGE_KEYS[page]}` },
        { id: "blank-3", text: "" },
        { id: "values", text: " VALUES" },
        { id: "absent", text: "  absent values stay as — or explicit waiting text" },
        { id: "fabrication", text: "  no hashrate, score, tree, credit, or payout is synthesized" },
        { id: "precedence", text: "  precedence      cli > env > config.toml > default" },
      ]
    : [
        { id: "rig", text: " RIG CREDENTIAL" },
        { id: "enter", text: "  enter             save the Rig ID and open the miner" },
        { id: "paste", text: "  paste             terminal paste into the hidden field" },
        { id: "escape", text: "  esc               clear the field (or cancel a replacement)" },
        { id: "quit", text: "  ctrl+c            quit" },
        { id: "help", text: "  ?                 close this key map" },
        { id: "blank-1", text: "" },
        { id: "storage", text: " STORAGE" },
        { id: "file", text: "  credential       ~/.config/glyph-pool/credentials, mode 0600" },
        {
          id: "secret",
          text: "  secret           never written to config files or terminal output",
        },
        {
          id: "validate",
          text: "  validation       local shape only; the pool checks the rig on connect",
        },
      ];

  return (
    <box style={{ flexDirection: "column" }}>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" KEY MAP"}
      </text>
      <Rule width={width} theme={theme} />
      {lines.map((line) => (
        <text key={line.id} fg={theme.fg} wrapMode="none" truncate>
          {line.text}
        </text>
      ))}
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" esc or ? closes"}
      </text>
    </box>
  );
}

export function ForgetRigDialog({ theme, width }: { theme: Theme; width: number }) {
  return (
    <box style={{ flexDirection: "column" }}>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" FORGET RIG CREDENTIAL"}
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.fg} wrapMode="none" truncate>
        {" Remove the stored Rig ID from this machine?"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" The miner returns to the rig prompt; nothing is revoked on the pool."}
      </text>
      <text> </text>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" [enter] forget rig        [esc] cancel"}
      </text>
    </box>
  );
}

export function QuitPendingDialog({
  theme,
  width,
  inflight,
  queued,
}: {
  theme: Theme;
  width: number;
  inflight: number;
  queued: number;
}) {
  return (
    <box style={{ flexDirection: "column" }}>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" QUIT WITH PENDING SHARES"}
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.fg} wrapMode="none" truncate>
        {` ${inflight} in-flight and ${queued} queued share(s) are unresolved.`}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" Quitting stops production; unresolved shares stay in the local queue."}
      </text>
      <text> </text>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" [enter] quit        [esc] keep mining"}
      </text>
    </box>
  );
}

export function SizeGate({
  theme,
  width,
  height,
}: {
  theme: Theme;
  width: number;
  height: number;
}) {
  return (
    <box style={{ flexDirection: "column", paddingLeft: 1, paddingTop: 1 }}>
      <text fg={theme.boldFg} wrapMode="none">
        {"GLYPH POOL / MINER"}
      </text>
      <text> </text>
      <text fg={theme.fg} wrapMode="none">
        {"terminal too small"}
      </text>
      <text fg={theme.muted} wrapMode="none">
        {`current ${width}x${height} · required 80x24`}
      </text>
      <text fg={theme.dim} wrapMode="none">
        {"resize to continue · ctrl+c quit"}
      </text>
    </box>
  );
}
