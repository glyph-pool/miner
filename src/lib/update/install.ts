import { randomBytes } from "node:crypto";
import { verifyChecksum } from "./checksum";
import { UpdateError } from "./errors";
import type { UpdateFs } from "./fs";

export interface UpdateArtifact {
  readonly bytes: Uint8Array;
  readonly expectedSha256: string;
}

export interface ApplyBundleOptions {
  /** Installed miner executable. */
  installPath: string;
  /** Installed scorer library beside the executable. */
  libraryPath: string;
  binary: UpdateArtifact;
  library: UpdateArtifact;
  fs: UpdateFs;
  binaryTempPath?: string;
  libraryTempPath?: string;
}

export interface AppliedBundle {
  readonly binaryMode: number;
  readonly libraryMode: number;
  readonly binaryRollbackPath: string;
  readonly libraryRollbackPath: string;
}

export interface RolledBackBundle {
  readonly binaryMode: number;
  readonly libraryMode: number;
}

function rollbackPath(installPath: string): string {
  return `${installPath}.rollback`;
}

function failureMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Installs the miner binary and scorer library as one update unit.
 *
 * Both payloads are staged in the install directory, checksum-verified, and only
 * then renamed over the installed files. The previous pair is kept as
 * `<binary>.rollback` / `<library>.rollback` for `glyph-miner update --rollback`.
 * A failure after the first rename restores the previous pair, so a partial
 * update is never left visible.
 */
export async function applyBundleUpdate(options: ApplyBundleOptions): Promise<AppliedBundle> {
  const { installPath, libraryPath, binary, library, fs } = options;
  const token = randomBytes(6).toString("hex");
  const binaryTemp = options.binaryTempPath ?? `${installPath}.update-${token}`;
  const libraryTemp = options.libraryTempPath ?? `${libraryPath}.update-${token}`;

  const existingBinary = await fs.stat(installPath);
  if (existingBinary === null) {
    throw new UpdateError("update.not_installed", `installed binary not found: ${installPath}`);
  }
  const existingLibrary = await fs.stat(libraryPath);
  const binaryMode = existingBinary.mode & 0o777;
  const libraryMode = existingLibrary === null ? 0o755 : existingLibrary.mode & 0o777;

  const binaryRollback = rollbackPath(installPath);
  const libraryRollback = rollbackPath(libraryPath);
  const cleanup: string[] = [binaryTemp, libraryTemp];

  let binaryRenamed = false;
  try {
    await fs.writeFile(binaryTemp, binary.bytes, 0o600);
    await fs.writeFile(libraryTemp, library.bytes, 0o600);
    verifyChecksum(await fs.readFile(binaryTemp), binary.expectedSha256);
    verifyChecksum(await fs.readFile(libraryTemp), library.expectedSha256);
    await fs.chmod(binaryTemp, binaryMode);
    await fs.chmod(libraryTemp, libraryMode);

    // Back up the current pair before replacing either file.
    await fs.copyFile(installPath, binaryRollback);
    await fs.chmod(binaryRollback, binaryMode);
    cleanup.push(binaryRollback);
    if (existingLibrary !== null) {
      await fs.copyFile(libraryPath, libraryRollback);
      await fs.chmod(libraryRollback, libraryMode);
      cleanup.push(libraryRollback);
    }

    await fs.rename(binaryTemp, installPath);
    binaryRenamed = true;
    await fs.rename(libraryTemp, libraryPath);

    return {
      binaryMode,
      libraryMode,
      binaryRollbackPath: binaryRollback,
      libraryRollbackPath: libraryRollback,
    };
  } catch (error) {
    if (binaryRenamed) {
      try {
        await fs.copyFile(binaryRollback, installPath);
        await fs.chmod(installPath, binaryMode);
      } catch {
        // The original failure is more useful than a restore failure.
      }
    }
    for (const path of cleanup) {
      try {
        await fs.unlink(path);
      } catch {
        // Best-effort cleanup; the primary failure is reported below.
      }
    }
    if (error instanceof UpdateError) throw error;
    throw new UpdateError(
      "update.install_failed",
      `cannot install the miner and scorer library: ${failureMessage(error)}`,
    );
  }
}

/**
 * Restores the previous binary/library pair kept by the most recent update.
 * Both rollback files must exist; never restore a mismatched binary/library.
 */
export async function rollbackBundle(options: {
  installPath: string;
  libraryPath: string;
  fs: UpdateFs;
}): Promise<RolledBackBundle> {
  const { installPath, libraryPath, fs } = options;
  const binaryRollback = rollbackPath(installPath);
  const libraryRollback = rollbackPath(libraryPath);
  const binaryBackup = await fs.stat(binaryRollback);
  const libraryBackup = await fs.stat(libraryRollback);
  if (binaryBackup === null || libraryBackup === null) {
    throw new UpdateError(
      "update.rollback_unavailable",
      `no rollback pair found (${binaryRollback}, ${libraryRollback}); reinstall a pinned version with install.sh --version`,
    );
  }

  const currentBinary = await fs.stat(installPath);
  const currentLibrary = await fs.stat(libraryPath);
  const binaryMode = binaryBackup.mode & 0o777;
  const libraryMode = libraryBackup.mode & 0o777;

  try {
    await fs.rename(binaryRollback, installPath);
    await fs.rename(libraryRollback, libraryPath);
  } catch (error) {
    // If the first rename landed, put the current binary back.
    if (currentBinary !== null && (await fs.stat(installPath)) !== null) {
      try {
        await fs.copyFile(libraryRollback, libraryPath);
        await fs.chmod(libraryPath, currentLibrary?.mode ?? libraryMode);
      } catch {
        // Fall through to the typed error.
      }
    }
    throw new UpdateError(
      "update.rollback_failed",
      `cannot restore the rollback pair: ${failureMessage(error)}`,
    );
  }

  return { binaryMode, libraryMode };
}
