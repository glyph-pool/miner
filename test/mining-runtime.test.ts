import { createHash } from "node:crypto";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import type { MiningWorker, MiningWorkerFactory } from "../src/lib/mining/controller";
import { createMiningRuntime, type MiningRuntime } from "../src/lib/mining/controller";
import type { MiningView } from "../src/lib/mining/state";
import type { FetchLike } from "../src/lib/protocol/artifact";
import { ulid } from "../src/lib/protocol/ids";
import {
  decodeMessage,
  type EpochPayload,
  encodeEnvelope,
  type JobPayload,
  type WelcomePayload,
} from "../src/lib/protocol/messages";
import type { ScorerWorkerInbound, ScorerWorkerOutbound } from "../src/lib/scorer/worker-protocol";

const cleanups: Array<() => Promise<void> | void> = [];
const temporary: string[] = [];

afterEach(async () => {
  while (cleanups.length > 0) await cleanups.pop()?.();
  await Promise.all(temporary.splice(0).map((path) => rm(path, { recursive: true, force: true })));
});

function sha256(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(createHash("sha256").update(bytes).digest());
}

function body(bytes: Uint8Array): ArrayBuffer {
  return new Uint8Array(bytes).buffer;
}

function artifactBundle(includeSeed = true): Uint8Array {
  const targets = Array.from({ length: 8766 }, (_, index) => String(index % 3)).join("");
  return new TextEncoder().encode(
    JSON.stringify({
      targets,
      shiftLimit: 6,
      ...(includeSeed ? { spectrumDigest: "ab".repeat(32) } : {}),
      publicKey: Buffer.from(new Uint8Array(32).fill(5)).toString("base64"),
    }),
  );
}

function job(artifact: Uint8Array, parent: { shift?: number; root?: boolean } = {}): JobPayload {
  const now = Date.now();
  const root = parent.root ?? true;
  return {
    jobId: ulid(),
    epoch: 42,
    issuedAt: now - 1000,
    deadline: now + 60_000,
    anchor: { tick: 10, digest: new Uint8Array(32).fill(1) },
    seed: new Uint8Array(32).fill(2),
    parent: {
      tick: root ? 0 : 9,
      index: root ? 0xffff_ffff : 7,
      score: "0",
      ...(parent.shift === undefined ? {} : { shift: parent.shift }),
      ann: new Uint8Array(34_816),
    },
    task: {
      topologyHash: new Uint8Array(32),
      dataHash: new Uint8Array(32),
      artifactUrl: "https://artifacts.example/task.bin",
      artifactSha256: sha256(artifact),
      sizeBytes: artifact.length,
    },
    thresholds: { pool: "4350", network: "4350" },
    nonce: { min: "0", max: "100000" },
    algorithm: { id: "bpp9000", version: "1.0.0" },
  };
}

interface FakeWorker extends MiningWorker {
  inbound: ScorerWorkerInbound[];
  terminated: boolean;
  emit(message: ScorerWorkerOutbound): void;
}

function fakeWorkerFactory(
  behavior: (worker: FakeWorker, start: Extract<ScorerWorkerInbound, { type: "start" }>) => void,
): { factory: MiningWorkerFactory; workers: FakeWorker[] } {
  const workers: FakeWorker[] = [];
  const factory = (): MiningWorker => {
    const worker: FakeWorker = {
      onmessage: null,
      onerror: null,
      inbound: [],
      terminated: false,
      emit(message: ScorerWorkerOutbound) {
        worker.onmessage?.({ data: message } as MessageEvent<ScorerWorkerOutbound>);
      },
      postMessage(message: ScorerWorkerInbound) {
        worker.inbound.push(message);
        if (message.type === "start") behavior(worker, message);
      },
      terminate() {
        worker.terminated = true;
      },
    };
    workers.push(worker);
    return worker;
  };
  return { factory, workers };
}

function workerEmit(worker: FakeWorker, message: ScorerWorkerOutbound): void {
  worker.emit(message);
}

