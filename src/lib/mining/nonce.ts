export const NONCE_ALGORITHM_BPP9000 = 1;
export const NONCE_MODE_WIRING = 2;
export const NONCE_L_MIN = 1;
export const NONCE_L_MAX = 10;
export const NONCE_K_MIN = 0;
export const NONCE_K_MAX = 255;

export interface NonceAttempt {
  numeric: bigint;
  numericDecimal: string;
  bytes: Uint8Array;
  k: number;
  l: number;
}

export interface NonceOptions {
  randomBytes?: (length: number) => Uint8Array;
  randomInt?: (maxExclusive: number) => number;
}

function secureBytes(length: number): Uint8Array {
  const bytes = new Uint8Array(length);
  crypto.getRandomValues(bytes);
  return bytes;
}

function secureInt(maxExclusive: number): number {
  if (maxExclusive <= 0) return 0;
  const limit = Math.floor(0x1_0000_0000 / maxExclusive) * maxExclusive;
  const buffer = new Uint32Array(1);
  while (true) {
    crypto.getRandomValues(buffer);
    const value = buffer[0] ?? 0;
    if (value < limit) return value % maxExclusive;
  }
}

/**
 * Canonical bpp9000 ant-mode nonce. Only the first three bytes are constrained:
 * algorithm 1, wiring mode 2 with L changes per step, and mutation count K.
 * Bytes 3..31 are free entropy. K is 0..255 and L is 1..10.
 */
export function generateNonce(numeric: bigint, options: NonceOptions = {}): NonceAttempt {
  const bytes = (options.randomBytes ?? secureBytes)(32);
  if (bytes.length !== 32) throw new RangeError("nonce must be 32 bytes");
  const randomInt = options.randomInt ?? secureInt;
  const k = Math.min(NONCE_K_MAX, Math.max(NONCE_K_MIN, randomInt(NONCE_K_MAX + 1)));
  const l = Math.min(NONCE_L_MAX, Math.max(NONCE_L_MIN, randomInt(NONCE_L_MAX) + NONCE_L_MIN));
  bytes[0] = NONCE_ALGORITHM_BPP9000;
  bytes[1] = (NONCE_MODE_WIRING << 4) | l;
  bytes[2] = k;
  return {
    numeric,
    numericDecimal: numeric.toString(10),
    bytes,
    k,
    l,
  };
}

/** Returns null when the inclusive numeric range is exhausted. */
export function nextNumericNonce(current: bigint, min: bigint, max: bigint): bigint | null {
  const next = current + 1n;
  if (next < min || next > max) return null;
  return next;
}
