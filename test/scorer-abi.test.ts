import { describe, expect, it } from "vitest";
import {
  type Dlopen,
  loadScorerLibrary,
  SCORER_SOLUTION_THRESHOLD,
  type ScorerLibraryHandle,
  scorerLibraryCandidates,
} from "../src/lib/scorer/abi";
import { SCORER_BACKEND_CPU, SCORER_BACKEND_GPU } from "../src/lib/scorer/device";

interface FakeState {
  closed: boolean;
  initialized: Uint8Array | null;
  threshold: number | null;
  score: number;
  shift: number;
  ranking: number;
  parentError: number;
  parentShift: number;
  failWith: number | null;
  errorMessage: string;
  withParent: boolean;
  abiVersion: number;
  plainCalls: number;
  parentCalls: number;
  capabilities: number;
  backendError: string;
  selectCalls: number[];
}

function fakeDlopen(state: FakeState): Dlopen {
  return (_path, _symbols): ScorerLibraryHandle => {
    const symbols: Record<string, (...args: unknown[]) => unknown> = {
      glyph_scorer_version: () => "glyph-scorer 0.2.0+g0123456789ab",
      glyph_scorer_abi_version: () => state.abiVersion,
      glyph_scorer_cpu_backend: () => "avx2",
      glyph_scorer_cpu_feature_mask: () => 3,
      glyph_scorer_capabilities: () => state.capabilities,
      glyph_scorer_select_backend: (...args: unknown[]) => {
        const requested = args[0] as number;
        state.selectCalls.push(requested);
        const outSelected = args[1] as Uint32Array;
        const error = args[2] as Uint8Array;
        const missing = requested & ~state.capabilities;
        if (requested === 0 || missing !== 0) {
          Buffer.from(state.backendError).copy(error);
          return -13;
        }
        outSelected[0] = requested;
        return 0;
      },
      glyph_scorer_init: (...args: unknown[]) => {
        state.initialized = new Uint8Array(args[0] as Uint8Array);
        if (state.failWith === -2) {
          const error = args[2] as Uint8Array;
          Buffer.from("no seed").copy(error);
          return -2;
        }
        return 0;
      },
      glyph_scorer_shutdown: () => undefined,
      glyph_score: (...args: unknown[]) => {
        state.plainCalls += 1;
        state.threshold = args[9] as number;
        if (state.failWith !== null && state.failWith !== -2) {
          const error = args[13] as Uint8Array;
          Buffer.from(state.errorMessage).copy(error);
          return state.failWith;
        }
        (args[10] as Uint32Array)[0] = state.score;
        (args[11] as Uint32Array)[0] = state.shift;
        (args[12] as Uint32Array)[0] = state.ranking;
        return 0;
      },
    };
    if (state.withParent) {
      symbols.glyph_score_with_parent = (...args: unknown[]) => {
        state.parentCalls += 1;
        state.threshold = args[9] as number;
        if (state.failWith !== null && state.failWith !== -2) {
          const error = args[15] as Uint8Array;
          Buffer.from(state.errorMessage).copy(error);
          return state.failWith;
        }
        (args[10] as Uint32Array)[0] = state.score;
        (args[11] as Uint32Array)[0] = state.shift;
        (args[12] as Uint32Array)[0] = state.ranking;
        (args[13] as Uint32Array)[0] = state.parentError;
        (args[14] as Uint32Array)[0] = state.parentShift;
        return 0;
      };
    }
    return {
      symbols,
      close: () => {
        state.closed = true;
      },
    };
  };
}

function fakeState(overrides: Partial<FakeState> = {}): FakeState {
  return {
    closed: false,
    initialized: null,
    threshold: null,
    score: 812,
    shift: 41,
    ranking: 1052684,
    parentError: 900,
    parentShift: 40,
    failWith: null,
    errorMessage: "",
    withParent: true,
    abiVersion: 2,
    plainCalls: 0,
    parentCalls: 0,
    capabilities: SCORER_BACKEND_CPU,
    backendError: "requested backend is not available in this build",
    selectCalls: [],
    ...overrides,
  };
}

