import { dlopen } from "bun:ffi";
import { homedir } from "node:os";
import { basename, dirname, isAbsolute, join } from "node:path";
import { GppError } from "../protocol/errors";
import { SCORER_ABI_VERSION, SCORER_SOLUTION_THRESHOLD } from "./constants";
import { SCORER_BACKEND_CPU } from "./device";

export { SCORER_ABI_VERSION, SCORER_SOLUTION_THRESHOLD };

export interface ScorerScoreInput {
  targets: Uint8Array;
  shiftLimit: number;
  parentAnn: Uint8Array;
  parentShift: number;
  /** The virtual root has no parent rating to compare against. */
  parentIsRoot: boolean;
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
  /**
   * Parent network rating on the child's task frames, before mutation.
   * `null` only when the loaded library lacks `glyph_score_with_parent` and the
   * root fallback `glyph_score` was used. `0xffff_ffff` is core's sentinel for
   * "parent could not be rated" and must reject the candidate.
   */
  parentError: number | null;
  /** Parent shift from the same re-rating; `null` on the root fallback. */
  parentShift: number | null;
}

export interface ScorerLibrary {
  readonly path: string;
  readonly version: string;
  readonly abiVersion: number;
  readonly backend: string;
  readonly featureMask: number | null;
  /** Device mask advertised by the library; null when the symbol is absent. */
  readonly capabilities: number | null;
  /**
   * Validates a requested device mask (CPU, GPU, or CPU|GPU) against the
   * library and returns the selected mask. Throws `scorer.backend_unavailable`
   * when a requested device is missing; it never substitutes silently.
   */
  selectBackend(requested: number): number;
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
  [-13]: "scorer.backend_unavailable",
};

