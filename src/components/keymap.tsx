import type { PageId } from "../lib/store/routing";
import type { Theme } from "../theme";

const GLOBAL_HINTS = ["1-5 pages", "left/right tab", "? keys", "q quit", "ctrl+c quit"];

const PAGE_HINTS: Record<PageId, string[]> = {
  dashboard: ["r refresh session"],
  mining: [],
  ann: [],
  payouts: [],
  settings: ["L sign out"],
};

export function KeyHints({
  theme,
  page,
  signedIn,
}: {
  theme: Theme;
  page: PageId;
  signedIn: boolean;
}) {
  const hints = signedIn
    ? [...PAGE_HINTS[page], ...GLOBAL_HINTS]
    : ["tab next field", "enter sign in", "? keys", "ctrl+c quit"];
  return (
    <box style={{ height: 1, flexDirection: "row", paddingLeft: 1, paddingRight: 1 }}>
      <text fg={theme.dim} wrapMode="none" truncate>
        {hints.join("  ·  ")}
      </text>
    </box>
  );
}
