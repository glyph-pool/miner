import { afterEach, describe, expect, it } from "vitest";
import { GppClient, type GppClientEvent } from "../src/lib/protocol/client";
import { ulid } from "../src/lib/protocol/ids";
import {
  decodeMessage,
  type EpochPayload,
  encodeEnvelope,
  type JobPayload,
  type SharePayload,
  type VerdictPayload,
  type WelcomePayload,
} from "../src/lib/protocol/messages";

interface TestServer {
  stop(): void;
  port: number;
  state: {
    connections: number;
    hellos: Array<Record<string, unknown>>;
    shares: SharePayload[];
  };
}

const servers: TestServer[] = [];

afterEach(() => {
  for (const server of servers.splice(0)) server.stop();
});

function welcomePayload(token: string, resumed: boolean): WelcomePayload {
  return {
    sessionId: ulid(),
    protocolVersion: "1.0.0",
    capabilities: [
      "gpp/resume-1",
      "gpp/two-stage-verdict-1",
      "gpp/hashrate-1",
      "gpp/credit-1",
      "gpp/stats-1",
    ],
    serverTime: Date.now(),
    heartbeat: { intervalMs: 5000, timeoutMs: 10000 },
    resumeToken: token,
    resumed,
    limits: { maxFrameBytes: 262144, maxInflightShares: 8, shareDeadlineGraceMs: 2000 },
  };
}

function epochPayload(): EpochPayload {
  const now = Date.now();
  return { epoch: 42, phase: "mining", startsAt: now - 1000, endsAt: now + 600_000 };
}

