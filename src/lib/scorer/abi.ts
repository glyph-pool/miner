import { dlopen } from "bun:ffi";
import { GppError } from "../protocol/errors";

export interface ScorerScoreInput {
  targets: Uint8Array;
  shiftLimit: number;
  parentAnn: Uint8Array;
  parentShift: number;
  publicKey: Uint8Array;
  nonce: Uint8Array;
  anchorDigest: Uint8Array;
  threshold: bigint;
}

export interface ScorerScore {
  /** Wrong-output count, 0..8760; lower is better. */
  score: number;
  shift: number;
  ranking: number;
}

export interface ScorerLibrary {
  readonly path: string;
  readonly version: string;
  init(miningSeed: Uint8Array): void;
  score(input: ScorerScoreInput): ScorerScore;
  shutdown(): void;
  close(): void;
}

type FFIValue = (...args: unknown[]) => unknown;

export interface ScorerLibraryHandle {
  symbols: Record<string, FFIValue | undefined>;
  close(): void;
}

export type Dlopen = (
  path: string,
  symbols: Record<string, { args: string[]; returns: string }>,
) => ScorerLibraryHandle;

export interface LoadScorerOptions {
  dlopenImpl?: Dlopen;
}

const ERROR_CAPACITY = 512;
export const SCORER_SOLUTION_THRESHOLD = 4350;

const SCORER_ERROR_CODES: Record<number, string> = {
  [-1]: "scorer.invalid_argument",
  [-2]: "scorer.no_context",
  [-3]: "scorer.invalid_task",
  [-4]: "scorer.task_hash_mismatch",
  [-5]: "scorer.invalid_ann",
  [-6]: "scorer.invalid_nonce",
  [-7]: "scorer.invalid_parent_shift",
  [-8]: "scorer.threshold_mismatch",
  [-9]: "scorer.deadline_exceeded",
  [-10]: "scorer.walk_timeout",
  [-11]: "scorer.internal",
  [-12]: "scorer.busy",
};

const SYMBOLS = {
  glyph_scorer_version: { args: [], returns: "cstring" },
  glyph_scorer_init: { args: ["ptr", "u64", "ptr", "u64"], returns: "i32" },
  glyph_scorer_shutdown: { args: [], returns: "void" },
  glyph_score: {
    args: [
      "ptr",
      "u64",
      "u32",
      "ptr",
      "u64",
      "u32",
      "ptr",
      "ptr",
      "ptr",
      "u32",
      "ptr",
      "ptr",
      "ptr",
      "ptr",
      "u64",
    ],
    returns: "i32",
  },
} as const;

function libraryError(code: string, message: string, cause?: unknown): GppError {
  return new GppError(code, message, {
    category: "scorer",
    cause,
  });
}

function readErrorBuffer(buffer: Uint8Array): string {
  const end = buffer.indexOf(0);
  const slice = buffer.subarray(0, end === -1 ? buffer.length : end);
  return Buffer.from(slice).toString("utf8").trim();
}

/**
 * Loads the C++ scorer with bun:ffi. There is no subprocess and no sidecar: the
 * same shared library is called by the TUI worker and by the pool.
 *
 * ABI assumed by the miner (slice-4):
 *   const char *glyph_scorer_version(void);
 *   int32_t glyph_scorer_init(const uint8_t *mining_seed, size_t seed_len,
 *                             char *error, size_t error_len);
 *   int32_t glyph_score(const uint8_t *targets, size_t targets_len,
 *                       uint32_t shift_limit,
 *                       const uint8_t *parent_ann, size_t parent_ann_len,
 *                       uint32_t parent_shift,
 *                       const uint8_t *public_key, const uint8_t *nonce,
 *                       const uint8_t *anchor_digest, uint32_t threshold,
 *                       uint32_t *out_score, uint32_t *out_shift,
 *                       uint32_t *out_ranking, char *error, size_t error_len);
 *   void glyph_scorer_shutdown(void);
 * Returns 0 on success, negative on failure. The active context from
 * glyph_scorer_init carries the mining seed; threshold is the pinned bpp9000
 * solution threshold. The ABI is pinned with the scorer library; changing it is
 * a versioned operational change, never a silent shim.
 */
