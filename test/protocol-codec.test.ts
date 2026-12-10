import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { decodeMessagePack, encodeMessagePack } from "../src/lib/protocol/codec";
import { GppError } from "../src/lib/protocol/errors";
import { ulid } from "../src/lib/protocol/ids";
import {
  decodeMessage,
  encodeEnvelope,
  type GppMessage,
  JobPayload,
  MAX_FRAME_BYTES,
} from "../src/lib/protocol/messages";

const FIXTURES =
  process.env.PROTOCOL_FIXTURES ?? join(import.meta.dirname, "../../protocol/fixtures");

function fixtureMessage(file: string, index = 0): { message: GppMessage; hex: string } {
  const fixture = JSON.parse(readFileSync(join(FIXTURES, `${file}.json`), "utf8")) as {
    messages: Array<{ msgpack?: { hex?: string } }>;
  };
  const entry = fixture.messages[index];
  if (entry?.msgpack?.hex === undefined)
    throw new Error(`fixture ${file}[${index}] has no msgpack`);
  return {
    message: decodeMessage(Uint8Array.from(Buffer.from(entry.msgpack.hex, "hex"))),
    hex: entry.msgpack.hex,
  };
}

describe("GPP/1 MessagePack codec", () => {
  it("decodes and re-encodes every canonical fixture byte-for-byte", () => {
    const files = [
      "handshake-hello",
      "handshake-welcome",
      "epoch",
      "job",
      "job-cancel",
      "difficulty",
      "share-verdict",
      "duplicate",
      "stale-job",
      "credit",
      "stats",
      "hashrate",
      "ping",
      "pong",
      "error",
      "close",
    ];
    for (const file of files) {
      const fixture = JSON.parse(readFileSync(join(FIXTURES, `${file}.json`), "utf8")) as {
        messages: Array<{ msgpack?: { hex?: string } }>;
      };
      for (let index = 0; index < fixture.messages.length; index += 1) {
        const entry = fixture.messages[index];
        if (entry?.msgpack?.hex === undefined) continue;
        const bytes = Uint8Array.from(Buffer.from(entry.msgpack.hex, "hex"));
        const message = decodeMessage(bytes);
        const encoded = encodeEnvelope(message.type, message.payload as Record<string, unknown>, {
          id: message.envelopeId,
          ts: message.ts,
        });
        expect(Buffer.from(encoded).toString("hex"), `${file}[${index}]`).toBe(entry.msgpack.hex);
      }
    }
  });

  it("rejects floats, extension types, duplicate keys, trailing bytes, and negatives", () => {
    const cases = [
      // {x: 1.5} as a map
      Uint8Array.from([0x81, 0xa1, 0x78, 0xcb, 0x3f, 0xf8, 0, 0, 0, 0, 0, 0]),
      // {x: ext(0, [])}
      Uint8Array.from([0x81, 0xa1, 0x78, 0xd4, 0x00, 0x00]),
      // duplicate x keys
      Uint8Array.from([0x82, 0xa1, 0x78, 0x01, 0xa1, 0x78, 0x02]),
      // negative fixint
      Uint8Array.from([0x81, 0xa1, 0x78, 0xff]),
    ];
    for (const bytes of cases) {
      expect(() => decodeMessagePack(bytes)).toThrowError(GppError);
    }
    const valid = encodeMessagePack({ ok: true });
    expect(() => decodeMessagePack(Uint8Array.from([...valid, 0x00]))).toThrowError(/trailing/);
  });

  it("enforces the frame limit before decoding", () => {
    const oversized = new Uint8Array(MAX_FRAME_BYTES + 1);
    oversized[0] = 0xc0;
    expect(() => decodeMessagePack(oversized)).toThrowError(/exceeds the limit/);
  });

  it("keeps uint64 values exact and encodes them as uint64", () => {
    const bytes = encodeMessagePack({ nonce: 0xffff_ffff_ffff_ffffn });
    expect(bytes).toContain(0xcf);
    const decoded = decodeMessagePack(bytes) as { nonce: bigint };
    expect(decoded.nonce).toBe(0xffff_ffff_ffff_ffffn);
  });

  it("encodes the live rig-token hello without a bearer field", () => {
    const bytes = encodeEnvelope("hello", {
      protocolVersion: "1.0.0",
      client: { name: "glyph-tui", version: "0.1.0", platform: "linux", arch: "x86_64" },
      capabilities: ["gpp/resume-1"],
      auth: { rigToken: "gpr_test_token" },
    });
    const message = decodeMessage(bytes);
    if (message.type !== "hello") throw new Error("expected hello");
    expect(message.payload.auth.rigToken).toBe("gpr_test_token");
    expect(message.payload.auth.bearer).toBeUndefined();
  });

  it("surfaces unknown message types without guessing semantics", () => {
    const bytes = encodeMessagePack({
      v: 1,
      type: "future_message",
      id: ulid(),
      ts: Date.now(),
      payload: {},
    });
    try {
      decodeMessage(bytes);
      throw new Error("expected an unknown type error");
    } catch (error) {
      expect(error).toBeInstanceOf(GppError);
      expect((error as GppError).code).toBe("protocol.unknown_type");
    }
  });

  it("rejects unsupported envelope versions with the version close code", () => {
    const bytes = encodeMessagePack({
      v: 2,
      type: "epoch",
      id: ulid(),
      ts: Date.now(),
      payload: {},
    });
    try {
      decodeMessage(bytes);
      throw new Error("expected a version error");
    } catch (error) {
      expect((error as GppError).code).toBe("protocol.version");
      expect((error as GppError).closeCode).toBe(4003);
    }
  });

  it("accepts parent.shift in range and rejects a shift beyond the cap", () => {
    const { message } = fixtureMessage("job");
    if (message.type !== "job") throw new Error("fixture is not a job");
    expect(
      JobPayload.safeParse({ ...message.payload, parent: { ...message.payload.parent, shift: 6 } })
        .success,
    ).toBe(true);
    expect(
      JobPayload.safeParse({
        ...message.payload,
        parent: { ...message.payload.parent, shift: 169 },
      }).success,
    ).toBe(false);
  });

  it("rejects a parent ANN that is not the canonical 34816 bytes", () => {
    const { message } = fixtureMessage("job");
    if (message.type !== "job") throw new Error("fixture is not a job");
    const mutated = {
      ...message.payload,
      parent: { ...message.payload.parent, ann: new Uint8Array(1024) },
    };
    const parsed = JobPayload.safeParse(mutated);
    expect(parsed.success).toBe(false);
  });
});
