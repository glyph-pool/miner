import { Unpackr } from "msgpackr";
import { GppError } from "./errors";

export interface MessagePackLimits {
  maxBytes: number;
  maxDepth: number;
  maxMapEntries: number;
  maxArrayEntries: number;
}

export const DEFAULT_LIMITS: MessagePackLimits = {
  maxBytes: 262_144,
  maxDepth: 8,
  maxMapEntries: 64,
  maxArrayEntries: 4096,
};

const decoder = new Unpackr({
  useRecords: false,
  useBigIntExtension: false,
  int64AsType: "bigint",
  mapsAsObjects: true,
  copyBuffers: true,
});
const utf8 = new TextDecoder("utf-8", { fatal: true });

const encoder = new TextEncoder();

class ByteWriter {
  private buffer = new Uint8Array(256);
  private length = 0;

  private ensure(extra: number): void {
    if (this.length + extra <= this.buffer.length) return;
    let size = this.buffer.length * 2;
    while (size < this.length + extra) size *= 2;
    const next = new Uint8Array(size);
    next.set(this.buffer.subarray(0, this.length));
    this.buffer = next;
  }

  push(byte: number): void {
    this.ensure(1);
    this.buffer[this.length] = byte;
    this.length += 1;
  }

  bytes(value: Uint8Array): void {
    this.ensure(value.length);
    this.buffer.set(value, this.length);
    this.length += value.length;
  }

  uint16(value: number): void {
    this.ensure(2);
    this.buffer[this.length] = (value >>> 8) & 0xff;
    this.buffer[this.length + 1] = value & 0xff;
    this.length += 2;
  }

  uint32(value: number): void {
    this.ensure(4);
    this.buffer[this.length] = (value >>> 24) & 0xff;
    this.buffer[this.length + 1] = (value >>> 16) & 0xff;
    this.buffer[this.length + 2] = (value >>> 8) & 0xff;
    this.buffer[this.length + 3] = value & 0xff;
    this.length += 4;
  }

  uint64(value: bigint): void {
    this.ensure(8);
    for (let index = 7; index >= 0; index -= 1) {
      this.buffer[this.length + index] = Number(value & 0xffn);
      value >>= 8n;
    }
    this.length += 8;
  }

  finish(): Uint8Array {
    return this.buffer.slice(0, this.length);
  }
}

function integerBytes(value: bigint, out: ByteWriter): void {
  if (value < 0n) {
    throw new GppError("protocol.encode", "negative integers are not allowed on the GPP/1 wire");
  }
  if (value <= 0x7fn) {
    out.push(Number(value));
  } else if (value <= 0xffn) {
    out.push(0xcc);
    out.push(Number(value));
  } else if (value <= 0xffffn) {
    out.push(0xcd);
    out.uint16(Number(value));
  } else if (value <= 0xffff_ffffn) {
    out.push(0xce);
    out.uint32(Number(value));
  } else if (value <= 0xffff_ffff_ffff_ffffn) {
    out.push(0xcf);
    out.uint64(value);
  } else {
    throw new GppError("protocol.encode", "integer exceeds uint64");
  }
}

function stringBytes(value: string, out: ByteWriter): void {
  const encoded = encoder.encode(value);
  const length = encoded.length;
  if (length <= 31) {
    out.push(0xa0 | length);
  } else if (length <= 0xff) {
    out.push(0xd9);
    out.push(length);
  } else if (length <= 0xffff) {
    out.push(0xda);
    out.uint16(length);
  } else if (length <= 0xffff_ffff) {
    out.push(0xdb);
    out.uint32(length);
  } else {
    throw new GppError("protocol.encode", "string is too large for MessagePack");
  }
  out.bytes(encoded);
}

function binaryBytes(value: Uint8Array, out: ByteWriter): void {
  const length = value.length;
  if (length <= 0xff) {
    out.push(0xc4);
    out.push(length);
  } else if (length <= 0xffff) {
    out.push(0xc5);
    out.uint16(length);
  } else if (length <= 0xffff_ffff) {
    out.push(0xc6);
    out.uint32(length);
  } else {
    throw new GppError("protocol.encode", "binary value is too large for MessagePack");
  }
  out.bytes(value);
}

function compareKeys(left: string, right: string): number {
  return Buffer.compare(Buffer.from(left, "utf8"), Buffer.from(right, "utf8"));
}

