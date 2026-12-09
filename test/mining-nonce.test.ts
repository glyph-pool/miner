import { describe, expect, it } from "vitest";
import {
  generateNonce,
  NONCE_ALGORITHM_BPP9000,
  NONCE_K_MAX,
  NONCE_MODE_WIRING,
  nextNumericNonce,
} from "../src/lib/mining/nonce";

describe("bpp9000 nonce generation", () => {
  it("sets algorithm, wiring mode, L, and K in the constrained bytes", () => {
    const attempt = generateNonce(12n, {
      randomBytes: (length) => new Uint8Array(length).fill(0xaa),
      randomInt: () => 0,
    });
    expect(attempt.bytes.length).toBe(32);
    expect(attempt.numericDecimal).toBe("12");
    expect(attempt.bytes[0]).toBe(NONCE_ALGORITHM_BPP9000);
    expect(attempt.bytes[1]).toBe((NONCE_MODE_WIRING << 4) | 1);
    expect(attempt.bytes[2]).toBe(0);
    expect(attempt.bytes[3]).toBe(0xaa);
    expect(attempt.l).toBe(1);
    expect(attempt.k).toBe(0);
  });

  it("bounds K to 0..255 and L to 1..10 even with an adversarial entropy source", () => {
    const high = generateNonce(1n, {
      randomBytes: (length) => new Uint8Array(length),
      randomInt: () => Number.MAX_SAFE_INTEGER,
    });
    expect(high.k).toBe(NONCE_K_MAX);
    expect(high.l).toBe(10);
    const negative = generateNonce(1n, {
      randomBytes: (length) => new Uint8Array(length),
      randomInt: () => -100,
    });
    expect(negative.k).toBe(0);
    expect(negative.l).toBe(1);
  });

  it("advances the numeric nonce and stops at the inclusive maximum", () => {
    expect(nextNumericNonce(4n, 0n, 5n)).toBe(5n);
    expect(nextNumericNonce(5n, 0n, 5n)).toBeNull();
    expect(nextNumericNonce(0n, 0n, 0n)).toBeNull();
  });
});
