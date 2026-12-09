import { describe, expect, it } from "vitest";
import {
  type Dlopen,
  loadScorerLibrary,
  SCORER_SOLUTION_THRESHOLD,
  type ScorerLibraryHandle,
  scorerLibraryCandidates,
} from "../src/lib/scorer/abi";

interface FakeState {
  closed: boolean;
  initialized: Uint8Array | null;
  threshold: number | null;
  score: number;
  shift: number;
  ranking: number;
  failWith: number | null;
  errorMessage: string;
}

function fakeDlopen(state: FakeState): Dlopen {
  return (_path, _symbols): ScorerLibraryHandle => ({
    symbols: {
      glyph_scorer_version: () => "glyph-scorer 0.1.0+g0123456789ab",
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
    },
    close: () => {
      state.closed = true;
    },
  });
}

const input = {
  targets: new Uint8Array(8766).fill(1),
  shiftLimit: 6,
  parentAnn: new Uint8Array(34816),
  parentShift: 0,
  publicKey: new Uint8Array(32).fill(1),
  nonce: new Uint8Array(32).fill(2),
  anchorDigest: new Uint8Array(32).fill(3),
  threshold: BigInt(SCORER_SOLUTION_THRESHOLD),
};

describe("scorer FFI adapter", () => {
  it("loads the version, initializes the seed, and maps score outputs", async () => {
    const state: FakeState = {
      closed: false,
      initialized: null,
      threshold: null,
      score: 812,
      shift: 41,
      ranking: 1052684,
      failWith: null,
      errorMessage: "",
    };
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    expect(library.version).toContain("0.1.0");
    const seed = new Uint8Array(32).fill(7);
    library.init(seed);
    expect(state.initialized).toEqual(seed);
    const result = library.score(input);
    expect(result).toEqual({ score: 812, shift: 41, ranking: 1052684 });
    expect(state.threshold).toBe(SCORER_SOLUTION_THRESHOLD);
    library.shutdown();
    library.close();
    expect(state.closed).toBe(true);
  });

  it("maps negative return codes and the C error buffer to a typed scorer error", async () => {
    const state: FakeState = {
      closed: false,
      initialized: null,
      threshold: null,
      score: 0,
      shift: 0,
      ranking: 0,
      failWith: -5,
      errorMessage: "invalid ANN",
    };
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
    const state: FakeState = {
      closed: false,
      initialized: null,
      threshold: null,
      score: 0,
      shift: 0,
      ranking: 0,
      failWith: -2,
      errorMessage: "no seed",
    };
    const library = await loadScorerLibrary("/tmp/libglyph_scorer.so", {
      dlopenImpl: fakeDlopen(state),
    });
    expect(() => library.init(new Uint8Array(32))).toThrowError(/no seed/);
    expect(() => library.score({ ...input, threshold: 0x1_0000_0000n })).toThrowError(
      /does not fit uint32/,
    );
    library.close();
  });

  it("reports an ABI mismatch when required symbols are missing", async () => {
    const dlopenImpl: Dlopen = () => ({
      symbols: { glyph_scorer_version: () => "x" },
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
});
