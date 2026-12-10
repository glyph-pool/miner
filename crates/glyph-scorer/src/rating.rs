//! Candidate acceptance, parent-beat and best-candidate rules.

/// Core's invalid parent-rating sentinel (`getAntParentRating` failed inside
/// the tick limit). A candidate carrying it is rejected; it is never repaired.
pub const PARENT_RATING_UNAVAILABLE: u32 = 0xffff_ffff;

/// A scorer rating, as returned by the shared library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateRating {
    pub score: u32,
    pub shift: u32,
    /// `None` only when the library lacks `glyph_score_with_parent`.
    pub parent_error: Option<u32>,
    /// `None` only when the library lacks `glyph_score_with_parent`.
    pub parent_shift: Option<u32>,
}

/// Why a candidate failed the local depth gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateRejection {
    ShiftAboveLimit,
    ScoreBelowFloor,
    ParentRatingUnavailable,
    ParentShiftMismatch,
    ParentNotBeaten,
}

impl CandidateRejection {
    pub const fn as_str(self) -> &'static str {
        match self {
            CandidateRejection::ShiftAboveLimit => "shift_above_limit",
            CandidateRejection::ScoreBelowFloor => "score_below_floor",
            CandidateRejection::ParentRatingUnavailable => "parent_rating_unavailable",
            CandidateRejection::ParentShiftMismatch => "parent_shift_mismatch",
            CandidateRejection::ParentNotBeaten => "parent_not_beaten",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateGateInput {
    pub rating: CandidateRating,
    /// Provider task-data shift limit for the job anchor.
    pub shift_limit: u32,
    /// Provider maximum allowed error count (pool threshold).
    pub threshold: u64,
    /// Root children have no parent rating to beat.
    pub parent_is_root: bool,
    /// Parent shift carried by the job; a rated parent must agree with it.
    pub job_parent_shift: u32,
}

/// Local depth gate. A candidate must stay inside the shift limit, clear the
/// frame-0 error floor (`shift > 0 || score <= threshold`), and — unless the
/// parent is the virtual root — strictly beat the parent re-rated on the
/// child's task data (higher shift, then lower error). Missing ratings fail
/// closed.
pub fn evaluate_candidate(input: &CandidateGateInput) -> Result<(), CandidateRejection> {
    let (score, shift) = (input.rating.score, input.rating.shift);
    if shift > input.shift_limit {
        return Err(CandidateRejection::ShiftAboveLimit);
    }
    if !(shift > 0 || u64::from(score) <= input.threshold) {
        return Err(CandidateRejection::ScoreBelowFloor);
    }
    if input.parent_is_root {
        return Ok(());
    }

    let (Some(parent_error), Some(parent_shift)) =
        (input.rating.parent_error, input.rating.parent_shift)
    else {
        return Err(CandidateRejection::ParentRatingUnavailable);
    };
    if parent_error == PARENT_RATING_UNAVAILABLE {
        return Err(CandidateRejection::ParentRatingUnavailable);
    }
    if parent_shift != input.job_parent_shift {
        return Err(CandidateRejection::ParentShiftMismatch);
    }
    if shift != parent_shift {
        return if shift > parent_shift {
            Ok(())
        } else {
            Err(CandidateRejection::ParentNotBeaten)
        };
    }
    if score < parent_error {
        Ok(())
    } else {
        Err(CandidateRejection::ParentNotBeaten)
    }
}

/// Best local candidate: higher shift, then lower error. A tie keeps the first
/// candidate; ranking is not part of the depth comparison.
pub fn candidate_beats_best(
    candidate_score: u32,
    candidate_shift: u32,
    best_score: u32,
    best_shift: u32,
) -> bool {
    if candidate_shift != best_shift {
        return candidate_shift > best_shift;
    }
    candidate_score < best_score
}