const input = {
  targets: new Uint8Array(8766).fill(1),
  shiftLimit: 6,
  parentAnn: new Uint8Array(34816),
  parentShift: 0,
  parentIsRoot: false,
  publicKey: new Uint8Array(32).fill(1),
  nonce: new Uint8Array(32).fill(2),
  anchorDigest: new Uint8Array(32).fill(3),
  threshold: BigInt(SCORER_SOLUTION_THRESHOLD),
};

describe("scorer FFI adapter", () => {
  it("uses glyph_score_with_parent and maps child and parent ratings", async () => {
    const state = fakeState();
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    expect(library.version).toContain("0.2.0");
    expect(library.abiVersion).toBe(2);
    expect(library.backend).toBe("avx2");
    expect(library.featureMask).toBe(3);
    const seed = new Uint8Array(32).fill(7);
    library.init(seed);
    expect(state.initialized).toEqual(seed);
    expect(library.score(input)).toEqual({
      score: 812,
      shift: 41,
      ranking: 1052684,
      parentError: 900,
      parentShift: 40,
    });
    expect(state.parentCalls).toBe(1);
    expect(state.plainCalls).toBe(0);
    expect(state.threshold).toBe(SCORER_SOLUTION_THRESHOLD);
    library.shutdown();
    library.close();
    expect(state.closed).toBe(true);
  });

  it("selects CPU and fails closed for GPU or auto requests", async () => {
    const state = fakeState();
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    expect(library.capabilities).toBe(SCORER_BACKEND_CPU);
    expect(library.selectBackend(SCORER_BACKEND_CPU)).toBe(SCORER_BACKEND_CPU);
    expect(() => library.selectBackend(SCORER_BACKEND_GPU)).toThrowError(
      /requested backend is not available/,
    );
    expect(() => library.selectBackend(SCORER_BACKEND_CPU | SCORER_BACKEND_GPU)).toThrowError(
      /not available/,
    );
    expect(state.selectCalls).toEqual([
      SCORER_BACKEND_CPU,
      SCORER_BACKEND_GPU,
      SCORER_BACKEND_CPU | SCORER_BACKEND_GPU,
    ]);
    library.close();
  });

  it("fails closed for GPU when the library lacks select_backend", async () => {
    const capabilities: Array<number> = [];
    const dlopenImpl: Dlopen = () => ({
      symbols: {
        glyph_scorer_version: () => "glyph-scorer 0.2.0+g0123456789ab",
        glyph_scorer_abi_version: () => 2,
        glyph_scorer_cpu_backend: () => "scalar",
        glyph_scorer_init: () => 0,
        glyph_scorer_shutdown: () => undefined,
        glyph_score: () => 0,
      },
      close: () => capabilities.push(1),
    });
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", { dlopenImpl });
    expect(library.capabilities).toBeNull();
    expect(library.selectBackend(SCORER_BACKEND_CPU)).toBe(SCORER_BACKEND_CPU);
    expect(() => library.selectBackend(SCORER_BACKEND_GPU)).toThrowError(
      /does not support the requested device mask 2/,
    );
    library.close();
    expect(capabilities).toEqual([1]);
  });

  it("maps the parent-unrated sentinel without repairing it", async () => {
    const state = fakeState({ parentError: 0xffff_ffff, parentShift: 0xffff_ffff });
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    const result = library.score(input);
    expect(result.parentError).toBe(0xffff_ffff);
    expect(result.parentShift).toBe(0xffff_ffff);
    library.close();
  });

  it("falls back to glyph_score only for a root parent", async () => {
    const state = fakeState({ withParent: false });
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    expect(() => library.score(input)).toThrowError(/glyph_score_with_parent is unavailable/);
    const result = library.score({ ...input, parentIsRoot: true });
    expect(result).toEqual({
      score: 812,
      shift: 41,
      ranking: 1052684,
      parentError: null,
      parentShift: null,
    });
    expect(state.plainCalls).toBe(1);
    library.close();
  });

  it("maps negative return codes and the C error buffer to a typed scorer error", async () => {
    const state = fakeState({ failWith: -5, errorMessage: "invalid ANN" });
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    library.init(new Uint8Array(32));
    try {
      library.score(input);
      throw new Error("expected a scorer rejection");
    } catch (error) {
      expect(error).toMatchObject({ code: "scorer.invalid_ann", message: "invalid ANN" });
    }
    library.close();
  });

  it("rejects a missing context init, bad seed length, and a threshold beyond uint32", async () => {
    const state = fakeState({ failWith: -2, errorMessage: "no seed" });
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    expect(() => library.init(new Uint8Array(32))).toThrowError(/no seed/);
    expect(() => library.score({ ...input, threshold: 0x1_0000_0000n })).toThrowError(
      /does not fit uint32/,
    );
    library.close();
  });

  it("rejects a parent shift outside the job shift limit", async () => {
    const state = fakeState();
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    expect(() => library.score({ ...input, parentShift: 7 })).toThrowError(
      /must not exceed shiftLimit/,
    );
    library.close();
  });

  it("requires ABI version 2", async () => {
    const state = fakeState({ abiVersion: 1 });
    await expect(
      loadScorerLibrary("/tmp/libglyph_scorer.so", { dlopenImpl: fakeDlopen(state) }),
    ).rejects.toMatchObject({
      code: "scorer.abi_mismatch",
      message: expect.stringMatching(/ABI 1.*requires ABI 2/),
    });
  });

  it("requires a byte-exact 32-byte nonce", async () => {
    const state = fakeState();
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    expect(() => library.score({ ...input, nonce: new Uint8Array(31) })).toThrowError(
      /must be 32 bytes/,
    );
    library.close();
  });

  it("reports an ABI mismatch when no scoring symbols exist", async () => {
    const dlopenImpl: Dlopen = () => ({
      symbols: {
        glyph_scorer_version: () => "x",
        glyph_scorer_abi_version: () => 2,
        glyph_scorer_cpu_backend: () => "scalar",
      },
      close: () => undefined,
    });
    await expect(
      loadScorerLibrary("/tmp/libglyph_scorer.so", { dlopenImpl }),
    ).rejects.toMatchObject({ code: "scorer.abi_mismatch" });
  });

  it("prefers GLYPH_SCORER_LIB over the configured path", () => {
    expect(scorerLibraryCandidates({ GLYPH_SCORER_LIB: "/lib/a.so" }, "/lib/b.so")).toEqual([
      "/lib/a.so",
    ]);
    expect(scorerLibraryCandidates({}, "/lib/b.so")).toEqual(["/lib/b.so"]);
    expect(scorerLibraryCandidates({}, "")).toEqual([]);
  });

  it("resolves the executable directory and the XDG cache after explicit paths", () => {
    expect(
      scorerLibraryCandidates({}, "", {
        execPath: "/opt/glyph/bin/glyph-miner",
        platform: "linux",
        home: "/home/tester",
      }),
    ).toEqual([
      "/opt/glyph/bin/libglyph_scorer.so",
      "/home/tester/.cache/glyph-pool/scorer/libglyph_scorer.so",
    ]);
    expect(
      scorerLibraryCandidates({ XDG_CACHE_HOME: "/cache" }, "", {
        execPath: "/opt/glyph/bin/glyph-miner",
        platform: "darwin",
        home: "/home/tester",
      }),
    ).toEqual([
      "/opt/glyph/bin/libglyph_scorer.dylib",
      "/cache/glyph-pool/scorer/libglyph_scorer.dylib",
    ]);
    // Running from source must not treat the Bun directory as an install dir.
    expect(
      scorerLibraryCandidates({}, "/lib/explicit.so", {
        execPath: "/usr/local/bin/bun",
        platform: "linux",
        home: "/home/tester",
      }),
    ).toEqual(["/lib/explicit.so", "/home/tester/.cache/glyph-pool/scorer/libglyph_scorer.so"]);
  });
});
