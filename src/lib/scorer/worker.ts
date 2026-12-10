import { generateNonce, nextNumericNonce } from "../mining/nonce";
import { GppError } from "../protocol/errors";
import { loadScorerLibrary, type ScorerLibrary, type ScorerScore } from "./abi";
import { deviceRequestMask } from "./device";
import { candidateBeatsBest, evaluateCandidate } from "./rating";
import type {
  ScorerBest,
  ScorerWorkerInbound,
  ScorerWorkerOutbound,
  ScorerWorkerStart,
} from "./worker-protocol";

interface WorkerScope {
  postMessage(message: ScorerWorkerOutbound): void;
  onmessage: ((event: MessageEvent<ScorerWorkerInbound>) => void) | null;
}

const scope = globalThis as unknown as WorkerScope;

let stopped = false;
let running = false;

function describe(error: unknown): { code: string; message: string } {
  if (error instanceof GppError) return { code: error.code, message: error.message };
  if (error instanceof Error) return { code: "mining.worker_error", message: error.message };
  return { code: "mining.worker_error", message: String(error) };
}

async function run(start: ScorerWorkerStart): Promise<void> {
  if (running) return;
  running = true;
  const input = start.input;
  let library: ScorerLibrary;
  const libraryCandidates = input.libraryPaths.filter((path) => path.trim().length > 0);
  if (libraryCandidates.length === 0) {
    scope.postMessage({
      type: "unavailable",
      code: "scorer.library_missing",
      message:
        "no scorer library is configured; set GLYPH_SCORER_LIB or reinstall glyph-miner with install.sh",
    });
    running = false;
    return;
  }
  const failures: string[] = [];
  let loaded: ScorerLibrary | null = null;
  let lastFailure: { code: string; message: string } | null = null;
  for (const candidate of libraryCandidates) {
    try {
      loaded = await loadScorerLibrary(candidate);
      break;
    } catch (error) {
      lastFailure = describe(error);
      failures.push(`${candidate}: ${lastFailure.message}`);
    }
  }
  if (loaded === null) {
    scope.postMessage({
      type: "unavailable",
      code:
        libraryCandidates.length === 1
          ? (lastFailure?.code ?? "scorer.unavailable")
          : "scorer.unavailable",
      message: `cannot load the scorer library; tried ${failures.join("; ")}`,
    });
    running = false;
    return;
  }
  library = loaded;
  // Device selection is fail-closed: a gpu/auto request that the library does
  // not advertise never falls back to CPU scoring.
  try {
    library.selectBackend(deviceRequestMask(input.device));
  } catch (error) {
    const failure = describe(error);
    scope.postMessage({
      type: "unavailable",
      code: failure.code,
      message: `${input.device} device requested: ${failure.message}`,
    });
    library.close();
    running = false;
    return;
  }
  if (input.miningSeed.length !== 32) {
    scope.postMessage({
      type: "fatal",
      code: "scorer.invalid_seed",
      message: "job mining seed must be 32 bytes",
    });
    library.close();
    running = false;
    return;
  }
  scope.postMessage({ type: "initializing", message: "deriving the epoch random pool" });
  try {
    library.init(input.miningSeed);
  } catch (error) {
    const failure = describe(error);
    scope.postMessage({ type: "unavailable", ...failure });
    library.close();
    running = false;
    return;
  }
  scope.postMessage({
    type: "ready",
    version: library.version,
    libraryPath: library.path,
    abiVersion: library.abiVersion,
    backend: library.backend,
    featureMask: library.featureMask,
    device: input.device,
    capabilities: library.capabilities,
  });

  let threshold: bigint;
  let acceptThreshold: bigint;
  let nonceMin: bigint;
  let nonceMax: bigint;
  try {
    threshold = BigInt(input.threshold);
    acceptThreshold = BigInt(input.acceptThreshold);
    nonceMin = BigInt(input.nonceMin);
    nonceMax = BigInt(input.nonceMax);
  } catch {
    scope.postMessage({
      type: "fatal",
      code: "mining.nonce_range",
      message: "invalid job nonce range",
    });
    library.close();
    running = false;
    return;
  }
  if (nonceMin > nonceMax) {
    scope.postMessage({
      type: "fatal",
      code: "mining.nonce_range",
      message: "job nonce min exceeds max",
    });
    library.close();
    running = false;
    return;
  }

  let numeric = nonceMin;
  let attemptNonce = generateNonce(numeric);
  let nextNumeric: bigint | null = nextNumericNonce(numeric, nonceMin, nonceMax);
  let attempts = 0;
  let candidates = 0;
  let best: ScorerBest | null = null;
  const startedAt = performance.now();
  let lastProgress = startedAt;
  const progressInterval = input.progressIntervalMs ?? 250;

  try {
    while (!stopped && numeric <= nonceMax) {
      let result: ScorerScore;
      try {
        result = library.score({
          targets: input.targets,
          shiftLimit: input.shiftLimit,
          parentAnn: input.parentAnn,
          parentShift: input.parentShift,
          parentIsRoot: input.parentIsRoot,
          publicKey: input.publicKey,
          nonce: attemptNonce.bytes,
          anchorDigest: input.anchorDigest,
          threshold,
        });
      } catch (error) {
        const failure = describe(error);
        scope.postMessage({ type: "fatal", ...failure });
        break;
      }
      attempts += 1;
      const numericDecimal = attemptNonce.numericDecimal;
      const gate = evaluateCandidate({
        rating: result,
        shiftLimit: input.shiftLimit,
        threshold: acceptThreshold,
        parentIsRoot: input.parentIsRoot,
        jobParentShift: input.parentShift,
      });
      if (!gate.ok && gate.reason === "parent_shift_mismatch") {
        // The scorer rated a different parent shift than the job carries; this
        // is an ABI/job binding failure, not a share outcome.
        scope.postMessage({
          type: "fatal",
          code: "scorer.parent_shift_mismatch",
          message: `the scorer returned parent shift ${result.parentShift}, expected ${input.parentShift}`,
        });
        break;
      }
      if (gate.ok) {
        if (best === null || candidateBeatsBest(result, best)) {
          best = {
            score: result.score,
            shift: result.shift,
            ranking: result.ranking,
            nonce: numericDecimal,
            parentError: result.parentError,
            parentShift: result.parentShift,
          };
        }
        candidates += 1;
        scope.postMessage({
          type: "candidate",
          nonce: numericDecimal,
          // The full 32-byte Qubic nonce, never the uint64 search-index hint.
          solution: attemptNonce.bytes,
          score: result.score,
          shift: result.shift,
          ranking: result.ranking,
          parentError: result.parentError,
          parentShift: result.parentShift,
        });
      }

      nextNumeric = nextNumericNonce(numeric, nonceMin, nonceMax);
      if (nextNumeric === null) break;
      numeric = nextNumeric;
      attemptNonce = generateNonce(numeric);
      nextNumeric = nextNumericNonce(numeric, nonceMin, nonceMax);

      const now = performance.now();
      if (now - lastProgress >= progressInterval) {
        lastProgress = now;
        scope.postMessage({
          type: "progress",
          attempts,
          elapsedMs: now - startedAt,
          best,
          candidates,
          nextNonce: nextNumeric?.toString() ?? null,
        });
      }
      if (attempts % 32 === 0) await Bun.sleep(0);
    }
  } finally {
    try {
      library.shutdown();
    } finally {
      library.close();
    }
  }

  scope.postMessage({
    type: "stopped",
    attempts,
    elapsedMs: performance.now() - startedAt,
    nextNonce: nextNumeric?.toString() ?? null,
  });
  running = false;
}

scope.onmessage = (event: MessageEvent<ScorerWorkerInbound>) => {
  const message = event.data;
  if (message.type === "stop") {
    stopped = true;
    return;
  }
  if (message.type === "start") {
    void run(message);
  }
};
