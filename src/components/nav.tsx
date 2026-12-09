import { PAGE_IDS, PAGE_LABELS, type PageId } from "../lib/store/routing";
import type { Theme } from "../theme";

function Tab({
  theme,
  id,
  index,
  active,
}: {
  theme: Theme;
  id: PageId;
  index: number;
  active: boolean;
}) {
  const label = `[${index + 1}] ${PAGE_LABELS[id]}`;
  if (active) {
    return (
      <span fg={theme.inverseFg} bg={theme.inverseBg}>
        {` ${label} `}
      </span>
    );
  }
  return <span fg={theme.muted}>{label}</span>;
}

export function Nav({ theme, page, hasRig }: { theme: Theme; page: PageId; hasRig: boolean }) {
  return (
    <box
      style={{
        height: 1,
        flexDirection: "row",
        justifyContent: "space-between",
        paddingLeft: 1,
        paddingRight: 1,
      }}
    >
      {hasRig ? (
        <text wrapMode="none" truncate>
          {PAGE_IDS.map((id, index) => (
            <span key={id}>
              {index > 0 ? "  " : ""}
              <Tab theme={theme} id={id} index={index} active={id === page} />
            </span>
          ))}
        </text>
      ) : (
        <text fg={theme.muted} wrapMode="none" truncate>
          {"rig required  ·  enter a Rig ID to open the miner shell"}
        </text>
      )}
      <text fg={theme.dim} wrapMode="none" truncate>
        {"? keys"}
      </text>
    </box>
  );
}
