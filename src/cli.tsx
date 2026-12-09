import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { createCliRenderer } from "@opentui/core";
import { createRoot } from "@opentui/react";
import { App } from "./app";
import {
  ConfigError,
  configHelp,
  parseCliArgs,
  type ResolvedConfig,
  resolveConfig,
} from "./lib/config";
import { RigError, RigManager, RigStore } from "./lib/rig";
import { runUpdateCommand } from "./lib/update/cli";
import { UpdateError } from "./lib/update/errors";
import { resolveInstallPath } from "./lib/update/install-path";
import { MINER_VERSION } from "./lib/version";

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

  if (argv[0] === "update") {
    const code = await runUpdateCommand(argv.slice(1), {
      env: process.env,
      execPath: process.execPath,
      home: homedir(),
      currentVersion: MINER_VERSION,
      readFile: readConfigFile,
      stdout: (line) => process.stdout.write(`${line}\n`),
    });
    process.exit(code);
  }

  const cli = parseCliArgs(argv);
  if (cli.help) {
    process.stdout.write(`${configHelp()}\n`);
    return;
  }
  if (cli.version) {
    process.stdout.write(`glyph-miner ${MINER_VERSION}\n`);
    return;
  }

  const config: ResolvedConfig = resolveConfig({
    argv,
    env: process.env,
    home: homedir(),
    readFile: readConfigFile,
  });

  let installPath: string | null = null;
  try {
    installPath = resolveInstallPath({ env: process.env, execPath: process.execPath });
  } catch {
    installPath = null;
  }

  const manager = new RigManager({
    apiOrigin: config.apiUrl,
    store: new RigStore(),
    rigId: config.rigId.length > 0 ? config.rigId : null,
  });

  const view = await manager.restore();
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
      initialView={view}
      installPath={installPath}
      onQuit={quit}
    />,
  );
}

main().catch((error: unknown) => {
  if (error instanceof ConfigError) {
    process.stderr.write(`glyph-miner: ${error.code} ${error.message}\n`);
  } else if (error instanceof RigError) {
    process.stderr.write(`glyph-miner: ${error.code} ${error.message}\n`);
  } else if (error instanceof UpdateError) {
    process.stderr.write(`glyph-miner: ${error.code} ${error.message}\n`);
  } else {
    const message = error instanceof Error ? error.message : String(error);
    process.stderr.write(`glyph-miner: ${message}\n`);
  }
  process.exit(1);
});
