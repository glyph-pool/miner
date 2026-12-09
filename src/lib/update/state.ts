import type { Channel } from "./channels";

export type UpdateUiState =
  | { kind: "idle" }
  | { kind: "checking" }
  | { kind: "up-to-date"; version: string; checkedAt: string }
  | { kind: "available"; version: string; channel: Channel; checkedAt: string }
  | { kind: "ahead"; version: string; channel: Channel; checkedAt: string }
  | { kind: "error"; code: string; message: string };

export function updateStateLabel(state: UpdateUiState): string {
  switch (state.kind) {
    case "idle":
      return "not checked";
    case "checking":
      return "checking manifest";
    case "up-to-date":
      return `up to date · checked ${state.checkedAt}`;
    case "available":
      return `update ${state.version} available (${state.channel}) · checked ${state.checkedAt}`;
    case "ahead":
      return `installed is ahead of ${state.channel} ${state.version} · checked ${state.checkedAt}`;
    case "error":
      return `${state.code} · ${state.message}`;
  }
}
