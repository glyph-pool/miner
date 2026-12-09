import { describeClose, GppError, isTerminalClose } from "./errors";
import { ulid, uuidv7 } from "./ids";
import {
  type AnnTreePayload,
  type ClosePayload,
  type CreditPayload,
  type DifficultyPayload,
  decodeMessage,
  type EpochPayload,
  type ErrorPayload,
  encodeEnvelope,
  encodeShare,
  GPP_PROTOCOL_VERSION,
  GPP_SUBPROTOCOL,
  type GppMessage,
  type GppMessageType,
  type JobCancelPayload,
  type JobPayload,
  MAX_FRAME_BYTES,
  parsePublicKeyExtension,
  parseShiftLimitExtension,
  parseTreeExtension,
  type SharePayload,
  type StatsPayload,
  type VerdictPayload,
  type WelcomePayload,
} from "./messages";

export type GppState =
  | "idle"
  | "connecting"
  | "handshaking"
  | "unassigned"
  | "ready"
  | "degraded"
  | "closed";

export interface JobExtensions {
  publicKey: Uint8Array | null;
  shiftLimit: number | null;
  tree: AnnTreePayload | null;
}

export interface JobSnapshot {
  payload: JobPayload;
  extensions: JobExtensions;
}

export interface GppSnapshot {
  state: GppState;
  endpoint: string;
  sessionId: string | null;
  protocolVersion: string | null;
  capabilities: string[];
  serverOffsetMs: number | null;
  rttMs: number | null;
  epoch: EpochPayload | null;
  job: JobSnapshot | null;
  difficulty: DifficultyPayload | null;
  credit: CreditPayload | null;
  stats: StatsPayload | null;
  inflightShares: number;
  queuedShares: number;
  lastError: { code: string; message: string } | null;
  reconnecting: boolean;
  nextRetryAt: number | null;
}

export type GppClientEvent =
  | { type: "state"; state: GppState }
  | { type: "welcome"; payload: WelcomePayload; publicKey: Uint8Array | null }
  | { type: "epoch"; payload: EpochPayload }
  | { type: "job"; payload: JobPayload; extensions: JobExtensions }
  | { type: "job_cancel"; payload: JobCancelPayload }
  | { type: "difficulty"; payload: DifficultyPayload }
  | { type: "verdict"; payload: VerdictPayload }
  | { type: "credit"; payload: CreditPayload }
  | { type: "stats"; payload: StatsPayload }
  | { type: "latency"; rttMs: number; offsetMs: number }
  | { type: "error"; error: GppError };

export interface WebSocketLike {
  binaryType: string;
  readonly readyState: number;
  readonly protocol?: string;
  readonly bufferedAmount?: number;
  onopen: ((event: Event) => void) | null;
  onmessage: ((event: MessageEvent) => void) | null;
  onerror: ((event: Event) => void) | null;
  onclose: ((event: CloseEvent) => void) | null;
  send(data: string | ArrayBufferLike | ArrayBufferView | Blob): void;
  close(code?: number, reason?: string): void;
}

export type WebSocketFactory = (url: string, protocols: string[]) => WebSocketLike;

export interface GppClientOptions {
  wsUrl: string;
  rigId: string;
  clientVersion?: string;
  platform?: "linux" | "macos" | "windows" | "other";
  arch?: "x86_64" | "aarch64" | "other";
  capabilities?: string[];
  webSocketFactory?: WebSocketFactory;
  reconnectBaseMs?: number;
  reconnectMaxMs?: number;
  random?: () => number;
  now?: () => number;
}

interface OutboxEntry {
  shareId: string;
  messageId: string;
  payload: SharePayload;
  bytes: Uint8Array;
  sent: boolean;
  messageSentAt: number | null;
}

const DEFAULT_CAPABILITIES = [
  "gpp/resume-1",
  "gpp/two-stage-verdict-1",
  "gpp/hashrate-1",
  "gpp/credit-1",
  "gpp/stats-1",
];

