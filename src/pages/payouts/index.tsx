import { PageTitle, Rule } from "../../components/rule";
import {
  type CreditRow,
  type PayoutRequest,
  type PayoutsData,
  type PayoutsView,
  payoutsErrorMessage,
} from "../../lib/payouts";
import type { Theme } from "../../theme";

const CREDIT_ROWS = 3;
const PAYOUT_ROWS = 4;

function clock(value: number): string {
  return new Date(value).toTimeString().slice(0, 8);
}

function isoTimes(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? "—" : date.toTimeString().slice(0, 8);
}

function truncate(value: string, max: number): string {
  return value.length <= max ? value : `${value.slice(0, Math.max(0, max - 1))}…`;
}

function CreditLine({ theme, credit }: { theme: Theme; credit: CreditRow }) {
  return (
    <text fg={theme.muted} wrapMode="none" truncate>
      {`  ${String(credit.workEpoch).padEnd(8)}`}
      <span fg={theme.fg}>{credit.weight.padStart(14)}</span>
      <span fg={theme.dim}>{" weight  "}</span>
      <span fg={theme.fg}>{credit.providerScore.padStart(8)}</span>
      <span fg={theme.dim}>{" score  "}</span>
      <span fg={theme.muted}>{credit.evidence}</span>
    </text>
  );
}

function PayoutLine({ theme, payout }: { theme: Theme; payout: PayoutRequest }) {
  return (
    <text fg={theme.muted} wrapMode="none" truncate>
      {`  ${isoTimes(payout.requestedAt).padEnd(10)}`}
      <span fg={theme.fg}>{truncate(payout.amount, 16).padEnd(17)}</span>
      <span fg={payout.status === "paid" ? theme.fg : theme.muted}>{payout.status.padEnd(11)}</span>
      <span fg={theme.dim}>
        {payout.txReference === null ? "—" : truncate(payout.txReference, 28)}
      </span>
    </text>
  );
}

function BalanceLine({ theme, data }: { theme: Theme; data: PayoutsData }) {
  return (
    <text fg={theme.dim} wrapMode="none" truncate>
      {" balance     "}
      <span fg={theme.fg}>{data.balance.available}</span>
      <span fg={theme.muted}>{` ${data.balance.currency}`}</span>
      <span fg={theme.dim}>{"  reserved "}</span>
      <span fg={theme.fg}>{data.balance.reserved}</span>
      <span fg={theme.dim}>{"  paid "}</span>
      <span fg={theme.fg}>{data.balance.paid}</span>
    </text>
  );
}

function CreditSection({ theme, data }: { theme: Theme; data: PayoutsData }) {
  const credits = data.credits;
  if (credits.length === 0) {
    return (
      <text fg={theme.muted} wrapMode="none" truncate>
        {" no confirmed credits recorded"}
      </text>
    );
  }
  const shown = credits.slice(0, CREDIT_ROWS);
  return (
    <>
      <text fg={theme.muted} wrapMode="none" truncate>
        {`  latest ${String(credits.length)} confirmed · newest first`}
      </text>
      {shown.map((credit) => (
        <CreditLine key={credit.shareId} theme={theme} credit={credit} />
      ))}
    </>
  );
}

function PayoutSection({ theme, data }: { theme: Theme; data: PayoutsData }) {
  const payouts = data.payouts;
  if (payouts.length === 0) {
    return (
      <text fg={theme.muted} wrapMode="none" truncate>
        {" no payout requests recorded"}
      </text>
    );
  }
  const shown = payouts.slice(0, PAYOUT_ROWS);
  return (
    <>
      <text fg={theme.dim} wrapMode="none" truncate>
        {"  requested  amount           status     reference"}
      </text>
      {shown.map((payout) => (
        <PayoutLine key={payout.id} theme={theme} payout={payout} />
      ))}
    </>
  );
}

function ledgerState(view: PayoutsView): string {
  if (view.data === null) {
    if (view.error !== null) return `unavailable · ${payoutsErrorMessage(view.error)}`;
    return view.loading ? "loading…" : "unavailable";
  }
  const updated = view.updatedAt === null ? "—" : clock(view.updatedAt);
  if (view.error !== null) return `stale · updated ${updated}`;
  return `synced · updated ${updated}${view.loading ? " · refreshing" : ""}`;
}

export function PayoutsPage({
  theme,
  width,
  view,
}: {
  theme: Theme;
  width: number;
  view: PayoutsView;
}) {
  const data = view.data;
  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle title="PAYOUTS" right="pool ledger" width={width} theme={theme} />
      <Rule width={width} theme={theme} />
      {data === null ? (
        <text fg={theme.muted} wrapMode="none" truncate>
          {` balance     ${view.loading ? "loading…" : "—"}`}
        </text>
      ) : (
        <BalanceLine theme={theme} data={data} />
      )}
      <text fg={theme.dim} wrapMode="none" truncate>
        {" credits"}
      </text>
      {data === null ? (
        <text fg={theme.dim} wrapMode="none" truncate>
          {"  awaiting the pool ledger"}
        </text>
      ) : (
        <CreditSection theme={theme} data={data} />
      )}
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" payouts"}
        {data === null ? null : (
          <span fg={theme.muted}>{` · ${String(data.payouts.length)} total`}</span>
        )}
      </text>
      {data === null ? (
        <text fg={theme.dim} wrapMode="none" truncate>
          {"  awaiting the pool ledger"}
        </text>
      ) : (
        <PayoutSection theme={theme} data={data} />
      )}
      <Rule width={width} theme={theme} />
      <text fg={theme.muted} wrapMode="none" truncate>
        {" ledger "}
        <span fg={view.error === null ? theme.fg : theme.boldFg}>{ledgerState(view)}</span>
      </text>
      {view.error !== null && data !== null ? (
        <text fg={theme.dim} wrapMode="none" truncate>
          {` ${payoutsErrorMessage(view.error)}`}
        </text>
      ) : null}
      <text fg={theme.dim} wrapMode="none" truncate>
        {" amounts are decimal strings · r refresh · read-only; never constructs payouts"}
      </text>
    </box>
  );
}