export function mapEntries(value: unknown): Array<[string, unknown]> | null {
  if (value instanceof Map) {
    const entries: Array<[string, unknown]> = [];
    for (const [key, item] of value) {
      if (typeof key !== "string") {
        throw new GppError("protocol.encode", "map keys must be strings");
      }
      entries.push([key, item]);
    }
    return entries;
  }
  if (
    typeof value === "object" &&
    value !== null &&
    !Array.isArray(value) &&
    !(value instanceof Uint8Array)
  ) {
    return Object.entries(value);
  }
  return null;
}

function encodedInteger(value: number | bigint): bigint {
  if (typeof value === "bigint") return value;
  if (!Number.isInteger(value)) {
    throw new GppError("protocol.encode", "floating-point values are not allowed");
  }
  if (!Number.isSafeInteger(value)) {
    throw new GppError("protocol.encode", "integer is not a safe JS number; pass a bigint");
  }
  return BigInt(value);
}

/**
 * Canonical GPP/1 MessagePack: shortest integer widths, string keys sorted by
 * UTF-8 bytes, `bin` for bytes, no ext, no floats, no nil for omitted fields.
 */
export function encodeMessagePack(value: unknown): Uint8Array {
  const out = new ByteWriter();
  writeValue(value, out);
  return out.finish();
}

function writeValue(value: unknown, out: ByteWriter): void {
  if (value === null) {
    out.push(0xc0);
    return;
  }
  if (value === undefined) {
    throw new GppError("protocol.encode", "undefined is not representable; omit absent fields");
  }
  if (typeof value === "boolean") {
    out.push(value ? 0xc3 : 0xc2);
    return;
  }
  if (typeof value === "string") {
    stringBytes(value, out);
    return;
  }
  if (typeof value === "number" || typeof value === "bigint") {
    integerBytes(encodedInteger(value), out);
    return;
  }
  if (value instanceof Uint8Array) {
    binaryBytes(value, out);
    return;
  }
  if (Array.isArray(value)) {
    const length = value.length;
    if (length <= 15) {
      out.push(0x90 | length);
    } else if (length <= 0xffff) {
      out.push(0xdc);
      out.uint16(length);
    } else if (length <= 0xffff_ffff) {
      out.push(0xdd);
      out.uint32(length);
    } else {
      throw new GppError("protocol.encode", "array is too large for MessagePack");
    }
    for (const item of value) writeValue(item, out);
    return;
  }

  const entries = mapEntries(value);
  if (entries !== null) {
    const present = entries.filter(([, item]) => item !== undefined);
    present.sort((left, right) => compareKeys(left[0], right[0]));
    const length = present.length;
    if (length <= 15) {
      out.push(0x80 | length);
    } else if (length <= 0xffff) {
      out.push(0xde);
      out.uint16(length);
    } else if (length <= 0xffff_ffff) {
      out.push(0xdf);
      out.uint32(length);
    } else {
      throw new GppError("protocol.encode", "map is too large for MessagePack");
    }
    for (const [key, item] of present) {
      stringBytes(key, out);
      writeValue(item, out);
    }
    return;
  }

  throw new GppError("protocol.encode", `cannot encode value of type ${typeof value}`);
}

interface ScanState {
  readonly bytes: Uint8Array;
  readonly limits: MessagePackLimits;
  offset: number;
}

function fail(message: string): never {
  throw new GppError("protocol.decode", message, { category: "protocol" });
}

function need(state: ScanState, count: number): void {
  if (state.offset + count > state.bytes.length) fail("truncated MessagePack value");
}

function readUint(state: ScanState, size: number): number {
  need(state, size);
  let value = 0;
  for (let index = 0; index < size; index += 1) {
    value = value * 256 + (state.bytes[state.offset + index] ?? 0);
  }
  state.offset += size;
  return value;
}

function readString(state: ScanState, length: number): string {
  need(state, length);
  const slice = state.bytes.subarray(state.offset, state.offset + length);
  state.offset += length;
  try {
    return utf8.decode(slice);
  } catch {
    fail("invalid UTF-8 string in MessagePack value");
  }
}

function skipBytes(state: ScanState, length: number): void {
  need(state, length);
  state.offset += length;
}

