import { describe, expect, it } from "vitest";
import {
  candidateBeatsBest,
  evaluateCandidate,
  PARENT_RATING_UNAVAILABLE,
} from "../src/lib/scorer/rating";

const base = {
  score: 1000,
  shift: 3,
  ranking: 10,
  parentError: 1200,
  parentShift: 3,
};

const gate = {
  shiftLimit: 6,
  threshold: 4350n,
  parentIsRoot: false,
  jobParentShift: 3,
};

describe("candidate rating gate", () => {
  it("rejects a child that does not strictly beat the parent", () => {
    expect(evaluateCandidate({ rating: { ...base, score: 1200 }, ...gate })).toEqual({
      ok: false,
      reason: "parent_not_beaten",
    });
    expect(evaluateCandidate({ rating: { ...base, score: 1199 }, ...gate })).toEqual({ ok: true });
    expect(evaluateCandidate({ rating: { ...base, shift: 2, parentShift: 3 }, ...gate })).toEqual({
      ok: false,
      reason: "parent_not_beaten",
    });
  });

  it("rejects missing parent ratings and shift mismatches", () => {
    expect(
      evaluateCandidate({
        rating: { ...base, parentError: PARENT_RATING_UNAVAILABLE },
        ...gate,
      }),
    ).toEqual({ ok: false, reason: "parent_rating_unavailable" });
    expect(evaluateCandidate({ rating: { ...base, parentError: null }, ...gate })).toEqual({
      ok: false,
      reason: "parent_rating_unavailable",
    });
    expect(evaluateCandidate({ rating: { ...base, parentShift: 2 }, ...gate })).toEqual({
      ok: false,
      reason: "parent_shift_mismatch",
    });
  });

  it("uses the frame-0 floor and shift limit", () => {
    expect(
      evaluateCandidate({
        rating: { ...base, shift: 0, score: 4351, parentShift: 0 },
        ...gate,
        jobParentShift: 0,
        parentIsRoot: true,
      }),
    ).toEqual({ ok: false, reason: "score_below_floor" });
    expect(
      evaluateCandidate({
        rating: { ...base, shift: 0, score: 4350, parentShift: 0 },
        ...gate,
        jobParentShift: 0,
        parentIsRoot: true,
      }),
    ).toEqual({ ok: true });
    expect(
      evaluateCandidate({
        rating: { ...base, shift: 7 },
        ...gate,
      }),
    ).toEqual({ ok: false, reason: "shift_above_limit" });
  });

  it("does not require a parent improvement for the root", () => {
    expect(
      evaluateCandidate({
        rating: { ...base, shift: 0, score: 4000, parentShift: null, parentError: null },
        ...gate,
        jobParentShift: 0,
        parentIsRoot: true,
      }),
    ).toEqual({ ok: true });
  });

  it("orders candidates by shift then error", () => {
    expect(candidateBeatsBest({ ...base, shift: 4 }, base)).toBe(true);
    expect(candidateBeatsBest({ ...base, score: 999 }, base)).toBe(true);
    expect(candidateBeatsBest({ ...base, shift: 2 }, base)).toBe(false);
    expect(candidateBeatsBest({ ...base, score: 1001 }, base)).toBe(false);
  });
});