const SYMBOLS = {
  glyph_scorer_version: { args: [], returns: "cstring" },
  glyph_scorer_abi_version: { args: [], returns: "u32" },
  glyph_scorer_cpu_backend: { args: [], returns: "cstring" },
  glyph_scorer_cpu_feature_mask: { args: [], returns: "u32" },
  glyph_scorer_capabilities: { args: [], returns: "u32" },
  glyph_scorer_select_backend: {
    args: ["u32", "ptr", "ptr", "u64"],
    returns: "i32",
  },
  glyph_scorer_init: { args: ["ptr", "u64", "ptr", "u64"], returns: "i32" },
  glyph_scorer_shutdown: { args: [], returns: "void" },
  glyph_score_with_parent: {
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
      "ptr",
      "ptr",
      "u64",
    ],
    returns: "i32",
  },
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
 * ABI assumed by the miner (ABI v2):
 *   const char *glyph_scorer_version(void);
 *   int32_t glyph_scorer_init(const uint8_t *mining_seed, size_t seed_len,
 *                             char *error, size_t error_len);
 *   int32_t glyph_score_with_parent(
 *                       const uint8_t *targets, size_t targets_len,
 *                       uint32_t shift_limit,
 *                       const uint8_t *parent_ann, size_t parent_ann_len,
 *                       uint32_t parent_shift,
 *                       const uint8_t *public_key, const uint8_t *nonce,
 *                       const uint8_t *anchor_digest, uint32_t threshold,
 *                       uint32_t *out_score, uint32_t *out_shift,
 *                       uint32_t *out_ranking, uint32_t *out_parent_error,
 *                       uint32_t *out_parent_shift, char *error,
 *                       size_t error_len);
 *   int32_t glyph_score(same inputs, three outputs, error, error_len);
 *   void glyph_scorer_shutdown(void);
 * Returns 0 on success, negative on failure. The active context from
 * glyph_scorer_init carries the mining seed; threshold is the provider's
 * maximum allowed error count (pool threshold). `glyph_score_with_parent` is
 * the normal path because the depth gate needs the parent re-rating;
 * `glyph_score` remains only as a root fallback when that symbol is absent.
 * The ABI is pinned with the scorer library; changing it is a versioned
 * operational change, never a silent shim.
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
  const abiSymbol = handle.symbols.glyph_scorer_abi_version;
  const backendSymbol = handle.symbols.glyph_scorer_cpu_backend;
  const featureMaskSymbol = handle.symbols.glyph_scorer_cpu_feature_mask;
  const capabilitiesSymbol = handle.symbols.glyph_scorer_capabilities;
  const selectBackendSymbol = handle.symbols.glyph_scorer_select_backend;
  const initSymbol = handle.symbols.glyph_scorer_init;
  const shutdownSymbol = handle.symbols.glyph_scorer_shutdown;
  const scoreWithParentSymbol = handle.symbols.glyph_score_with_parent;
  const scoreSymbol = handle.symbols.glyph_score;
  const scoreWithParent =
    typeof scoreWithParentSymbol === "function" ? scoreWithParentSymbol : null;
  const scoreOnly = typeof scoreSymbol === "function" ? scoreSymbol : null;
  if (
    typeof versionSymbol !== "function" ||
    typeof abiSymbol !== "function" ||
    typeof backendSymbol !== "function" ||
    typeof initSymbol !== "function" ||
    (scoreWithParent === null && scoreOnly === null)
  ) {
    handle.close();
    throw libraryError(
      "scorer.abi_mismatch",
      "the scorer library does not export glyph_scorer_version, glyph_scorer_abi_version, glyph_scorer_cpu_backend, glyph_scorer_init and glyph_score_with_parent (or a root-only glyph_score fallback)",
    );
  }

  let abiVersion: number;
  try {
    const raw = abiSymbol();
    abiVersion = typeof raw === "number" ? raw : Number(raw);
  } catch (error) {
    handle.close();
    throw libraryError("scorer.version_unreadable", "glyph_scorer_abi_version failed", error);
  }
  if (abiVersion !== SCORER_ABI_VERSION) {
    handle.close();
    throw libraryError(
      "scorer.abi_mismatch",
      `the scorer library exports ABI ${abiVersion}; this miner requires ABI ${SCORER_ABI_VERSION}`,
    );
  }

  let backend: string;
  try {
    const raw = backendSymbol();
    backend = typeof raw === "string" ? raw.trim() : "";
  } catch (error) {
    handle.close();
    throw libraryError("scorer.version_unreadable", "glyph_scorer_cpu_backend failed", error);
  }
  if (backend !== "avx512" && backend !== "avx2" && backend !== "scalar") {
    handle.close();
    throw libraryError(
      "scorer.abi_mismatch",
      `the scorer library reported an unknown CPU backend: ${backend.length > 0 ? backend : "(empty)"}`,
    );
  }

  let featureMask: number | null = null;
  if (typeof featureMaskSymbol === "function") {
    try {
      const raw = featureMaskSymbol();
      featureMask = typeof raw === "number" ? raw : Number(raw);
    } catch {
      featureMask = null;
    }
  }

  let capabilities: number | null = null;
  if (typeof capabilitiesSymbol === "function") {
    try {
      const raw = capabilitiesSymbol();
      capabilities = typeof raw === "number" ? raw : Number(raw);
      if (!Number.isInteger(capabilities)) capabilities = null;
    } catch {
      capabilities = null;
    }
  }

  const selectBackend =
    typeof selectBackendSymbol === "function"
      ? (requested: number): number => {
          const errorBuffer = new Uint8Array(ERROR_CAPACITY);
          const outSelected = new Uint32Array(1);
          let status: unknown;
          try {
            status = selectBackendSymbol(
              requested,
              outSelected,
              errorBuffer,
              BigInt(ERROR_CAPACITY),
            );
          } catch (error) {
            throw libraryError(
              "scorer.backend_unavailable",
              "glyph_scorer_select_backend raised inside the FFI call",
              error,
            );
          }
          const numericStatus = typeof status === "number" ? status : Number(status);
          if (numericStatus !== 0) {
            const detail = readErrorBuffer(errorBuffer);
            throw libraryError(
              SCORER_ERROR_CODES[numericStatus] ?? "scorer.backend_unavailable",
              detail.length > 0 ? detail : `glyph_scorer_select_backend returned ${numericStatus}`,
            );
          }
          const selected = outSelected[0] ?? 0;
          if (selected === 0 || selected !== requested) {
            throw libraryError(
              "scorer.backend_unavailable",
              `glyph_scorer_select_backend selected mask ${selected} for request ${requested}; refusing a partial or substituted device`,
            );
          }
          return selected;
        }
      : (requested: number): number => {
          // ABI v2 libraries export select_backend. Without it, only an
          // unambiguous CPU request is accepted; GPU/auto fail closed because
          // the selection cannot be validated.
          const advertised = capabilities ?? SCORER_BACKEND_CPU;
          const cpuSelected =
            requested === SCORER_BACKEND_CPU && (advertised & SCORER_BACKEND_CPU) !== 0;
          if (!cpuSelected) {
            throw libraryError(
              "scorer.backend_unavailable",
              `this scorer library does not support the requested device mask ${requested} (capabilities ${advertised})`,
            );
          }
          return SCORER_BACKEND_CPU;
        };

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
    abiVersion,
    backend,
    featureMask,
    capabilities,
    selectBackend,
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
      if (
        !Number.isInteger(input.parentShift) ||
        input.parentShift < 0 ||
        input.parentShift > 168
      ) {
        throw libraryError("scorer.invalid_parent_shift", "parentShift must be in 0..168");
      }
      if (input.parentShift > input.shiftLimit) {
        throw libraryError("scorer.invalid_parent_shift", "parentShift must not exceed shiftLimit");
      }
      if (scoreWithParent === null && !input.parentIsRoot) {
        throw libraryError(
          "scorer.abi_mismatch",
          "glyph_score_with_parent is unavailable; refusing to score a non-root parent without a parent rating",
        );
      }
      if (input.threshold < 0n || input.threshold > 0xffff_ffffn) {
        throw libraryError("scorer.threshold", "the scoring threshold does not fit uint32");
      }
      const outScore = new Uint32Array(1);
      const outShift = new Uint32Array(1);
      const outRanking = new Uint32Array(1);
      const outParentError = new Uint32Array(1);
      const outParentShift = new Uint32Array(1);
      const errorBuffer = new Uint8Array(ERROR_CAPACITY);
      let status: unknown;
      let callName: string;
      if (scoreWithParent !== null) {
        callName = "glyph_score_with_parent";
        try {
          status = scoreWithParent(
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
            outParentError,
            outParentShift,
            errorBuffer,
            BigInt(ERROR_CAPACITY),
          );
        } catch (error) {
          throw libraryError(
            "scorer.call_failed",
            "glyph_score_with_parent raised inside the FFI call",
            error,
          );
        }
      } else {
        if (scoreOnly === null) {
          throw libraryError("scorer.abi_mismatch", "no glyph_score symbol is available");
        }
        callName = "glyph_score";
        try {
          status = scoreOnly(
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
      }
      const numericStatus = typeof status === "number" ? status : Number(status);
      if (numericStatus !== 0) {
        const detail = readErrorBuffer(errorBuffer);
        throw libraryError(
          SCORER_ERROR_CODES[numericStatus] ?? "scorer.score_failed",
          detail.length > 0 ? detail : `${callName} returned ${numericStatus}`,
        );
      }
      const score = outScore[0] ?? 0;
      const shift = outShift[0] ?? 0;
      const ranking = outRanking[0] ?? 0;
      const parentError = scoreWithParent === null ? null : (outParentError[0] ?? 0);
      const parentShift = scoreWithParent === null ? null : (outParentShift[0] ?? 0);
      const parentUnrated = parentError === 0xffff_ffff;
      if (
        score > 0xffff ||
        shift > 0xffff ||
        ranking > 0xffff_ffff ||
        (parentShift !== null && !parentUnrated && parentShift > 168)
      ) {
        throw libraryError("scorer.invalid_result", `${callName} returned out-of-range outputs`);
      }
      return { score, shift, ranking, parentError, parentShift };
    },
    shutdown(): void {
      if (typeof shutdownSymbol === "function") shutdownSymbol();
    },
    close(): void {
      handle.close();
    },
  };
}