const QUEUE_LIMIT = 4096;
const HANDSHAKE_TIMEOUT_MS = 10_000;

function endpointFor(wsUrl: string): string {
  const base = wsUrl.replace(/\/+$/, "");
  if (!base.endsWith("/gpp/v1")) return `${base}/gpp/v1`;
  return base;
}

function equalBytes(left: Uint8Array, right: Uint8Array): boolean {
  if (left.length !== right.length) return false;
  for (let index = 0; index < left.length; index += 1) {
    if (left[index] !== right[index]) return false;
  }
  return true;
}

function sameJob(left: JobPayload, right: JobPayload): boolean {
  return (
    left.jobId === right.jobId &&
    left.epoch === right.epoch &&
    left.anchor.tick === right.anchor.tick &&
    equalBytes(left.anchor.digest, right.anchor.digest) &&
    equalBytes(left.seed, right.seed) &&
    left.parent.tick === right.parent.tick &&
    left.parent.index === right.parent.index &&
    left.parent.score === right.parent.score &&
    left.parent.shift === right.parent.shift &&
    equalBytes(left.parent.ann, right.parent.ann) &&
    left.task.artifactSha256.length === right.task.artifactSha256.length &&
    equalBytes(left.task.artifactSha256, right.task.artifactSha256) &&
    left.task.sizeBytes === right.task.sizeBytes &&
    left.task.artifactUrl === right.task.artifactUrl &&
    left.thresholds.pool === right.thresholds.pool &&
    left.thresholds.network === right.thresholds.network &&
    left.nonce.min === right.nonce.min &&
    left.nonce.max === right.nonce.max &&
    left.deadline === right.deadline
  );
}

export class GppClient {
  private readonly endpoint: string;
  private readonly rigId: string;
  private readonly clientVersion: string;
  private readonly platform: "linux" | "macos" | "windows" | "other";
  private readonly arch: "x86_64" | "aarch64" | "other";
  private readonly capabilities: string[];
  private readonly factory: WebSocketFactory;
  private readonly reconnectBaseMs: number;
  private readonly reconnectMaxMs: number;
  private readonly now: () => number;
  private readonly random: () => number;
  private readonly listeners = new Set<(event: GppClientEvent) => void>();

  private socket: WebSocketLike | null = null;
  private state: GppState = "idle";
  private stopped = true;
  private freshHello = false;
  private reconnectAttempts = 0;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private handshakeTimer: ReturnType<typeof setTimeout> | null = null;
  private heartbeatTimer: ReturnType<typeof setTimeout> | null = null;
  private flushTimer: ReturnType<typeof setTimeout> | null = null;
  private nextRetryAt: number | null = null;

  private sessionId: string | null = null;
  private protocolVersion: string | null = null;
  private granted: string[] = [];
  private resumeToken: string | null = null;
  private serverTime: number | null = null;
  private serverOffsetMs: number | null = null;
  private rttMs: number | null = null;
  private lastInboundAt = 0;
  private heartbeatIntervalMs = 15_000;
  private heartbeatTimeoutMs = 45_000;
  private maxInflight = 8;
  private shareDeadlineGraceMs = 2000;
  private maxFrameBytes = MAX_FRAME_BYTES;
  private pingNonce = 0n;
  private pendingPings = new Map<bigint, number>();
  private lastPingAt = 0;

  private epoch: EpochPayload | null = null;
  private job: JobSnapshot | null = null;
  private difficulty: DifficultyPayload | null = null;
  private credit: CreditPayload | null = null;
  private stats: StatsPayload | null = null;
  private lastError: { code: string; message: string } | null = null;

  private readonly queued: OutboxEntry[] = [];
  private readonly outbox = new Map<string, OutboxEntry>();
  private readonly messageIndex = new Map<string, string>();

