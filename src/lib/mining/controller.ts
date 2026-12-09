import { homedir } from "node:os";
import {
  type FetchLike,
  loadVerifiedTaskArtifact,
  type VerifiedArtifact,
} from "../protocol/artifact";
import {
  GppClient,
  type GppClientEvent,
  type GppSnapshot,
  type JobExtensions,
  type WebSocketFactory,
} from "../protocol/client";
import { GppError } from "../protocol/errors";
import type { JobPayload, VerdictPayload } from "../protocol/messages";
import { type DecodedTaskArtifact, decodeTaskArtifact, TASK_WINDOW_WIDTH } from "../protocol/task";
import { maskRigId } from "../rig/credentials";
import { scorerLibraryCandidates } from "../scorer/abi";
import type { ScorerWorkerInbound, ScorerWorkerOutbound } from "../scorer/worker-protocol";
import {
  emptyArtifact,
  emptyScorer,
  emptyShares,
  emptyWorker,
  errorView,
  initialMiningView,
  jobView,
  type MiningError,
  type MiningView,
} from "./state";

export interface MiningWorker {
  onmessage: ((event: MessageEvent<ScorerWorkerOutbound>) => void) | null;
  onerror?: ((event: ErrorEvent) => void) | null;
  postMessage(message: ScorerWorkerInbound): void;
  terminate(): void;
}

export type MiningWorkerFactory = () => MiningWorker;

export type MiningViewListener = (view: MiningView) => void;

export interface MiningRuntimeOptions {
  wsUrl: string;
  rigId: string;
  scorerPath: string;
  /** Compiled executable path; defaults to process.execPath. */
  execPath?: string;
  /** Home directory for the XDG scorer cache; defaults to the OS home. */
  home?: string;
  /** Runtime platform; defaults to process.platform. */
  platform?: string;
  clientVersion?: string;
  env?: Record<string, string | undefined>;
  fetchImpl?: FetchLike;
  cacheDir?: string;
  workerFactory?: MiningWorkerFactory;
  webSocketFactory?: WebSocketFactory;
  reconnectBaseMs?: number;
  now?: () => number;
}

export interface MiningRuntime {
  readonly snapshot: MiningView;
  subscribe(listener: MiningViewListener): () => void;
  start(): void;
  stop(): void;
  reconnect(): void;
  retryScorer(): void;
}

const MAX_ERRORS = 20;

function defaultWorkerFactory(): MiningWorker {
  return new Worker(new URL("../scorer/worker.ts", import.meta.url), {
    type: "module",
  }) as unknown as MiningWorker;
}

function gppEndpoint(wsUrl: string): string {
  const base = wsUrl.replace(/\/+$/, "");
  return base.endsWith("/gpp/v1") ? base : `${base}/gpp/v1`;
}

const MAX_SHIFT = 168;

/**
 * The parent shift and root identity carried by the job. The root's shift is
 * the protocol constant 0; a non-root job without a valid shift fails closed
 * rather than being inferred or repaired.
 */
function parentRatingOf(job: JobPayload): { shift: number; root: boolean } | null {
  const root = job.parent.tick === 0 && job.parent.index === 0xffff_ffff;
  const raw = (job.parent as unknown as Record<string, unknown>).shift;
  const shift = raw === undefined ? (root ? 0 : null) : raw;
  if (
    typeof shift !== "number" ||
    !Number.isInteger(shift) ||
    shift < 0 ||
    shift > MAX_SHIFT ||
    (root && shift !== 0)
  ) {
    return null;
  }
  return { shift, root };
}

export class MiningSession implements MiningRuntime {
  private readonly client: GppClient | null;
  private readonly workerFactory: MiningWorkerFactory;
  private readonly scorerLibraryPath: string;
  private readonly scorerLibraryPaths: string[];
  private readonly fetchImpl: FetchLike | undefined;
  private readonly cacheDir: string | undefined;
  private readonly now: () => number;
  private readonly listeners = new Set<MiningViewListener>();

  private view: MiningView;
  private stopped = true;
  private started = false;
  private currentJob: { payload: JobPayload; extensions: JobExtensions } | null = null;
  private currentParentShift: number | null = null;
  private currentParentIsRoot = false;
  private decodedTask: DecodedTaskArtifact | null = null;
  private nextNumericNonce: bigint | null = null;

