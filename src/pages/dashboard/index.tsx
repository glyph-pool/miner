import { useEffect, useState } from "react";
import { PageTitle, Rule } from "../../components/rule";
import { connectionLabel, type MiningView } from "../../lib/mining/state";
import type { RigView } from "../../lib/rig";
import type { Theme } from "../../theme";

function clock(ms: number | null): string {
  if (ms === null) return "—";
  return new Date(ms).toTimeString().slice(0, 8);
}

function duration(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  return hours > 0
    ? `${hours}h${String(minutes).padStart(2, "0")}m`
    : `${minutes}m${String(seconds).padStart(2, "0")}s`;
}

function artifactLabel(snapshot: MiningView): string {
  switch (snapshot.artifact.state) {
    case "verified":
      return `verified${snapshot.artifact.fromCache ? " · cached" : ""} · ${
        snapshot.artifact.targetsLength ?? "?"
      } targets`;
    case "fetching":
      return "fetching";
    case "error":
      return `error · ${snapshot.artifact.error?.code ?? "artifact.error"}`;
    case "none":
      return "—";
  }
}

function scorerLabel(snapshot: MiningView): string {
  const device = snapshot.scorer.device;
  if (snapshot.scorer.state === "ready") {
    return `${device} · ${snapshot.scorer.backend ?? "ready"} ABI ${
      snapshot.scorer.abiVersion ?? "?"
    }`;
  }
  if (snapshot.scorer.state === "unavailable") {
    return `${device} · unavailable · ${snapshot.scorer.error?.code ?? "scorer.unavailable"}`;
  }
  return `${device} · ${snapshot.scorer.state}`;
}

