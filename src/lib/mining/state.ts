import type { AnnTreePayload, GppState, JobSnapshot } from "../protocol";
import type { GppError } from "../protocol/errors";

export type ArtifactState = "none" | "fetching" | "verified" | "error";
export type ScorerState = "idle" | "loading" | "ready" | "unavailable";
export type MiningRunState = "idle" | "starting" | "running" | "stopped" | "error";

export interface MiningError {
  at: number;
  code: string;
  message: string;
}

export interface ArtifactView {
  state: ArtifactState;
  fromCache: boolean;
  targetsLength: number | null;
  shiftLimit: number | null;
  publicKeyAvailable: boolean;
  error: MiningError | null;
}

export interface ScorerView {
  state: ScorerState;
  version: string | null;
  libraryPath: string | null;
  abiVersion: number | null;
  backend: string | null;
  featureMask: number | null;
  error: MiningError | null;
}

export interface ScorerBestView {
  /** Wrong-output count; lower is better. */
  score: number;
  shift: number;
  ranking: number;
  nonce: string;
  /** Parent re-rated on the candidate's task data; null on root fallback. */
  parentError: number | null;
  parentShift: number | null;
}

export interface WorkerView {
  state: MiningRunState;
  attempts: number;
  elapsedMs: number;
  attemptsPerSecond: number | null;
  candidates: number;
  best: ScorerBestView | null;
  error: MiningError | null;
  stopReason: string | null;
}

export interface SharesView {
  submitted: number;
  inflight: number;
  queued: number;
  accepted: number;
  rejected: number;
  stale: number;
  providerPending: number;
  lastVerdict: {
    shareId: string;
    status: string;
    stage: string;
    final: boolean;
    reasonCode: string | null;
    score: string | null;
    credit: string | null;
  } | null;
}

export interface EpochView {
  epoch: number;
  phase: string;
  startsAt: number;
  endsAt: number;
}

export interface JobView {
  jobId: string;
  epoch: number;
  issuedAt: number;
  deadline: number;
  parentTick: number;
  parentIndex: number;
  parentScore: string;
  parentAnnBytes: number;
  parentShift: number | null;
  anchorTick: number;
  artifactUrl: string;
  artifactSize: number;
  thresholds: { pool: string; network: string };
  nonceRange: { min: string; max: string };
}

export interface AnnView {
  state: "none" | "ready";
  tree: AnnTreePayload | null;
  root: {
    id: string;
    parentId: null;
    depth: 0;
    score: string;
    shift: number | null;
  } | null;
  annBytes: number;
}

export interface MiningView {
  rigConfigured: boolean;
  rigLabel: string;
  connection: GppState;
  endpoint: string;
  sessionId: string | null;
  capabilities: string[];
  serverOffsetMs: number | null;
  rttMs: number | null;
  reconnecting: boolean;
  nextRetryAt: number | null;
  epoch: EpochView | null;
  job: JobView | null;
  artifact: ArtifactView;
  scorer: ScorerView;
  worker: WorkerView;
  shares: SharesView;
  credit: {
    epoch: number;
    acceptedShares: number;
    creditedScore: string;
    pendingScore: string;
  } | null;
  ann: AnnView;
  errors: MiningError[];
}

export function emptyArtifact(): ArtifactView {
  return {
    state: "none",
    fromCache: false,
    targetsLength: null,
    shiftLimit: null,
    publicKeyAvailable: false,
    error: null,
  };
}

export function emptyScorer(): ScorerView {
  return {
    state: "idle",
    version: null,
    libraryPath: null,
    abiVersion: null,
    backend: null,
    featureMask: null,
    error: null,
  };
}

export function emptyWorker(): WorkerView {
  return {
    state: "idle",
    attempts: 0,
    elapsedMs: 0,
    attemptsPerSecond: null,
    candidates: 0,
    best: null,
    error: null,
    stopReason: null,
  };
}

export function emptyShares(): SharesView {
  return {
    submitted: 0,
    inflight: 0,
    queued: 0,
    accepted: 0,
    rejected: 0,
    stale: 0,
    providerPending: 0,
    lastVerdict: null,
  };
}

export function initialMiningView(options: {
  rigConfigured: boolean;
  rigLabel: string;
  endpoint: string;
}): MiningView {
  return {
    rigConfigured: options.rigConfigured,
    rigLabel: options.rigLabel,
    connection: "idle",
    endpoint: options.endpoint,
    sessionId: null,
    capabilities: [],
    serverOffsetMs: null,
    rttMs: null,
    reconnecting: false,
    nextRetryAt: null,
    epoch: null,
    job: null,
    artifact: emptyArtifact(),
    scorer: emptyScorer(),
    worker: emptyWorker(),
    shares: emptyShares(),
    credit: null,
    ann: { state: "none", tree: null, root: null, annBytes: 0 },
    errors: [],
  };
}

export function jobView(job: JobSnapshot, parentShift: number | null): JobView {
  return {
    jobId: job.payload.jobId,
    epoch: job.payload.epoch,
    issuedAt: job.payload.issuedAt,
    deadline: job.payload.deadline,
    parentTick: job.payload.parent.tick,
    parentIndex: job.payload.parent.index,
    parentScore: job.payload.parent.score,
    parentAnnBytes: job.payload.parent.ann.length,
    parentShift,
    anchorTick: job.payload.anchor.tick,
    artifactUrl: job.payload.task.artifactUrl,
    artifactSize: job.payload.task.sizeBytes,
    thresholds: {
      pool: job.payload.thresholds.pool,
      network: job.payload.thresholds.network,
    },
    nonceRange: { min: job.payload.nonce.min, max: job.payload.nonce.max },
  };
}

export function errorView(error: GppError, now: number): MiningError {
  return { at: now, code: error.code, message: error.message };
}
