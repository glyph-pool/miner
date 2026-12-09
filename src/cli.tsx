import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { createCliRenderer } from "@opentui/core";
import { createRoot } from "@opentui/react";
import pkg from "../package.json";
import { App } from "./app";
import { AuthError } from "./lib/auth";
import { SessionManager } from "./lib/auth/session";
import {
  ConfigError,
  configHelp,
  parseCliArgs,
  type ResolvedConfig,
  resolveConfig,
} from "./lib/config";
import { SessionStore } from "./lib/secrets";

function readConfigFile(path: string): string | null {
  try {
    return readFileSync(path, "utf8");
  } catch (error) {
    if (error instanceof Error && "code" in error && error.code === "ENOENT") return null;
    throw new ConfigError("config.unreadable", `cannot read config file ${path}`);
  }
}

async function main(): Promise<void> {
  const argv = Bun.argv.slice(2);

  const cli = parseCliArgs(argv);
  if (cli.help) {
    process.stdout.write(`${configHelp()}\n`);
    return;
  }
  if (cli.version) {
    process.stdout.write(`glyph-miner ${pkg.version}\n`);
    return;
  }

  const config: ResolvedConfig = resolveConfig({
    argv,
    env: process.env,
    home: homedir(),
    readFile: readConfigFile,
  });

  const store = new SessionStore();
  const manager = new SessionManager({
    apiOrigin: config.apiUrl,
    store,
    prefillUsername: config.username,
  });

  const restored = await manager.restore();
  const renderer = await createCliRenderer({
    exitOnCtrlC: false,
    screenMode: "alternate-screen",
  });

  let quitting = false;
  const quit = (): void => {
    if (quitting) return;
    quitting = true;
    renderer.destroy();
    void renderer.closed.then(() => process.exit(0));
  };

  createRoot(renderer).render(
    <App
      config={config}
      manager={manager}
      initialView={restored.view}
      initialError={restored.error}
      onQuit={quit}
    />,
  );
}

main().catch((error: unknown) => {
  if (error instanceof ConfigError) {
    process.stderr.write(`glyph-miner: ${error.code} ${error.message}\n`);
  } else if (error instanceof AuthError) {
    process.stderr.write(`glyph-miner: ${error.code} ${error.message}\n`);
  } else {
    const message = error instanceof Error ? error.message : String(error);
    process.stderr.write(`glyph-miner: ${message}\n`);
  }
  process.exit(1);
});
