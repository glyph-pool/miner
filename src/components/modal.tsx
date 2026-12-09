import { Rule } from "../components/rule";
import type { PageId } from "../lib/store/routing";
import type { Theme } from "../theme";

const PAGE_KEYS: Record<PageId, string> = {
  dashboard: "r refresh the session check",
  mining: "no mining controls are active in this slice",
  ann: "no ANN controls are active in this slice",
  payouts: "no ledger controls are active in this slice",
  settings: "L sign out (confirmation) · ctrl+c quits without signing out",
};

export function HelpOverlay({
  theme,
  width,
  page,
  signedIn,
}: {
  theme: Theme;
  width: number;
  page: PageId;
  signedIn: boolean;
}) {
  const lines: Array<{ id: string; text: string }> = signedIn
    ? [
        { id: "global", text: " GLOBAL" },
        { id: "jump", text: "  1-5          jump to dashboard, mining, ann, payouts, settings" },
        { id: "cycle", text: "  left/right   previous/next page (wraps)" },
        { id: "tab", text: "  tab          next page; shift+tab previous page" },
        { id: "help", text: "  ?            close this key map" },
        { id: "quit", text: "  q            quit; ctrl+c quits immediately" },
        { id: "signout", text: "  L            sign out (settings only, confirmation)" },
        { id: "blank-1", text: "" },
        { id: "page", text: ` PAGE  ${page}` },
        { id: "page-keys", text: `  ${PAGE_KEYS[page]}` },
        { id: "blank-2", text: "" },
        { id: "values", text: " VALUES" },
        { id: "absent", text: "  absent values stay as — or explicit waiting text" },
        { id: "fabrication", text: "  no hashrate, score, tree, credit, or payout is synthesized" },
      ]
    : [
        { id: "signin", text: " SIGN IN" },
        { id: "tab", text: "  tab / shift+tab   switch username and password" },
        { id: "enter", text: "  enter             submit from either field" },
        { id: "paste", text: "  paste             terminal paste into the focused field" },
        { id: "escape", text: "  esc               clear the error, then the focused field" },
        { id: "quit", text: "  ctrl+c            quit" },
        { id: "help", text: "  ?                 close this key map" },
        { id: "blank-1", text: "" },
        { id: "storage", text: " STORAGE" },
        {
          id: "token",
          text: "  token            OS keyring, else ~/.config/glyph-pool/credentials (0600)",
        },
        { id: "password", text: "  password         never stored, never logged, always masked" },
        {
          id: "secrets",
          text: "  secrets          never written to config files or terminal output",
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

export function SignOutDialog({ theme, width }: { theme: Theme; width: number }) {
  return (
    <box style={{ flexDirection: "column" }}>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" SIGN OUT"}
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.fg} wrapMode="none" truncate>
        {" Revoke the current bearer session and delete the stored token?"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" If the pool cannot be reached, local credentials are cleared anyway."}
      </text>
      <text> </text>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" [enter] confirm sign out        [esc] cancel"}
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
