import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import type { FetchLike } from "../src/lib/protocol/artifact";
import { loadVerifiedTaskArtifact } from "../src/lib/protocol/artifact";
import { encodeMessagePack } from "../src/lib/protocol/codec";
import { GppError } from "../src/lib/protocol/errors";
import type { TaskDescriptor } from "../src/lib/protocol/messages";
import { decodeTaskArtifact } from "../src/lib/protocol/task";

const WINDOW = 8760;

function sha256(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(createHash("sha256").update(bytes).digest());
}

function body(bytes: Uint8Array): ArrayBuffer {
  return new Uint8Array(bytes).buffer;
}

function descriptor(bytes: Uint8Array, url = "https://artifacts.example/task.bin"): TaskDescriptor {
  return {
    topologyHash: new Uint8Array(32),
    dataHash: new Uint8Array(32),
    artifactUrl: url,
    artifactSha256: sha256(bytes),
    sizeBytes: bytes.length,
  };
}

const temporary: string[] = [];
async function cacheDirectory(): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), "glyph-artifact-"));
  temporary.push(directory);
  return directory;
}

afterEach(async () => {
  await Promise.all(temporary.splice(0).map((path) => rm(path, { recursive: true, force: true })));
});

function jsonBundle(): Uint8Array {
  const targets = Array.from({ length: WINDOW + 6 }, (_, index) => String(index % 3)).join("");
  return new TextEncoder().encode(
    JSON.stringify({
      targets,
      shiftLimit: 6,
      spectrumDigest: "ab".repeat(32),
      publicKey: Buffer.from(new Uint8Array(32).fill(9)).toString("base64"),
    }),
  );
}

describe("task artifact decoding", () => {
  it("decodes a JSON bundle with a trit string, shift limit, and identity key", () => {
    const decoded = decodeTaskArtifact(jsonBundle());
    expect(decoded.targets.length).toBe(WINDOW + 6);
    expect(decoded.shiftLimit).toBe(6);
    expect(decoded.publicKey?.length).toBe(32);
    expect(decoded.miningSeed).toEqual(new Uint8Array(32).fill(0xab));
    expect(decoded.targets[0]).toBe(0);
    expect(decoded.targets[1]).toBe(1);
  });

  it("decodes raw and ASCII trit bytes using the 8760-trit window", () => {
    const raw = new Uint8Array(WINDOW + 6);
    raw.fill(2);
    const decodedRaw = decodeTaskArtifact(raw);
    expect(decodedRaw.shiftLimit).toBe(6);
    expect(decodedRaw.targets.every((trit) => trit === 2)).toBe(true);

    const ascii = new TextEncoder().encode("012".repeat((WINDOW + 6) / 3));
    const decodedAscii = decodeTaskArtifact(ascii);
    expect(decodedAscii.targets.length).toBe(WINDOW + 6);
    expect(decodedAscii.shiftLimit).toBe(6);
  });

  it("decodes a MessagePack bundle and rejects non-trit targets", () => {
    const targets = new Uint8Array(WINDOW);
    const bundle = encodeMessagePack({ targets, shiftLimit: 0 });
    const decoded = decodeTaskArtifact(bundle);
    expect(decoded.shiftLimit).toBe(0);
    expect(decoded.miningSeed).toBeNull();
    expect(decoded.targets.length).toBe(WINDOW);

    const invalid = new Uint8Array(WINDOW);
    invalid[13] = 3;
    expect(() => decodeTaskArtifact(invalid)).toThrowError(/not a trit/);
  });

  it("rejects a shift limit above the scoring cap", () => {
    expect(() =>
      decodeTaskArtifact(encodeMessagePack({ targets: new Uint8Array(WINDOW), shiftLimit: 200 })),
    ).toThrowError(/shiftLimit/);
  });
});

describe("verified artifact fetch", () => {
  it("verifies length and SHA-256, caches by hash, and reuses the cache", async () => {
    const bytes = jsonBundle();
    const dir = await cacheDirectory();
    const fetchImpl: FetchLike = async () =>
      new Response(body(bytes), { headers: { "content-length": String(bytes.length) } });
    const first = await loadVerifiedTaskArtifact(descriptor(bytes), {
      fetchImpl,
      cacheDir: dir,
    });
    expect(first.fromCache).toBe(false);
    expect(first.bytes.length).toBe(bytes.length);

    const cachedFile = join(dir, Buffer.from(sha256(bytes)).toString("hex"));
    expect((await readFile(cachedFile)).length).toBe(bytes.length);

    const offline: FetchLike = async () => {
      throw new Error("network must not be used for a verified cache hit");
    };
    const second = await loadVerifiedTaskArtifact(descriptor(bytes), {
      fetchImpl: offline,
      cacheDir: dir,
    });
    expect(second.fromCache).toBe(true);
  });

  it("rejects a SHA-256 mismatch without writing a cache entry", async () => {
    const bytes = jsonBundle();
    const dir = await cacheDirectory();
    const expected = descriptor(bytes);
    const tampered = new Uint8Array(bytes);
    tampered[0] = 0x5b;
    const fetchImpl: FetchLike = async () => new Response(body(tampered));
    await expect(
      loadVerifiedTaskArtifact(expected, { fetchImpl, cacheDir: dir }),
    ).rejects.toMatchObject({ code: "artifact.hash_mismatch" });
  });

  it("rejects an oversized body before accepting it", async () => {
    const bytes = jsonBundle();
    const dir = await cacheDirectory();
    const expected = descriptor(bytes);
    expected.sizeBytes = bytes.length - 1;
    const fetchImpl: FetchLike = async () => new Response(body(bytes));
    await expect(
      loadVerifiedTaskArtifact(expected, { fetchImpl, cacheDir: dir }),
    ).rejects.toBeInstanceOf(GppError);
  });

  it("bounds redirects to three hops", async () => {
    const bytes = jsonBundle();
    const dir = await cacheDirectory();
    let calls = 0;
    const fetchImpl: FetchLike = async () => {
      calls += 1;
      return new Response(null, {
        status: 302,
        headers: { location: "https://artifacts.example/next" },
      });
    };
    await expect(
      loadVerifiedTaskArtifact(descriptor(bytes), { fetchImpl, cacheDir: dir }),
    ).rejects.toMatchObject({ code: "artifact.redirect_limit" });
    expect(calls).toBe(4);
  });

  it("requires an https artifact URL with no credentials", async () => {
    const bytes = jsonBundle();
    const dir = await cacheDirectory();
    await expect(
      loadVerifiedTaskArtifact(descriptor(bytes, "http://artifacts.example/task.bin"), {
        fetchImpl: async () => new Response(body(bytes)),
        cacheDir: dir,
      }),
    ).rejects.toMatchObject({ code: "artifact.invalid_url" });
  });
});
