import type { TokenSource } from "../secrets";

export type { TokenSource };

const TOKEN_SOURCE_LABEL: Record<TokenSource, string> = {
  keyring: "OS keyring",
  file: "credentials file (0600)",
  memory: "memory only (this run)",
  none: "none",
};

export function tokenSourceLabel(source: TokenSource): string {
  return TOKEN_SOURCE_LABEL[source];
}

const SOURCE_LABEL: Record<string, string> = {
  cli: "cli",
  env: "env",
  file: "config.toml",
  default: "default",
};

export function configSourceLabel(source: string): string {
  return SOURCE_LABEL[source] ?? source;
}

export function yesNo(value: boolean): string {
  return value ? "on" : "off";
}
