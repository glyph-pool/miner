/**
 * Scorer ABI and protocol constants shared by the Bun loader and the release
 * updater. Keep this module free of `bun:ffi` so manifest parsing can run in
 * tests and in the update command without loading the native library.
 */
export const SCORER_ABI_VERSION = 2;

/** Provider bpp9000 solution threshold (`score <= 4350`). */
export const SCORER_SOLUTION_THRESHOLD = 4350;
