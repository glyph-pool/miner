import type { SessionStore, TokenSource } from "../secrets";
import {
  AuthError,
  type AuthErrorInfo,
  authErrorInfo,
  type FetchLike,
  fetchSession,
  signInWithPassword,
  signOutWithToken,
} from ".";

export interface SessionView {
  status: "signed-in" | "signed-out";
  username: string | null;
  expiresAt: string | null;
  tokenSource: TokenSource;
  keyringAvailable: boolean | null;
}

export interface RestoreResult {
  view: SessionView;
  error: AuthErrorInfo | null;
}

export class SessionManager {
  private readonly apiOrigin: string;
  private readonly store: SessionStore;
  private readonly fetchImpl: FetchLike | undefined;
  private token: string | null = null;
  private view: SessionView;

  constructor(options: {
    apiOrigin: string;
    store: SessionStore;
    fetchImpl?: FetchLike;
    prefillUsername?: string;
  }) {
    this.apiOrigin = options.apiOrigin;
    this.store = options.store;
    this.fetchImpl = options.fetchImpl;
    this.view = {
      status: "signed-out",
      username:
        options.prefillUsername !== undefined && options.prefillUsername.length > 0
          ? options.prefillUsername
          : null,
      expiresAt: null,
      tokenSource: "none",
      keyringAvailable: null,
    };
  }

  get snapshot(): SessionView {
    return {
      ...this.view,
      keyringAvailable: this.store.keyringAvailable,
    };
  }

  async restore(): Promise<RestoreResult> {
    const loaded = await this.store.load(this.apiOrigin);
    const keyringAvailable = this.store.keyringAvailable;
    if (loaded === null) {
      this.view = { ...this.view, keyringAvailable };
      return { view: this.snapshot, error: null };
    }

    this.token = loaded.record.token;
    try {
      const session = await fetchSession({
        apiOrigin: this.apiOrigin,
        token: loaded.record.token,
        ...(this.fetchImpl === undefined ? {} : { fetchImpl: this.fetchImpl }),
      });
      this.view = {
        status: "signed-in",
        username: session.username,
        expiresAt: session.expiresAt,
        tokenSource: loaded.source,
        keyringAvailable,
      };
      return { view: this.snapshot, error: null };
    } catch (error) {
      this.token = null;
      const info = authErrorInfo(error);
      if (error instanceof AuthError && error.code === "auth.session_expired") {
        await this.store.clear();
        this.view = {
          status: "signed-out",
          username: loaded.record.username,
          expiresAt: null,
          tokenSource: "none",
          keyringAvailable: this.store.keyringAvailable,
        };
      } else {
        this.view = {
          status: "signed-out",
          username: loaded.record.username,
          expiresAt: null,
          tokenSource: loaded.source,
          keyringAvailable: this.store.keyringAvailable,
        };
      }
      return { view: this.snapshot, error: info };
    }
  }

  async signIn(username: string, password: string): Promise<SessionView> {
    const signed = await signInWithPassword({
      apiOrigin: this.apiOrigin,
      username,
      password,
      ...(this.fetchImpl === undefined ? {} : { fetchImpl: this.fetchImpl }),
    });
    const session = await fetchSession({
      apiOrigin: this.apiOrigin,
      token: signed.token,
      ...(this.fetchImpl === undefined ? {} : { fetchImpl: this.fetchImpl }),
    });

    let tokenSource: TokenSource = "memory";
    try {
      tokenSource = await this.store.save({
        apiOrigin: this.apiOrigin,
        username: session.username,
        token: signed.token,
        expiresAt: session.expiresAt,
      });
    } catch {
      tokenSource = "memory";
    }

    this.token = signed.token;
    this.view = {
      status: "signed-in",
      username: session.username,
      expiresAt: session.expiresAt,
      tokenSource,
      keyringAvailable: this.store.keyringAvailable,
    };
    return this.snapshot;
  }

  async refresh(): Promise<SessionView> {
    if (this.token === null) {
      throw new AuthError("auth.session_expired", "there is no session token to check");
    }
    const session = await fetchSession({
      apiOrigin: this.apiOrigin,
      token: this.token,
      ...(this.fetchImpl === undefined ? {} : { fetchImpl: this.fetchImpl }),
    });
    this.view = {
      ...this.view,
      status: "signed-in",
      username: session.username,
      expiresAt: session.expiresAt,
    };
    return this.snapshot;
  }

  async invalidate(): Promise<SessionView> {
    await this.store.clear();
    this.token = null;
    this.view = {
      status: "signed-out",
      username: this.view.username,
      expiresAt: null,
      tokenSource: "none",
      keyringAvailable: this.store.keyringAvailable,
    };
    return this.snapshot;
  }

  async signOut(): Promise<{ view: SessionView; error: AuthErrorInfo | null }> {
    const token = this.token;
    let error: AuthErrorInfo | null = null;
    if (token !== null) {
      const revoked = await signOutWithToken({
        apiOrigin: this.apiOrigin,
        token,
        ...(this.fetchImpl === undefined ? {} : { fetchImpl: this.fetchImpl }),
      });
      if (!revoked) {
        error = {
          code: "auth.local_signout",
          message: "signed out locally; the pool could not revoke the session",
          status: null,
          retryAfterSeconds: null,
        };
      }
    }

    await this.store.clear();
    this.token = null;
    this.view = {
      status: "signed-out",
      username: this.view.username,
      expiresAt: null,
      tokenSource: "none",
      keyringAvailable: this.store.keyringAvailable,
    };
    return { view: this.snapshot, error };
  }
}
