const CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

function randomBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  crypto.getRandomValues(bytes);
  return bytes;
}

function encodeCrockford(bytes: Uint8Array, characters: number): string {
  let value = 0n;
  for (const byte of bytes) value = (value << 8n) | BigInt(byte);
  let out = "";
  for (let index = 0; index < characters; index += 1) {
    out = CROCKFORD.charAt(Number(value & 31n)) + out;
    value >>= 5n;
  }
  return out;
}

/** 26-character Crockford base32 ULID: 48-bit timestamp, 80 bits of randomness. */
export function ulid(now: number = Date.now(), random: Uint8Array = randomBytes(10)): string {
  if (random.length !== 10) throw new RangeError("ULID randomness must be 10 bytes");
  const time = Buffer.alloc(6);
  time.writeUIntBE(Math.max(0, Math.trunc(now)), 0, 6);
  const bytes = new Uint8Array(16);
  bytes.set(time, 0);
  bytes.set(random, 6);
  return encodeCrockford(bytes, 26);
}

/** Canonical lowercase UUIDv7. */
export function uuidv7(now: number = Date.now(), random: Uint8Array = randomBytes(10)): string {
  if (random.length !== 10) throw new RangeError("UUIDv7 randomness must be 10 bytes");
  const bytes = new Uint8Array(16);
  const time = BigInt(Math.max(0, Math.trunc(now)));
  bytes[0] = Number((time >> 40n) & 0xffn);
  bytes[1] = Number((time >> 32n) & 0xffn);
  bytes[2] = Number((time >> 24n) & 0xffn);
  bytes[3] = Number((time >> 16n) & 0xffn);
  bytes[4] = Number((time >> 8n) & 0xffn);
  bytes[5] = Number(time & 0xffn);
  bytes[6] = 0x70 | ((random[0] ?? 0) & 0x0f);
  bytes[7] = random[1] ?? 0;
  bytes[8] = 0x80 | ((random[2] ?? 0) & 0x3f);
  bytes.set(random.subarray(3, 10), 9);
  const hex = Buffer.from(bytes).toString("hex");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export const ULID_PATTERN = /^[0-9A-HJKMNP-TV-Z]{26}$/;
export const UUIDV7_PATTERN =
  /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
export const DECIMAL_PATTERN = /^(0|[1-9][0-9]{0,77})$/;
export const DECIMAL_FRACTION_PATTERN = /^(0|[1-9][0-9]{0,77})(\.[0-9]{1,6})?$/;