export function DashboardPage({
  theme,
  width,
  apiUrl,
  rig,
  snapshot,
}: {
  theme: Theme;
  width: number;
  apiUrl: string;
  rig: RigView;
  snapshot: MiningView;
}) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer as unknown as number);
  }, []);

  const store = rig.source === "file" ? "0600 credentials file" : rig.source;
  const job = snapshot.job;
  const deadline =
    job === null
      ? "—"
      : `${clock(job.deadline)} (${
          job.deadline <= now ? "passed" : `${Math.ceil((job.deadline - now) / 1000)}s`
        })`;
  const error = snapshot.errors[0] ?? null;
  const uptime = snapshot.connectedSince === null ? "—" : duration(now - snapshot.connectedSince);
  const verdicts = snapshot.shares.verdicts.slice(0, 5);

  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle
        title="DASHBOARD"
        right={snapshot.updatedAt === null ? "updated —" : `updated ${clock(snapshot.updatedAt)}`}
        width={width}
        theme={theme}
      />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" rig         "}
        <span fg={theme.fg}>{rig.maskedRigId}</span>
        <span fg={theme.muted}>{`  assignment ${connectionLabel(snapshot.connection)}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" credential  "}
        <span fg={theme.fg}>{store}</span>
        <span fg={theme.muted}>{`  api ${apiUrl}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" epoch       "}
        <span fg={theme.fg}>
          {snapshot.epoch === null ? "—" : `${snapshot.epoch.epoch} / ${snapshot.epoch.phase}`}
        </span>
        <span fg={theme.muted}>{`  endpoint ${snapshot.endpoint}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" job         "}
        <span fg={theme.fg}>{job === null ? "awaiting assignment" : job.jobId}</span>
        <span fg={theme.muted}>{`  deadline ${deadline}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" anchor      "}
        <span fg={theme.fg}>{job === null ? "—" : job.anchorTick}</span>
        <span fg={theme.muted}>{`  parent shift ${
          job === null ? "—" : (job.parentShift ?? "—")
        }  ann ${job === null ? "—" : job.parentAnnBytes} bytes`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" task        "}
        <span fg={theme.fg}>{artifactLabel(snapshot)}</span>
        <span fg={theme.muted}>{`  scorer ${scorerLabel(snapshot)}`}</span>
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" worker      "}
        <span fg={theme.fg}>{snapshot.worker.state}</span>
        <span fg={theme.muted}>{`  attempts ${snapshot.worker.attempts}  ${
          snapshot.worker.attemptsPerSecond === null
            ? "rate —"
            : `${snapshot.worker.attemptsPerSecond.toFixed(1)}/s`
        }`}</span>
        <span fg={theme.muted}>{`  hashrate ${
          snapshot.hashrate === null ? "—" : `${snapshot.hashrate.hashesPerSecond} H/s`
        }`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" local best  "}
        <span fg={theme.fg}>
          {snapshot.worker.best === null
            ? "—"
            : `error ${snapshot.worker.best.score} · shift ${snapshot.worker.best.shift}/168 · advisory`}
        </span>
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" inflight    "}
        <span fg={theme.fg}>
          {`${snapshot.shares.inflight}/${snapshot.maxInflightShares ?? "—"}`}
        </span>
        <span fg={theme.muted}>{`  pending ${snapshot.credit?.pendingScore ?? "—"}`}</span>
        <span fg={theme.muted}>{`  credited ${snapshot.credit?.creditedScore ?? "—"}`}</span>
        <span fg={theme.muted}>{`  queue ${snapshot.shares.queued}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" shares      "}
        <span fg={theme.fg}>{`accepted ${snapshot.shares.accepted}`}</span>
        <span fg={theme.muted}>{`  provider-pending ${snapshot.shares.providerPending}`}</span>
        <span fg={theme.muted}>{`  duplicate ${snapshot.shares.duplicates}`}</span>
        <span fg={theme.muted}>{`  rejected ${snapshot.shares.rejected}`}</span>
        <span fg={theme.muted}>{`  dropped ${snapshot.shares.dropped}`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" session     "}
        <span fg={theme.fg}>{snapshot.sessionId ?? "—"}</span>
        <span fg={theme.muted}>{`  uptime ${uptime}  rtt ${
          snapshot.rttMs === null ? "—" : `${Math.round(snapshot.rttMs)}ms`
        }  resume ${snapshot.resumeAvailable ? "yes" : "no"}`}</span>
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" verdicts"}
      </text>
      {verdicts.length === 0 ? (
        <text fg={theme.muted} wrapMode="none" truncate>
          {"  no verdicts in this session; values are never synthesized"}
        </text>
      ) : (
        verdicts.map((verdict) => (
          <text
            key={`${verdict.at}-${verdict.shareId}-${verdict.stage}`}
            fg={theme.fg}
            wrapMode="none"
            truncate
          >
            {`  ${clock(verdict.at)}  ${verdict.shareId.slice(0, 8)}  ${verdict.stage}  ${
              verdict.status
            }  ${verdict.reasonCode ?? (verdict.final ? "final" : "provisional")}`}
          </text>
        ))
      )}
      <Rule width={width} theme={theme} />
      {snapshot.connection === "closed" || snapshot.reconnecting ? (
        <text fg={theme.boldFg} wrapMode="none" truncate>
          {` ! offline · pool unreachable${
            snapshot.nextRetryAt === null
              ? ""
              : ` · retry ${Math.max(0, Math.ceil((snapshot.nextRetryAt - now) / 1000))}s`
          }`}
        </text>
      ) : error === null ? (
        <text fg={theme.muted} wrapMode="none" truncate>
          {" values are as received from the pool and scorer; no projected earnings"}
        </text>
      ) : (
        <text fg={theme.boldFg} wrapMode="none" truncate>
          {` ! ${error.code}  ${error.message}${
            error.detail?.expected === undefined || error.detail.actual === undefined
              ? ""
              : `  expected ${String(error.detail.expected).slice(0, 12)}… actual ${String(
                  error.detail.actual,
                ).slice(0, 12)}…`
          }`}
        </text>
      )}
    </box>
  );
}
