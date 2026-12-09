import { basename } from "node:path";
import { UpdateError } from "./errors";

export function resolveInstallPath(input: {
  env: Record<string, string | undefined>;
  execPath: string;
}): string {
  const override = input.env.GLYPH_MINER_INSTALL_PATH?.trim();
  if (override !== undefined && override.length > 0) return override;
  const executable = basename(input.execPath).toLowerCase();
  if (/^(bun|node)(-debug)?(\.exe)?$/.test(executable)) {
    throw new UpdateError(
      "update.install_path_unknown",
      "cannot determine the installed binary while running from source; run the installed glyph-miner or set GLYPH_MINER_INSTALL_PATH",
    );
  }
  return input.execPath;
}
