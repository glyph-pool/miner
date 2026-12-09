import { useEffect, useState } from "react";
import { PageTitle, Rule } from "../../components/rule";
import type { MiningView } from "../../lib/mining/state";
import type { Theme } from "../../theme";

const CONNECTION_LABEL: Record<MiningView["connection"], string> = {
  idle: "idle",
  connecting: "connecting",
  handshaking: "handshaking",
  unassigned: "connected · awaiting job",
  ready: "ready",
  degraded: "reconnecting",
  closed: "closed",
};

function phaseLine(view: MiningView, now: number): string {
  if (view.epoch === null) return "phase —";
  const { startsAt, endsAt } = view.epoch;
  const total = endsAt - startsAt;
  const elapsed = Math.min(Math.max(0, now - startsAt), total);
  const percent = total <= 0 ? null : Math.floor((elapsed / total) * 100);
  return `phase ${view.epoch.phase} · epoch ${view.epoch.epoch}${
    percent === null ? " · progress unknown" : ` · ${percent}%`
  }`;
}

function deadlineLine(view: MiningView, now: number): string {
  if (view.job === null) return "deadline —";
  const remaining = view.job.deadline - now;
  if (remaining <= 0) return "deadline passed";
  const seconds = Math.ceil(remaining / 1000);
  return `deadline ${seconds}s`;
}

function scorerLine(view: MiningView): string {
  if (view.scorer.state === "ready") {
    const backend = view.scorer.backend === null ? "" : ` · ${view.scorer.backend}`;
    const abi = view.scorer.abiVersion === null ? "" : ` · ABI ${view.scorer.abiVersion}`;
    return `scorer ${view.scorer.version ?? "ready"}${backend}${abi} · ${
      view.scorer.libraryPath ?? "library"
    }`;
  }
  if (view.scorer.state === "unavailable") {
    return `scorer unavailable · ${view.scorer.error?.code ?? "scorer.unavailable"}`;
  }
  if (view.scorer.state === "loading") return "scorer loading shared library";
  return "scorer not started";
}

function verdictLine(view: MiningView): string {
  const verdict = view.shares.lastVerdict;
  if (verdict === null) return "verdict —";
  const reason = verdict.reasonCode === null ? "" : ` · ${verdict.reasonCode}`;
  const score = verdict.score === null ? "" : ` · error ${verdict.score}`;
  const credit = verdict.credit === null ? "" : ` · credit ${verdict.credit}`;
  return `verdict ${verdict.status} ${verdict.stage}${
    verdict.final ? " final" : " provisional"
  }${reason}${score}${credit}`;
}

