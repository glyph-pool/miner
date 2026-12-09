import { chmod, mkdir, readFile, rename, rm, stat, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { z } from "zod";

export const RIG_ID_MAX_LENGTH = 4096;
export const RIG_FILE_MODE = 0o600;

export type RigSource = "file" | "memory" | "none";

export interface RigRecord {
  apiOrigin: string;
  rigId: string;
}

export interface LoadedRig {
  record: RigRecord;
  source: "file";
}

export class RigError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.name = "RigError";
    this.code = code;
  }
}

const StoredRig = z
  .object({
    apiOrigin: z.string().min(1),
    rigId: z.string().min(1),
  })
  .strict();

function parseRecord(raw: string): RigRecord | null {
  try {
    const parsed = StoredRig.safeParse(JSON.parse(raw));
    return parsed.success ? parsed.data : null;
  } catch {
    return null;
  }
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function isErrnoCode(error: unknown, code: string): boolean {
  return typeof error === "object" && error !== null && "code" in error && error.code === code;
}

export function rigCredentialsPath(home: string = homedir()): string {
  return join(home, ".config", "glyph-pool", "credentials");
}

export function normalizeRigId(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed.length === 0) throw new RigError("rig.missing", "a rig ID is required");
  if (trimmed.length > RIG_ID_MAX_LENGTH) {
    throw new RigError("rig.invalid", `rig ID must be at most ${RIG_ID_MAX_LENGTH} bytes`);
  }
  if (/\s/.test(trimmed)) {
    throw new RigError("rig.invalid", "rig ID must not contain whitespace");
  }
  return trimmed;
}

export function maskRigId(rigId: string | null): string {
  if (rigId === null || rigId.length === 0) return "—";
  if (rigId.length <= 8) return "•".repeat(rigId.length);
  return `${rigId.slice(0, 4)}…${rigId.slice(-4)}`;
}

export class RigStore {
  readonly path: string;

  constructor(options: { home?: string; path?: string } = {}) {
    this.path = options.path ?? rigCredentialsPath(options.home ?? homedir());
  }

  async load(apiOrigin: string): Promise<LoadedRig | null> {
    let raw: string;
    try {
      const metadata = await stat(this.path);
      if ((metadata.mode & 0o077) !== 0) {
        throw new RigError("rig.permissions", `${this.path} must be mode 0600`);
      }
      raw = await readFile(this.path, "utf8");
    } catch (error) {
      if (error instanceof RigError) throw error;
      if (isErrnoCode(error, "ENOENT")) return null;
      return null;
    }
    const record = parseRecord(raw);
    if (record === null || record.apiOrigin !== apiOrigin) return null;
    return { record, source: "file" };
  }

  async save(record: RigRecord): Promise<void> {
    const directory = dirname(this.path);
    await mkdir(directory, { recursive: true, mode: 0o700 }).catch((error: unknown) => {
      throw new RigError("rig.storage", `cannot create ${directory}: ${errorMessage(error)}`);
    });
    const temporary = `${this.path}.${process.pid}.${Date.now()}.tmp`;
    try {
      await writeFile(temporary, JSON.stringify(record), { mode: RIG_FILE_MODE });
      await chmod(temporary, RIG_FILE_MODE);
      await rename(temporary, this.path);
      await chmod(this.path, RIG_FILE_MODE);
    } catch (error) {
      await rm(temporary, { force: true }).catch(() => undefined);
      throw new RigError(
        "rig.storage",
        `cannot store the rig credential at ${this.path}: ${errorMessage(error)}`,
      );
    }
  }

  async clear(): Promise<void> {
    try {
      await rm(this.path, { force: true });
    } catch (error) {
      throw new RigError(
        "rig.storage",
        `cannot remove the rig credential at ${this.path}: ${errorMessage(error)}`,
      );
    }
  }
}
