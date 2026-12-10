import { z } from "zod";
import {
  DEFAULT_LIMITS,
  decodeMessagePack,
  encodeMessagePack,
  type MessagePackLimits,
} from "./codec";
import { GppError } from "./errors";
import {
  DECIMAL_FRACTION_PATTERN,
  DECIMAL_PATTERN,
  ulid as makeUlid,
  ULID_PATTERN,
  UUIDV7_PATTERN,
} from "./ids";

export const GPP_PROTOCOL_VERSION = "1.0.0";
export const GPP_SUBPROTOCOL = "gpp.v1";
export const MAX_FRAME_BYTES = 262_144;
export const PARENT_ANN_BYTES = 34_816;

export const MESSAGE_TYPES = [
  "hello",
  "welcome",
  "epoch",
  "job",
  "job_cancel",
  "difficulty",
  "share",
  "verdict",
  "hashrate",
  "credit",
  "stats",
  "ping",
  "pong",
  "error",
  "close",
] as const;

export type GppMessageType = (typeof MESSAGE_TYPES)[number];

/** Accounting modes a miner may request for its authenticated rig. */
export const ACCOUNTING_MODES = ["solo", "pplns"] as const;
export type AccountingMode = (typeof ACCOUNTING_MODES)[number];

export const EPOCH_PHASES = ["open", "mining", "closing", "closed"] as const;

const messageTypeSet: Record<string, true> = Object.fromEntries(
  MESSAGE_TYPES.map((type) => [type, true]),
);

const Uint64Schema = z.preprocess((value) => {
  if (typeof value === "bigint") return value;
  if (typeof value === "number" && Number.isInteger(value) && value >= 0) return BigInt(value);
  if (typeof value === "string" && DECIMAL_PATTERN.test(value)) return BigInt(value);
  return value;
}, z.bigint().min(0n).max(0xffff_ffff_ffff_ffffn));

const SafeUint64 = Uint64Schema.refine(
  (value) => value <= BigInt(Number.MAX_SAFE_INTEGER),
  "integer exceeds the safe JS range",
).transform(Number);

const Uint32Schema = SafeUint64.refine((value) => value <= 0xffff_ffff, "integer exceeds uint32");

const Timestamp = SafeUint64;
const Decimal = z.string().regex(DECIMAL_PATTERN, "must be an unsigned decimal string");
const DecimalFraction = z
  .string()
  .regex(DECIMAL_FRACTION_PATTERN, "must be an unsigned decimal-fraction string");
const PositiveDecimal = Decimal.refine((value) => BigInt(value) > 0n, "must be greater than zero");
const Bytes32 = z
  .instanceof(Uint8Array)
  .refine((value) => value.length === 32, "must be exactly 32 bytes");
const Bytes = z.instanceof(Uint8Array).refine((value) => value.length > 0, "must not be empty");
const Ulid = z.string().regex(ULID_PATTERN, "must be a canonical ULID");
const Uuid7 = z.string().regex(UUIDV7_PATTERN, "must be a canonical UUIDv7");
const Capability = z.string().regex(/^gpp\/[a-z0-9]+(-[a-z0-9]+)*$/);
const Semver = z
  .string()
  .regex(
    /^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/,
  );

const EnvelopeSchema = z
  .object({
    v: z.literal(1),
    type: z.string().min(1).max(64),
    id: Ulid,
    ts: Timestamp,
    payload: z.record(z.string(), z.unknown()),
  })
  .loose();

export type GppEnvelope = z.infer<typeof EnvelopeSchema>;

export const WelcomePayload = z
  .object({
    sessionId: Ulid,
    protocolVersion: Semver,
    capabilities: z.array(Capability).max(32),
    serverTime: Timestamp,
    heartbeat: z
      .object({
        intervalMs: z.number().int().min(5000).max(60000),
        timeoutMs: z.number().int().min(10000).max(180000),
      })
      .loose()
      .refine(
        (value) => value.timeoutMs >= value.intervalMs * 2,
        "timeoutMs must be >= 2x intervalMs",
      ),
    resumeToken: z.string().min(1).max(512).optional(),
    resumed: z.boolean(),
    limits: z
      .object({
        maxFrameBytes: z.literal(MAX_FRAME_BYTES),
        maxInflightShares: z.number().int().min(1).max(64),
        shareDeadlineGraceMs: z.number().int().min(0).max(30000),
      })
      .loose(),
  })
  .loose();

export type WelcomePayload = z.infer<typeof WelcomePayload>;

export const EpochPayload = z
  .object({
    epoch: SafeUint64,
    phase: z.string().min(1).max(32),
    startsAt: Timestamp,
    endsAt: Timestamp,
  })
  .loose()
  .refine((value) => value.endsAt > value.startsAt, "endsAt must be after startsAt");

export type EpochPayload = z.infer<typeof EpochPayload>;

