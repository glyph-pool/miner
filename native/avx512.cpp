// AVX-512 bpp9000 kernels.
//
// Two paths, both ported from the public reference scorer's AVX-512 branch
// (Qiner/src/score_bpp9000.h):
//   * `tick_bitslice` / `score_frame_avx512`: the neuron-parallel tick. All 1024
//     neurons tick together, one lane per neuron, 64 neurons per block, with
//     vpermb-based LUT lookup. Used for parent rating, the base rating of a
//     walk, and the fallback for non-canonical change counts.
//   * `Avx512Kernel` + `simd::run_walk`: the mutation-parallel walk. 64
//     candidate steps per batch are evaluated side by side and resolved in
//     order; only the accepted step is replayed (see batch_simd.hpp).
#include "bpp9000.hpp"
#include "batch_simd.hpp"

#include <cstring>

#if defined(__x86_64__) || defined(__i386__)
#include <immintrin.h>

#pragma GCC push_options
#pragma GCC target("avx512f,avx512bw,avx512vl,avx512vbmi,gfni")

namespace gp {
namespace {

// --- neuron-parallel bit-sliced tick -------------------------------------

constexpr std::size_t BLOCKS = POPULATION / 64;  // 16
constexpr std::size_t PWINDOWS = (POPULATION / 8 + 127) / 128;  // 1
constexpr std::size_t PLANE_BYTES = PWINDOWS * 128;             // 128

struct SingleCaches {
    uint8_t plane0[PLANE_BYTES];
    uint8_t plane1[PLANE_BYTES];
    uint64_t plane_out0[PLANE_BYTES / 8];
    uint64_t plane_out1[PLANE_BYTES / 8];
    uint8_t idx[BLOCKS][NEIGHBORS][64];
    uint64_t win[BLOCKS][NEIGHBORS][PWINDOWS];
    uint8_t ctl[BLOCKS][NEIGHBORS][64];
    uint8_t tbl[BLOCKS][2048];
    uint64_t tmask[16];
    uint8_t lane_base[64];
    uint8_t sh3[64];
    uint8_t sh9[64];
    uint8_t ones[64];
};

thread_local SingleCaches g_single;

void build_constants() {
    SingleCaches& c = g_single;
    for (unsigned r = 0; r < 16; ++r) {
        c.tmask[r] = 0;
        for (unsigned l = 0; l < 64; ++l) {
            if (l / 4 == r) {
                c.tmask[r] |= 1ULL << l;
            }
        }
    }
    for (unsigned l = 0; l < 64; ++l) {
        c.lane_base[l] = static_cast<uint8_t>((l % 4) * 32);
        c.sh3[l] = static_cast<uint8_t>(3 * (l % 16));
        c.sh9[l] = static_cast<uint8_t>(9 * (l % 16));
        c.ones[l] = 1;
    }
}

void build_single_caches(const Engine& engine) {
    SingleCaches& c = g_single;
    for (std::size_t b = 0; b < BLOCKS; ++b) {
        for (std::size_t j = 0; j < NEIGHBORS; ++j) {
            for (std::size_t w = 0; w < PWINDOWS; ++w) {
                c.win[b][j][w] = 0;
            }
            for (std::size_t l = 0; l < 64; ++l) {
                const unsigned s = engine.cur.wiring[(b * 64 + l) * NEIGHBORS + j];
                const unsigned byte_idx = s >> 3;
                c.idx[b][j][l] = static_cast<uint8_t>(byte_idx & 127);
                c.win[b][j][byte_idx / 128] |= 1ULL << l;
                c.ctl[b][j][l] =
                    static_cast<uint8_t>((l & 7) * 8 + (s & 7));
            }
        }
    }
    for (std::size_t b = 0; b < BLOCKS; ++b) {
        for (std::size_t l = 0; l < 64; ++l) {
            std::memcpy(c.tbl[b] + l * 32, engine.cur.lut + (b * 64 + l) * LUT_SIZE,
                        LUT_SIZE);
        }
    }
    std::memset(c.plane0, 0, sizeof(c.plane0));
    std::memset(c.plane1, 0, sizeof(c.plane1));
    for (std::size_t n = 0; n < POPULATION; ++n) {
        if (engine.cur.initial[n] & 1) {
            c.plane0[n >> 3] |= static_cast<uint8_t>(1u << (n & 7));
        }
        if (engine.cur.initial[n] & 2) {
            c.plane1[n >> 3] |= static_cast<uint8_t>(1u << (n & 7));
        }
    }
}

inline unsigned get_trit(unsigned n) {
    const SingleCaches& c = g_single;
    const unsigned b0 = (c.plane0[n >> 3] >> (n & 7)) & 1u;
    const unsigned b1 = (c.plane1[n >> 3] >> (n & 7)) & 1u;
    return b0 | (b1 << 1);
}

inline __m512i gather_trits(const uint8_t* pl0, const uint8_t* pl1, const uint8_t* idx_slot,
                            const uint64_t* win_slot, const uint8_t* ctl_slot, __m512i m1) {
    const __m512i idx = _mm512_loadu_si512(idx_slot);
    const __m512i ctl = _mm512_loadu_si512(ctl_slot);
    __m512i acc0 = idx;
    __m512i acc1 = idx;
    for (std::size_t w = 0; w < PWINDOWS; ++w) {
        const __mmask64 k = static_cast<__mmask64>(win_slot[w]);
        acc0 = _mm512_mask2_permutex2var_epi8(
            _mm512_loadu_si512(pl0 + w * 128), acc0, k,
            _mm512_loadu_si512(pl0 + w * 128 + 64));
        acc1 = _mm512_mask2_permutex2var_epi8(
            _mm512_loadu_si512(pl1 + w * 128), acc1, k,
            _mm512_loadu_si512(pl1 + w * 128 + 64));
    }
    const __m512i g0 = _mm512_and_si512(_mm512_multishift_epi64_epi8(ctl, acc0), m1);
    const __m512i g1 = _mm512_and_si512(_mm512_multishift_epi64_epi8(ctl, acc1), m1);
    return _mm512_or_si512(g0, _mm512_add_epi8(g1, g1));
}

inline void tick_bitslice() {
    SingleCaches& c = g_single;
    const __m512i m3 = _mm512_loadu_si512(c.sh3);
    const __m512i m9 = _mm512_loadu_si512(c.sh9);
    const __m512i lb = _mm512_loadu_si512(c.lane_base);
    const __m512i m1 = _mm512_loadu_si512(c.ones);
    for (std::size_t b = 0; b < BLOCKS; ++b) {
        const __m512i t0 = gather_trits(c.plane0, c.plane1, c.idx[b][0], c.win[b][0],
                                        c.ctl[b][0], m1);
        const __m512i t1 = gather_trits(c.plane0, c.plane1, c.idx[b][1], c.win[b][1],
                                        c.ctl[b][1], m1);
        const __m512i t2 = gather_trits(c.plane0, c.plane1, c.idx[b][2], c.win[b][2],
                                        c.ctl[b][2], m1);
        __m512i idx = _mm512_add_epi8(
            _mm512_add_epi8(t0, _mm512_shuffle_epi8(m3, t1)),
            _mm512_add_epi8(_mm512_shuffle_epi8(m9, t2), lb));
        for (unsigned r = 0; r < 16; ++r) {
            idx = _mm512_mask2_permutex2var_epi8(
                _mm512_loadu_si512(c.tbl[b] + r * 128), idx,
                static_cast<__mmask64>(c.tmask[r]),
                _mm512_loadu_si512(c.tbl[b] + r * 128 + 64));
        }
        c.plane_out0[b] = static_cast<uint64_t>(_mm512_test_epi8_mask(idx, m1));
        c.plane_out1[b] =
            static_cast<uint64_t>(_mm512_test_epi8_mask(idx, _mm512_add_epi8(m1, m1)));
    }
    std::memcpy(c.plane0, c.plane_out0, POPULATION / 8);
    std::memcpy(c.plane1, c.plane_out1, POPULATION / 8);
}

// --- mutation-parallel batch backend -------------------------------------

struct Avx512Kernel {
    static simd::Batch& batch() {
        static thread_local simd::Batch b;
        return b;
    }

