import { z } from "zod";

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export type AuthErrorCode =
  | "auth.invalid_credentials"
  | "auth.rate_limited"
  | "auth.token_missing"
  | "auth.captcha_required"
  | "auth.session_expired"
  | "auth.network"
  | "auth.http";

export interface AuthErrorInfo {
  code: string;
  message: string;
  status: number | null;
  retryAfterSeconds: number | null;
}

export class AuthError extends Error {
  readonly code: AuthErrorCode;
  readonly status: number | null;
  readonly retryAfterSeconds: number | null;

  constructor(
    code: AuthErrorCode,
    message: string,
    options: { status?: number; retryAfterSeconds?: number | null } = {},
  ) {
    super(message);
    this.name = "AuthError";
    this.code = code;
    this.status = options.status ?? null;
    this.retryAfterSeconds = options.retryAfterSeconds ?? null;
  }
}

export interface SessionInfo {
  username: string;
  expiresAt: string | null;
}

const SessionResponse = z
  .object({
    user: z
      .object({
        username: z.string().optional(),
        displayUsername: z.string().optional(),
        name: z.string().optional(),
      })
      .loose(),
    session: z
      .object({
        expiresAt: z.string().optional(),
      })
      .loose()
      .nullable()
      .optional(),
  })
  .loose();

const AuthErrorBody = z
  .object({
    code: z.string().optional(),
    message: z.string().optional(),
  })
  .loose();

export interface SignedInToken {
  token: string;
}

const REQUEST_TIMEOUT_MS = 10_000;

export function authErrorInfo(error: unknown): AuthErrorInfo {
  if (error instanceof AuthError) {
    return {
      code: error.code,
      message: error.message,
      status: error.status,
      retryAfterSeconds: error.retryAfterSeconds,
    };
  }
  return {
    code: "auth.network",
    message: error instanceof Error ? error.message : "network request failed",
    status: null,
    retryAfterSeconds: null,
  };
}

function authUrl(apiOrigin: string, path: string): string {
  return new URL(`/api/auth${path}`, apiOrigin).toString();
}

export async function signInWithPassword(options: {
  apiOrigin: string;
  username: string;
  password: string;
  fetchImpl?: FetchLike;
}): Promise<SignedInToken> {
  const fetchImpl = options.fetchImpl ?? fetch;
  let response: Response;
  try {
    response = await fetchImpl(authUrl(options.apiOrigin, "/sign-in/username"), {
      method: "POST",
      headers: { "content-type": "application/json", accept: "application/json" },
      body: JSON.stringify({
        username: options.username,
        password: options.password,
        rememberMe: true,
      }),
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
  } catch (error) {
    throw new AuthError("auth.network", `cannot reach the pool: ${networkMessage(error)}`);
  }

  const body = await safeJson(response);
  if (!response.ok) {
    throw signInFailure(response, body);
  }

  const token = response.headers.get("set-auth-token");
  if (token === null || token.length === 0) {
    throw new AuthError(
      "auth.token_missing",
      "the pool did not return set-auth-token; check that the bearer plugin is enabled",
      { status: response.status },
    );
  }

  return { token };
}

export async function fetchSession(options: {
  apiOrigin: string;
  token: string;
  fetchImpl?: FetchLike;
}): Promise<SessionInfo> {
  const fetchImpl = options.fetchImpl ?? fetch;
  let response: Response;
  try {
    response = await fetchImpl(authUrl(options.apiOrigin, "/get-session"), {
      method: "GET",
      headers: { authorization: `Bearer ${options.token}`, accept: "application/json" },
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
  } catch (error) {
    throw new AuthError("auth.network", `cannot reach the pool: ${networkMessage(error)}`);
  }

  if (response.status === 401 || response.status === 403) {
    throw new AuthError("auth.session_expired", "the stored session was rejected", {
      status: response.status,
    });
  }
  if (!response.ok) {
    throw new AuthError("auth.http", `session check failed with HTTP ${response.status}`, {
      status: response.status,
    });
  }

  const parsed = SessionResponse.safeParse(await safeJson(response));
  if (!parsed.success) {
    throw new AuthError("auth.session_expired", "no session is attached to this token", {
      status: response.status,
    });
  }

  const username = firstString(
    parsed.data.user.username,
    parsed.data.user.displayUsername,
    parsed.data.user.name,
  );
  if (username === null) {
    throw new AuthError("auth.session_expired", "session response did not include a username", {
      status: response.status,
    });
  }

  const expiresAt = firstString(parsed.data.session?.expiresAt);
  return { username, expiresAt };
}

export async function signOutWithToken(options: {
  apiOrigin: string;
  token: string;
  fetchImpl?: FetchLike;
}): Promise<boolean> {
  const fetchImpl = options.fetchImpl ?? fetch;
  try {
    const response = await fetchImpl(authUrl(options.apiOrigin, "/sign-out"), {
      method: "POST",
      headers: { authorization: `Bearer ${options.token}`, accept: "application/json" },
      signal: AbortSignal.timeout(3_000),
    });
    return response.ok;
  } catch {
    return false;
  }
}

function signInFailure(response: Response, body: unknown): AuthError {
  const parsed = AuthErrorBody.safeParse(body);
  const code = parsed.success ? firstString(parsed.data.code) : null;
  const message = parsed.success ? firstString(parsed.data.message) : null;
  const detail = message ?? `sign-in failed with HTTP ${response.status}`;

  if (response.status === 429) {
    return new AuthError("auth.rate_limited", detail, {
      status: response.status,
      retryAfterSeconds: retryAfterSeconds(response),
    });
  }
  if (
    response.status === 403 &&
    (code === "captcha_required" || detail.toLowerCase().includes("captcha"))
  ) {
    return new AuthError("auth.captcha_required", "this pool requires a browser sign-in", {
      status: response.status,
    });
  }
  if (response.status === 400 || response.status === 401) {
    return new AuthError("auth.invalid_credentials", detail, { status: response.status });
  }
  return new AuthError("auth.http", detail, { status: response.status });
}

function retryAfterSeconds(response: Response): number | null {
  const header = response.headers.get("retry-after");
  if (header === null) return null;
  const seconds = Number.parseInt(header, 10);
  return Number.isFinite(seconds) && seconds >= 0 ? seconds : null;
}

async function safeJson(response: Response): Promise<unknown> {
  try {
    return (await response.json()) as unknown;
  } catch {
    return null;
  }
}

function firstString(...values: unknown[]): string | null {
  for (const value of values) {
    if (typeof value === "string" && value.length > 0) return value;
  }
  return null;
}

function networkMessage(error: unknown): string {
  if (error instanceof Error) {
    if (error.name === "TimeoutError") return "request timed out";
    return error.message;
  }
  return "network request failed";
}