export interface ScorerLibrarySearch {
  /** Compiled miner path. When set, the executable directory is searched. */
  execPath?: string;
  /** `process.platform` value; libglyph_scorer.so on Linux, .dylib on macOS. */
  platform?: string;
  /** Home directory used for the XDG cache fallback. */
  home?: string;
}

function scorerLibraryFileNameFor(platform: string): string | null {
  if (platform === "linux") return "libglyph_scorer.so";
  if (platform === "darwin") return "libglyph_scorer.dylib";
  return null;
}

/**
 * Writable cache fallback used by the installer/updater and a future embedded
 * extraction path:
 *   $XDG_CACHE_HOME/glyph-pool/scorer/libglyph_scorer.{so,dylib}
 * or ~/.cache/... when XDG_CACHE_HOME is unset or relative.
 */
export function scorerCacheLibraryPath(
  env: Record<string, string | undefined>,
  home: string,
  platform: string,
): string | null {
  const name = scorerLibraryFileNameFor(platform);
  if (name === null) return null;
  const xdg = env.XDG_CACHE_HOME?.trim();
  const base = xdg !== undefined && xdg.length > 0 && isAbsolute(xdg) ? xdg : join(home, ".cache");
  return join(base, "glyph-pool", "scorer", name);
}

/**
 * Ordered scorer library candidates. `GLYPH_SCORER_LIB` is authoritative and
 * never falls back; an explicit `scorer_path` is tried next. With a compiled
 * executable context, the library beside the binary is preferred, then the
 * XDG cache. Missing candidates are not an error here; the worker reports
 * `scorer.unavailable` only after every candidate fails to load.
 */
export function scorerLibraryCandidates(
  env: Record<string, string | undefined>,
  configPath: string,
  search: ScorerLibrarySearch = {},
): string[] {
  const override = env.GLYPH_SCORER_LIB?.trim();
  if (override !== undefined && override.length > 0) return [override];

  const candidates: string[] = [];
  const configured = configPath.trim();
  if (configured.length > 0) candidates.push(configured);

  if (search.execPath !== undefined) {
    const platform = search.platform ?? process.platform;
    const name = scorerLibraryFileNameFor(platform);
    if (name !== null) {
      const executable = basename(search.execPath).toLowerCase();
      if (!/^(bun|node)(-debug)?(\.exe)?$/.test(executable)) {
        candidates.push(join(dirname(search.execPath), name));
      }
      const home = search.home ?? env.HOME ?? homedir();
      const cached = scorerCacheLibraryPath(env, home, platform);
      if (cached !== null) candidates.push(cached);
    }
  }

  return [...new Set(candidates)];
}