function jobPayload(): JobPayload {
  const now = Date.now();
  return {
    jobId: ulid(),
    epoch: 42,
    issuedAt: now - 1000,
    deadline: now + 60_000,
    anchor: { tick: 1, digest: new Uint8Array(32).fill(1) },
    seed: new Uint8Array(32).fill(2),
    parent: {
      tick: 0,
      index: 0xffff_ffff,
      score: "0",
      ann: new Uint8Array(34_816),
    },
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

function startServer(options: {
  closeFirst?: boolean;
  verdicts?: boolean;
  conflictParentShift?: boolean;
}): TestServer {
  const state: TestServer["state"] = { connections: 0, hellos: [], shares: [] };
  const job = jobPayload();
  let sentConflict = false;
  let firstToken = "";
  const server = Bun.serve({
    port: 0,
    fetch(request, bunServer) {
      if (bunServer.upgrade(request)) return undefined;
      return new Response("upgrade required", { status: 400 });
    },
    websocket: {
      open() {
        state.connections += 1;
      },
      message(ws, raw) {
        const bytes = typeof raw === "string" ? new TextEncoder().encode(raw) : new Uint8Array(raw);
        const message = decodeMessage(bytes);
        if (message.type === "hello") {
          state.hellos.push(message.payload as unknown as Record<string, unknown>);
          const resumed = state.connections > 1;
          const token = resumed ? firstToken : "resume-token-1";
          if (!resumed) firstToken = token;
          ws.send(encodeEnvelope("welcome", welcomePayload(token, resumed)));
          ws.send(encodeEnvelope("epoch", epochPayload()));
          ws.send(encodeEnvelope("job", job));
          if (options.conflictParentShift === true && !sentConflict) {
            sentConflict = true;
            ws.send(encodeEnvelope("job", { ...job, parent: { ...job.parent, shift: 5 } }));
          }
          if (options.closeFirst === true && state.connections === 1) {
            ws.close(4006, "test restart");
          }
          return;
        }
        if (message.type === "share") {
          state.shares.push(message.payload);
          if (options.verdicts === true) {
            const provisional: VerdictPayload = {
              shareId: message.payload.shareId,
              status: "accepted",
              stage: "pool",
              final: false,
              duplicate: false,
              score: "10",
            };
            const final: VerdictPayload = {
              shareId: message.payload.shareId,
              status: "accepted",
              stage: "provider",
              final: true,
              duplicate: false,
              score: "10",
              credit: "100",
            };
            ws.send(encodeEnvelope("verdict", provisional));
            ws.send(encodeEnvelope("verdict", final));
          }
          return;
        }
        if (message.type === "ping") {
          ws.send(encodeEnvelope("pong", { nonce: message.payload.nonce, serverTime: Date.now() }));
        }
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
  return new Promise((resolve, reject) => {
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
  });
}

function clientFor(
  port: number,
  overrides: Partial<{ rigId: string; accountingMode: "solo" | "pplns" }> = {},
): GppClient {
  return new GppClient({
    wsUrl: `ws://127.0.0.1:${port}`,
    rigId: overrides.rigId ?? "rig-test-token",
    ...(overrides.accountingMode === undefined ? {} : { accountingMode: overrides.accountingMode }),
    reconnectBaseMs: 10,
    reconnectMaxMs: 50,
  });
}

describe("GPP/1 client", () => {
  it("handshakes with the rig token and walks a share through verdicts", async () => {
    const server = startServer({ verdicts: true });
    const client = clientFor(server.port);
    const welcome = nextEvent(client, (event) => event.type === "welcome");
    const job = nextEvent(client, (event) => event.type === "job");
    client.start();
    await welcome;
    const jobEvent = (await job) as Extract<GppClientEvent, { type: "job" }>;
    expect(server.state.hellos[0]?.auth).toEqual({ rigToken: "rig-test-token" });
    expect(server.state.hellos[0]).not.toHaveProperty("accountingMode");
    expect(client.snapshot.state).toBe("ready");

    const verdict = nextEvent(client, (event) => event.type === "verdict" && event.payload.final);
    expect(() => client.submitShare({ nonce: "1", solution: new Uint8Array(31) })).toThrowError(
      /full 32-byte Qubic nonce/,
    );
    const submitted = client.submitShare({
      nonce: "1",
      solution: new Uint8Array(32).fill(4),
    });
    expect(submitted.shareId).toMatch(/^[0-9a-f-]{36}$/);
    const settled = (await verdict) as Extract<GppClientEvent, { type: "verdict" }>;
    expect(settled.payload.status).toBe("accepted");
    expect(settled.payload.credit).toBe("100");
    expect(server.state.shares[0]?.jobId).toBe((jobEvent.payload as JobPayload).jobId);
    expect(client.snapshot.inflightShares).toBe(0);
    client.stop();
  });

  it("sends the configured accounting mode in hello", async () => {
    const server = startServer({});
    const client = clientFor(server.port, { accountingMode: "solo" });
    const welcome = nextEvent(client, (event) => event.type === "welcome");
    client.start();
    await welcome;
    expect(server.state.hellos[0]?.accountingMode).toBe("solo");
    client.stop();
  });

  it("treats a re-issued job with a changed parent shift as a protocol violation", async () => {
    const server = startServer({ conflictParentShift: true });
    const client = clientFor(server.port);
    const error = nextEvent(client, (event) => event.type === "error");
    client.start();
    const failure = (await error) as Extract<GppClientEvent, { type: "error" }>;
    expect(failure.error.code).toBe("protocol.violation");
    expect(failure.error.message).toMatch(/job fields changed/);
    client.stop();
  });

  it("refuses to submit before a job is active", () => {
    const client = clientFor(1);
    expect(() => client.submitShare({ nonce: "1", solution: new Uint8Array(32) })).toThrowError(
      /no active GPP\/1 job/,
    );
  });

  it("resumes with the in-memory token after an abnormal close", async () => {
    const server = startServer({ closeFirst: true });
    const client = clientFor(server.port);
    const resumed = nextEvent(
      client,
      (event) => event.type === "welcome" && event.payload.resumed,
      5000,
    );
    client.start();
    const welcome = (await resumed) as Extract<GppClientEvent, { type: "welcome" }>;
    expect(welcome.payload.resumed).toBe(true);
    expect(server.state.connections).toBeGreaterThanOrEqual(2);
    const resumedHello = server.state.hellos[1];
    expect(resumedHello?.resume).toEqual({ token: "resume-token-1" });
    client.stop();
  });

  it("reports a missing rig credential without connecting", () => {
    const client = new GppClient({ wsUrl: "ws://127.0.0.1:1", rigId: "" });
    const errors: string[] = [];
    client.subscribe((event) => {
      if (event.type === "error") errors.push(event.error.code);
    });
    client.start();
    expect(errors).toContain("auth.rig_token_missing");
    expect(client.snapshot.state).toBe("closed");
  });
});