const HttpsUrl = z
  .string()
  .min(1)
  .max(2048)
  .refine((raw) => {
    try {
      const url = new URL(raw);
      return (
        url.protocol === "https:" &&
        url.username.length === 0 &&
        url.password.length === 0 &&
        url.hash.length === 0
      );
    } catch {
      return false;
    }
  }, "must be an https URL without credentials or a fragment");

const TaskDescriptor = z
  .object({
    topologyHash: Bytes32,
    dataHash: Bytes32,
    artifactUrl: HttpsUrl,
    artifactSha256: Bytes32,
    sizeBytes: SafeUint64.refine((value) => value > 0, "must be positive"),
  })
  .loose();

export type TaskDescriptor = z.infer<typeof TaskDescriptor>;

const ParentSchema = z
  .object({
    tick: SafeUint64,
    index: Uint32Schema,
    score: Decimal,
    /** Parent's achieved shift; absent on legacy/root jobs where it means 0. */
    shift: z.number().int().min(0).max(168).optional(),
    ann: z
      .instanceof(Uint8Array)
      .refine(
        (value) => value.length === PARENT_ANN_BYTES,
        `parent ANN must be exactly ${PARENT_ANN_BYTES} bytes`,
      ),
  })
  .loose();

export type JobParent = z.infer<typeof ParentSchema>;

export const JobPayload = z
  .object({
    jobId: Ulid,
    epoch: SafeUint64,
    issuedAt: Timestamp,
    deadline: Timestamp,
    anchor: z.object({ tick: SafeUint64, digest: Bytes32 }).loose(),
    seed: Bytes32,
    parent: ParentSchema,
    task: TaskDescriptor,
    thresholds: z.object({ pool: PositiveDecimal, network: PositiveDecimal }).loose(),
    nonce: z
      .object({
        min: Decimal,
        max: Decimal,
      })
      .loose()
      .refine((value) => BigInt(value.min) <= BigInt(value.max), "nonce min exceeds max"),
    algorithm: z.object({ id: z.literal("bpp9000"), version: z.string().min(1).max(32) }).loose(),
  })
  .loose()
  .refine((value) => value.deadline > value.issuedAt, "deadline must be after issuedAt");

export type JobPayload = z.infer<typeof JobPayload>;

export const JobCancelPayload = z
  .object({
    jobId: Ulid,
    reason: z.enum(["replaced", "expired", "epoch_closed", "draining"]),
    replacementJobId: Ulid.optional(),
  })
  .loose();

export type JobCancelPayload = z.infer<typeof JobCancelPayload>;

export const DifficultyPayload = z
  .object({
    pool: PositiveDecimal,
    network: PositiveDecimal,
    effectiveFrom: Timestamp,
  })
  .loose();

export type DifficultyPayload = z.infer<typeof DifficultyPayload>;

export const SharePayload = z
  .object({
    shareId: Uuid7,
    jobId: Ulid,
    nonce: Decimal,
    solution: Bytes.refine(
      (value) => value.length === 32,
      "bpp9000 solution must be the full 32-byte Qubic nonce",
    ),
    hashrate: z.object({ hashesPerSecond: DecimalFraction }).loose().optional(),
  })
  .loose();

export type SharePayload = z.infer<typeof SharePayload>;

export const VerdictPayload = z
  .object({
    shareId: Uuid7,
    status: z.enum(["accepted", "rejected", "stale"]),
    stage: z.enum(["pool", "provider"]),
    final: z.boolean(),
    duplicate: z.boolean(),
    reasonCode: z.string().min(1).max(64).optional(),
    score: Decimal.optional(),
    credit: Decimal.optional(),
    provider: z
      .object({
        status: z.enum(["accepted", "rejected", "stale"]),
        reference: z.string().max(128).optional(),
      })
      .loose()
      .optional(),
  })
  .loose()
  .refine(
    (value) => value.status === "accepted" || value.reasonCode !== undefined,
    "reasonCode is required for a non-accepted verdict",
  );

export type VerdictPayload = z.infer<typeof VerdictPayload>;

export const HashratePayload = z
  .object({
    sampledAt: Timestamp,
    windowMs: z.number().int().min(1000).max(3600000),
    hashesPerSecond: DecimalFraction,
    devices: z
      .array(z.object({ id: z.string().min(1).max(64), hashesPerSecond: DecimalFraction }).loose())
      .max(16)
      .optional(),
  })
  .loose();

export type HashratePayload = z.infer<typeof HashratePayload>;

export const CreditPayload = z
  .object({
    epoch: SafeUint64,
    acceptedShares: SafeUint64,
    creditedScore: Decimal,
    pendingScore: Decimal,
    unit: z.literal("score"),
  })
  .loose();

export type CreditPayload = z.infer<typeof CreditPayload>;

