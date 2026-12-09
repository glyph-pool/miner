export const PAGE_IDS = ["dashboard", "mining", "ann", "payouts", "settings"] as const;
export type PageId = (typeof PAGE_IDS)[number];

export const PAGE_LABELS: Record<PageId, string> = {
  dashboard: "dashboard",
  mining: "mining",
  ann: "ann",
  payouts: "payouts",
  settings: "settings",
};

export function pageForNumber(value: string): PageId | null {
  if (value.length !== 1) return null;
  const index = Number(value);
  if (!Number.isInteger(index) || index < 1 || index > PAGE_IDS.length) return null;
  return PAGE_IDS[index - 1] ?? null;
}

export function cyclePage(current: PageId, delta: 1 | -1): PageId {
  const index = PAGE_IDS.indexOf(current);
  const next = (index + delta + PAGE_IDS.length) % PAGE_IDS.length;
  return PAGE_IDS[next] ?? "dashboard";
}
