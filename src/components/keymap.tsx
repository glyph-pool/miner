import type { PageId } from "../lib/store/routing";
import type { Theme } from "../theme";

const GLOBAL_HINTS = ["[ ] pages", "g jump", "r refresh", "R reconnect", "? keys", "q quit"];

const PAGE_HINTS: Record<PageId, string[]> = {
  dashboard: [],
  mining: ["space pause"],
  ann: [],
  payouts: ["r refresh"],
  settings: ["u check updates", "e replace rig", "x forget rig"],
};

export function KeyHints({ theme, page, hasRig }: { theme: Theme; page: PageId; hasRig: boolean }) {
  const hints = hasRig
    ? [...PAGE_HINTS[page], ...GLOBAL_HINTS]
    : ["enter save rig", "ctrl+v paste", "? keys", "ctrl+c quit"];
  return (
    <box style={{ height: 1, flexDirection: "row", paddingLeft: 1, paddingRight: 1 }}>
      <text fg={theme.dim} wrapMode="none" truncate>
        {hints.join("  ·  ")}
      </text>
    </box>
  );
}
