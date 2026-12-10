use std::collections::HashMap;
use std::path::PathBuf;

use glyph_scorer::{
    CandidateGateInput, CandidateRating, CandidateRejection, Device, FixedEntropy,
    NONCE_ALGORITHM_BPP9000, NONCE_MODE_WIRING, NonceEntropy, PARENT_RATING_UNAVAILABLE,
    SCORER_BACKEND_ALL, SCORER_BACKEND_CPU, SCORER_BACKEND_GPU, Scorer, ScorerLibrarySearch,
    candidate_beats_best, evaluate_candidate, generate_nonce, next_numeric_nonce,
    scorer_cache_library_path, scorer_library_candidates, scorer_library_file_name,
};

fn rating(
    score: u32,
    shift: u32,
    parent_error: Option<u32>,
    parent_shift: Option<u32>,
) -> CandidateRating {
    CandidateRating {
        score,
        shift,
        parent_error,
        parent_shift,
    }
}

fn gate(rating: CandidateRating, parent_is_root: bool) -> Result<(), CandidateRejection> {
    evaluate_candidate(&CandidateGateInput {
        rating,
        shift_limit: 10,
        threshold: 4350,
        parent_is_root,
        job_parent_shift: 2,
    })
}

#[test]
fn device_modes_map_to_explicit_masks() {
    assert_eq!(SCORER_BACKEND_CPU, 1);
    assert_eq!(SCORER_BACKEND_GPU, 2);
    assert_eq!(Device::Cpu.request_mask(), SCORER_BACKEND_CPU);
    assert_eq!(Device::Gpu.request_mask(), SCORER_BACKEND_GPU);
    assert_eq!(Device::Auto.request_mask(), SCORER_BACKEND_ALL);
    assert_eq!(SCORER_BACKEND_ALL, SCORER_BACKEND_CPU | SCORER_BACKEND_GPU);
}

#[test]
fn device_parses_only_exact_lowercase_names() {
    assert_eq!(Device::parse("cpu"), Some(Device::Cpu));
    assert_eq!(Device::parse("gpu"), Some(Device::Gpu));
    assert_eq!(Device::parse("auto"), Some(Device::Auto));
    assert_eq!(Device::parse("CPU"), None);
    assert_eq!(Device::parse(""), None);
    assert_eq!(Device::parse("auto "), None);
    for device in Device::ALL {
        assert_eq!(Device::parse(device.as_str()), Some(device));
        assert_eq!(device.to_string(), device.as_str());
    }
}

#[test]
fn rating_rejects_shift_above_limit() {
    assert_eq!(
        gate(rating(0, 11, None, None), true),
        Err(CandidateRejection::ShiftAboveLimit)
    );
    assert_eq!(gate(rating(0, 10, None, None), true), Ok(()));
}

#[test]
fn rating_applies_frame_zero_error_floor() {
    // shift > 0 always clears the floor, even with a huge error count.
    assert_eq!(gate(rating(9999, 1, None, None), true), Ok(()));
    // shift == 0 needs score <= threshold.
    assert_eq!(gate(rating(4350, 0, None, None), true), Ok(()));
    assert_eq!(
        gate(rating(4351, 0, None, None), true),
        Err(CandidateRejection::ScoreBelowFloor)
    );
}

#[test]
fn root_children_need_no_parent_rating() {
    assert!(gate(rating(0, 0, None, None), true).is_ok());
    assert!(gate(rating(10, 3, None, None), true).is_ok());
}

#[test]
fn non_root_requires_a_rated_parent() {
    assert_eq!(
        gate(rating(0, 3, None, Some(2)), false),
        Err(CandidateRejection::ParentRatingUnavailable)
    );
    assert_eq!(
        gate(rating(0, 3, Some(1), None), false),
        Err(CandidateRejection::ParentRatingUnavailable)
    );
    assert_eq!(
        gate(
            rating(0, 3, Some(PARENT_RATING_UNAVAILABLE), Some(2)),
            false
        ),
        Err(CandidateRejection::ParentRatingUnavailable)
    );
}

#[test]
fn parent_shift_must_match_the_job() {
    assert_eq!(
        gate(rating(0, 3, Some(9), Some(5)), false),
        Err(CandidateRejection::ParentShiftMismatch)
    );
}

