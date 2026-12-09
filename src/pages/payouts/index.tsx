import { PageTitle, Rule } from "../../components/rule";
import type { Theme } from "../../theme";

export function PayoutsPage({ theme, width }: { theme: Theme; width: number }) {
  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle title="PAYOUTS" right="provider ledger" width={width} theme={theme} />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" balance     "}
        <span fg={theme.fg}>—</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" pending     "}
        <span fg={theme.fg}>—</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" paid        "}
        <span fg={theme.fg}>—</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" address     "}
        <span fg={theme.fg}>—</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" last payout "}
        <span fg={theme.fg}>—</span>
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.fg} wrapMode="none" truncate>
        {" payouts unavailable · provider ledger not connected"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" ledger      provider ledger unavailable"}
      </text>
      <text fg={theme.muted} wrapMode="none" truncate>
        {" subsystem   provider ledger"}
      </text>
      <text fg={theme.muted} wrapMode="none" truncate>
        {" next        provider-confirmed balance and epoch payout projection"}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" note        amounts are decimal strings from the provider; never computed locally"}
      </text>
    </box>
  );
}
