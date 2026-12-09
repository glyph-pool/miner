import { decodeMessagePack } from "./codec";
import { GppError } from "./errors";

export interface DecodedTaskArtifact {
  targets: Uint8Array;
  shiftLimit: number;
  /** Epoch mining seed (provider `spectrumDigest`) for the scorer context. */
  miningSeed: Uint8Array | null;
  publicKey: Uint8Array | null;
  epoch: number | null;
  source: "json" | "msgpack" | "raw";
}

export const TASK_WINDOW_WIDTH = 8760;
const MAX_TARGET_LENGTH = 65536;
const MAX_SHIFT_LIMIT = 168;
const BASE64_PATTERN = /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/;

function invalid(message: string): never {
  throw new GppError("artifact.invalid", message, { category: "artifact" });
}

function decodeBase64(value: string, field: string): Uint8Array {
  const compact = value.replaceAll(/\s+/g, "");
  if (compact.length === 0 || !BASE64_PATTERN.test(compact)) {
    invalid(`${field} is not canonical base64`);
  }
  const bytes = Buffer.from(compact, "base64");
  if (bytes.toString("base64") !== compact) invalid(`${field} is not canonical base64`);
  return new Uint8Array(bytes);
}

function tritString(value: string): Uint8Array | null {
  if (value.length < TASK_WINDOW_WIDTH) return null;
  const out = new Uint8Array(value.length);
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code < 0x30 || code > 0x32) return null;
    out[index] = code - 0x30;
  }
  return out;
}

function targetsFrom(value: unknown, field: string): Uint8Array {
  if (value instanceof Uint8Array) return value;
  if (Array.isArray(value)) {
    const out = new Uint8Array(value.length);
    for (let index = 0; index < value.length; index += 1) {
      const trit = value[index];
      if (trit !== 0 && trit !== 1 && trit !== 2) {
        invalid(`${field}[${index}] is not a trit`);
      }
      out[index] = trit;
    }
    return out;
  }
  if (typeof value === "string") {
    const asTrits = tritString(value);
    if (asTrits !== null) return asTrits;
    return decodeBase64(value, field);
  }
  invalid(`${field} must be bin, a trit string, base64, or an array of trits`);
}

function numberOrNull(value: unknown, field: string): number | null {
  if (value === undefined || value === null) return null;
  if (typeof value === "bigint" && value >= 0n && value <= BigInt(Number.MAX_SAFE_INTEGER)) {
    return Number(value);
  }
  if (typeof value === "number" && Number.isSafeInteger(value) && value >= 0) return value;
  invalid(`${field} must be an unsigned integer`);
}

function bytes32From(value: unknown, field: string): Uint8Array | null {
  if (value === undefined || value === null) return null;
  let bytes: Uint8Array;
  if (value instanceof Uint8Array) {
    bytes = value;
  } else if (typeof value === "string") {
    bytes = /^[0-9a-fA-F]{64}$/.test(value)
      ? new Uint8Array(Buffer.from(value, "hex"))
      : decodeBase64(value, field);
  } else {
    invalid(`${field} must be bin(32), 64-hex, or base64`);
  }
  if (bytes.length !== 32) invalid(`${field} must be exactly 32 bytes`);
  return bytes;
}

function recordOf(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || value instanceof Uint8Array) {
    invalid("task artifact must be a map or raw target bytes");
  }
  if (value instanceof Map) {
    const record: Record<string, unknown> = {};
    for (const [key, item] of value) {
      if (typeof key !== "string") invalid("task artifact map keys must be strings");
      record[key] = item;
    }
    return record;
  }
  return value as Record<string, unknown>;
}

function finish(
  targets: Uint8Array,
  shiftLimitValue: number | null,
  publicKey: Uint8Array | null,
  miningSeed: Uint8Array | null,
  epoch: number | null,
  source: DecodedTaskArtifact["source"],
): DecodedTaskArtifact {
  if (targets.length < TASK_WINDOW_WIDTH) {
    invalid(`targets length ${targets.length} is below the ${TASK_WINDOW_WIDTH}-trit window`);
  }
  if (targets.length > MAX_TARGET_LENGTH) invalid("targets exceed the length cap");
  for (let index = 0; index < targets.length; index += 1) {
    const trit = targets[index];
    if (trit !== 0 && trit !== 1 && trit !== 2) {
      invalid(`targets[${index}] is not a trit`);
    }
  }
  const derived = targets.length > TASK_WINDOW_WIDTH ? targets.length - TASK_WINDOW_WIDTH : 0;
  const shiftLimit = shiftLimitValue ?? derived;
  if (shiftLimit > MAX_SHIFT_LIMIT) {
    invalid(`shiftLimit ${shiftLimit} exceeds the scoring cap ${MAX_SHIFT_LIMIT}`);
  }
  return { targets, shiftLimit, miningSeed, publicKey, epoch, source };
}

