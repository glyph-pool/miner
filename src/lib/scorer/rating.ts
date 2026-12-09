/**
 * Core's invalid parent-rating sentinel (`getAntParentRating` failed inside the
 * tick limit). A candidate carrying it is rejected; it is never repaired.
 */
export const PARENT_RATING_UNAVAILABLE = 0xffff_ffff;

export interface CandidateRating {
  score: number;
  shift: number;
  ranking: number;
  parentError: number | null;
  parentShift: number | null;
}

export type CandidateRejection =
  | "shift_above_limit"
  | "score_below_floor"
  | "parent_rating_unavailable"
  | "parent_shift_mismatch"
  | "parent_not_beaten";

export interface CandidateGateInput {
  rating: CandidateRating;
  /** Provider task-data shift limit for the job anchor. */
  shiftLimit: number;
  /** Provider maximum allowed error count (pool threshold). */
  threshold: bigint;
  /** Root children have no parent rating to beat. */
  parentIsRoot: boolean;
  /** Parent shift carried by the job; a rated parent must agree with it. */
  jobParentShift: number;
}

/**
 * Local depth gate. A candidate must stay inside the shift limit, clear the
 * frame-0 error floor (`shift > 0 || score <= threshold`), and — unless the
 * parent is the virtual root — strictly beat the parent re-rated on the child's
 * task data (higher shift, then lower error). Missing ratings fail closed.
 */
export function evaluateCandidate(
  input: CandidateGateInput,
): { ok: true } | { ok: false; reason: CandidateRejection } {
  const { score, shift } = input.rating;
  if (!Number.isInteger(shift) || shift < 0 || shift > input.shiftLimit) {
    return { ok: false, reason: "shift_above_limit" };
  }
  if (!(shift > 0 || BigInt(score) <= input.threshold)) {
    return { ok: false, reason: "score_below_floor" };
  }
  if (input.parentIsRoot) return { ok: true };

  const { parentError, parentShift } = input.rating;
  if (
    parentError === null ||
    parentError === PARENT_RATING_UNAVAILABLE ||
    parentShift === null ||
    !Number.isInteger(parentShift) ||
    parentShift < 0
  ) {
    return { ok: false, reason: "parent_rating_unavailable" };
  }
  if (parentShift !== input.jobParentShift) {
    return { ok: false, reason: "parent_shift_mismatch" };
  }
  if (shift !== parentShift) {
    return shift > parentShift ? { ok: true } : { ok: false, reason: "parent_not_beaten" };
  }
  return score < parentError ? { ok: true } : { ok: false, reason: "parent_not_beaten" };
}

/**
 * Best local candidate: higher shift, then lower error. A tie keeps the first
 * candidate; ranking is not part of the depth comparison.
 */
export function candidateBeatsBest(
  candidate: Pick<CandidateRating, "score" | "shift">,
  best: Pick<CandidateRating, "score" | "shift">,
): boolean {
  if (candidate.shift !== best.shift) return candidate.shift > best.shift;
  return candidate.score < best.score;
}
