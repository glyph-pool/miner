import { randomBytes } from "node:crypto";
import { verifyChecksum } from "./checksum";
import { UpdateError } from "./errors";
import type { UpdateFs } from "./fs";

export interface ApplyUpdateOptions {
  installPath: string;
  bytes: Uint8Array;
  expectedSha256: string;
  fs: UpdateFs;
  tempPath?: string;
}

export interface AppliedUpdate {
  readonly mode: number;
  readonly tempPath: string;
}

export async function applyUpdateBytes(options: ApplyUpdateOptions): Promise<AppliedUpdate> {
  const { installPath, bytes, expectedSha256, fs } = options;
  const tempPath = options.tempPath ?? `${installPath}.update-${randomBytes(6).toString("hex")}`;

  const existing = await fs.stat(installPath);
  if (existing === null) {
    throw new UpdateError("update.not_installed", `installed binary not found: ${installPath}`);
  }
  const mode = existing.mode & 0o777;

  let written = false;
  try {
    await fs.writeFile(tempPath, bytes, 0o600);
    written = true;
    const persisted = await fs.readFile(tempPath);
    verifyChecksum(persisted, expectedSha256);
    await fs.chmod(tempPath, mode);
    await fs.rename(tempPath, installPath);
    return { mode, tempPath };
  } catch (error) {
    if (written) {
      try {
        await fs.unlink(tempPath);
      } catch {
        // Preserve the original failure; a stale temp file is not fatal.
      }
    }
    if (error instanceof UpdateError) throw error;
    const message = error instanceof Error ? error.message : String(error);
    throw new UpdateError("update.install_failed", `cannot replace ${installPath}: ${message}`);
  }
}