  private worker: MiningWorker | null = null;
  private workerGeneration = 0;
  private jobGeneration = 0;
  private deadlineTimer: ReturnType<typeof setTimeout> | null = null;
  private retireTimers = new Set<ReturnType<typeof setTimeout>>();
  private readonly verdicts = new Map<string, VerdictPayload>();

  constructor(options: MiningRuntimeOptions) {
    const env = options.env ?? process.env;
    this.workerFactory = options.workerFactory ?? defaultWorkerFactory;
    this.scorerLibraryPaths = scorerLibraryCandidates(env, options.scorerPath, {
      execPath: options.execPath ?? process.execPath,
      platform: options.platform ?? process.platform,
      home: options.home ?? homedir(),
    });
    this.scorerLibraryPath = this.scorerLibraryPaths[0] ?? "";
    this.fetchImpl = options.fetchImpl;
    this.cacheDir = options.cacheDir;
    this.now = options.now ?? Date.now;
    this.view = initialMiningView({
      rigConfigured: options.rigId.trim().length > 0,
      rigLabel: maskRigId(options.rigId.trim()),
      endpoint: gppEndpoint(options.wsUrl),
    });

    const rigId = options.rigId.trim();
    if (rigId.length === 0) {
      this.client = null;
      this.appendError(
        new GppError("auth.rig_token_missing", "no rig ID is configured", {
          category: "auth",
        }),
      );
      this.view = { ...this.view, connection: "closed" };
    } else {
      this.client = new GppClient({
        wsUrl: options.wsUrl,
        rigId,
        ...(options.clientVersion === undefined ? {} : { clientVersion: options.clientVersion }),
        ...(options.webSocketFactory === undefined
          ? {}
          : { webSocketFactory: options.webSocketFactory }),
        ...(options.reconnectBaseMs === undefined
          ? {}
          : { reconnectBaseMs: options.reconnectBaseMs }),
        now: this.now,
      });
      this.client.subscribe((event) => this.applyClientEvent(event));
    }
  }

  get snapshot(): MiningView {
    return this.view;
  }

  get gpp(): GppSnapshot | null {
    return this.client?.snapshot ?? null;
  }

  subscribe(listener: MiningViewListener): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private publish(): void {
    const view = this.view;
    for (const listener of this.listeners) {
      try {
        listener(view);
      } catch {
        // A render listener cannot break the protocol or worker lifecycle.
      }
    }
  }

  private patch(changes: Partial<MiningView>): void {
    this.view = { ...this.view, ...changes };
    this.publish();
  }

  private patchSync(): void {
    if (this.client === null) return;
    const snapshot = this.client.snapshot;
    this.patch({
      connection: snapshot.state,
      sessionId: snapshot.sessionId,
      capabilities: snapshot.capabilities,
      serverOffsetMs: snapshot.serverOffsetMs,
      rttMs: snapshot.rttMs,
      reconnecting: snapshot.reconnecting,
      nextRetryAt: snapshot.nextRetryAt,
      shares: {
        ...this.view.shares,
        inflight: snapshot.inflightShares,
        queued: snapshot.queuedShares,
      },
      ...(snapshot.credit === null
        ? {}
        : {
            credit: {
              epoch: snapshot.credit.epoch,
              acceptedShares: snapshot.credit.acceptedShares,
              creditedScore: snapshot.credit.creditedScore,
              pendingScore: snapshot.credit.pendingScore,
            },
          }),
    });
  }

  start(): void {
    if (this.started) return;
    this.started = true;
    this.stopped = false;
    if (this.client === null) {
      this.appendError(
        new GppError("auth.rig_token_missing", "no rig ID is configured", { category: "auth" }),
      );
      this.patchSync();
      return;
    }
    this.client.start();
    this.patchSync();
  }

  stop(): void {
    this.stopped = true;
    this.jobGeneration += 1;
    clearTimeout(this.deadlineTimer as unknown as number);
    this.deadlineTimer = null;
    for (const timer of this.retireTimers) clearTimeout(timer as unknown as number);
    this.retireTimers.clear();
    this.terminateWorker();
    this.client?.stop();
    this.patch({ connection: "closed", reconnecting: false, nextRetryAt: null });
  }

  reconnect(): void {
    this.client?.reconnect();
  }

