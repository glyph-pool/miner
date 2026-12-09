import { maskRigId, normalizeRigId, RigError, type RigSource, type RigStore } from "./credentials";

export {
  type LoadedRig,
  maskRigId,
  normalizeRigId,
  RIG_FILE_MODE,
  RIG_ID_MAX_LENGTH,
  RigError,
  type RigRecord,
  type RigSource,
  RigStore,
  rigCredentialsPath,
} from "./credentials";

export interface RigView {
  status: "ready" | "missing";
  rigId: string | null;
  maskedRigId: string;
  source: RigSource;
  storagePath: string;
  warning: string | null;
}

export interface RigErrorInfo {
  code: string;
  message: string;
}

export function rigErrorInfo(error: unknown): RigErrorInfo {
  if (error instanceof RigError) return { code: error.code, message: error.message };
  return {
    code: "rig.storage",
    message: error instanceof Error ? error.message : "cannot store the rig credential",
  };
}

export class RigManager {
  private readonly apiOrigin: string;
  private readonly store: RigStore;
  private readonly initialRigId: string | null;
  private rigId: string | null = null;
  private source: RigSource = "none";
  private warning: string | null = null;

  constructor(options: { apiOrigin: string; store: RigStore; rigId?: string | null }) {
    this.apiOrigin = options.apiOrigin;
    this.store = options.store;
    const raw = options.rigId?.trim() ?? "";
    this.initialRigId = raw.length === 0 ? null : normalizeRigId(raw);
  }

  get snapshot(): RigView {
    return {
      status: this.rigId === null ? "missing" : "ready",
      rigId: this.rigId,
      maskedRigId: maskRigId(this.rigId),
      source: this.source,
      storagePath: this.store.path,
      warning: this.warning,
    };
  }

  async restore(): Promise<RigView> {
    if (this.initialRigId !== null) {
      this.rigId = this.initialRigId;
      this.source = "memory";
      try {
        await this.store.save({ apiOrigin: this.apiOrigin, rigId: this.initialRigId });
        this.source = "file";
        this.warning = null;
      } catch (error) {
        this.warning = error instanceof Error ? error.message : String(error);
      }
      return this.snapshot;
    }

    try {
      const loaded = await this.store.load(this.apiOrigin);
      if (loaded !== null) {
        this.rigId = normalizeRigId(loaded.record.rigId);
        this.source = "file";
        this.warning = null;
      }
    } catch (error) {
      this.rigId = null;
      this.source = "none";
      this.warning = error instanceof Error ? error.message : String(error);
    }
    return this.snapshot;
  }

  async replace(raw: string): Promise<RigView> {
    const rigId = normalizeRigId(raw);
    await this.store.save({ apiOrigin: this.apiOrigin, rigId });
    this.rigId = rigId;
    this.source = "file";
    this.warning = null;
    return this.snapshot;
  }

  async clear(): Promise<RigView> {
    await this.store.clear();
    this.rigId = null;
    this.source = "none";
    this.warning = null;
    return this.snapshot;
  }
}
