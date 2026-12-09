export interface ScorerWorkerStart {
  type: "start";
  input: {
    libraryPath: string;
    jobId: string;
    miningSeed: Uint8Array;
    targets: Uint8Array;
    shiftLimit: number;
    parentAnn: Uint8Array;
    parentShift: number;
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
}

export type ScorerWorkerOutbound =
  | { type: "initializing"; message: string }
  | { type: "ready"; version: string; libraryPath: string }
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
    }
  | { type: "fatal"; code: string; message: string }
  | {
      type: "stopped";
      attempts: number;
      elapsedMs: number;
      nextNonce: string | null;
    };