function skipValue(state: ScanState, depth: number): void {
  if (depth > state.limits.maxDepth) fail("MessagePack nesting exceeds the allowed depth");
  need(state, 1);
  const prefix = state.bytes[state.offset] ?? 0;
  state.offset += 1;

  if (prefix <= 0x7f) return;
  if (prefix >= 0xe0) fail("negative integers are not valid GPP/1 values");
  if (prefix >= 0x80 && prefix <= 0x8f) {
    scanMap(state, depth, prefix & 0x0f);
    return;
  }
  if (prefix >= 0x90 && prefix <= 0x9f) {
    scanArray(state, depth, prefix & 0x0f);
    return;
  }
  if (prefix >= 0xa0 && prefix <= 0xbf) {
    readString(state, prefix & 0x1f);
    return;
  }

  switch (prefix) {
    case 0xc0:
    case 0xc2:
    case 0xc3:
      return;
    case 0xc1:
      fail("reserved MessagePack prefix 0xc1");
      return;
    case 0xc4:
      skipBytes(state, readUint(state, 1));
      return;
    case 0xc5:
      skipBytes(state, readUint(state, 2));
      return;
    case 0xc6:
      skipBytes(state, readUint(state, 4));
      return;
    case 0xc7:
    case 0xc8:
    case 0xc9:
    case 0xd4:
    case 0xd5:
    case 0xd6:
    case 0xd7:
    case 0xd8:
      fail("MessagePack extension types are not allowed");
      return;
    case 0xca:
    case 0xcb:
      fail("floating-point values are not allowed");
      return;
    case 0xcc:
    case 0xd0:
      readUint(state, 1);
      return;
    case 0xcd:
    case 0xd1:
      readUint(state, 2);
      return;
    case 0xce:
    case 0xd2:
      readUint(state, 4);
      return;
    case 0xcf:
    case 0xd3:
      readUint(state, 8);
      return;
    case 0xd9:
      readString(state, readUint(state, 1));
      return;
    case 0xda:
      readString(state, readUint(state, 2));
      return;
    case 0xdb:
      readString(state, readUint(state, 4));
      return;
    case 0xdc:
      scanArray(state, depth, readUint(state, 2));
      return;
    case 0xdd:
      scanArray(state, depth, readUint(state, 4));
      return;
    case 0xde:
      scanMap(state, depth, readUint(state, 2));
      return;
    case 0xdf:
      scanMap(state, depth, readUint(state, 4));
      return;
    default:
      fail(`unsupported MessagePack prefix 0x${prefix.toString(16)}`);
  }
}

function scanArray(state: ScanState, depth: number, count: number): void {
  if (count > state.limits.maxArrayEntries) fail("MessagePack array exceeds the allowed length");
  for (let index = 0; index < count; index += 1) skipValue(state, depth + 1);
}

function scanMap(state: ScanState, depth: number, count: number): void {
  if (count > state.limits.maxMapEntries) fail("MessagePack map exceeds the allowed length");
  const seen = new Set<string>();
  for (let index = 0; index < count; index += 1) {
    need(state, 1);
    const prefix = state.bytes[state.offset] ?? 0;
    let keyLength: number;
    if (prefix >= 0xa0 && prefix <= 0xbf) {
      keyLength = prefix & 0x1f;
      state.offset += 1;
    } else if (prefix === 0xd9) {
      state.offset += 1;
      keyLength = readUint(state, 1);
    } else if (prefix === 0xda) {
      state.offset += 1;
      keyLength = readUint(state, 2);
    } else if (prefix === 0xdb) {
      state.offset += 1;
      keyLength = readUint(state, 4);
    } else {
      fail("MessagePack map keys must be strings");
    }
    const key = readString(state, keyLength);
    if (seen.has(key)) fail(`duplicate MessagePack map key: ${key}`);
    seen.add(key);
    skipValue(state, depth + 1);
  }
}

export function scanMessagePack(
  bytes: Uint8Array,
  limits: MessagePackLimits = DEFAULT_LIMITS,
): void {
  if (bytes.length === 0) fail("empty MessagePack frame");
  if (bytes.length > limits.maxBytes) {
    throw new GppError("transport.frame_too_large", "MessagePack frame exceeds the limit", {
      category: "transport",
      closeCode: 1009,
    });
  }
  const state: ScanState = { bytes, limits, offset: 0 };
  skipValue(state, 0);
  if (state.offset !== bytes.length) fail("trailing bytes after MessagePack value");
}

/**
 * Strict decode of one MessagePack value. The structural scan enforces the
 * GPP/1 profile before `msgpackr` sees the bytes; the decoder never becomes the
 * schema validator.
 */
export function decodeMessagePack(
  bytes: Uint8Array,
  limits: MessagePackLimits = DEFAULT_LIMITS,
): unknown {
  scanMessagePack(bytes, limits);
  try {
    return decoder.decode(bytes);
  } catch (error) {
    throw new GppError("protocol.decode", "cannot decode MessagePack frame", {
      category: "protocol",
      cause: error,
    });
  }
}
