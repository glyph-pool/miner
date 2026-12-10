import { mkdtemp, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { ShareQueueStore } from "../src/lib/mining/share-queue";
import { GppClient, type GppClientEvent } from "../src/lib/protocol/client";
import { ulid } from "../src/lib/protocol/ids";
import {
  decodeMessage,
  type EpochPayload,
  encodeEnvelope,
  type JobPayload,
  type SharePayload,
  type WelcomePayload,
} from "../src/lib/protocol/messages";

interface ServerState {
  connections: number;
  shares: Array<{ payload: SharePayload; envelopeId: string }>;
  send: (message: Uint8Array) => void;
  waitForShares(count: number): Promise<void>;
}

interface TestServer {
  port: number;
  state: ServerState;
  stop(): void;
}

const servers: TestServer[] = [];
const temporary: string[] = [];

afterEach(async () => {
  for (const server of servers.splice(0)) server.stop();
  await Promise.all(temporary.splice(0).map((path) => rm(path, { recursive: true, force: true })));
});

function jobPayload(jobId: string): JobPayload {
  const now = Date.now();
  return {
    jobId,
    epoch: 42,
    issuedAt: now - 1000,
    deadline: now + 60_000,
    anchor: { tick: 1, digest: new Uint8Array(32).fill(1) },
    seed: new Uint8Array(32).fill(2),
    parent: { tick: 0, index: 0xffff_ffff, score: "0", ann: new Uint8Array(34_816) },
    task: {
      topologyHash: new Uint8Array(32),
      dataHash: new Uint8Array(32),
      artifactUrl: "https://artifacts.example/task.bin",
      artifactSha256: new Uint8Array(32).fill(3),
      sizeBytes: 4096,
    },
    thresholds: { pool: "4350", network: "4350" },
    nonce: { min: "0", max: "100000" },
    algorithm: { id: "bpp9000", version: "1.0.0" },
  };
}

function startServer(job: JobPayload, options: { closeOnFirstShare?: boolean } = {}): TestServer {
  let socket: { send(data: Uint8Array): void; close(code?: number, reason?: string): void } | null =
    null;
  const shareWaiters: Array<{ count: number; resolve: () => void }> = [];
  const state: ServerState = {
    connections: 0,
    shares: [],
    send: (message) => socket?.send(message),
    waitForShares: (count) => {
      if (state.shares.length >= count) return Promise.resolve();
      const { promise, resolve } = Promise.withResolvers<void>();
      shareWaiters.push({ count, resolve });
      return promise;
    },
  };
  const server = Bun.serve({
    port: 0,
    fetch(request, bunServer) {
      if (bunServer.upgrade(request)) return undefined;
      return new Response("upgrade required", { status: 400 });
    },
    websocket: {
      open(ws) {
        socket = ws as unknown as typeof socket;
        state.connections += 1;
      },
      message(ws, raw) {
        const bytes = typeof raw === "string" ? new TextEncoder().encode(raw) : new Uint8Array(raw);
        const message = decodeMessage(bytes);
        if (message.type === "hello") {
          const welcome: WelcomePayload = {
            sessionId: ulid(),
            protocolVersion: "1.0.0",
            capabilities: ["gpp/resume-1", "gpp/two-stage-verdict-1"],
            serverTime: Date.now(),
            heartbeat: { intervalMs: 5000, timeoutMs: 10000 },
            resumeToken: "token",
            resumed: state.connections > 1,
            limits: { maxFrameBytes: 262144, maxInflightShares: 8, shareDeadlineGraceMs: 2000 },
          };
          const now = Date.now();
          const epoch: EpochPayload = {
            epoch: job.epoch,
            phase: "mining",
            startsAt: now - 1000,
            endsAt: now + 600_000,
          };
          ws.send(encodeEnvelope("welcome", welcome));
          ws.send(encodeEnvelope("epoch", epoch));
          ws.send(encodeEnvelope("job", job));
          return;
        }
        if (message.type === "share") {
          state.shares.push({ payload: message.payload, envelopeId: message.envelopeId });
          for (const waiter of [...shareWaiters]) {
            if (state.shares.length < waiter.count) continue;
            shareWaiters.splice(shareWaiters.indexOf(waiter), 1);
            waiter.resolve();
          }
          if (options.closeOnFirstShare === true && state.connections === 1) {
            ws.close(4006, "restart");
          }
          return;
        }
        if (message.type === "close") ws.close(1000, "bye");
      },
    },
  });
  const testServer: TestServer = {
    port: server.port ?? 0,
    state,
    stop: () => server.stop(true),
  };
  servers.push(testServer);
  return testServer;
}

function nextEvent(
  client: GppClient,
  predicate: (event: GppClientEvent) => boolean,
  timeoutMs = 3000,
): Promise<GppClientEvent> {
  const { promise, resolve, reject } = Promise.withResolvers<GppClientEvent>();
  const timer = setTimeout(() => {
    unsubscribe();
    reject(new Error("timed out waiting for a GPP/1 event"));
  }, timeoutMs);
  const unsubscribe = client.subscribe((event) => {
    if (!predicate(event)) return;
    clearTimeout(timer);
    unsubscribe();
    resolve(event);
  });
  return promise;
}

async function storeDir(): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), "glyph-shares-"));
  temporary.push(directory);
  return directory;
}

