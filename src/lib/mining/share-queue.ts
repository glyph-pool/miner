import { chmodSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { z } from "zod";

/**
 * One unresolved share persisted before its frame is written. The envelope id
 * and timestamp are kept so a retry or a process restart resends the exact
 * same GPP/1 envelope; the pool deduplicates by `shareId`.
 */
export interface PendingShareRecord {
  shareId: string;
  messageId: string;
  jobId: string;
  nonce: string;
  /** base64 of the 32-byte bpp9000 solution. */
  solution: string;
  /** Envelope timestamp (unix ms) used for the first send. */
  ts: number;
  attempts: number;
}

export interface PendingShareLoad {
  records: PendingShareRecord[];
  /** True when the state file existed but was not readable as a v1 store. */
  corrupt: boolean;
}

const QUEUE_FILE_VERSION = 1;
const DEFAULT_MAX_ENTRIES = 4096;

const SHARE_ID = z
  .string()
  .regex(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
const ULID = z.string().regex(/^[0-9A-HJKMNP-TV-Z]{26}$/);
const DECIMAL = z.string().regex(/^(?:0|[1-9][0-9]*)$/);
const BASE64 = z.string().regex(/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/);

const RecordSchema = z
  .object({
    shareId: SHARE_ID,
    messageId: ULID,
    jobId: ULID,
    nonce: DECIMAL,
    solution: BASE64.refine((value) => Buffer.from(value, "base64").length === 32, "not 32 bytes"),
    ts: z.number().int().min(0),
    attempts: z.number().int().min(0),
  })
  .strict();

const FileSchema = z
  .object({
    v: z.literal(QUEUE_FILE_VERSION),
    entries: z.array(RecordSchema).max(DEFAULT_MAX_ENTRIES),
  })
  .strict();

export function defaultShareStatePath(
  env: Record<string, string | undefined> = process.env,
  home = homedir(),
): string {
  const xdg = env.XDG_STATE_HOME?.trim();
  const base = xdg?.startsWith("/") ? xdg : join(home, ".local", "state");
  return join(base, "glyph-pool", "pending-shares.json");
}

/**
 * Small synchronous, content-bounded store for unresolved shares. Writes are
 * atomic (temp file + rename) and `0600` in a `0700` directory; a persistence
 * failure is surfaced to the caller so a share is never sent unpersisted.
 */
export class ShareQueueStore {
  readonly path: string;
  private readonly maxEntries: number;

  constructor(path: string, options: { maxEntries?: number } = {}) {
    this.path = path;
    this.maxEntries = options.maxEntries ?? DEFAULT_MAX_ENTRIES;
  }

  load(): PendingShareLoad {
    let raw: string;
    try {
      raw = readFileSync(this.path, "utf8");
    } catch {
      return { records: [], corrupt: false };
    }
    let document: unknown;
    try {
      document = JSON.parse(raw);
    } catch {
      return { records: [], corrupt: true };
    }
    const parsed = FileSchema.safeParse(document);
    if (!parsed.success) return { records: [], corrupt: true };
    return { records: parsed.data.entries, corrupt: false };
  }

  put(record: PendingShareRecord): void {
    const current = this.load();
    const entries = current.records.filter((entry) => entry.shareId !== record.shareId);
    if (entries.length >= this.maxEntries) {
      throw new Error("the pending share queue is full");
    }
    entries.push(record);
    this.write(entries);
  }

  remove(shareId: string): void {
    const current = this.load();
    const entries = current.records.filter((entry) => entry.shareId !== shareId);
    if (entries.length === current.records.length) return;
    this.write(entries);
  }

  private write(entries: PendingShareRecord[]): void {
    const directory = dirname(this.path);
    mkdirSync(directory, { recursive: true, mode: 0o700 });
    try {
      chmodSync(directory, 0o700);
    } catch {
      // A pre-existing directory owned by another user keeps its mode; the
      // file itself is still created with 0600.
    }
    const temporary = `${this.path}.${process.pid}.${Date.now()}.tmp`;
    const body = `${JSON.stringify({ v: QUEUE_FILE_VERSION, entries })}\n`;
    try {
      writeFileSync(temporary, body, { mode: 0o600 });
      chmodSync(temporary, 0o600);
      renameSync(temporary, this.path);
      chmodSync(this.path, 0o600);
    } catch (error) {
      try {
        rmSync(temporary, { force: true });
      } catch {
        // The temporary file may not exist.
      }
      throw error;
    }
  }
}
