import { chmod, mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  credentialsPath,
  SECRET_NAME,
  SECRET_SERVICE,
  type SecretsAdapter,
  type SessionRecord,
  SessionStore,
} from "../src/lib/secrets";

const API = "http://localhost:4000";

const temporaryDirectories: string[] = [];

async function temporaryHome(): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), "glyph-miner-store-"));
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

function unavailableSecrets(): SecretsAdapter {
  return {
    get: () => Promise.reject(new Error("no secret service")),
    set: () => Promise.reject(new Error("no secret service")),
    delete: () => Promise.reject(new Error("no secret service")),
  };
}

class MemorySecrets implements SecretsAdapter {
  readonly values = new Map<string, string>();

  get(options: { service: string; name: string }): Promise<string | null> {
    return Promise.resolve(this.values.get(`${options.service}/${options.name}`) ?? null);
  }

  set(options: { service: string; name: string; value: string }): Promise<void> {
    this.values.set(`${options.service}/${options.name}`, options.value);
    return Promise.resolve();
  }

  delete(options: { service: string; name: string }): Promise<boolean> {
    return Promise.resolve(this.values.delete(`${options.service}/${options.name}`));
  }
}

const record: SessionRecord = {
  apiOrigin: API,
  username: "miner.one",
  token: "token-123",
  expiresAt: "2027-01-01T00:00:00.000Z",
};

describe("session storage", () => {
  it("keeps the credentials fallback under ~/.config/glyph-pool", () => {
    expect(credentialsPath("/home/tester")).toBe("/home/tester/.config/glyph-pool/credentials");
  });

  it("falls back to a 0600 credentials file when the keyring is unavailable", async () => {
    const home = await temporaryHome();
    const store = new SessionStore({ home, secrets: unavailableSecrets() });

    expect(await store.load(API)).toBeNull();
    expect(store.keyringAvailable).toBe(false);

    await expect(store.save(record)).resolves.toBe("file");
    const path = join(home, ".config", "glyph-pool", "credentials");
    const mode = (await stat(path)).mode & 0o777;
    expect(mode).toBe(0o600);
    expect(JSON.parse(await readFile(path, "utf8"))).toEqual(record);

    const loaded = await store.load(API);
    expect(loaded).toEqual({ record, source: "file" });

    expect(await store.load("http://localhost:9999")).toBeNull();
  });

  it("uses the keyring when available and removes the fallback file", async () => {
    const home = await temporaryHome();
    const fallbackDirectory = join(home, ".config", "glyph-pool");
    const secrets = new MemorySecrets();
    const store = new SessionStore({ home, secrets });

    await store.save({ ...record, token: "older" });
    expect(store.keyringAvailable).toBe(true);
    expect(secrets.values.get(`${SECRET_SERVICE}/${SECRET_NAME}`)).toContain("older");

    const loaded = await store.load(API);
    expect(loaded?.source).toBe("keyring");
    expect(loaded?.record.token).toBe("older");

    const fallback = await readFile(join(fallbackDirectory, "credentials"), "utf8").catch(
      () => null,
    );
    expect(fallback).toBeNull();
  });

  it("clears both storage locations on sign-out", async () => {
    const home = await temporaryHome();
    const secrets = new MemorySecrets();
    const store = new SessionStore({ home, secrets });
    await store.save(record);

    await store.clear();
    expect(secrets.values.size).toBe(0);
    expect(await store.load(API)).toBeNull();
  });

  it("ignores an unreadable or malformed fallback file", async () => {
    const home = await temporaryHome();
    const path = join(home, ".config", "glyph-pool", "credentials");
    await mkdir(join(home, ".config", "glyph-pool"), { recursive: true });
    await writeFile(path, "not-json", { mode: 0o600 });
    await chmod(path, 0o600);

    const store = new SessionStore({ home, secrets: unavailableSecrets() });
    expect(await store.load(API)).toBeNull();
  });
});
