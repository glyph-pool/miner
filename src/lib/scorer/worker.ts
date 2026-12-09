import { generateNonce, nextNumericNonce } from "../mining/nonce";
import { GppError } from "../protocol/errors";
import { loadScorerLibrary, type ScorerLibrary, type ScorerScore } from "./abi";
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
  try {
    library = await loadScorerLibrary(input.libraryPath);
  } catch (error) {
    const failure = describe(error);
    scope.postMessage({ type: "unavailable", ...failure });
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
  scope.postMessage({ type: "ready", version: library.version, libraryPath: library.path });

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
      if (best === null || result.ranking < best.ranking) {
        best = {
          score: result.score,
          shift: result.shift,
          ranking: result.ranking,
          nonce: numericDecimal,
        };
      }
      if (BigInt(result.score) <= acceptThreshold) {
        candidates += 1;
        scope.postMessage({
          type: "candidate",
          nonce: numericDecimal,
          solution: attemptNonce.bytes.slice(),
          score: result.score,
          shift: result.shift,
          ranking: result.ranking,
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