export async function loadScorerLibrary(
  path: string,
  options: LoadScorerOptions = {},
): Promise<ScorerLibrary> {
  if (path.trim().length === 0) {
    throw libraryError("scorer.library_missing", "no scorer library path is configured");
  }
  let handle: ScorerLibraryHandle;
  try {
    const open: Dlopen =
      options.dlopenImpl ??
      ((libraryPath, symbols) =>
        dlopen(
          libraryPath,
          symbols as Parameters<typeof dlopen>[1],
        ) as unknown as ScorerLibraryHandle);
    handle = await open(
      path,
      SYMBOLS as unknown as Record<string, { args: string[]; returns: string }>,
    );
  } catch (error) {
    throw libraryError("scorer.unavailable", `cannot load the scorer library at ${path}`, error);
  }

  const versionSymbol = handle.symbols.glyph_scorer_version;
  const initSymbol = handle.symbols.glyph_scorer_init;
  const shutdownSymbol = handle.symbols.glyph_scorer_shutdown;
  const scoreSymbol = handle.symbols.glyph_score;
  if (
    typeof versionSymbol !== "function" ||
    typeof initSymbol !== "function" ||
    typeof scoreSymbol !== "function"
  ) {
    handle.close();
    throw libraryError(
      "scorer.abi_mismatch",
      "the scorer library does not export glyph_scorer_version, glyph_scorer_init and glyph_score",
    );
  }

  let version: string;
  try {
    const raw = versionSymbol();
    version = typeof raw === "string" ? raw : "";
  } catch (error) {
    handle.close();
    throw libraryError("scorer.version_unreadable", "glyph_scorer_version failed", error);
  }
  if (version.trim().length === 0) {
    handle.close();
    throw libraryError("scorer.version_unreadable", "glyph_scorer_version returned no version");
  }

  return {
    path,
    version,
    init(miningSeed: Uint8Array): void {
      if (miningSeed.length !== 32) {
        throw libraryError("scorer.invalid_input", "mining seed must be 32 bytes");
      }
      const errorBuffer = new Uint8Array(ERROR_CAPACITY);
      let status: unknown;
      try {
        status = initSymbol(miningSeed, 32n, errorBuffer, BigInt(ERROR_CAPACITY));
      } catch (error) {
        throw libraryError(
          "scorer.init_failed",
          "glyph_scorer_init raised inside the FFI call",
          error,
        );
      }
      const numericStatus = typeof status === "number" ? status : Number(status);
      if (numericStatus !== 0) {
        const detail = readErrorBuffer(errorBuffer);
        throw libraryError(
          "scorer.init_failed",
          detail.length > 0 ? detail : `glyph_scorer_init returned ${numericStatus}`,
        );
      }
    },
    score(input: ScorerScoreInput): ScorerScore {
      if (input.targets.length === 0 || input.parentAnn.length === 0) {
        throw libraryError("scorer.invalid_input", "targets and parent ANN must not be empty");
      }
      if (
        input.publicKey.length !== 32 ||
        input.nonce.length !== 32 ||
        input.anchorDigest.length !== 32
      ) {
        throw libraryError(
          "scorer.invalid_input",
          "public key, nonce and anchor digest must be 32 bytes",
        );
      }
      if (!Number.isInteger(input.shiftLimit) || input.shiftLimit < 0) {
        throw libraryError("scorer.invalid_input", "shiftLimit must be a non-negative integer");
      }
      if (input.threshold < 0n || input.threshold > 0xffff_ffffn) {
        throw libraryError("scorer.threshold", "the scoring threshold does not fit uint32");
      }
      const outScore = new Uint32Array(1);
      const outShift = new Uint32Array(1);
      const outRanking = new Uint32Array(1);
      const errorBuffer = new Uint8Array(ERROR_CAPACITY);
      let status: unknown;
      try {
        status = scoreSymbol(
          input.targets,
          BigInt(input.targets.length),
          input.shiftLimit,
          input.parentAnn,
          BigInt(input.parentAnn.length),
          input.parentShift,
          input.publicKey,
          input.nonce,
          input.anchorDigest,
          Number(input.threshold),
          outScore,
          outShift,
          outRanking,
          errorBuffer,
          BigInt(ERROR_CAPACITY),
        );
      } catch (error) {
        throw libraryError("scorer.call_failed", "glyph_score raised inside the FFI call", error);
      }
      const numericStatus = typeof status === "number" ? status : Number(status);
      if (numericStatus !== 0) {
        const detail = readErrorBuffer(errorBuffer);
        throw libraryError(
          SCORER_ERROR_CODES[numericStatus] ?? "scorer.score_failed",
          detail.length > 0 ? detail : `glyph_score returned ${numericStatus}`,
        );
      }
      const score = outScore[0] ?? 0;
      const shift = outShift[0] ?? 0;
      const ranking = outRanking[0] ?? 0;
      if (score > 0xffff || shift > 0xffff || ranking > 0xffff_ffff) {
        throw libraryError("scorer.invalid_result", "glyph_score returned out-of-range outputs");
      }
      return { score, shift, ranking };
    },
    shutdown(): void {
      if (typeof shutdownSymbol === "function") shutdownSymbol();
    },
    close(): void {
      handle.close();
    },
  };
}

export function scorerLibraryCandidates(
  env: Record<string, string | undefined>,
  configPath: string,
): string[] {
  const configured = env.GLYPH_SCORER_LIB;
  if (configured !== undefined && configured.trim().length > 0) return [configured.trim()];
  const path = configPath.trim();
  return path.length > 0 ? [path] : [];
}