export const StatsPayload = z
  .object({
    epoch: SafeUint64,
    minersOnline: SafeUint64,
    poolHashrate: DecimalFraction,
    sharesAccepted: SafeUint64,
    sharesRejected: SafeUint64,
    updatedAt: Timestamp,
  })
  .loose();

export type StatsPayload = z.infer<typeof StatsPayload>;

export const PingPayload = z.object({ nonce: Uint64Schema }).loose();
export type PingPayload = z.infer<typeof PingPayload>;

export const PongPayload = z
  .object({ nonce: Uint64Schema, serverTime: Timestamp.optional() })
  .loose();
export type PongPayload = z.infer<typeof PongPayload>;

export const ErrorPayload = z
  .object({
    code: z.string().min(1).max(64),
    message: z.string().min(1).max(512),
    retryable: z.boolean(),
    ref: Ulid.optional(),
    retryAfterMs: z.number().int().min(1).max(3600000).optional(),
    details: z.record(z.string(), z.unknown()).optional(),
  })
  .loose();

export type ErrorPayload = z.infer<typeof ErrorPayload>;

export const ClosePayload = z
  .object({
    code: z.number().int(),
    reason: z.string().min(1).max(256),
    retryable: z.boolean(),
    reconnectAfterMs: z.number().int().min(0).max(3600000).optional(),
  })
  .loose();

export type ClosePayload = z.infer<typeof ClosePayload>;

export const HelloPayload = z
  .object({
    protocolVersion: Semver,
    client: z
      .object({
        name: z.string().regex(/^[a-z0-9][a-z0-9._-]{0,63}$/),
        version: z.string().regex(/^[0-9A-Za-z][0-9A-Za-z.+-]{0,31}$/),
        platform: z.enum(["linux", "macos", "windows", "other"]),
        arch: z.enum(["x86_64", "aarch64", "other"]).optional(),
      })
      .loose(),
    capabilities: z.array(Capability).max(32),
    auth: z
      .object({
        rigToken: z.string().min(1).max(4096).optional(),
        // Fixture-only spelling from the original spec; never sent by the miner.
        bearer: z.string().min(1).max(4096).optional(),
      })
      .loose()
      .refine(
        (value) => value.rigToken !== undefined || value.bearer !== undefined,
        "auth must carry a rig token",
      ),
    accountingMode: z.enum(ACCOUNTING_MODES).optional(),
    resume: z
      .object({ token: z.string().min(1).max(512) })
      .loose()
      .optional(),
  })
  .loose();

export type HelloPayload = z.infer<typeof HelloPayload>;

const AnnNodeSchema = z
  .object({
    id: z.string().min(1).max(128),
    parentId: z.string().min(1).max(128).nullable().optional(),
    depth: z.number().int().min(0).max(64),
    score: Decimal.optional(),
    shift: z.number().int().min(0).max(168).optional(),
    rankingKey: SafeUint64.optional(),
    childCount: z.number().int().min(0).optional(),
    state: z
      .enum(["root", "parent", "current", "visited", "available", "predicted", "stale"])
      .optional(),
    source: z.enum(["provider", "session-cache", "local-advisory"]).optional(),
  })
  .loose();

export const AnnTreePayload = z
  .object({
    rootId: z.string().min(1).max(128).optional(),
    currentId: z.string().min(1).max(128).optional(),
    visited: z.number().int().min(0).optional(),
    total: z.number().int().min(0).optional(),
    partial: z.boolean().optional(),
    nodes: z.array(AnnNodeSchema).max(8000),
  })
  .loose();

export type AnnTreePayload = z.infer<typeof AnnTreePayload>;

export interface MessageBase<T extends GppMessageType, P> {
  type: T;
  envelopeId: string;
  ts: number;
  payload: P;
}

export type GppMessage =
  | MessageBase<"hello", HelloPayload>
  | MessageBase<"welcome", WelcomePayload>
  | MessageBase<"epoch", EpochPayload>
  | MessageBase<"job", JobPayload>
  | MessageBase<"job_cancel", JobCancelPayload>
  | MessageBase<"difficulty", DifficultyPayload>
  | MessageBase<"share", SharePayload>
  | MessageBase<"verdict", VerdictPayload>
  | MessageBase<"hashrate", HashratePayload>
  | MessageBase<"credit", CreditPayload>
  | MessageBase<"stats", StatsPayload>
  | MessageBase<"ping", PingPayload>
  | MessageBase<"pong", PongPayload>
  | MessageBase<"error", ErrorPayload>
  | MessageBase<"close", ClosePayload>;

function parsePayload<T>(schema: z.ZodType<T>, payload: unknown, type: string): T {
  const parsed = schema.safeParse(payload);
  if (!parsed.success) {
    const field = parsed.error.issues[0]?.path.join(".") ?? "payload";
    throw new GppError("protocol.invalid_payload", `invalid ${type} payload at ${field}`, {
      category: "protocol",
      closeCode: type === "welcome" || type === "job" ? 4004 : null,
      detail: { type, field },
    });
  }
  return parsed.data;
}