  constructor(options: GppClientOptions) {
    this.endpoint = endpointFor(options.wsUrl);
    this.rigId = options.rigId.trim();
    this.clientVersion = options.clientVersion ?? "0.0.0";
    this.platform = options.platform ?? platformName();
    this.arch = options.arch ?? archName();
    this.capabilities = options.capabilities ?? DEFAULT_CAPABILITIES;
    this.factory =
      options.webSocketFactory ??
      ((url, protocols) => new WebSocket(url, protocols) as unknown as WebSocketLike);
    this.reconnectBaseMs = options.reconnectBaseMs ?? 1000;
    this.reconnectMaxMs = options.reconnectMaxMs ?? 60_000;
    this.now = options.now ?? Date.now;
    this.random = options.random ?? Math.random;
  }

  get snapshot(): GppSnapshot {
    return {
      state: this.state,
      endpoint: this.endpoint,
      sessionId: this.sessionId,
      protocolVersion: this.protocolVersion,
      capabilities: [...this.granted],
      serverOffsetMs: this.serverOffsetMs,
      rttMs: this.rttMs,
      epoch: this.epoch,
      job: this.job,
      difficulty: this.difficulty,
      credit: this.credit,
      stats: this.stats,
      inflightShares: this.inflightCount(),
      queuedShares: this.queued.length,
      lastError: this.lastError,
      reconnecting: this.retryTimer !== null,
      nextRetryAt: this.nextRetryAt,
    };
  }

  get currentJob(): JobSnapshot | null {
    return this.job;
  }