function startServer(jobPayload: JobPayload): {
  port: number;
  stop(): void;
  shares: number;
} {
  const state = { shares: 0 };
  const server = Bun.serve({
    port: 0,
    fetch(request, bunServer) {
      if (bunServer.upgrade(request)) return undefined;
      return new Response("upgrade required", { status: 400 });
    },
    websocket: {
      message(ws, raw) {
        const bytes = typeof raw === "string" ? new TextEncoder().encode(raw) : new Uint8Array(raw);
        const message = decodeMessage(bytes);
        if (message.type === "hello") {
          const welcome: WelcomePayload = {
            sessionId: ulid(),
            protocolVersion: "1.0.0",
            capabilities: ["gpp/resume-1", "gpp/two-stage-verdict-1", "gpp/credit-1"],
            serverTime: Date.now(),
            heartbeat: { intervalMs: 5000, timeoutMs: 10000 },
            resumeToken: "token",
            resumed: false,
            limits: { maxFrameBytes: 262144, maxInflightShares: 8, shareDeadlineGraceMs: 2000 },
          };
          const now = Date.now();
          const epoch: EpochPayload = {
            epoch: 42,
            phase: "mining",
            startsAt: now - 1000,
            endsAt: now + 600_000,
          };
          ws.send(encodeEnvelope("welcome", welcome));
          ws.send(encodeEnvelope("epoch", epoch));
          ws.send(encodeEnvelope("job", jobPayload));
          return;
        }
        if (message.type === "share") {
          state.shares += 1;
          ws.send(
            encodeEnvelope("verdict", {
              shareId: message.payload.shareId,
              status: "accepted",
              stage: "provider",
              final: true,
              duplicate: false,
              score: "10",
              credit: "100",
            }),
          );
        }
      },
    },
  });
  cleanups.push(() => server.stop(true));
  return { port: server.port ?? 0, stop: () => server.stop(true), shares: state.shares };
}

async function waitForView(
  runtime: MiningRuntime,
  predicate: (view: MiningView) => boolean,
  timeoutMs = 3000,
): Promise<MiningView> {
  if (predicate(runtime.snapshot)) return runtime.snapshot;
  const { promise, resolve, reject } = Promise.withResolvers<MiningView>();
  const timer = setTimeout(() => {
    unsubscribe();
    reject(new Error("timed out waiting for the mining view"));
  }, timeoutMs);
  const unsubscribe = runtime.subscribe((view) => {
    if (!predicate(view)) return;
    clearTimeout(timer);
    unsubscribe();
    resolve(view);
  });
  return promise;
}

