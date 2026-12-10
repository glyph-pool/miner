import { PageTitle, Rule } from "../../components/rule";
import type { ResolvedConfig } from "../../lib/config";
import { configSourceLabel, yesNo } from "../../lib/format";
import type { RigView } from "../../lib/rig";
import { type UpdateUiState, updateStateLabel } from "../../lib/update";
import type { Theme } from "../../theme";

function ConfigRow({
  theme,
  label,
  value,
  source,
}: {
  theme: Theme;
  label: string;
  value: string;
  source: string;
}) {
  return (
    <text fg={theme.dim} wrapMode="none" truncate>
      {` ${label.padEnd(11)}`}
      <span fg={theme.fg}>{value}</span>
      <span fg={theme.dim}>{`  [${configSourceLabel(source)}]`}</span>
    </text>
  );
}

function sourceLabel(rig: RigView): string {
  if (rig.source === "file") return "0600 file";
  if (rig.source === "memory") return "memory only";
  return "not stored";
}

export function SettingsPage({
  theme,
  width,
  config,
  rig,
  notice,
  version,
  installPath,
  update,
}: {
  theme: Theme;
  width: number;
  config: ResolvedConfig;
  rig: RigView;
  notice: string | null;
  version: string;
  installPath: string | null;
  update: UpdateUiState;
}) {
  return (
    <box style={{ flexDirection: "column" }}>
      <PageTitle title="SETTINGS" right="runtime + release" width={width} theme={theme} />
      <Rule width={width} theme={theme} />
      <text fg={theme.dim} wrapMode="none" truncate>
        {" release     "}
        <span fg={theme.fg}>{version}</span>
        <span fg={theme.muted}>{` · ${config.channel}`}</span>
        <span fg={theme.dim}>{` [${configSourceLabel(config.sources.channel)}]`}</span>
        <span fg={theme.muted}>{" · auto "}</span>
        <span fg={theme.fg}>{config.autoUpdate}</span>
        <span fg={theme.dim}>{` [${configSourceLabel(config.sources.autoUpdate)}]`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" install     "}
        <span fg={theme.fg}>{installPath ?? "— (running from source)"}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" update      "}
        <span fg={update.kind === "error" ? theme.boldFg : theme.fg}>
          {updateStateLabel(update)}
        </span>
      </text>
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" [u] check for updates        glyph-miner update installs a release"}
      </text>
      <Rule width={width} theme={theme} />
      <ConfigRow theme={theme} label="api" value={config.apiUrl} source={config.sources.apiUrl} />
      <ConfigRow theme={theme} label="ws" value={config.wsUrl} source={config.sources.wsUrl} />
      <ConfigRow
        theme={theme}
        label="scorer"
        value={config.scorerPath.length > 0 ? config.scorerPath : "bundled (beside executable)"}
        source={config.sources.scorerPath}
      />
      <ConfigRow
        theme={theme}
        label="device"
        value={config.device}
        source={config.sources.device}
      />
      {config.device === "cpu" ? null : (
        <text fg={theme.boldFg} wrapMode="none" truncate>
          {"             GPU scoring is not implemented; gpu/auto mining fails closed"}
        </text>
      )}
      <text fg={theme.dim} wrapMode="none" truncate>
        {" display     "}
        <span fg={theme.fg}>{config.theme}</span>
        <span fg={theme.dim}>{` [${configSourceLabel(config.sources.theme)}]`}</span>
        <span fg={theme.muted}>{" · color "}</span>
        <span fg={theme.fg}>{yesNo(config.color)}</span>
        <span fg={theme.dim}>{` [${configSourceLabel(config.sources.color)}]`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" layout      "}
        <span fg={theme.muted}>{"ascii "}</span>
        <span fg={theme.fg}>{yesNo(config.ascii)}</span>
        <span fg={theme.dim}>{` [${configSourceLabel(config.sources.ascii)}]`}</span>
        <span fg={theme.muted}>{" · reduced motion "}</span>
        <span fg={theme.fg}>{yesNo(config.reducedMotion)}</span>
        <span fg={theme.dim}>{` [${configSourceLabel(config.sources.reducedMotion)}]`}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" rig         "}
        <span fg={theme.fg}>{rig.maskedRigId}</span>
        <span fg={theme.muted}>{` · ${sourceLabel(rig)}`}</span>
        {rig.warning === null ? null : <span fg={theme.boldFg}>{` · ${rig.warning}`}</span>}
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" storage     "}
        <span fg={theme.muted}>{rig.storagePath}</span>
        <span fg={theme.dim}>{" · mode 0600"}</span>
      </text>
      <text fg={theme.dim} wrapMode="none" truncate>
        {" config      "}
        <span fg={theme.fg}>{config.configPath}</span>
        <span fg={theme.muted}>{config.configFileLoaded ? " · loaded" : " · not present"}</span>
      </text>
      <Rule width={width} theme={theme} />
      <text fg={theme.boldFg} wrapMode="none" truncate>
        {" [e] replace rig        [x] forget rig"}
      </text>
      <text fg={notice === null ? theme.dim : theme.muted} wrapMode="none" truncate>
        {notice === null
          ? " replace opens a hidden Rig ID field; forget removes only the local copy"
          : ` ${notice}`}
      </text>
    </box>
  );
}