#[test]
fn candidate_must_strictly_beat_the_parent() {
    // Higher shift wins without looking at the error count.
    assert_eq!(gate(rating(9999, 4, Some(0), Some(2)), false), Ok(()));
    // Lower shift loses.
    assert_eq!(
        gate(rating(0, 1, Some(9), Some(2)), false),
        Err(CandidateRejection::ParentNotBeaten)
    );
    // Equal shift needs a strictly lower error count.
    assert_eq!(gate(rating(8, 2, Some(9), Some(2)), false), Ok(()));
    assert_eq!(
        gate(rating(9, 2, Some(9), Some(2)), false),
        Err(CandidateRejection::ParentNotBeaten)
    );
    assert_eq!(
        gate(rating(10, 2, Some(9), Some(2)), false),
        Err(CandidateRejection::ParentNotBeaten)
    );
}

#[test]
fn best_candidate_prefers_shift_then_error() {
    assert!(candidate_beats_best(9000, 3, 1, 2));
    assert!(!candidate_beats_best(1, 2, 9000, 3));
    assert!(candidate_beats_best(10, 3, 20, 3));
    assert!(!candidate_beats_best(20, 3, 10, 3));
    // A tie keeps the incumbent.
    assert!(!candidate_beats_best(10, 3, 10, 3));
}

#[test]
fn nonce_constrains_only_the_first_three_bytes() {
    let entropy_bytes = [0xaa_u8; 32];
    let mut entropy = FixedEntropy {
        bytes: Some(entropy_bytes),
        value: 9,
    };
    let attempt = generate_nonce(42, &mut entropy);
    assert_eq!(attempt.numeric, 42);
    assert_eq!(attempt.bytes[0], NONCE_ALGORITHM_BPP9000);
    assert_eq!(attempt.bytes[1], (NONCE_MODE_WIRING << 4) | attempt.l);
    assert_eq!(attempt.bytes[2], attempt.k);
    assert_eq!(attempt.k, 9);
    assert_eq!(attempt.l, 10);
    assert!(attempt.bytes[3..].iter().all(|&byte| byte == 0xaa));
}

#[test]
fn nonce_ranges_clamp_k_and_l() {
    let mut low = FixedEntropy {
        bytes: Some([0; 32]),
        value: 0,
    };
    let attempt = generate_nonce(0, &mut low);
    assert_eq!(attempt.k, 0);
    assert_eq!(attempt.l, 1);

    let mut high = FixedEntropy {
        bytes: Some([0; 32]),
        value: u32::MAX,
    };
    let attempt = generate_nonce(0, &mut high);
    assert_eq!(attempt.k, 255);
    assert_eq!(attempt.l, 6);
    assert_eq!(attempt.bytes[1], (NONCE_MODE_WIRING << 4) | 6);
}

#[test]
fn next_nonce_walks_the_inclusive_range() {
    assert_eq!(next_numeric_nonce(5, 5, 7), Some(6));
    assert_eq!(next_numeric_nonce(6, 5, 7), Some(7));
    assert_eq!(next_numeric_nonce(7, 5, 7), None);
    assert_eq!(next_numeric_nonce(4, 5, 7), Some(5));
    assert_eq!(next_numeric_nonce(0, 5, 7), None);
    assert_eq!(next_numeric_nonce(u64::MAX, 0, u64::MAX), None);
}

#[test]
fn system_entropy_fills_and_stays_in_range() {
    let mut entropy = glyph_scorer::SystemEntropy;
    let mut bytes = [0u8; 32];
    entropy.random_bytes(&mut bytes);
    assert!(bytes.iter().any(|&byte| byte != 0));
    for _ in 0..16 {
        assert!(entropy.random_below(11) < 11);
    }
    assert_eq!(entropy.random_below(0), 0);
}

#[test]
fn library_file_names_follow_the_platform() {
    assert_eq!(
        scorer_library_file_name("linux"),
        Some("libglyph_scorer.so")
    );
    assert_eq!(
        scorer_library_file_name("win32"),
        Some("libglyph_scorer.dll")
    );
    assert_eq!(
        scorer_library_file_name("windows"),
        Some("libglyph_scorer.dll")
    );
    assert_eq!(scorer_library_file_name("darwin"), None);
}

