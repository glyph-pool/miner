import { createHash } from "node:crypto";
import { UpdateError } from "./errors";

export function sha256Hex(data: Uint8Array): string {
  return createHash("sha256").update(data).digest("hex");
}

export function checksumMatches(data: Uint8Array, expected: string): boolean {
  return sha256Hex(data) === expected.toLowerCase();
}

export function verifyChecksum(data: Uint8Array, expected: string): void {
  const actual = sha256Hex(data);
  if (actual !== expected.toLowerCase()) {
    throw new UpdateError(
      "update.checksum_mismatch",
      `SHA-256 mismatch: expected ${expected.toLowerCase()}, got ${actual}`,
    );
  }
}