describe("pending share persistence", () => {
  it("writes a private queue file with the pending record", async () => {
    const directory = await storeDir();
    const path = join(directory, "pending-shares.json");
    const store = new ShareQueueStore(path);
    const record = {
      shareId: "0194f2a0-0000-7000-8000-000000000001",
      messageId: ulid(),
      jobId: ulid(),
      nonce: "7",
      solution: Buffer.from(new Uint8Array(32).fill(9)).toString("base64"),
      ts: Date.now(),
      attempts: 1,
    };
    store.put(record);
    expect(store.load()).toEqual({ records: [record], corrupt: false });
    expect((await stat(path)).mode & 0o777).toBe(0o600);
    expect((await stat(directory)).mode & 0o777).toBe(0o700);
    store.remove(record.shareId);
    expect(store.load().records).toEqual([]);
  });

  it("treats an unreadable queue file as corrupt instead of inventing entries", async () => {
    const directory = await storeDir();
    const path = join(directory, "pending-shares.json");
    await Bun.write(path, "{not json");
    expect(new ShareQueueStore(path).load()).toEqual({ records: [], corrupt: true });
  });

  it("restores an unresolved share and resends the same shareId and envelope", async () => {
    const jobId = ulid();
    const server = startServer(jobPayload(jobId));
    const directory = await storeDir();
    const store = new ShareQueueStore(join(directory, "pending-shares.json"));
    const record = {
      shareId: "0194f2a0-0000-7000-8000-000000000002",
      messageId: ulid(),
      jobId,
      nonce: "12",
      solution: Buffer.from(new Uint8Array(32).fill(4)).toString("base64"),
      ts: Date.now() - 500,
      attempts: 1,
    };
    store.put(record);
    const client = new GppClient({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-test-token",
      shareStore: store,
      reconnectBaseMs: 10,
      reconnectMaxMs: 50,
    });
    client.start();
    expect(client.snapshot.queuedShares).toBe(1);
    await server.state.waitForShares(1);
    const [share] = server.state.shares;
    expect(share?.payload.shareId).toBe(record.shareId);
    expect(share?.envelopeId).toBe(record.messageId);
    client.stop();
  });

  it("drops queued shares for a cancelled job and clears the persisted entry", async () => {
    const jobId = ulid();
    const job = jobPayload(jobId);
    const server = startServer(job);
    const directory = await storeDir();
    const store = new ShareQueueStore(join(directory, "pending-shares.json"));
    const client = new GppClient({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-test-token",
      shareStore: store,
      reconnectBaseMs: 10,
      reconnectMaxMs: 50,
    });
    const ready = nextEvent(client, (event) => event.type === "state" && event.state === "ready");
    const dropped = nextEvent(client, (event) => event.type === "shares_dropped");
    client.start();
    await ready;
    const submitted = client.submitShare({ nonce: "3", solution: new Uint8Array(32).fill(7) });
    await server.state.waitForShares(1);
    expect(store.load().records.map((entry) => entry.shareId)).toEqual([submitted.shareId]);
    server.state.send(encodeEnvelope("job_cancel", { jobId, reason: "expired" }));
    const event = (await dropped) as Extract<GppClientEvent, { type: "shares_dropped" }>;
    expect(event.reason).toBe("job_cancelled");
    expect(event.shareIds).toEqual([submitted.shareId]);
    expect(store.load().records).toEqual([]);
    expect(client.snapshot.inflightShares).toBe(0);
    expect(client.snapshot.queuedShares).toBe(0);
    client.stop();
  });

  it("resends an unresolved share after a resumed reconnect without changing its id", async () => {
    const jobId = ulid();
    const server = startServer(jobPayload(jobId), { closeOnFirstShare: true });
    const directory = await storeDir();
    const store = new ShareQueueStore(join(directory, "pending-shares.json"));
    const client = new GppClient({
      wsUrl: `ws://127.0.0.1:${server.port}`,
      rigId: "rig-test-token",
      shareStore: store,
      reconnectBaseMs: 10,
      reconnectMaxMs: 50,
    });
    const ready = nextEvent(client, (event) => event.type === "state" && event.state === "ready");
    client.start();
    await ready;
    const submitted = client.submitShare({ nonce: "4", solution: new Uint8Array(32).fill(8) });
    await server.state.waitForShares(2);
    const first = server.state.shares[0];
    const second = server.state.shares[1];
    expect(first?.payload.shareId).toBe(submitted.shareId);
    expect(second?.payload.shareId).toBe(submitted.shareId);
    expect(second?.envelopeId).toBe(first?.envelopeId);
    expect(store.load().records.map((entry) => entry.shareId)).toEqual([submitted.shareId]);
    const verdict = nextEvent(client, (event) => event.type === "verdict");
    server.state.send(
      encodeEnvelope("verdict", {
        shareId: submitted.shareId,
        status: "accepted",
        stage: "provider",
        final: true,
        duplicate: true,
      }),
    );
    await verdict;
    expect(store.load().records).toEqual([]);
    client.stop();
  });
});