  retryScorer(): void {
    if (this.currentJob === null || this.decodedTask === null) return;
    if (this.currentJob.payload.deadline <= this.now()) return;
    if (this.currentParentShift === null || this.decodedTask.miningSeed === null) return;
    if (this.nextNumericNonce === null) return;
    this.startWorker(
      this.currentJob,
      this.decodedTask,
      this.currentJob.payload.seed,
      this.currentJob.extensions.shiftLimit ?? this.decodedTask.shiftLimit,
      this.currentParentShift,
      this.currentParentIsRoot,
    );
  }

  private applyClientEvent(event: GppClientEvent): void {
    switch (event.type) {
      case "welcome":
        this.patchSync();
        return;
      case "epoch":
        this.patch({
          epoch: {
            epoch: event.payload.epoch,
            phase: event.payload.phase,
            startsAt: event.payload.startsAt,
            endsAt: event.payload.endsAt,
          },
        });
        if (event.payload.phase !== "mining") {
          this.stopWorker("phase");
        } else if (
          this.currentJob !== null &&
          this.decodedTask !== null &&
          this.worker === null &&
          this.view.connection === "ready"
        ) {
          this.retryScorer();
        }
        if (this.currentJob !== null && this.currentJob.payload.epoch !== event.payload.epoch) {
          this.clearJob();
        }
        return;
      case "job":
        void this.acceptJob({ payload: event.payload, extensions: event.extensions });
        return;
      case "job_cancel":
        if (this.currentJob !== null && this.currentJob.payload.jobId === event.payload.jobId) {
          this.clearJob();
        }
        return;
      case "difficulty":
        this.patchSync();
        return;
      case "verdict":
        this.applyVerdict(event.payload);
        return;
      case "credit":
        this.patch({
          credit: {
            epoch: event.payload.epoch,
            acceptedShares: event.payload.acceptedShares,
            creditedScore: event.payload.creditedScore,
            pendingScore: event.payload.pendingScore,
          },
        });
        return;
      case "stats":
        this.patchSync();
        return;
      case "latency":
        this.patch({ rttMs: event.rttMs, serverOffsetMs: event.offsetMs });
        return;
      case "state":
        this.patchSync();
        if (event.state === "degraded" || event.state === "closed") {
          this.stopWorker(event.state === "closed" ? "connection closed" : "connection degraded");
        } else if (
          event.state === "ready" &&
          this.currentJob !== null &&
          this.decodedTask !== null &&
          this.worker === null
        ) {
          this.retryScorer();
        }
        return;
      case "error":
        this.appendError(event.error);
        this.patchSync();
        return;
    }
  }

  private applyVerdict(payload: VerdictPayload): void {
    const previous = this.verdicts.get(payload.shareId);
    if (previous?.final === true) return;
    this.verdicts.set(payload.shareId, payload);
    let accepted = 0;
    let rejected = 0;
    let stale = 0;
    let providerPending = 0;
    for (const verdict of this.verdicts.values()) {
      if (!verdict.final) {
        if (verdict.status === "accepted") providerPending += 1;
      } else if (verdict.status === "accepted") accepted += 1;
      else if (verdict.status === "rejected") rejected += 1;
      else stale += 1;
    }
    const shares = this.client?.snapshot;
    this.patch({
      shares: {
        submitted: this.view.shares.submitted,
        inflight: shares?.inflightShares ?? 0,
        queued: shares?.queuedShares ?? 0,
        accepted,
        rejected,
        stale,
        providerPending,
        lastVerdict: {
          shareId: payload.shareId,
          status: payload.status,
          stage: payload.stage,
          final: payload.final,
          reasonCode: payload.reasonCode ?? null,
          score: payload.score ?? null,
          credit: payload.credit ?? null,
        },
      },
    });
  }