describe("mining runtime", () => {
  it("fetches and verifies the artifact, starts the worker with job inputs, and submits a candidate", async () => {
    const bytes = artifactBundle();
    const jobPayload = job(bytes);
    const server = startServer(jobPayload);
    const cacheDir = await mkdtemp(join(tmpdir(), "glyph-runtime-"));
    temporary.push(cacheDir);
    const { factory, workers } = fakeWorkerFactory((worker, start) => {
      workerEmit(worker, { type: "initializing", message: "init" });
      workerEmit(worker, {
        type: "ready",
        version: "test-version",
        libraryPath: start.input.libraryPaths[0] ?? "",
        abiVersion: 2,
        backend: "avx2",
        featureMask: 2,
        device: start.input.device,
        capabilities: 1,
      });
      workerEmit(worker, {
        type: "progress",
        attempts: 4,
        elapsedMs: 1000,
        best: {
          score: 10,
          shift: 6,
          ranking: 12,
          nonce: "1",
          parentError: 20,
          parentShift: 5,
        },
        candidates: 1,
        nextNonce: "8",
      });
      workerEmit(worker, {
        type: "candidate",
        nonce: "7",
        solution: new Uint8Array(32).fill(9),
        score: 10,
        shift: 6,
        ranking: 12,
        parentError: 20,
        parentShift: 5,
      });
    });
    const fetchImpl: FetchLike = async () => new Response(body(bytes));
    const runtime = createMiningRuntime({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-token",
      scorerPath: "/tmp/libglyph_scorer.so",
      env: {},
      shareStatePath: null,
      fetchImpl,
      cacheDir,
      workerFactory: factory,
      webSocketFactory: (url, protocols) => new WebSocket(url, protocols) as never,
    });
    cleanups.push(() => runtime.stop());
    runtime.start();

    const verified = await waitForView(
      runtime,
      (view) => view.artifact.state === "verified" && view.worker.state === "running",
    );
    expect(verified.artifact.targetsLength).toBe(8766);
    expect(verified.artifact.shiftLimit).toBe(6);
    expect(verified.scorer.state).toBe("ready");
    expect(verified.worker.attempts).toBeGreaterThanOrEqual(0);
    expect(workers.length).toBe(1);
    const start = workers[0]?.inbound.find((message) => message.type === "start");
    if (start?.type !== "start") throw new Error("worker was not started");
    expect(start.input.shiftLimit).toBe(6);
    expect(start.input.parentShift).toBe(0);
    expect(start.input.parentIsRoot).toBe(true);
    expect(start.input.targets.length).toBe(8766);
    expect(start.input.miningSeed).toEqual(new Uint8Array(32).fill(0xab));
    expect(start.input.publicKey).toEqual(jobPayload.seed);
    expect(start.input.threshold).toBe("4350");
    expect(start.input.acceptThreshold).toBe("4350");
    expect(start.input.publicKey.length).toBe(32);
    expect(start.input.device).toBe("cpu");
    expect(verified.scorer.device).toBe("cpu");
    expect(verified.scorer.capabilities).toBe(1);

    const settled = await waitForView(runtime, (view) => view.shares.accepted === 1);
    expect(settled.shares.submitted).toBe(1);
    expect(settled.shares.lastVerdict?.credit).toBe("100");
    expect(settled.worker.best?.score).toBe(10);
    runtime.stop();
    expect(workers[0]?.terminated).toBe(true);
  });

  it("fails closed with an explicit state when a GPU device is requested", async () => {
    const bytes = artifactBundle();
    const jobPayload = job(bytes);
    const server = startServer(jobPayload);
    const cacheDir = await mkdtemp(join(tmpdir(), "glyph-runtime-"));
    temporary.push(cacheDir);
    const { factory, workers } = fakeWorkerFactory((worker, start) => {
      expect(start.input.device).toBe("gpu");
      workerEmit(worker, {
        type: "unavailable",
        code: "scorer.backend_unavailable",
        message: "gpu device requested: requested backend is not available in this build",
      });
    });
    const runtime = createMiningRuntime({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-token",
      scorerPath: "/tmp/libglyph_scorer.so",
      device: "gpu",
      env: {},
      shareStatePath: null,
      fetchImpl: async () => new Response(body(bytes)),
      cacheDir,
      workerFactory: factory,
    });
    cleanups.push(() => runtime.stop());
    runtime.start();

    const view = await waitForView(runtime, (state) => state.scorer.state === "unavailable");
    expect(view.device).toBe("gpu");
    expect(view.scorer.device).toBe("gpu");
    expect(view.scorer.backend).toBeNull();
    expect(view.scorer.error?.code).toBe("scorer.backend_unavailable");
    expect(view.scorer.error?.message).toContain("gpu device requested");
    expect(view.worker.state).toBe("error");
    expect(view.worker.stopReason).toBe("scorer unavailable");
    expect(workers.length).toBe(1);
  });

  it("pauses production without releasing the job and resumes with a fresh worker", async () => {
    const bytes = artifactBundle();
    const jobPayload = job(bytes);
    const server = startServer(jobPayload);
    const cacheDir = await mkdtemp(join(tmpdir(), "glyph-runtime-"));
    temporary.push(cacheDir);
    const { factory, workers } = fakeWorkerFactory((worker, start) => {
      workerEmit(worker, {
        type: "ready",
        version: "test-version",
        libraryPath: start.input.libraryPaths[0] ?? "",
        abiVersion: 2,
        backend: "avx2",
        featureMask: 2,
        device: start.input.device,
        capabilities: 1,
      });
    });
    const runtime = createMiningRuntime({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-token",
      scorerPath: "/tmp/libglyph_scorer.so",
      env: {},
      shareStatePath: null,
      fetchImpl: async () => new Response(body(bytes)),
      cacheDir,
      workerFactory: factory,
    });
    cleanups.push(() => runtime.stop());
    runtime.start();
    await waitForView(runtime, (view) => view.worker.state === "running");
    runtime.setPaused(true);
    expect(runtime.snapshot.paused).toBe(true);
    expect(runtime.snapshot.job).not.toBeNull();
    expect(runtime.snapshot.artifact.state).toBe("verified");
    runtime.setPaused(false);
    await waitForView(runtime, (view) => view.worker.state === "running" && workers.length >= 2);
    expect(runtime.snapshot.paused).toBe(false);
  });

  it("passes a non-root parent shift to the worker", async () => {
    const bytes = artifactBundle();
    const jobPayload = job(bytes, { root: false, shift: 4 });
    const server = startServer(jobPayload);
    const cacheDir = await mkdtemp(join(tmpdir(), "glyph-runtime-"));
    temporary.push(cacheDir);
    const { factory, workers } = fakeWorkerFactory((worker, start) => {
      workerEmit(worker, {
        type: "ready",
        version: "test-version",
        libraryPath: start.input.libraryPaths[0] ?? "",
        abiVersion: 2,
        backend: "avx2",
        featureMask: 2,
        device: start.input.device,
        capabilities: 1,
      });
    });
    const runtime = createMiningRuntime({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-token",
      scorerPath: "/tmp/libglyph_scorer.so",
      env: {},
      shareStatePath: null,
      fetchImpl: async () => new Response(body(bytes)),
      cacheDir,
      workerFactory: factory,
    });
    cleanups.push(() => runtime.stop());
    runtime.start();
    const view = await waitForView(
      runtime,
      (state) => state.worker.state === "running" && state.job !== null,
    );
    expect(view.job?.parentShift).toBe(4);
    const start = workers[0]?.inbound.find((message) => message.type === "start");
    if (start?.type !== "start") throw new Error("worker was not started");
    expect(start.input.parentShift).toBe(4);
    expect(start.input.parentIsRoot).toBe(false);
  });

  it("fails closed when a non-root job omits the parent shift", async () => {
    const bytes = artifactBundle();
    const jobPayload = job(bytes, { root: false });
    const server = startServer(jobPayload);
    const cacheDir = await mkdtemp(join(tmpdir(), "glyph-runtime-"));
    temporary.push(cacheDir);
    const { factory, workers } = fakeWorkerFactory(() => undefined);
    const runtime = createMiningRuntime({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-token",
      scorerPath: "/tmp/libglyph_scorer.so",
      env: {},
      shareStatePath: null,
      fetchImpl: async () => new Response(body(bytes)),
      cacheDir,
      workerFactory: factory,
    });
    cleanups.push(() => runtime.stop());
    runtime.start();
    const view = await waitForView(
      runtime,
      (state) => state.worker.stopReason === "parent shift unavailable",
    );
    expect(view.errors[0]?.code).toBe("mining.parent_shift");
    expect(workers.length).toBe(0);
    expect(view.worker.best).toBeNull();
  });

  it("fails closed when the root parent carries a non-zero shift", async () => {
    const bytes = artifactBundle();
    const jobPayload = job(bytes, { root: true, shift: 3 });
    const server = startServer(jobPayload);
    const cacheDir = await mkdtemp(join(tmpdir(), "glyph-runtime-"));
    temporary.push(cacheDir);
    const { factory, workers } = fakeWorkerFactory(() => undefined);
    const runtime = createMiningRuntime({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-token",
      scorerPath: "/tmp/libglyph_scorer.so",
      env: {},
      shareStatePath: null,
      fetchImpl: async () => new Response(body(bytes)),
      cacheDir,
      workerFactory: factory,
    });
    cleanups.push(() => runtime.stop());
    runtime.start();
    const view = await waitForView(
      runtime,
      (state) => state.worker.stopReason === "parent shift unavailable",
    );
    expect(view.errors[0]?.code).toBe("mining.parent_shift");
    expect(workers.length).toBe(0);
  });

  it("rejects a parent shift above the task shift limit", async () => {
    const bytes = artifactBundle();
    const jobPayload = job(bytes, { root: false, shift: 7 });
    const server = startServer(jobPayload);
    const cacheDir = await mkdtemp(join(tmpdir(), "glyph-runtime-"));
    temporary.push(cacheDir);
    const { factory, workers } = fakeWorkerFactory(() => undefined);
    const runtime = createMiningRuntime({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-token",
      scorerPath: "/tmp/libglyph_scorer.so",
      env: {},
      shareStatePath: null,
      fetchImpl: async () => new Response(body(bytes)),
      cacheDir,
      workerFactory: factory,
    });
    cleanups.push(() => runtime.stop());
    runtime.start();
    const view = await waitForView(
      runtime,
      (state) => state.worker.stopReason === "parent shift exceeds the task shift limit",
    );
    expect(view.errors[0]?.code).toBe("mining.parent_shift");
    expect(workers.length).toBe(0);
  });

  it("refuses to score when the artifact has no epoch mining seed", async () => {
    const bytes = artifactBundle(false);
    const jobPayload = job(bytes);
    const server = startServer(jobPayload);
    const cacheDir = await mkdtemp(join(tmpdir(), "glyph-runtime-"));
    temporary.push(cacheDir);
    const { factory, workers } = fakeWorkerFactory(() => undefined);
    const runtime = createMiningRuntime({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-token",
      scorerPath: "/tmp/libglyph_scorer.so",
      env: {},
      shareStatePath: null,
      fetchImpl: async () => new Response(body(bytes)),
      cacheDir,
      workerFactory: factory,
    });
    cleanups.push(() => runtime.stop());
    runtime.start();
    const view = await waitForView(
      runtime,
      (state) => state.worker.stopReason === "epoch mining seed unavailable",
    );
    expect(view.artifact.state).toBe("verified");
    expect(view.artifact.publicKeyAvailable).toBe(true);
    expect(view.errors[0]?.code).toBe("artifact.missing_seed");
    expect(workers.length).toBe(0);
    expect(view.worker.best).toBeNull();
    expect(view.shares.submitted).toBe(0);
  });

  it("shows an explicit unavailable scorer state instead of fabricating a score", async () => {
    const bytes = artifactBundle();
    const jobPayload = job(bytes);
    const server = startServer(jobPayload);
    const cacheDir = await mkdtemp(join(tmpdir(), "glyph-runtime-"));
    temporary.push(cacheDir);
    const { factory } = fakeWorkerFactory((worker) => {
      workerEmit(worker, {
        type: "unavailable",
        code: "scorer.unavailable",
        message: "cannot load the scorer library",
      });
    });
    const runtime = createMiningRuntime({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-token",
      scorerPath: "/tmp/missing.so",
      env: {},
      shareStatePath: null,
      fetchImpl: async () => new Response(body(bytes)),
      cacheDir,
      workerFactory: factory,
    });
    cleanups.push(() => runtime.stop());
    runtime.start();
    const view = await waitForView(runtime, (state) => state.scorer.state === "unavailable");
    expect(view.scorer.error?.code).toBe("scorer.unavailable");
    expect(view.worker.state).toBe("error");
    expect(view.worker.best).toBeNull();
    expect(view.shares.submitted).toBe(0);
    expect(view.worker.stopReason).toBe("scorer unavailable");
  });
});
