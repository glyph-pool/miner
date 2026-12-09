import { PageTitle, Rule } from "../../components/rule";
import type { Theme } from "../../theme";

export function AnnPage({ theme, width }: { theme: Theme; width: number }) {
  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle title="ANN COLONY" right="awaiting tree" width={width} theme={theme} />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" tree        "}
        <span fg={theme.fg}>awaiting provider root/parent ANN</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" session     "}
        <span fg={theme.fg}>not connected</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" walk        "}
        <span fg={theme.fg}>—</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" sampled     "}
        <span fg={theme.fg}>—</span>
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.muted} wrapMode="none" truncate>
        {" subsystem   provider feed + ANN snapshot"}
      </text>
      <text fg={theme.muted} wrapMode="none" truncate>
        {" next        epoch context, parent ANN bytes, task artifact verification"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" note        no node positions, scores, or shifts are drawn without provider data"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" source      —"}
      </text>
    </box>
  );
}
