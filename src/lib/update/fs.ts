import { chmod, copyFile, readFile, rename, stat, unlink, writeFile } from "node:fs/promises";

export interface FileStat {
  readonly mode: number;
}

export interface UpdateFs {
  readFile(path: string): Promise<Uint8Array>;
  writeFile(path: string, data: Uint8Array, mode: number): Promise<void>;
  copyFile(from: string, to: string): Promise<void>;
  chmod(path: string, mode: number): Promise<void>;
  rename(from: string, to: string): Promise<void>;
  stat(path: string): Promise<FileStat | null>;
  unlink(path: string): Promise<void>;
}

function isErrnoCode(error: unknown, code: string): boolean {
  return typeof error === "object" && error !== null && "code" in error && error.code === code;
}

export const nodeUpdateFs: UpdateFs = {
  readFile: async (path) => new Uint8Array(await readFile(path)),
  writeFile: async (path, data, mode) => {
    await writeFile(path, data, { mode });
  },
  copyFile: (from, to) => copyFile(from, to),
  chmod: (path, mode) => chmod(path, mode),
  rename: (from, to) => rename(from, to),
  stat: async (path) => {
    try {
      const result = await stat(path);
      return { mode: result.mode };
    } catch (error) {
      if (isErrnoCode(error, "ENOENT")) return null;
      throw error;
    }
  },
  unlink: async (path) => {
    try {
      await unlink(path);
    } catch (error) {
      if (isErrnoCode(error, "ENOENT")) return;
      throw error;
    }
  },
};