  private async acceptJob(job: { payload: JobPayload; extensions: JobExtensions }): Promise<void> {
    this.stopWorker("job_changed");
    this.currentJob = job;
    const parentRating = parentRatingOf(job.payload);
    this.currentParentShift = parentRating?.shift ?? null;
    this.currentParentIsRoot = parentRating?.root ?? false;
    this.decodedTask = null;
    this.nextNumericNonce = BigInt(job.payload.nonce.min);
    this.verdicts.clear();
    this.jobGeneration += 1;
    const generation = this.jobGeneration;
    const jobViewValue = jobView(job, this.currentParentShift);
    this.patch({
      job: jobViewValue,
      artifact: { ...emptyArtifact(), state: "fetching" },
      scorer: { ...emptyScorer(), libraryPath: this.scorerLibraryPath },
      worker: emptyWorker(),
      shares: emptyShares(),
      ann: {
        state: "ready",
        tree: job.extensions.tree,
        root: {
          id: `${job.payload.parent.tick}:${job.payload.parent.index}`,
          parentId: null,
          depth: 0,
          score: job.payload.parent.score,
          shift: this.currentParentShift,
        },
        annBytes: job.payload.parent.ann.length,
      },
    });

    let verified: VerifiedArtifact;
    try {
      verified = await loadVerifiedTaskArtifact(job.payload.task, {
        ...(this.fetchImpl === undefined ? {} : { fetchImpl: this.fetchImpl }),
        ...(this.cacheDir === undefined ? {} : { cacheDir: this.cacheDir }),
      });
    } catch (error) {
      if (generation !== this.jobGeneration) return;
      const failure =
        error instanceof GppError
          ? error
          : new GppError("artifact.fetch", error instanceof Error ? error.message : String(error), {
              category: "artifact",
              retryable: true,
            });
      this.appendError(failure);
      this.patch({
        artifact: {
          ...emptyArtifact(),
          state: "error",
          error: errorView(failure, this.now()),
        },
        worker: { ...emptyWorker(), state: "error", error: errorView(failure, this.now()) },
      });
      return;
    }
    if (generation !== this.jobGeneration) return;

    let decoded: DecodedTaskArtifact;
    try {
      decoded = decodeTaskArtifact(verified.bytes);
    } catch (error) {
      if (generation !== this.jobGeneration) return;
      const failure =
        error instanceof GppError
          ? error
          : new GppError(
              "artifact.invalid",
              error instanceof Error ? error.message : String(error),
              {
                category: "artifact",
              },
            );
      this.appendError(failure);
      this.patch({
        artifact: {
          ...emptyArtifact(),
          state: "error",
          fromCache: verified.fromCache,
          error: errorView(failure, this.now()),
        },
        worker: { ...emptyWorker(), state: "error", error: errorView(failure, this.now()) },
      });
      return;
    }
    if (generation !== this.jobGeneration) return;
    this.decodedTask = decoded;
    const shiftLimit = job.extensions.shiftLimit ?? decoded.shiftLimit;
    if (decoded.targets.length !== TASK_WINDOW_WIDTH + shiftLimit) {
      const failure = new GppError(
        "artifact.targets_length",
        `the task carries ${decoded.targets.length} targets but shift limit ${shiftLimit} requires ${TASK_WINDOW_WIDTH + shiftLimit}`,
        { category: "artifact" },
      );
      this.appendError(failure);
      this.patch({
        artifact: {
          ...emptyArtifact(),
          state: "error",
          fromCache: verified.fromCache,
          error: errorView(failure, this.now()),
        },
        worker: { ...emptyWorker(), state: "error", error: errorView(failure, this.now()) },
      });
      return;
    }
    this.patch({
      artifact: {
        state: "verified",
        fromCache: verified.fromCache,
        targetsLength: decoded.targets.length,
        shiftLimit,
        publicKeyAvailable: true,
        error: null,
      },
    });
    if (decoded.miningSeed === null) {
      const failure = new GppError(
        "artifact.missing_seed",
        "the task artifact did not include the epoch mining seed (spectrumDigest)",
        { category: "artifact" },
      );
      this.appendError(failure);
      this.patch({
        worker: {
          ...emptyWorker(),
          state: "error",
          stopReason: "epoch mining seed unavailable",
          error: errorView(failure, this.now()),
        },
      });
      return;
    }
    if (this.currentParentShift === null) {
      const failure = new GppError(
        "mining.parent_shift",
        "the job parent shift is missing or invalid (root shift is 0; non-root jobs must send parent.shift)",
        { category: "mining" },
      );
      this.appendError(failure);
      this.patch({
        worker: {
          ...emptyWorker(),
          state: "error",
          stopReason: "parent shift unavailable",
          error: errorView(failure, this.now()),
        },
      });
      return;
    }
    if (this.currentParentShift > shiftLimit) {
      const failure = new GppError(
        "mining.parent_shift",
        `the parent shift ${this.currentParentShift} exceeds the task shift limit ${shiftLimit}`,
        { category: "mining" },
      );
      this.appendError(failure);
      this.patch({
        worker: {
          ...emptyWorker(),
          state: "error",
          stopReason: "parent shift exceeds the task shift limit",
          error: errorView(failure, this.now()),
        },
      });
      return;
    }
    this.startWorker(
      job,
      decoded,
      job.payload.seed,
      shiftLimit,
      this.currentParentShift,
      this.currentParentIsRoot,
    );
  }

