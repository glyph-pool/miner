export type GppErrorCategory =
  | "transport"
  | "protocol"
  | "auth"
  | "pool"
  | "provider"
  | "scorer"
  | "artifact"
  | "mining"
  | "ui";

export interface GppErrorOptions {
  category?: GppErrorCategory;
  retryable?: boolean;
  closeCode?: number | null;
  retryAfterMs?: number | null;
  cause?: unknown;
  detail?: Record<string, string | number | boolean>;
}

/**
 * One typed failure for every miner-side subsystem. `code` is the branch point;
 * messages are human-readable and never stable.
 */
export class GppError extends Error {
  readonly code: string;
  readonly category: GppErrorCategory;
  readonly retryable: boolean;
  readonly closeCode: number | null;
  readonly retryAfterMs: number | null;
  readonly detail: Record<string, string | number | boolean>;

  constructor(code: string, message: string, options: GppErrorOptions = {}) {
    super(message, options.cause === undefined ? undefined : { cause: options.cause });
    this.name = "GppError";
    this.code = code;
    this.category = options.category ?? categoryForCode(code);
    this.retryable = options.retryable ?? false;
    this.closeCode = options.closeCode ?? null;
    this.retryAfterMs = options.retryAfterMs ?? null;
    this.detail = options.detail ?? {};
  }

  toJSON(): {
    code: string;
    category: GppErrorCategory;
    message: string;
    retryable: boolean;
    detail: Record<string, string | number | boolean>;
  } {
    return {
      code: this.code,
      category: this.category,
      message: this.message,
      retryable: this.retryable,
      detail: this.detail,
    };
  }
}

function categoryForCode(code: string): GppErrorCategory {
  const prefix = code.slice(0, code.indexOf("."));
  switch (prefix) {
    case "transport":
    case "protocol":
    case "auth":
    case "pool":
    case "provider":
    case "scorer":
    case "artifact":
    case "mining":
    case "ui":
      return prefix;
    default:
      return "protocol";
  }
}

export interface CloseDescription {
  name: string;
  retryable: boolean;
  terminalForToken: boolean;
  resumeUnknown: boolean;
  freshHello: boolean;
}

const CLOSE_CODES: Record<number, CloseDescription> = {
  1000: {
    name: "NORMAL",
    retryable: false,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  1001: {
    name: "GOING_AWAY",
    retryable: true,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  1003: {
    name: "UNSUPPORTED_DATA",
    retryable: false,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  1009: {
    name: "FRAME_TOO_LARGE",
    retryable: false,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  1013: {
    name: "TRY_AGAIN_LATER",
    retryable: true,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  4000: {
    name: "AUTH_REQUIRED",
    retryable: false,
    terminalForToken: true,
    resumeUnknown: false,
    freshHello: false,
  },
  4001: {
    name: "AUTH_INVALID",
    retryable: false,
    terminalForToken: true,
    resumeUnknown: false,
    freshHello: false,
  },
  4002: {
    name: "AUTH_EXPIRED",
    retryable: false,
    terminalForToken: true,
    resumeUnknown: false,
    freshHello: false,
  },
  4003: {
    name: "VERSION_UNSUPPORTED",
    retryable: false,
    terminalForToken: true,
    resumeUnknown: false,
    freshHello: false,
  },
  4004: {
    name: "PROTOCOL_VIOLATION",
    retryable: false,
    terminalForToken: true,
    resumeUnknown: false,
    freshHello: false,
  },
  4005: {
    name: "RATE_LIMITED",
    retryable: true,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  4006: {
    name: "HEARTBEAT_TIMEOUT",
    retryable: true,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  4007: {
    name: "SESSION_REPLACED",
    retryable: false,
    terminalForToken: true,
    resumeUnknown: false,
    freshHello: false,
  },
  4008: {
    name: "RESUME_UNKNOWN",
    retryable: true,
    terminalForToken: false,
    resumeUnknown: true,
    freshHello: true,
  },
  4009: {
    name: "SERVER_DRAINING",
    retryable: true,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  4010: {
    name: "PROVIDER_UNAVAILABLE",
    retryable: true,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  4011: {
    name: "SERVER_OVERLOADED",
    retryable: true,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: false,
  },
  4012: {
    name: "SESSION_EXPIRED",
    retryable: true,
    terminalForToken: false,
    resumeUnknown: false,
    freshHello: true,
  },
};

export function describeClose(code: number): CloseDescription | null {
  return CLOSE_CODES[code] ?? null;
}

export function isTerminalClose(code: number): boolean {
  const description = describeClose(code);
  return description === null ? false : description.terminalForToken;
}

export function closeCodeForError(error: GppError): number | null {
  if (error.closeCode !== null) return error.closeCode;
  switch (error.code) {
    case "auth.rig_token_missing":
    case "auth.token_missing":
      return 4000;
    case "auth.invalid_token":
      return 4001;
    case "protocol.version":
      return 4003;
    case "protocol.violation":
    case "protocol.decode":
      return 4004;
    case "transport.heartbeat_timeout":
      return 4006;
    default:
      return null;
  }
}

export function errorMessage(error: unknown): string {
  if (error instanceof GppError) return `${error.code}: ${error.message}`;
  if (error instanceof Error) return error.message;
  return String(error);
}
