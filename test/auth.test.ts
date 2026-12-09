import { describe, expect, it } from "vitest";
import {
  AuthError,
  type FetchLike,
  fetchSession,
  signInWithPassword,
  signOutWithToken,
} from "../src/lib/auth";

const API = "http://localhost:4000";

function jsonResponse(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", ...headers },
  });
}

function mockFetch(
  handler: (input: string, init: RequestInit | undefined) => Response | Promise<Response>,
): FetchLike {
  return (input, init) => Promise.resolve(handler(input, init));
}

describe("sign-in", () => {
  it("posts username credentials and returns the bearer token header", async () => {
    let capturedUrl = "";
    let capturedInit: RequestInit | undefined;
    const result = await signInWithPassword({
      apiOrigin: API,
      username: "miner.one",
      password: "correct horse",
      fetchImpl: mockFetch((url, init) => {
        capturedUrl = url;
        capturedInit = init;
        return jsonResponse({}, 200, { "set-auth-token": "token-123" });
      }),
    });

    expect(result.token).toBe("token-123");
    expect(capturedUrl).toBe("http://localhost:4000/api/auth/sign-in/username");
    expect(capturedInit?.method).toBe("POST");
    const body = JSON.parse(String(capturedInit?.body)) as Record<string, unknown>;
    expect(body).toEqual({ username: "miner.one", password: "correct horse", rememberMe: true });
  });

  it("fails with auth.token_missing when the bearer header is absent", async () => {
    await expect(
      signInWithPassword({
        apiOrigin: API,
        username: "miner.one",
        password: "pw",
        fetchImpl: mockFetch(() => jsonResponse({ token: "in-body" })),
      }),
    ).rejects.toMatchObject({ code: "auth.token_missing" });
  });

  it("maps rejected credentials to auth.invalid_credentials", async () => {
    await expect(
      signInWithPassword({
        apiOrigin: API,
        username: "miner.one",
        password: "wrong",
        fetchImpl: mockFetch(() => jsonResponse({ message: "Invalid username or password" }, 401)),
      }),
    ).rejects.toMatchObject({ code: "auth.invalid_credentials", status: 401 });
  });

  it("maps rate limits and carries Retry-After", async () => {
    await expect(
      signInWithPassword({
        apiOrigin: API,
        username: "miner.one",
        password: "pw",
        fetchImpl: mockFetch(() =>
          jsonResponse({ message: "Too many attempts" }, 429, { "retry-after": "30" }),
        ),
      }),
    ).rejects.toMatchObject({ code: "auth.rate_limited", retryAfterSeconds: 30 });
  });

  it("maps captcha challenges without retrying", async () => {
    await expect(
      signInWithPassword({
        apiOrigin: API,
        username: "miner.one",
        password: "pw",
        fetchImpl: mockFetch(() => jsonResponse({ code: "captcha_required" }, 403)),
      }),
    ).rejects.toMatchObject({ code: "auth.captcha_required" });
  });

  it("maps transport failures to auth.network", async () => {
    const failure = await signInWithPassword({
      apiOrigin: API,
      username: "miner.one",
      password: "pw",
      fetchImpl: () => Promise.reject(new Error("connect ECONNREFUSED")),
    }).catch((error: unknown) => error);

    expect(failure).toBeInstanceOf(AuthError);
    expect(failure).toMatchObject({ code: "auth.network" });
  });
});

describe("session check", () => {
  it("sends the bearer token and parses the canonical username", async () => {
    let authorization: string | null = null;
    const session = await fetchSession({
      apiOrigin: API,
      token: "token-123",
      fetchImpl: mockFetch((url, init) => {
        authorization = new Headers(init?.headers).get("authorization");
        expect(url).toBe("http://localhost:4000/api/auth/get-session");
        return jsonResponse({
          user: { username: "miner.one", displayUsername: "Miner.One" },
          session: { expiresAt: "2027-01-01T00:00:00.000Z" },
        });
      }),
    });

    expect(authorization).toBe("Bearer token-123");
    expect(session).toEqual({ username: "miner.one", expiresAt: "2027-01-01T00:00:00.000Z" });
  });

  it("treats 401 and a null session as expired", async () => {
    await expect(
      fetchSession({
        apiOrigin: API,
        token: "stale",
        fetchImpl: mockFetch(() => jsonResponse({}, 401)),
      }),
    ).rejects.toMatchObject({ code: "auth.session_expired" });

    await expect(
      fetchSession({
        apiOrigin: API,
        token: "stale",
        fetchImpl: mockFetch(() => jsonResponse(null)),
      }),
    ).rejects.toMatchObject({ code: "auth.session_expired" });
  });

  it("rejects a session payload without a username", async () => {
    await expect(
      fetchSession({
        apiOrigin: API,
        token: "token-123",
        fetchImpl: mockFetch(() => jsonResponse({ user: {}, session: {} })),
      }),
    ).rejects.toMatchObject({ code: "auth.session_expired" });
  });
});

describe("sign-out", () => {
  it("reports whether the remote revoke succeeded", async () => {
    const ok = await signOutWithToken({
      apiOrigin: API,
      token: "token-123",
      fetchImpl: mockFetch(() => new Response(null, { status: 204 })),
    });
    expect(ok).toBe(true);

    const failed = await signOutWithToken({
      apiOrigin: API,
      token: "token-123",
      fetchImpl: () => Promise.reject(new Error("offline")),
    });
    expect(failed).toBe(false);
  });
});