  private startWorker(
    job: { payload: JobPayload },
    decoded: DecodedTaskArtifact,
    publicKey: Uint8Array,
    shiftLimit: number,
    parentShift: number,
    parentIsRoot: boolean,
  ): void {
    this.stopWorker("restart");
    if (this.stopped || job.payload.deadline <= this.now()) return;
    if (decoded.miningSeed === null) return;
    if (this.nextNumericNonce === null) return;
    this.workerGeneration += 1;
    const generation = this.workerGeneration;
    let worker: MiningWorker;
    try {
      worker = this.workerFactory();
    } catch (error) {
      const failure = new GppError(
        "scorer.worker_unavailable",
        error instanceof Error ? error.message : "cannot spawn the scorer worker",
        { category: "scorer" },
      );
      this.appendError(failure);
      this.patch({
        worker: { ...emptyWorker(), state: "error", error: errorView(failure, this.now()) },
      });
      return;
    }
    this.worker = worker;
    this.patch({
      scorer: { ...emptyScorer(), libraryPath: this.scorerLibraryPath, state: "loading" },
    });
    this.patch({ worker: { ...emptyWorker(), state: "starting" } });

    worker.onmessage = (event: MessageEvent<ScorerWorkerOutbound>) => {
      if (this.worker !== worker || this.workerGeneration !== generation) return;
      this.applyWorkerMessage(event.data);
    };
    worker.onerror = (event: ErrorEvent) => {
      if (this.worker !== worker || this.workerGeneration !== generation) return;
      const failure = new GppError(
        "scorer.worker_error",
        event.message.length > 0 ? event.message : "the scorer worker crashed",
        { category: "scorer" },
      );
      this.appendError(failure);
      this.patch({
        worker: { ...this.view.worker, state: "error", error: errorView(failure, this.now()) },
      });
      this.terminateWorker();
    };

    worker.postMessage({
      type: "start",
      input: {
        libraryPaths: this.scorerLibraryPaths,
        jobId: job.payload.jobId,
        miningSeed: decoded.miningSeed,
        targets: decoded.targets,
        shiftLimit,
        parentAnn: job.payload.parent.ann,
        parentShift,
        parentIsRoot,
        publicKey,
        anchorDigest: job.payload.anchor.digest,
        threshold: job.payload.thresholds.pool,
        acceptThreshold: job.payload.thresholds.pool,
        nonceMin: (this.nextNumericNonce ?? BigInt(job.payload.nonce.min)).toString(),
        nonceMax: job.payload.nonce.max,
        progressIntervalMs: 250,
      },
    });

    clearTimeout(this.deadlineTimer as unknown as number);
    const remaining = job.payload.deadline - this.now();
    if (remaining <= 0) {
      this.stopWorker("deadline");
      return;
    }
    this.deadlineTimer = setTimeout(
      () => {
        this.deadlineTimer = null;
        this.stopWorker("deadline");
      },
      Math.min(remaining, 0x7fff_ffff),
    );
  }