export function MiningPage({
  theme,
  width,
  snapshot,
}: {
  theme: Theme;
  width: number;
  snapshot: MiningView;
}) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);

  const best = snapshot.worker.best;
  const bestParent =
    best === null || best.parentError === null
      ? ""
      : best.parentError === 0xffff_ffff
        ? " · parent unrated"
        : ` · parent error ${best.parentError} · shift ${best.parentShift ?? "—"}`;
  const error = snapshot.errors[0] ?? null;
  const rate =
    snapshot.worker.attemptsPerSecond === null
      ? "—"
      : `${snapshot.worker.attemptsPerSecond.toFixed(1)}/s`;
  const artifact =
    snapshot.artifact.state === "verified"
      ? `verified · ${snapshot.artifact.targetsLength ?? "?"} targets · shiftLimit ${
          snapshot.artifact.shiftLimit ?? "?"
        }${snapshot.artifact.fromCache ? " · cache" : ""}`
      : snapshot.artifact.state === "error"
        ? `error · ${snapshot.artifact.error?.code ?? "artifact.error"}`
        : snapshot.artifact.state;

  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle
        title="MINING"
        right={snapshot.rigConfigured ? CONNECTION_LABEL[snapshot.connection] : "no rig ID"}
        width={width}
        theme={theme}
      />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" rig         "}
        <span fg={theme.fg}>{snapshot.rigLabel}</span>
        <span fg={theme.muted}>{`  ${snapshot.endpoint}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" session     "}
        <span fg={theme.fg}>{snapshot.sessionId ?? "—"}</span>
        <span fg={theme.muted}>{`  offset ${
          snapshot.serverOffsetMs === null ? "—" : `${Math.round(snapshot.serverOffsetMs)}ms`
        }`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" epoch       "}
        <span fg={theme.fg}>{phaseLine(snapshot, now)}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" job         "}
        <span fg={theme.fg}>
          {snapshot.job === null ? "awaiting assignment" : snapshot.job.jobId}
        </span>
        {snapshot.job === null ? null : (
          <span fg={theme.muted}>{`  max error ${snapshot.job.thresholds.pool}`}</span>
        )}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" parent      "}
        <span fg={theme.fg}>
          {snapshot.job === null
            ? "—"
            : `${snapshot.job.parentTick}/${snapshot.job.parentIndex} · error ${snapshot.job.parentScore} · shift ${snapshot.job.parentShift ?? "—"}/168`}
        </span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" task        "}
        <span fg={theme.fg}>{artifact}</span>
        {snapshot.artifact.state === "error" ? (
          <span fg={theme.muted}>{`  ${snapshot.artifact.error?.message ?? ""}`}</span>
        ) : null}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" scorer      "}
        <span fg={theme.fg}>{scorerLine(snapshot)}</span>
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" worker      "}
        <span fg={theme.fg}>{snapshot.worker.state}</span>
        <span fg={theme.muted}>{`  attempts ${snapshot.worker.attempts}`}</span>
        <span fg={theme.muted}>{`  ${rate}`}</span>
        <span fg={theme.muted}>{`  candidates ${snapshot.worker.candidates}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" local best  "}
        <span fg={theme.fg}>
          {best === null
            ? "—"
            : `error ${best.score} (lower is better) · shift ${best.shift}/168 · ranking ${best.ranking} · nonce ${best.nonce}${bestParent}`}
        </span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" shares      "}
        <span fg={theme.fg}>{snapshot.shares.submitted}</span>
        <span fg={theme.muted}> submitted</span>
        <span fg={theme.muted}>{`  ${snapshot.shares.inflight} inflight`}</span>
        <span fg={theme.muted}>{`  ${snapshot.shares.queued} queued`}</span>
        <span fg={theme.muted}>{`  ${snapshot.shares.providerPending} provider-pending`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" verdicts    "}
        <span fg={theme.fg}>{snapshot.shares.accepted} accepted</span>
        <span fg={theme.muted}>{`  ${snapshot.shares.rejected} rejected`}</span>
        <span fg={theme.muted}>{`  ${snapshot.shares.stale} stale`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" last        "}
        <span fg={theme.fg}>{verdictLine(snapshot)}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" credit      "}
        {snapshot.credit === null ? (
          <span fg={theme.fg}>—</span>
        ) : (
          <span fg={theme.fg}>
            {`${snapshot.credit.creditedScore} credited · ${snapshot.credit.pendingScore} pending · ${snapshot.credit.acceptedShares} final shares`}
          </span>
        )}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" clock       "}
        <span fg={theme.fg}>{deadlineLine(snapshot, now)}</span>
        <span fg={theme.muted}>{`  rtt ${
          snapshot.rttMs === null ? "—" : `${Math.round(snapshot.rttMs)}ms`
        }`}</span>
      </text>
      {snapshot.worker.stopReason === null ? null : (
        <text fg={theme.muted} wrapMode="none" truncate>
          {" stop        "}
          <span fg={theme.fg}>{snapshot.worker.stopReason}</span>
        </text>
      )}
      <Rule width={width} theme={theme} />
      {error === null ? (
        <text fg={theme.dim} wrapMode="none" truncate>
          {" events      only pool and scorer events are shown; no synthetic hashrate or credit"}
        </text>
      ) : (
        <text fg={theme.boldFg} wrapMode="none" truncate>
          {` ! ${error.code}  ${error.message}`}
        </text>
      )}
      {snapshot.reconnecting ? (
        <text fg={theme.muted} wrapMode="none" truncate>
          {` reconnecting${
            snapshot.nextRetryAt === null
              ? ""
              : ` in ${Math.max(0, Math.ceil((snapshot.nextRetryAt - now) / 1000))}s`
          }`}
        </text>
      ) : null}
    </box>
  );
}