function decodePayload(type: GppMessageType, payload: unknown): GppMessage["payload"] {
  switch (type) {
    case "hello":
      return parsePayload(HelloPayload, payload, type);
    case "welcome":
      return parsePayload(WelcomePayload, payload, type);
    case "epoch":
      return parsePayload(EpochPayload, payload, type);
    case "job":
      return parsePayload(JobPayload, payload, type);
    case "job_cancel":
      return parsePayload(JobCancelPayload, payload, type);
    case "difficulty":
      return parsePayload(DifficultyPayload, payload, type);
    case "share":
      return parsePayload(SharePayload, payload, type);
    case "verdict":
      return parsePayload(VerdictPayload, payload, type);
    case "hashrate":
      return parsePayload(HashratePayload, payload, type);
    case "credit":
      return parsePayload(CreditPayload, payload, type);
    case "stats":
      return parsePayload(StatsPayload, payload, type);
    case "ping":
      return parsePayload(PingPayload, payload, type);
    case "pong":
      return parsePayload(PongPayload, payload, type);
    case "error":
      return parsePayload(ErrorPayload, payload, type);
    case "close":
      return parsePayload(ClosePayload, payload, type);
  }
}

export function decodeMessage(
  bytes: Uint8Array,
  limits: MessagePackLimits = DEFAULT_LIMITS,
): GppMessage {
  const value = decodeMessagePack(bytes, limits);
  if (typeof value === "object" && value !== null && "v" in value) {
    const version = (value as { v?: unknown }).v;
    if (version !== 1 && version !== 1n) {
      throw new GppError("protocol.version", "unsupported GPP/1 envelope major", {
        category: "protocol",
        closeCode: 4003,
        detail: { version: String(version) },
      });
    }
  }
  const envelope = EnvelopeSchema.safeParse(value);
  if (!envelope.success) {
    const field = envelope.error.issues[0]?.path.join(".") ?? "envelope";
    throw new GppError("protocol.violation", `invalid GPP/1 envelope at ${field}`, {
      category: "protocol",
      closeCode: 4004,
      detail: { field },
    });
  }
  const message = envelope.data;
  if (messageTypeSet[message.type] !== true) {
    throw new GppError("protocol.unknown_type", `unknown GPP/1 type ${message.type}`, {
      category: "protocol",
      retryable: false,
    });
  }
  const type = message.type as GppMessageType;
  const payload = decodePayload(type, message.payload);
  return {
    type,
    envelopeId: message.id,
    ts: message.ts,
    payload,
  } as GppMessage;
}

export interface OutboundEnvelope {
  v: 1;
  type: GppMessageType;
  id: string;
  ts: number;
  payload: Record<string, unknown>;
}

export interface EncodeOptions {
  id?: string;
  ts?: number;
}

export function encodeEnvelope(
  type: GppMessageType,
  payload: Record<string, unknown>,
  options: EncodeOptions = {},
): Uint8Array {
  const envelope: OutboundEnvelope = {
    v: 1,
    type,
    id: options.id ?? makeUlid(),
    ts: options.ts ?? Date.now(),
    payload,
  };
  return encodeMessagePack(envelope);
}

export function encodeShare(payload: SharePayload, options: EncodeOptions = {}): Uint8Array {
  return encodeEnvelope(
    "share",
    {
      shareId: payload.shareId,
      jobId: payload.jobId,
      nonce: payload.nonce,
      solution: payload.solution,
      ...(payload.hashrate === undefined ? {} : { hashrate: payload.hashrate }),
    },
    options,
  );
}

export function parsePublicKeyExtension(value: unknown): Uint8Array | null {
  if (typeof value !== "object" || value === null) return null;
  const record = value as Record<string, unknown>;
  const direct = record.publicKey;
  if (direct instanceof Uint8Array && direct.length === 32) return direct;
  const identity = record.identity;
  if (typeof identity === "object" && identity !== null) {
    const nested = (identity as Record<string, unknown>).publicKey;
    if (nested instanceof Uint8Array && nested.length === 32) return nested;
  }
  return null;
}

export function parseTreeExtension(value: unknown): AnnTreePayload | null {
  if (value === undefined) return null;
  const parsed = AnnTreePayload.safeParse(value);
  return parsed.success ? parsed.data : null;
}

export function parseShiftLimitExtension(value: unknown): number | null {
  if (typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 168) {
    return value;
  }
  if (typeof value === "bigint" && value >= 0n && value <= 168n) return Number(value);
  return null;
}

export { Bytes32, Decimal, DecimalFraction, Ulid, Uuid7 };