  private applyWorkerMessage(message: ScorerWorkerOutbound): void {
    switch (message.type) {
      case "initializing":
        this.patch({
          scorer: {
            ...this.view.scorer,
            state: "loading",
          },
        });
        return;
      case "ready":
        this.patch({
          scorer: {
            state: "ready",
            version: message.version,
            libraryPath: message.libraryPath,
            abiVersion: message.abiVersion,
            backend: message.backend,
            featureMask: message.featureMask,
            error: null,
          },
          worker: { ...this.view.worker, state: "running" },
        });
        return;
      case "unavailable": {
        const failure = new GppError(message.code, message.message, { category: "scorer" });
        this.appendError(failure);
        this.patch({
          scorer: {
            state: "unavailable",
            version: null,
            libraryPath: this.scorerLibraryPath,
            abiVersion: null,
            backend: null,
            featureMask: null,
            error: errorView(failure, this.now()),
          },
          worker: {
            ...this.view.worker,
            state: "error",
            stopReason: "scorer unavailable",
            error: errorView(failure, this.now()),
          },
        });
        return;
      }
      case "progress": {
        const attemptsPerSecond =
          message.elapsedMs > 0
            ? Math.round((message.attempts / message.elapsedMs) * 10_000) / 10
            : null;
        if (message.nextNonce !== null) this.nextNumericNonce = BigInt(message.nextNonce);
        this.patch({
          worker: {
            ...this.view.worker,
            state: "running",
            attempts: message.attempts,
            elapsedMs: message.elapsedMs,
            attemptsPerSecond,
            candidates: message.candidates,
            best: message.best,
          },
        });
        return;
      }
      case "candidate":
        this.submitCandidate(message);
        return;
      case "fatal": {
        const failure = new GppError(message.code, message.message, { category: "scorer" });
        this.appendError(failure);
        this.patch({
          worker: {
            ...this.view.worker,
            state: "error",
            stopReason: "scorer failure",
            error: errorView(failure, this.now()),
          },
        });
        return;
      }
      case "stopped":
        this.nextNumericNonce = message.nextNonce === null ? null : BigInt(message.nextNonce);
        this.patch({
          worker: {
            ...this.view.worker,
            state: this.view.worker.state === "error" ? "error" : "stopped",
            attempts: message.attempts,
            elapsedMs: message.elapsedMs,
            attemptsPerSecond:
              message.elapsedMs > 0
                ? Math.round((message.attempts / message.elapsedMs) * 10_000) / 10
                : null,
            stopReason: this.view.worker.stopReason ?? "nonce range exhausted",
          },
        });
        return;
    }
  }

  private submitCandidate(message: Extract<ScorerWorkerOutbound, { type: "candidate" }>): void {
    if (this.stopped || this.client === null || this.currentJob === null) return;
    if (this.view.connection !== "ready") return;
    try {
      this.client.submitShare({ nonce: message.nonce, solution: message.solution });
      const shares = this.client.snapshot;
      this.patch({
        shares: {
          ...this.view.shares,
          submitted: this.view.shares.submitted + 1,
          inflight: shares.inflightShares,
          queued: shares.queuedShares,
        },
      });
    } catch (error) {
      if (error instanceof GppError) {
        this.appendError(error);
      }
    }
  }

  private stopWorker(reason: string): void {
    clearTimeout(this.deadlineTimer as unknown as number);
    this.deadlineTimer = null;
    const worker = this.worker;
    this.worker = null;
    this.workerGeneration += 1;
    if (worker !== null) {
      try {
        worker.postMessage({ type: "stop" });
      } catch {
        // The worker may already be gone.
      }
      const timer = setTimeout(() => {
        this.retireTimers.delete(timer);
        worker.terminate();
      }, 250);
      this.retireTimers.add(timer);
    }
    if (this.view.worker.state === "running" || this.view.worker.state === "starting") {
      this.patch({
        worker: { ...this.view.worker, state: "stopped", stopReason: reason },
      });
    }
  }

  private terminateWorker(): void {
    const worker = this.worker;
    this.worker = null;
    this.workerGeneration += 1;
    if (worker !== null) worker.terminate();
  }

  private clearJob(): void {
    this.stopWorker("job_cancelled");
    this.currentJob = null;
    this.decodedTask = null;
    this.currentParentShift = null;
    this.currentParentIsRoot = false;
    this.nextNumericNonce = null;
    this.jobGeneration += 1;
    this.patch({
      job: null,
      artifact: emptyArtifact(),
      scorer: emptyScorer(),
      worker: emptyWorker(),
      ann: { state: "none", tree: null, root: null, annBytes: 0 },
    });
  }

  private appendError(error: GppError): void {
    const entry: MiningError = errorView(error, this.now());
    this.view = {
      ...this.view,
      errors: [entry, ...this.view.errors].slice(0, MAX_ERRORS),
    };
    this.publish();
  }
}

export function createMiningRuntime(options: MiningRuntimeOptions): MiningRuntime {
  return new MiningSession(options);
}
