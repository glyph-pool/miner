import type { DeviceMode } from "./device";

export interface ScorerWorkerStart {
  type: "start";
  input: {
    /**
     * Ordered shared-library candidates: GLYPH_SCORER_LIB, explicit config,
     * the executable directory, then the XDG cache. The first that loads and
     * reports the expected ABI wins.
     */
    libraryPaths: string[];
    /** Configured device: cpu, gpu, or auto. Validated by select_backend. */
    device: DeviceMode;
    jobId: string;
    miningSeed: Uint8Array;
    targets: Uint8Array;
    shiftLimit: number;
    parentAnn: Uint8Array;
    parentShift: number;
    /** True for the virtual root `(tick=0, index=0xffffffff)` parent. */
    parentIsRoot: boolean;
    publicKey: Uint8Array;
    anchorDigest: Uint8Array;
    threshold: string;
    acceptThreshold: string;
    nonceMin: string;
    nonceMax: string;
    progressIntervalMs?: number;
  };
}

export interface ScorerWorkerStop {
  type: "stop";
}

export type ScorerWorkerInbound = ScorerWorkerStart | ScorerWorkerStop;

export interface ScorerBest {
  score: number;
  shift: number;
  ranking: number;
  nonce: string;
  /** Parent re-rating on the same task data; null on the root fallback. */
  parentError: number | null;
  parentShift: number | null;
}

export type ScorerWorkerOutbound =
  | { type: "initializing"; message: string }
  | {
      type: "ready";
      version: string;
      libraryPath: string;
      abiVersion: number;
      backend: string;
      featureMask: number | null;
      /** Configured device mode that was selected successfully (CPU today). */
      device: DeviceMode;
      /** Device mask advertised by the scorer library. */
      capabilities: number | null;
    }
  | { type: "unavailable"; code: string; message: string }
  | {
      type: "progress";
      attempts: number;
      elapsedMs: number;
      best: ScorerBest | null;
      candidates: number;
      nextNonce: string | null;
    }
  | {
      type: "candidate";
      nonce: string;
      solution: Uint8Array;
      score: number;
      shift: number;
      ranking: number;
      parentError: number | null;
      parentShift: number | null;
    }
  | { type: "fatal"; code: string; message: string }
  | {
      type: "stopped";
      attempts: number;
      elapsedMs: number;
      nextNonce: string | null;
    };