#[test]
fn library_candidates_prefer_the_override_and_explicit_path() {
    let mut env = HashMap::new();
    env.insert("GLYPH_SCORER_LIB".to_string(), "/lib/a.so".to_string());
    assert_eq!(
        scorer_library_candidates(
            &env,
            PathBuf::from("/lib/b.so").as_path(),
            &ScorerLibrarySearch::default()
        ),
        vec![PathBuf::from("/lib/a.so")]
    );

    let empty = HashMap::new();
    assert_eq!(
        scorer_library_candidates(
            &empty,
            PathBuf::from("/lib/b.so").as_path(),
            &ScorerLibrarySearch::default()
        ),
        vec![PathBuf::from("/lib/b.so")]
    );
    assert!(
        scorer_library_candidates(
            &empty,
            PathBuf::from("").as_path(),
            &ScorerLibrarySearch::default()
        )
        .is_empty()
    );
}

#[test]
fn library_candidates_add_the_executable_directory_and_cache() {
    let empty = HashMap::new();
    let search = ScorerLibrarySearch {
        exec_path: Some(PathBuf::from("/opt/glyph/bin/glyph-miner")),
        platform: Some("linux".to_string()),
        home: Some(PathBuf::from("/home/tester")),
    };
    assert_eq!(
        scorer_library_candidates(&empty, PathBuf::from("").as_path(), &search),
        vec![
            PathBuf::from("/opt/glyph/bin/libglyph_scorer.so"),
            PathBuf::from("/opt/glyph/lib/libglyph_scorer.so"),
            PathBuf::from("/home/tester/.cache/glyph-pool/scorer/libglyph_scorer.so"),
        ]
    );

    let mut env = HashMap::new();
    env.insert("XDG_CACHE_HOME".to_string(), "/cache".to_string());
    let search = ScorerLibrarySearch {
        exec_path: Some(PathBuf::from("/opt/glyph/bin/glyph-miner")),
        platform: Some("win32".to_string()),
        home: Some(PathBuf::from("/home/tester")),
    };
    assert_eq!(
        scorer_library_candidates(&env, PathBuf::from("").as_path(), &search),
        vec![
            PathBuf::from("/opt/glyph/bin/libglyph_scorer.dll"),
            PathBuf::from("/opt/glyph/lib/libglyph_scorer.dll"),
            PathBuf::from("/cache/glyph-pool/scorer/libglyph_scorer.dll"),
        ]
    );

    // A relative XDG cache path falls back to ~/.cache.
    let mut env = HashMap::new();
    env.insert("XDG_CACHE_HOME".to_string(), "relative".to_string());
    assert_eq!(
        scorer_cache_library_path(&env, PathBuf::from("/home/tester").as_path(), "linux"),
        Some(PathBuf::from(
            "/home/tester/.cache/glyph-pool/scorer/libglyph_scorer.so"
        ))
    );
}

#[test]
fn library_candidates_ignore_a_bun_runtime_directory() {
    let empty = HashMap::new();
    let search = ScorerLibrarySearch {
        exec_path: Some(PathBuf::from("/usr/local/bin/bun")),
        platform: Some("linux".to_string()),
        home: Some(PathBuf::from("/home/tester")),
    };
    assert_eq!(
        scorer_library_candidates(&empty, PathBuf::from("/lib/explicit.so").as_path(), &search),
        vec![
            PathBuf::from("/lib/explicit.so"),
            PathBuf::from("/home/tester/.cache/glyph-pool/scorer/libglyph_scorer.so"),
        ]
    );
}

#[test]
fn missing_library_is_a_typed_error() {
    let error = Scorer::load(&[], Device::Cpu).expect_err("no paths must fail");
    assert_eq!(error.code, "scorer.library_missing");

    let missing = PathBuf::from("/nonexistent/glyph/libglyph_scorer.so");
    let error = Scorer::load(std::slice::from_ref(&missing), Device::Cpu)
        .expect_err("missing library must fail");
    assert_eq!(error.code, "scorer.unavailable");
    assert!(
        error
            .message
            .contains("/nonexistent/glyph/libglyph_scorer.so")
    );
}

#[test]
fn scorer_handle_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Scorer>();
}
