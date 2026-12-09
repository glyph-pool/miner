import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import type { FetchLike } from "../src/lib/auth";
import { SessionManager } from "../src/lib/auth/session";
import { type SecretsAdapter, SessionStore } from "../src/lib/secrets";

const API = "http://localhost:4000";

const temporaryDirectories: string[] = [];

async function temporaryHome(): Promise<string> {
  const directory = await mkdtemp(join(tmpdir(), "glyph-miner-session-"));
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

const unavailableSecrets: SecretsAdapter = {
  get: () => Promise.reject(new Error("no secret service")),
  set: () => Promise.reject(new Error("no secret service")),
  delete: () => Promise.reject(new Error("no secret service")),
};

function json(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", ...headers },
  });
}

function authServer(): FetchLike {
  return (input, init) => {
    if (input.endsWith("/sign-in/username")) {
      return Promise.resolve(json({}, 200, { "set-auth-token": "token-123" }));
    }
    if (input.endsWith("/get-session")) {
      const authorized = new Headers(init?.headers).get("authorization") === "Bearer token-123";
      if (!authorized) return Promise.resolve(json(null, 401));
      return Promise.resolve(
        json({
          user: { username: "miner.one" },
          session: { expiresAt: "2027-01-01T00:00:00.000Z" },
        }),
      );
    }
    if (input.endsWith("/sign-out")) {
      return Promise.resolve(new Response(null, { status: 204 }));
    }
    return Promise.resolve(json({}, 404));
  };
}

describe("session manager", () => {
  it("signs in, validates, stores, restores, and signs out", async () => {
    const home = await temporaryHome();
    const store = new SessionStore({ home, secrets: unavailableSecrets });
    const manager = new SessionManager({ apiOrigin: API, store, fetchImpl: authServer() });

    const restored = await manager.restore();
    expect(restored.view.status).toBe("signed-out");
    expect(restored.error).toBeNull();
    expect(restored.view.keyringAvailable).toBe(false);

    const signedIn = await manager.signIn("miner.one", "pw");
    expect(signedIn).toMatchObject({
      status: "signed-in",
      username: "miner.one",
      expiresAt: "2027-01-01T00:00:00.000Z",
      tokenSource: "file",
    });

    const second = new SessionManager({ apiOrigin: API, store, fetchImpl: authServer() });
    const restoredAgain = await second.restore();
    expect(restoredAgain.error).toBeNull();
    expect(restoredAgain.view).toMatchObject({
      status: "signed-in",
      username: "miner.one",
      tokenSource: "file",
    });

    const out = await second.signOut();
    expect(out.error).toBeNull();
    expect(out.view.status).toBe("signed-out");
    expect(out.view.tokenSource).toBe("none");

    const third = new SessionManager({ apiOrigin: API, store, fetchImpl: authServer() });
    expect((await third.restore()).view.status).toBe("signed-out");
  });

  it("clears a stored session that the pool rejects", async () => {
    const home = await temporaryHome();
    const store = new SessionStore({ home, secrets: unavailableSecrets });
    const signedIn = new SessionManager({ apiOrigin: API, store, fetchImpl: authServer() });
    await signedIn.signIn("miner.one", "pw");

    const rejecting: FetchLike = () => Promise.resolve(json(null, 401));
    const manager = new SessionManager({ apiOrigin: API, store, fetchImpl: rejecting });
    const restored = await manager.restore();
    expect(restored.error?.code).toBe("auth.session_expired");
    expect(restored.view.status).toBe("signed-out");
    expect(restored.view.tokenSource).toBe("none");
    expect(await store.load(API)).toBeNull();
  });

  it("keeps the stored token on a network failure but stays signed out", async () => {
    const home = await temporaryHome();
    const store = new SessionStore({ home, secrets: unavailableSecrets });
    const seeded = new SessionManager({ apiOrigin: API, store, fetchImpl: authServer() });
    await seeded.signIn("miner.one", "pw");

    const offline: FetchLike = () => Promise.reject(new Error("ECONNREFUSED"));
    const manager = new SessionManager({ apiOrigin: API, store, fetchImpl: offline });
    const restored = await manager.restore();
    expect(restored.error?.code).toBe("auth.network");
    expect(restored.view.status).toBe("signed-out");
    expect(restored.view.username).toBe("miner.one");
    expect(await store.load(API)).not.toBeNull();
  });

  it("does not send a token issued for a different API origin", async () => {
    const home = await temporaryHome();
    const store = new SessionStore({ home, secrets: unavailableSecrets });
    const seeded = new SessionManager({ apiOrigin: API, store, fetchImpl: authServer() });
    await seeded.signIn("miner.one", "pw");

    let called = false;
    const manager = new SessionManager({
      apiOrigin: "http://localhost:5000",
      store,
      fetchImpl: () => {
        called = true;
        return Promise.resolve(json(null, 401));
      },
    });
    const restored = await manager.restore();
    expect(restored.view.status).toBe("signed-out");
    expect(called).toBe(false);
  });
});
