import type { BorderCharacters } from "@opentui/core";
import type { ThemeName } from "../lib/config";

export interface Theme {
  name: ThemeName;
  fg: string;
  muted: string;
  dim: string;
  border: string;
  inverseFg: string;
  inverseBg: string;
  boldFg: string;
  ascii: boolean;
  borderChars: BorderCharacters | undefined;
}

const ASCII_BORDER: BorderCharacters = {
  topLeft: "+",
  topRight: "+",
  bottomLeft: "+",
  bottomRight: "+",
  horizontal: "-",
  vertical: "|",
  topT: "+",
  bottomT: "+",
  leftT: "+",
  rightT: "+",
  cross: "+",
};

const GRAPHITE = {
  fg: "#d8d8d8",
  muted: "#9a9a9a",
  dim: "#6e6e6e",
  border: "#5a5a5a",
  inverseFg: "#101010",
  inverseBg: "#d8d8d8",
};

export function createTheme(name: ThemeName, ascii: boolean): Theme {
  const palette =
    name === "high-contrast"
      ? {
          fg: "#ffffff",
          muted: "#e0e0e0",
          dim: "#b0b0b0",
          border: "#9a9a9a",
          inverseFg: "#000000",
          inverseBg: "#ffffff",
        }
      : GRAPHITE;

  return {
    name,
    ...palette,
    boldFg: "#ffffff",
    ascii,
    borderChars: ascii ? ASCII_BORDER : undefined,
  };
}