  subscribe(listener: (event: GppClientEvent) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private emit(event: GppClientEvent): void {
    for (const listener of this.listeners) {
      try {
        listener(event);
      } catch {
        // A UI listener must not tear down the protocol connection.
      }
    }
  }

  private setState(state: GppState): void {
    if (this.state === state) return;
    this.state = state;
    this.emit({ type: "state", state });
  }

  start(): void {
    if (!this.stopped) return;
    if (this.rigId.length === 0) {
      const error = new GppError("auth.rig_token_missing", "no rig ID is configured", {
        category: "auth",
        closeCode: 4000,
      });
      this.lastError = { code: error.code, message: error.message };
      this.setState("closed");
      this.emit({ type: "error", error });
      return;
    }
    this.stopped = false;
    this.connect();
  }

  stop(code = 1000, reason = "miner shutdown"): void {
    this.stopped = true;
    this.clearTimers();
    const socket = this.socket;
    if (socket !== null && socket.readyState === 1) {
      try {
        this.sendEnvelope("close", { code, reason, retryable: false });
        socket.close(code, reason.slice(0, 123));
      } catch {
        socket.close();
      }
    } else {
      socket?.close();
    }
    this.socket = null;
    this.setState("closed");
  }

  /** Force a fresh connection after a UI recovery action. */
  reconnect(): void {
    if (this.stopped) return;
    this.teardownSocket();
    this.scheduleReconnect("transport.manual_reconnect", 0, false);
  }

  submitShare(input: { nonce: string; solution: Uint8Array }): { shareId: string } {
    if (this.state !== "ready" || this.job === null) {
      throw new GppError("pool.no_job", "no active GPP/1 job", { category: "pool" });
    }
    if (this.epoch !== null && this.epoch.phase !== "mining") {
      throw new GppError("pool.phase_closed", "the epoch is not in the mining phase", {
        category: "pool",
      });
    }
    if (this.now() > this.job.payload.deadline + this.shareDeadlineGraceMs) {
      throw new GppError("pool.deadline_passed", "the job deadline has passed", {
        category: "pool",
      });
    }
    if (input.solution.length !== 32) {
      throw new GppError(
        "protocol.invalid_payload",
        "bpp9000 solution must be the full 32-byte Qubic nonce",
        { category: "protocol" },
      );
    }
    if (this.outbox.size >= QUEUE_LIMIT) {
      throw new GppError("pool.queue_full", "the pending share queue is full", {
        category: "pool",
      });
    }

    const shareId = uuidv7();
    const envelopeId = ulid();
    const payload: SharePayload = {
      shareId,
      jobId: this.job.payload.jobId,
      nonce: input.nonce,
      solution: new Uint8Array(input.solution),
    };
    const bytes = encodeShare(payload, { id: envelopeId, ts: this.now() });
    const entry: OutboxEntry = {
      shareId,
      messageId: envelopeId,
      payload,
      bytes,
      sent: false,
      messageSentAt: null,
    };
    this.messageIndex.set(envelopeId, shareId);
    this.outbox.set(shareId, entry);
    this.queued.push(entry);
    this.flushShares();
    return { shareId };
  }

  reportHashrate(payload: { sampledAt: number; windowMs: number; hashesPerSecond: string }): void {
    if (!this.granted.includes("gpp/hashrate-1")) {
      throw new GppError(
        "protocol.capability_unsupported",
        "the pool did not grant gpp/hashrate-1",
        { category: "protocol" },
      );
    }
    if (this.state !== "ready") {
      throw new GppError("transport.not_ready", "the GPP/1 session is not ready", {
        category: "transport",
        retryable: true,
      });
    }
    this.sendEnvelope("hashrate", payload);
  }

  private connect(): void {
    this.teardownSocket();
    this.setState("connecting");
    let socket: WebSocketLike;
    try {
      socket = this.factory(this.endpoint, [GPP_SUBPROTOCOL]);
    } catch (error) {
      this.scheduleReconnect("transport.connect_failed", 0, false, error);
      return;
    }
    this.socket = socket;
    socket.binaryType = "arraybuffer";
    this.lastInboundAt = this.now();
    this.lastError = null;

    socket.onopen = () => {
      if (this.socket !== socket) return;
      const selected = socket.protocol ?? "";
      if (selected.length > 0 && selected !== GPP_SUBPROTOCOL) {
        this.failAndReconnect(
          new GppError("protocol.version", `pool selected unsupported subprotocol ${selected}`, {
            category: "protocol",
            closeCode: 4003,
          }),
          4003,
          false,
        );
        return;
      }
      this.setState("handshaking");
      this.sendHello(socket);
      this.handshakeTimer = setTimeout(() => {
        if (this.socket !== socket || this.state !== "handshaking") return;
        this.failAndReconnect(
          new GppError("transport.handshake_timeout", "the pool did not send welcome", {
            category: "transport",
            retryable: true,
          }),
          4006,
          false,
        );
      }, HANDSHAKE_TIMEOUT_MS);
    };

    socket.onmessage = (event: MessageEvent) => {
      if (this.socket !== socket) return;
      void this.handleFrame(event.data);
    };

    socket.onerror = () => {
      if (this.socket !== socket) return;
      this.failAndReconnect(
        new GppError("transport.socket", "the WebSocket reported an error", {
          category: "transport",
          retryable: true,
        }),
        1006,
        false,
      );
    };

    socket.onclose = (event: CloseEvent) => {
      if (this.socket !== socket) return;
      this.socket = null;
      this.clearSessionTimers();
      const code = typeof event.code === "number" ? event.code : 1006;
      const description = describeClose(code);
      if (this.stopped) {
        this.setState("closed");
        return;
      }
      if (
        description?.terminalForToken === true ||
        isTerminalClose(code) ||
        description?.retryable === false
      ) {
        this.lastError = {
          code: `pool.close_${code}`,
          message: description?.name ?? `WebSocket closed with ${code}`,
        };
        this.setState("closed");
        return;
      }
      this.scheduleReconnect("transport.closed", 0, description?.freshHello === true);
    };
  }

  private sendHello(socket: WebSocketLike): void {
    const payload: Record<string, unknown> = {
      protocolVersion: GPP_PROTOCOL_VERSION,
      client: {
        name: "glyph-tui",
        version: this.clientVersion,
        platform: this.platform,
        arch: this.arch,
      },
      capabilities: this.capabilities,
      // The rig token is the only miner credential. There is no better-auth
      // session and no bearer field in the live handshake.
      auth: { rigToken: this.rigId },
    };
    if (!this.freshHello && this.resumeToken !== null) {
      payload.resume = { token: this.resumeToken };
    }
    try {
      socket.send(encodeEnvelope("hello", payload, { ts: this.now() }));
    } catch (error) {
      this.failAndReconnect(
        new GppError("transport.send", "cannot send hello", {
          category: "transport",
          retryable: true,
          cause: error,
        }),
        1006,
        false,
      );
    }
  }

  private async handleFrame(data: unknown): Promise<void> {
    if (typeof data === "string") {
      this.failAndDecode("text WebSocket frames are a GPP/1 protocol violation");
      return;
    }
    let bytes: Uint8Array | null = null;
    if (data instanceof ArrayBuffer) bytes = new Uint8Array(data);
    else if (data instanceof Uint8Array) bytes = new Uint8Array(data);
    else if (typeof Blob !== "undefined" && data instanceof Blob) {
      try {
        bytes = new Uint8Array(await data.arrayBuffer());
      } catch {
        this.failAndDecode("cannot read a binary WebSocket frame");
        return;
      }
    }
    if (bytes === null) {
      this.failAndDecode("unsupported WebSocket frame type");
      return;
    }
    this.lastInboundAt = this.now();
    let message: GppMessage;
    try {
      message = decodeMessage(bytes, {
        maxBytes: this.maxFrameBytes,
        maxDepth: 8,
        maxMapEntries: 64,
        maxArrayEntries: 4096,
      });
    } catch (error) {
      if (error instanceof GppError && error.code === "protocol.unknown_type") {
        this.emit({ type: "error", error });
        return;
      }
      if (error instanceof GppError && error.code === "protocol.invalid_payload") {
        this.emit({ type: "error", error });
        return;
      }
      if (error instanceof GppError && error.closeCode !== null) {
        this.failAndReconnect(error, error.closeCode, false);
        return;
      }
      this.failAndDecode(error instanceof Error ? error.message : "cannot decode GPP/1 frame");
      return;
    }
    this.dispatch(message);
  }

  private dispatch(message: GppMessage): void {
    switch (message.type) {
      case "welcome":
        this.applyWelcome(message.payload);
        return;
      case "epoch":
        this.epoch = message.payload;
        this.emit({ type: "epoch", payload: message.payload });
        return;
      case "job":
        this.applyJob(message.payload);
        return;
      case "job_cancel":
        if (this.job !== null && this.job.payload.jobId === message.payload.jobId) {
          this.job = null;
          this.setState("unassigned");
        }
        this.emit({ type: "job_cancel", payload: message.payload });
        return;
      case "difficulty":
        this.difficulty = message.payload;
        this.emit({ type: "difficulty", payload: message.payload });
        return;
      case "verdict":
        this.applyVerdict(message.payload);
        return;
      case "credit":
        this.credit = message.payload;
        this.emit({ type: "credit", payload: message.payload });
        return;
      case "stats":
        this.stats = message.payload;
        this.emit({ type: "stats", payload: message.payload });
        return;
      case "ping": {
        const pong: Record<string, unknown> = { nonce: message.payload.nonce };
        if (this.serverTime !== null) pong.serverTime = this.serverTime;
        this.sendEnvelope("pong", pong);
        return;
      }
      case "pong":
        this.applyPong(message.payload.nonce, message.payload.serverTime ?? null);
        return;
      case "error":
        this.applyServerError(message.payload);
        return;
      case "close":
        this.applyServerClose(message.payload);
        return;
      case "hello":
      case "share":
      case "hashrate":
        // Pool-to-miner messages cannot use these types. Ignore rather than
        // inventing semantics; the pool's error path is authoritative.
        return;
    }
  }

  private applyWelcome(payload: WelcomePayload): void {
    if (this.handshakeTimer !== null) {
      clearTimeout(this.handshakeTimer as unknown as number);
      this.handshakeTimer = null;
    }
    const [major, minor] = payload.protocolVersion.split(".").map((part) => Number(part));
    if (major !== 1 || (minor ?? 0) > 0) {
      this.failAndReconnect(
        new GppError(
          "protocol.version",
          `negotiated unsupported version ${payload.protocolVersion}`,
          {
            category: "protocol",
            closeCode: 4003,
          },
        ),
        4003,
        false,
      );
      return;
    }
    this.sessionId = payload.sessionId;
    this.protocolVersion = payload.protocolVersion;
    this.granted = payload.capabilities.filter((capability) =>
      this.capabilities.includes(capability),
    );
    this.resumeToken = payload.resumeToken ?? null;
    this.heartbeatIntervalMs = payload.heartbeat.intervalMs;
    this.heartbeatTimeoutMs = payload.heartbeat.timeoutMs;
    this.maxFrameBytes = payload.limits.maxFrameBytes;
    this.maxInflight = payload.limits.maxInflightShares;
    this.shareDeadlineGraceMs = payload.limits.shareDeadlineGraceMs;
    this.serverTime = payload.serverTime;
    if (this.serverOffsetMs === null) {
      this.serverOffsetMs = payload.serverTime - this.now();
    }
    this.reconnectAttempts = 0;
    this.nextRetryAt = null;
    if (!payload.resumed) this.freshHello = false;
    this.setState("unassigned");
    this.emit({
      type: "welcome",
      payload,
      publicKey: parsePublicKeyExtension(payload as unknown as Record<string, unknown>),
    });
    this.startHeartbeat();

    for (const entry of this.outbox.values()) {
      entry.sent = false;
      entry.messageSentAt = null;
    }
    this.resendOutbox();
    if (this.job !== null) this.setState("ready");
  }

  private applyJob(payload: JobPayload): void {
    if (this.epoch !== null && payload.epoch !== this.epoch.epoch) {
      this.failAndReconnect(
        new GppError("protocol.violation", "job epoch does not match the current epoch", {
          category: "protocol",
          closeCode: 4004,
        }),
        4004,
        false,
      );
      return;
    }
    if (this.job !== null && this.job.payload.jobId === payload.jobId) {
      if (!sameJob(this.job.payload, payload)) {
        this.failAndReconnect(
          new GppError("protocol.violation", "job fields changed under the same jobId", {
            category: "protocol",
            closeCode: 4004,
          }),
          4004,
          false,
        );
        return;
      }
      return;
    }
    this.job = {
      payload,
      extensions: {
        publicKey: parsePublicKeyExtension(payload as unknown as Record<string, unknown>),
        shiftLimit: parseShiftLimitExtension(
          (payload as unknown as Record<string, unknown>).shiftLimit,
        ),
        tree: parseTreeExtension((payload as unknown as Record<string, unknown>).tree),
      },
    };
    this.setState("ready");
    this.flushShares();
    this.emit({ type: "job", payload, extensions: this.job.extensions });
  }

  private applyVerdict(payload: VerdictPayload): void {
    const entry = this.outbox.get(payload.shareId);
    if (entry !== undefined && payload.final) {
      this.outbox.delete(payload.shareId);
      this.messageIndex.delete(entry.messageId);
    }
    this.emit({ type: "verdict", payload });
    this.flushShares();
  }

  private applyPong(nonce: bigint, serverTime: number | null): void {
    const sentAt = this.pendingPings.get(nonce);
    if (sentAt === undefined) return;
    this.pendingPings.delete(nonce);
    const receivedAt = this.now();
    this.rttMs = Math.max(0, receivedAt - sentAt);
    if (serverTime !== null) {
      this.serverTime = serverTime;
      this.serverOffsetMs = serverTime - receivedAt + this.rttMs / 2;
    }
    this.emit({
      type: "latency",
      rttMs: this.rttMs,
      offsetMs: this.serverOffsetMs ?? 0,
    });
  }

  private applyServerError(payload: ErrorPayload): void {
    const error = new GppError(`pool.${payload.code}`, payload.message, {
      category: "pool",
      retryable: payload.retryable,
      retryAfterMs: payload.retryAfterMs ?? null,
      detail: payload.ref === undefined ? {} : { ref: payload.ref },
    });
    this.lastError = { code: error.code, message: error.message };
    this.emit({ type: "error", error });

    if (payload.ref !== undefined) {
      const shareId = this.messageIndex.get(payload.ref);
      if (shareId !== undefined) {
        const entry = this.outbox.get(shareId);
        if (entry !== undefined && payload.retryable) {
          entry.sent = false;
          if (!this.queued.includes(entry)) this.queued.push(entry);
          this.scheduleFlush(payload.retryAfterMs ?? 250);
        }
      }
    }
    if (
      payload.code === "AUTH_REQUIRED" ||
      payload.code === "AUTH_INVALID" ||
      payload.code === "AUTH_EXPIRED"
    ) {
      this.stopped = true;
      this.teardownSocket();
      this.setState("closed");
    }
  }

  private applyServerClose(payload: ClosePayload): void {
    if (this.socket !== null && this.socket.readyState === 1) {
      try {
        this.socket.close(payload.code, payload.reason.slice(0, 123));
      } catch {
        this.socket.close();
      }
    }
    this.lastError = { code: `pool.close_${payload.code}`, message: payload.reason };
    const description = describeClose(payload.code);
    if (description?.terminalForToken === true || description?.retryable === false) {
      this.stopped = true;
      this.teardownSocket();
      this.setState("closed");
      return;
    }
    this.teardownSocket();
    this.scheduleReconnect(
      "pool.close",
      this.retryDelay(payload.reconnectAfterMs ?? 0),
      description?.freshHello === true,
    );
  }

  private startHeartbeat(): void {
    clearTimeout(this.heartbeatTimer as unknown as number);
    const tick = (): void => {
      if (this.stopped || this.socket === null) return;
      const now = this.now();
      if (now - this.lastInboundAt > this.heartbeatTimeoutMs) {
        this.failAndReconnect(
          new GppError("transport.heartbeat_timeout", "the pool missed the liveness deadline", {
            category: "transport",
            retryable: true,
          }),
          4006,
          false,
        );
        return;
      }
      if (now - this.lastPingAt >= this.heartbeatIntervalMs) {
        this.lastPingAt = now;
        this.pingNonce += 1n;
        this.pendingPings.set(this.pingNonce, now);
        try {
          this.sendEnvelope("ping", { nonce: this.pingNonce });
        } catch (error) {
          this.failAndReconnect(
            new GppError("transport.send", "cannot send a heartbeat ping", {
              category: "transport",
              retryable: true,
              cause: error,
            }),
            1006,
            false,
          );
          return;
        }
        for (const [nonce, sentAt] of this.pendingPings) {
          if (now - sentAt > this.heartbeatIntervalMs * 2) this.pendingPings.delete(nonce);
        }
      }
      this.heartbeatTimer = setTimeout(
        tick,
        Math.max(1000, Math.floor(this.heartbeatIntervalMs / 2)),
      );
    };
    this.heartbeatTimer = setTimeout(
      tick,
      Math.max(1000, Math.floor(this.heartbeatIntervalMs / 2)),
    );
  }

  private flushShares(): void {
    if (this.state !== "ready" || this.socket === null || this.socket.readyState !== 1) return;
    if (this.epoch !== null && this.epoch.phase !== "mining") return;
    while (this.inflightCount() < this.maxInflight) {
      const entry = this.queued.shift();
      if (entry === undefined) return;
      if (entry.sent) continue;
      try {
        this.socket.send(entry.bytes);
      } catch {
        entry.sent = false;
        this.queued.unshift(entry);
        return;
      }
      entry.sent = true;
      entry.messageSentAt = this.now();
    }
  }

  private resendOutbox(): void {
    for (const entry of this.outbox.values()) {
      if (!entry.sent) continue;
      entry.sent = false;
      entry.messageSentAt = null;
      this.queued.push(entry);
    }
    this.flushShares();
  }

  private inflightCount(): number {
    let count = 0;
    for (const entry of this.outbox.values()) if (entry.sent) count += 1;
    return count;
  }

  private sendEnvelope(type: GppMessageType, payload: Record<string, unknown>): void {
    if (this.socket === null || this.socket.readyState !== 1) {
      throw new GppError("transport.not_ready", "the WebSocket is not open", {
        category: "transport",
        retryable: true,
      });
    }
    this.socket.send(encodeEnvelope(type, payload, { ts: this.now() }));
  }

  private scheduleFlush(delayMs: number): void {
    if (this.flushTimer !== null) return;
    this.flushTimer = setTimeout(
      () => {
        this.flushTimer = null;
        this.flushShares();
      },
      Math.max(50, delayMs),
    );
  }

  private retryDelay(lowerBoundMs: number | null): number {
    const exponential = Math.min(
      this.reconnectMaxMs,
      this.reconnectBaseMs * 2 ** Math.min(this.reconnectAttempts, 16),
    );
    const jittered = Math.floor(exponential * (0.5 + this.random() * 0.5));
    const delay = Math.max(jittered, lowerBoundMs ?? 0);
    this.reconnectAttempts += 1;
    return Math.max(0, delay);
  }

  private scheduleReconnect(
    code: string,
    delayMs: number,
    freshHello: boolean,
    cause?: unknown,
  ): void {
    if (this.stopped) return;
    this.clearSessionTimers();
    if (freshHello) {
      this.resumeToken = null;
      this.freshHello = true;
    }
    this.nextRetryAt = this.now() + delayMs;
    this.setState("degraded");
    if (cause !== undefined) {
      this.lastError = {
        code,
        message: cause instanceof Error ? cause.message : String(cause),
      };
    }
    if (this.retryTimer !== null) clearTimeout(this.retryTimer as unknown as number);
    this.retryTimer = setTimeout(() => {
      this.retryTimer = null;
      this.nextRetryAt = null;
      if (this.stopped) return;
      this.connect();
    }, delayMs);
  }

  private failAndReconnect(error: GppError, closeCode: number, freshHello: boolean): void {
    this.lastError = { code: error.code, message: error.message };
    this.emit({ type: "error", error });
    const socket = this.socket;
    if (socket !== null) {
      try {
        socket.close(closeCode, error.message.slice(0, 123));
      } catch {
        socket.close();
      }
    }
    this.socket = null;
    if (isTerminalClose(closeCode) || describeClose(closeCode)?.retryable === false) {
      this.teardownSocket();
      this.setState("closed");
      return;
    }
    this.scheduleReconnect(error.code, this.retryDelay(error.retryAfterMs), freshHello, error);
  }

  private failAndDecode(message: string): void {
    const error = new GppError("protocol.violation", message, {
      category: "protocol",
      closeCode: 4004,
    });
    this.failAndReconnect(error, 4004, false);
  }

  private teardownSocket(): void {
    const socket = this.socket;
    this.socket = null;
    if (socket !== null) {
      socket.onopen = null;
      socket.onmessage = null;
      socket.onerror = null;
      socket.onclose = null;
      try {
        socket.close();
      } catch {
        // The socket may already be closed.
      }
    }
    this.clearSessionTimers();
  }

  private clearSessionTimers(): void {
    clearTimeout(this.handshakeTimer as unknown as number);
    clearTimeout(this.heartbeatTimer as unknown as number);
    clearTimeout(this.flushTimer as unknown as number);
    this.handshakeTimer = null;
    this.heartbeatTimer = null;
    this.flushTimer = null;
    this.pendingPings.clear();
  }

  private clearTimers(): void {
    this.clearSessionTimers();
    clearTimeout(this.retryTimer as unknown as number);
    this.retryTimer = null;
    this.nextRetryAt = null;
  }
}

function platformName(): "linux" | "macos" | "windows" | "other" {
  if (process.platform === "linux") return "linux";
  if (process.platform === "darwin") return "macos";
  if (process.platform === "win32") return "windows";
  return "other";
}

function archName(): "x86_64" | "aarch64" | "other" {
  if (process.arch === "x64") return "x86_64";
  if (process.arch === "arm64") return "aarch64";
  return "other";
}