function decodeRecord(
  record: Record<string, unknown>,
  source: "json" | "msgpack",
): DecodedTaskArtifact {
  const targets = targetsFrom(record.targets ?? record.target, "targets");
  const shiftLimit = numberOrNull(record.shiftLimit ?? record.shift_limit, "shiftLimit");
  if (shiftLimit !== null && shiftLimit > MAX_SHIFT_LIMIT) {
    invalid(`shiftLimit ${shiftLimit} exceeds the scoring cap ${MAX_SHIFT_LIMIT}`);
  }
  const identity = record.identity;
  const nested =
    typeof identity === "object" && identity !== null && !(identity instanceof Uint8Array)
      ? (identity as Record<string, unknown>)
      : {};
  const context = record.context;
  const nestedContext =
    typeof context === "object" && context !== null && !(context instanceof Uint8Array)
      ? (context as Record<string, unknown>)
      : {};
  const publicKey = bytes32From(
    record.publicKey ?? record.public_key ?? nested.publicKey,
    "publicKey",
  );
  const miningSeed = bytes32From(
    record.spectrumDigest ??
      record.spectrum_digest ??
      record.miningSeed ??
      record.mining_seed ??
      nestedContext.spectrumDigest ??
      nestedContext.miningSeed,
    "spectrumDigest",
  );
  const epoch = numberOrNull(record.epoch, "epoch");
  return finish(targets, shiftLimit, publicKey, miningSeed, epoch, source);
}

function looksLikeJson(bytes: Uint8Array): boolean {
  for (const byte of bytes) {
    if (byte === 0x20 || byte === 0x09 || byte === 0x0a || byte === 0x0d) continue;
    return byte === 0x7b;
  }
  return false;
}

function looksLikeMessagePackMap(bytes: Uint8Array): boolean {
  const prefix = bytes[0];
  return (
    prefix !== undefined &&
    ((prefix >= 0x80 && prefix <= 0x8f) || prefix === 0xde || prefix === 0xdf)
  );
}

function asciiTrits(bytes: Uint8Array): Uint8Array | null {
  if (bytes.length < TASK_WINDOW_WIDTH) return null;
  const out = new Uint8Array(bytes.length);
  for (let index = 0; index < bytes.length; index += 1) {
    const byte = bytes[index] ?? 0;
    if (byte < 0x30 || byte > 0x32) return null;
    out[index] = byte - 0x30;
  }
  return out;
}

/**
 * Task artifacts are content-addressed bundles published by the pool. The
 * canonical bundle is a JSON or MessagePack map with `targets` (bin, trit
 * string, base64, or trit array), `shiftLimit`, and an optional identity
 * `publicKey`. Raw target bytes are accepted only when every byte is a trit or
 * ASCII 0..2; the extra length above the 8760-trit frame is then the shift
 * limit, which is exactly the provider's 8766/6 shape.
 */
export function decodeTaskArtifact(bytes: Uint8Array): DecodedTaskArtifact {
  if (bytes.length === 0) invalid("task artifact is empty");
  if (looksLikeJson(bytes)) {
    let parsed: unknown;
    try {
      parsed = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
    } catch (error) {
      throw new GppError("artifact.invalid", "task artifact JSON is malformed", {
        category: "artifact",
        cause: error,
      });
    }
    return decodeRecord(recordOf(parsed), "json");
  }
  if (looksLikeMessagePackMap(bytes)) {
    let parsed: unknown;
    try {
      parsed = decodeMessagePack(bytes, {
        maxBytes: bytes.length,
        maxDepth: 8,
        maxMapEntries: 64,
        maxArrayEntries: 8192,
      });
    } catch (error) {
      throw new GppError("artifact.invalid", "task artifact MessagePack is malformed", {
        category: "artifact",
        cause: error,
      });
    }
    return decodeRecord(recordOf(parsed), "msgpack");
  }
  const ascii = asciiTrits(bytes);
  if (ascii !== null) return finish(ascii, null, null, null, null, "raw");
  return finish(bytes, null, null, null, null, "raw");
}
