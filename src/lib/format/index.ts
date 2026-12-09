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
