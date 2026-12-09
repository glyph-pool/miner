import { chmod, mkdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { z } from "zod";

export const SECRET_SERVICE = "glyph-pool-miner";
export const SECRET_NAME = "session";

export type TokenSource = "keyring" | "file" | "memory" | "none";

export interface SessionRecord {
  apiOrigin: string;
  username: string;
  token: string;
  expiresAt: string | null;
}

export interface LoadedSession {
  record: SessionRecord;
  source: "keyring" | "file";
}

export interface SecretsAdapter {
  get(options: { service: string; name: string }): Promise<string | null>;
  set(options: { service: string; name: string; value: string }): Promise<void>;
  delete(options: { service: string; name: string }): Promise<boolean>;
}

export class StorageError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "StorageError";
  }
}

const StoredSession = z
  .object({
    apiOrigin: z.string().min(1),
    username: z.string().min(1),
    token: z.string().min(1),
    expiresAt: z.string().nullable(),
  })
  .strict();

function parseRecord(raw: string | null): SessionRecord | null {
  if (raw === null || raw.length === 0) return null;
  try {
    const parsed = StoredSession.safeParse(JSON.parse(raw));
    return parsed.success ? parsed.data : null;
  } catch {
    return null;
  }
}

export function credentialsPath(home: string = homedir()): string {
  return join(home, ".config", "glyph-pool", "credentials");
}

export class SessionStore {
  readonly fallbackPath: string;
  private readonly secrets: SecretsAdapter | null;
  private keyring: boolean | null = null;

  constructor(
    options: { home?: string; fallbackPath?: string; secrets?: SecretsAdapter | null } = {},
  ) {
    this.fallbackPath = options.fallbackPath ?? credentialsPath(options.home ?? homedir());
    this.secrets =
      options.secrets === undefined ? (Bun.secrets as SecretsAdapter) : options.secrets;
  }

  get keyringAvailable(): boolean | null {
    return this.keyring;
  }

  async load(apiOrigin: string): Promise<LoadedSession | null> {
    const keyringRecord = await this.readKeyring(apiOrigin);
    if (keyringRecord !== null) return keyringRecord;

    const fileRecord = await this.readFallback();
    if (fileRecord !== null && fileRecord.apiOrigin === apiOrigin) {
      return { record: fileRecord, source: "file" };
    }
    return null;
  }

  async save(record: SessionRecord): Promise<Exclude<TokenSource, "none" | "memory">> {
    const raw = JSON.stringify(record);
    if (this.secrets !== null && this.keyring !== false) {
      try {
        await this.secrets.set({ service: SECRET_SERVICE, name: SECRET_NAME, value: raw });
        this.keyring = true;
        await this.removeFallback();
        return "keyring";
      } catch {
        this.keyring = false;
      }
    }

    try {
      await this.writeFallback(raw);
      return "file";
    } catch (error) {
      throw new StorageError(
        `cannot store the session in the OS keyring or at ${this.fallbackPath}: ${errorMessage(error)}`,
      );
    }
  }

  async clear(): Promise<void> {
    if (this.secrets !== null && this.keyring !== false) {
      try {
        await this.secrets.delete({ service: SECRET_SERVICE, name: SECRET_NAME });
        this.keyring = true;
      } catch {
        this.keyring = false;
      }
    }
    await this.removeFallback();
  }

  private async readKeyring(apiOrigin: string): Promise<LoadedSession | null> {
    if (this.secrets === null) {
      this.keyring = false;
      return null;
    }
    let raw: string | null;
    try {
      raw = await this.secrets.get({ service: SECRET_SERVICE, name: SECRET_NAME });
      this.keyring = true;
    } catch {
      this.keyring = false;
      return null;
    }
    const record = parseRecord(raw);
    if (record === null || record.apiOrigin !== apiOrigin) return null;
    return { record, source: "keyring" };
  }

  private async readFallback(): Promise<SessionRecord | null> {
    try {
      return parseRecord(await readFile(this.fallbackPath, "utf8"));
    } catch {
      return null;
    }
  }

  private async writeFallback(raw: string): Promise<void> {
    const directory = dirname(this.fallbackPath);
    await mkdir(directory, { recursive: true, mode: 0o700 }).catch((error: unknown) => {
      throw new StorageError(`cannot create ${directory}: ${errorMessage(error)}`);
    });
    const temporary = `${this.fallbackPath}.${process.pid}.${Date.now()}.tmp`;
    try {
      await writeFile(temporary, raw, { mode: 0o600 });
      await rename(temporary, this.fallbackPath);
      await chmod(this.fallbackPath, 0o600);
    } catch (error) {
      await rm(temporary, { force: true }).catch(() => undefined);
      throw error;
    }
  }

  private async removeFallback(): Promise<void> {
    await rm(this.fallbackPath, { force: true }).catch(() => undefined);
  }
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