    static Rating advance_base(Engine& engine) {
        for (;;) {
            const unsigned frame_error = score_frame_avx512(engine);
            if (frame_error > engine.config().advance_threshold) {
                return Rating{frame_error, static_cast<uint32_t>(engine.shift)};
            }
            if (engine.shift >= engine.shift_limit) {
                return Rating{frame_error, static_cast<uint32_t>(engine.shift)};
            }
            ++engine.shift;
        }
    }

    static inline __attribute__((always_inline)) void patch_slot(
        const simd::Batch& b, const uint8_t (*now)[simd::LANES], unsigned head,
        __m512i& src) {
        while (head) {
            const simd::WireFix& fix = b.wire[head - 1];
            head = fix.next >= 0 ? static_cast<unsigned>(fix.next) + 1 : 0;
            src = _mm512_mask_mov_epi8(src, static_cast<__mmask64>(fix.lane_mask),
                                       _mm512_loadu_si512(now[fix.alt]));
        }
    }

    static void tick(simd::Batch& b) {
        const WalkState& base = *b.base_state;
        const uint8_t (*now)[simd::LANES] = b.now;
        uint8_t (*wip)[simd::LANES] = b.wip;
        const uint32_t* wiring = base.wiring;
        const unsigned* wire_head = b.wire_head;
        const unsigned* lut_head = b.lut_head;
        // A trit is 0..2, so vpshufb replaces the 3*t1 / 9*t2 add chains.
        const __m512i mul3 = _mm512_set1_epi64(0x15120F0C09060300ULL);
        const __m512i mul9 = _mm512_set1_epi64(0x3F362D241B120900ULL);

        for (unsigned n = 0; n < POPULATION; ++n) {
            const unsigned* w = wiring + n * NEIGHBORS;
            const unsigned* wh = wire_head + n * NEIGHBORS;
            __m512i s0 = _mm512_loadu_si512(now[w[0]]);
            patch_slot(b, now, wh[0], s0);
            __m512i s1 = _mm512_loadu_si512(now[w[1]]);
            patch_slot(b, now, wh[1], s1);
            __m512i s2 = _mm512_loadu_si512(now[w[2]]);
            patch_slot(b, now, wh[2], s2);
            const __m512i idx = _mm512_add_epi8(
                s0, _mm512_add_epi8(_mm512_shuffle_epi8(mul3, s1),
                                    _mm512_shuffle_epi8(mul9, s2)));
            const __m512i table = _mm512_loadu_si512(b.tab + n * 32);
            __m512i out = _mm512_permutexvar_epi8(idx, table);
            for (unsigned h = lut_head[n]; h;) {
                const simd::LutFix& fix = b.lut[h - 1];
                h = fix.next >= 0 ? static_cast<unsigned>(fix.next) + 1 : 0;
                const __mmask64 eq =
                    _mm512_cmpeq_epi8_mask(idx, _mm512_set1_epi8(static_cast<char>(fix.entry)));
                out = _mm512_mask_mov_epi8(
                    out, eq & static_cast<__mmask64>(fix.lane_mask),
                    _mm512_set1_epi8(static_cast<char>(fix.value)));
            }
            _mm512_storeu_si512(wip[n], out);
        }
        b.now = wip;
        b.wip = const_cast<uint8_t (*)[simd::LANES]>(now);
    }
};

}  // namespace

unsigned score_frame_avx512(Engine& engine) {
    build_constants();
    build_single_caches(engine);

    unsigned failures = 0;
    uint64_t counter = 0;
    uint64_t ticks = 0;
    const uint64_t limit = engine.shift + WINDOW_WIDTH;
    const uint32_t control = engine.control_;
    const uint32_t output = engine.output_;
    const uint8_t* targets = engine.targets();

    while (counter < limit) {
        if (++ticks >= MAX_TICKS) {
            engine.ticks_ += ticks;
            return INVALID_ERROR;
        }
        tick_bitslice();
        if (get_trit(control) != TRIT_UNKNOWN) {
            if (counter >= engine.shift && get_trit(output) != targets[counter]) {
                ++failures;
            }
            ++counter;
        }
    }
    engine.ticks_ += ticks;
    return failures;
}

Rating compute_from_current_avx512(Engine& engine, unsigned l, uint64_t k, uint8_t mode) {
    return simd::run_walk<Avx512Kernel>(engine, l, k, mode);
}

}  // namespace gp

#pragma GCC pop_options

#else

namespace gp {
unsigned score_frame_avx512(Engine& engine) { return score_frame_scalar(engine); }
Rating compute_from_current_avx512(Engine& engine, unsigned, uint64_t, uint8_t) {
    return Rating::worst();
}
}  // namespace gp

#endif
