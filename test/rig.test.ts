import { chmod, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  maskRigId,
  normalizeRigId,
  RIG_ID_MAX_LENGTH,
  RigError,
  RigManager,
  RigStore,
  rigCredentialsPath,
} from "../src/lib/rig";

const API = "https://api.pool.glyphq.org";
const temporaryDirectories: string[] = [];

async function temporaryHome(): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), "glyph-miner-rig-"));
  temporaryDirectories.push(directory);
  return directory;
}

afterEach(async () => {
  await Promise.all(
    temporaryDirectories
      .splice(0)
      .map((directory) => rm(directory, { recursive: true, force: true })),
  );
});

describe("rig credential storage", () => {
  it("keeps the credential under ~/.config/glyph-pool with mode 0600", async () => {
    const home = await temporaryHome();
    expect(rigCredentialsPath(home)).toBe(join(home, ".config", "glyph-pool", "credentials"));

    const store = new RigStore({ home });
    await store.save({ apiOrigin: API, rigId: "rig-secret-123" });

    const path = join(home, ".config", "glyph-pool", "credentials");
    expect((await stat(path)).mode & 0o777).toBe(0o600);
    expect(JSON.parse(await readFile(path, "utf8"))).toEqual({
      apiOrigin: API,
      rigId: "rig-secret-123",
    });

    const loaded = await store.load(API);
    expect(loaded).toEqual({
      record: { apiOrigin: API, rigId: "rig-secret-123" },
      source: "file",
    });
    expect(await store.load("https://other.example")).toBeNull();
  });

  it("refuses a credential file readable by another local user", async () => {
    const home = await temporaryHome();
    const store = new RigStore({ home });
    await store.save({ apiOrigin: API, rigId: "rig-secret-123" });
    await chmod(store.path, 0o644);

    await expect(store.load(API)).rejects.toThrowError(/mode 0600/);
  });

  it("ignores a malformed credential file", async () => {
    const home = await temporaryHome();
    const store = new RigStore({ home });
    await store.save({ apiOrigin: API, rigId: "rig-secret-123" });
    await writeFile(store.path, "not-json", { mode: 0o600 });
    await chmod(store.path, 0o600);

    expect(await store.load(API)).toBeNull();
  });

  it("clears only the stored credential", async () => {
    const home = await temporaryHome();
    const store = new RigStore({ home });
    await store.save({ apiOrigin: API, rigId: "rig-secret-123" });
    await store.clear();
    expect(await store.load(API)).toBeNull();
  });
});

describe("rig manager", () => {
  it("persists an initial cli/env credential and reports the file source", async () => {
    const home = await temporaryHome();
    const manager = new RigManager({
      apiOrigin: API,
      store: new RigStore({ home }),
      rigId: "rig-from-env",
    });

    const view = await manager.restore();
    expect(view.status).toBe("ready");
    expect(view.source).toBe("file");
    expect(view.maskedRigId).not.toContain("rig-from-env");
    expect(await new RigStore({ home }).load(API)).toEqual({
      record: { apiOrigin: API, rigId: "rig-from-env" },
      source: "file",
    });
  });

  it("continues in memory when the initial credential cannot be persisted", async () => {
    class FailingStore extends RigStore {
      override save(): Promise<void> {
        return Promise.reject(new RigError("rig.storage", "disk is read-only"));
      }
    }
    const manager = new RigManager({
      apiOrigin: API,
      store: new FailingStore({ home: await temporaryHome() }),
      rigId: "rig-memory",
    });

    const view = await manager.restore();
    expect(view.status).toBe("ready");
    expect(view.source).toBe("memory");
    expect(view.warning).toContain("read-only");
  });

  it("loads, replaces, and clears a stored rig credential", async () => {
    const home = await temporaryHome();
    const store = new RigStore({ home });
    await store.save({ apiOrigin: API, rigId: "rig-one" });

    const manager = new RigManager({ apiOrigin: API, store });
    expect((await manager.restore()).maskedRigId).toBe(maskRigId("rig-one"));

    const replaced = await manager.replace("rig-two");
    expect(replaced.status).toBe("ready");
    expect(replaced.source).toBe("file");
    expect((await store.load(API))?.record.rigId).toBe("rig-two");

    const cleared = await manager.clear();
    expect(cleared.status).toBe("missing");
    expect(cleared.source).toBe("none");
    expect(await store.load(API)).toBeNull();
  });
});

describe("rig credential validation", () => {
  it("normalizes surrounding whitespace and rejects empty or internal whitespace", () => {
    expect(normalizeRigId("  rig-one  ")).toBe("rig-one");
    expect(() => normalizeRigId("")).toThrowError(RigError);
    expect(() => normalizeRigId("rig one")).toThrowError(/whitespace/);
    expect(() => normalizeRigId("x".repeat(RIG_ID_MAX_LENGTH + 1))).toThrowError(/at most/);
  });

  it("masks short and long values without revealing the full credential", () => {
    expect(maskRigId(null)).toBe("—");
    expect(maskRigId("abc")).toBe("•••");
    const masked = maskRigId("rig-0123456789");
    expect(masked).toBe("rig-…6789");
    expect(masked).not.toContain("0123456789");
  });
});
