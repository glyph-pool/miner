// AVX2 bpp9000 tick kernel.
//
// Bit-sliced neuron evaluation, ported from the public reference scorer's
// AVX2 branch (Qiner/src/score_bpp9000.h, tickBitSliced/lutTree). Neuron n owns
// bit n of two state words: bit 0 and bit 1 of its trit. One tick evaluates all
// 1024 neurons: three vpshufb passes gather every neuron's neighbour trits and
// a 27-entry ternary mux tree resolves each LUT, 256 neurons per iteration.
#include "bpp9000.hpp"
#include "batch_simd.hpp"

#include <cstring>

#if defined(__x86_64__) || defined(__i386__)
#include <immintrin.h>

#pragma GCC push_options
#pragma GCC target("avx2")

namespace gp {
namespace {

// Fixed at the production population: 1024 neurons = 32 groups of 32, 8
// 128-neuron plane chunks, 16 state words.
constexpr std::size_t GROUPS = NEURON_COUNT / 32;   // 32
constexpr std::size_t CHUNKS = NEURON_COUNT / 128;  // 8
constexpr std::size_t WORDS = NEURON_COUNT / 64;    // 16
static_assert(NEURON_COUNT == 1024, "the AVX2 bit-sliced caches are sized for 1024 neurons");

struct Caches {
    // One shuffle control byte and one source-bit mask per neuron, per slot and
    // 32-neuron group; chunks index the 128-neuron plane blocks.
    uint8_t ctrl[NEIGHBORS][GROUPS][CHUNKS][32];
    uint8_t bit[NEIGHBORS][GROUPS][32];
    // avx_lut[e][plane][word]: bit n set when LUT entry e's plane bit is set.
    uint64_t lut[LUT_SIZE][2][WORDS];
    uint64_t in[NEIGHBORS][2][WORDS];
    uint64_t state[2][WORDS];
};

thread_local Caches g_caches;

inline void build_caches(const Engine& engine) {
    Caches& c = g_caches;
    std::memset(c.ctrl, 0x80, sizeof(c.ctrl));
    for (std::size_t j = 0; j < NEIGHBORS; ++j) {
        for (std::size_t n = 0; n < NEURON_COUNT; ++n) {
            const uint32_t s = engine.cur.wiring[n * NEIGHBORS + j];
            c.ctrl[j][n >> 5][s >> 7][n & 31] = static_cast<uint8_t>((s >> 3) & 15);
            c.bit[j][n >> 5][n & 31] = static_cast<uint8_t>(1u << (s & 7));
        }
    }
    std::memset(c.lut, 0, sizeof(c.lut));
    for (std::size_t n = 0; n < NEURON_COUNT; ++n) {
        const uint8_t* row = engine.cur.lut + n * LUT_SIZE;
        const uint64_t bit = 1ULL << (n & 63);
        for (std::size_t e = 0; e < LUT_SIZE; ++e) {
            if (row[e] == 1) {
                c.lut[e][0][n >> 6] |= bit;
            } else if (row[e] == 2) {
                c.lut[e][1][n >> 6] |= bit;
            }
        }
    }
}

inline void load_state(const uint8_t* trits) {
    Caches& c = g_caches;
    std::memset(c.state, 0, sizeof(c.state));
    for (std::size_t n = 0; n < NEURON_COUNT; ++n) {
        if (trits[n] == 1) {
            c.state[0][n >> 6] |= 1ULL << (n & 63);
        } else if (trits[n] == 2) {
            c.state[1][n >> 6] |= 1ULL << (n & 63);
        }
    }
}

inline unsigned state_trit(unsigned n) {
    const Caches& c = g_caches;
    return static_cast<unsigned>((c.state[0][n >> 6] >> (n & 63)) & 1) |
           (static_cast<unsigned>((c.state[1][n >> 6] >> (n & 63)) & 1) << 1);
}

// Pick y where the source trit is 1, z where it is 2, x where it is 0.
inline __m256i mux3(__m256i x, __m256i y, __m256i z, __m256i lo, __m256i hi, __m256i known) {
    return _mm256_or_si256(_mm256_andnot_si256(known, x),
                           _mm256_or_si256(_mm256_and_si256(lo, y), _mm256_and_si256(hi, z)));
}

inline __m256i lut_plane(const uint64_t* lut, unsigned e) {
    return _mm256_loadu_si256(
        reinterpret_cast<const __m256i*>(lut + static_cast<std::size_t>(e) * 2 * WORDS));
}

// The 27-entry ternary mux tree for one output plane, written out so it stays
// in registers.
inline __m256i lut_tree(const uint64_t* lut, __m256i a0, __m256i a1, __m256i b0, __m256i b1,
                        __m256i c0, __m256i c1) {
    const __m256i ak = _mm256_or_si256(a0, a1);
    const __m256i bk = _mm256_or_si256(b0, b1);
    const __m256i n0 = mux3(
        mux3(lut_plane(lut, 0), lut_plane(lut, 1), lut_plane(lut, 2), a0, a1, ak),
        mux3(lut_plane(lut, 3), lut_plane(lut, 4), lut_plane(lut, 5), a0, a1, ak),
        mux3(lut_plane(lut, 6), lut_plane(lut, 7), lut_plane(lut, 8), a0, a1, ak), b0, b1, bk);
    const __m256i n1 = mux3(
        mux3(lut_plane(lut, 9), lut_plane(lut, 10), lut_plane(lut, 11), a0, a1, ak),
        mux3(lut_plane(lut, 12), lut_plane(lut, 13), lut_plane(lut, 14), a0, a1, ak),
        mux3(lut_plane(lut, 15), lut_plane(lut, 16), lut_plane(lut, 17), a0, a1, ak), b0, b1, bk);
    const __m256i n2 = mux3(
        mux3(lut_plane(lut, 18), lut_plane(lut, 19), lut_plane(lut, 20), a0, a1, ak),
        mux3(lut_plane(lut, 21), lut_plane(lut, 22), lut_plane(lut, 23), a0, a1, ak),
        mux3(lut_plane(lut, 24), lut_plane(lut, 25), lut_plane(lut, 26), a0, a1, ak), b0, b1, bk);
    return mux3(n0, n1, n2, c0, c1, _mm256_or_si256(c0, c1));
}

inline void tick_bitsliced() {
    Caches& c = g_caches;
    const uint8_t* plane0 = reinterpret_cast<const uint8_t*>(c.state[0]);
    const uint8_t* plane1 = reinterpret_cast<const uint8_t*>(c.state[1]);

    // Pass 1: every neuron's three source trits, one 32-neuron group per word.
    for (std::size_t j = 0; j < NEIGHBORS; ++j) {
        uint32_t* out0 = reinterpret_cast<uint32_t*>(c.in[j][0]);
        uint32_t* out1 = reinterpret_cast<uint32_t*>(c.in[j][1]);
        for (std::size_t g = 0; g < GROUPS; g += 2) {
            __m256i acc_a0 = _mm256_setzero_si256();
            __m256i acc_a1 = _mm256_setzero_si256();
            __m256i acc_b0 = _mm256_setzero_si256();
            __m256i acc_b1 = _mm256_setzero_si256();
            for (std::size_t ch = 0; ch < CHUNKS; ++ch) {
                const __m256i t0 = _mm256_broadcastsi128_si256(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(plane0 + 16 * ch)));
                const __m256i t1 = _mm256_broadcastsi128_si256(
                    _mm_loadu_si128(reinterpret_cast<const __m128i*>(plane1 + 16 * ch)));
                const __m256i ca =
                    _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.ctrl[j][g][ch]));
                const __m256i cb =
                    _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.ctrl[j][g + 1][ch]));
                acc_a0 = _mm256_or_si256(acc_a0, _mm256_shuffle_epi8(t0, ca));
                acc_a1 = _mm256_or_si256(acc_a1, _mm256_shuffle_epi8(t1, ca));
                acc_b0 = _mm256_or_si256(acc_b0, _mm256_shuffle_epi8(t0, cb));
                acc_b1 = _mm256_or_si256(acc_b1, _mm256_shuffle_epi8(t1, cb));
            }
            const __m256i ba = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.bit[j][g]));
            const __m256i bb =
                _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.bit[j][g + 1]));
            out0[g] = static_cast<uint32_t>(_mm256_movemask_epi8(
                _mm256_cmpeq_epi8(_mm256_and_si256(acc_a0, ba), ba)));
            out1[g] = static_cast<uint32_t>(_mm256_movemask_epi8(
                _mm256_cmpeq_epi8(_mm256_and_si256(acc_a1, ba), ba)));
            out0[g + 1] = static_cast<uint32_t>(_mm256_movemask_epi8(
                _mm256_cmpeq_epi8(_mm256_and_si256(acc_b0, bb), bb)));
            out1[g + 1] = static_cast<uint32_t>(_mm256_movemask_epi8(
                _mm256_cmpeq_epi8(_mm256_and_si256(acc_b1, bb), bb)));
        }
    }

    // Pass 2: resolve the LUT mux tree, 256 neurons per iteration.
    for (std::size_t w = 0; w < WORDS; w += 4) {
        const __m256i a0 =
            _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.in[0][0] + w));
        const __m256i a1 =
            _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.in[0][1] + w));
        const __m256i b0 =
            _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.in[1][0] + w));
        const __m256i b1 =
            _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.in[1][1] + w));
        const __m256i c0 =
            _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.in[2][0] + w));
        const __m256i c1 =
            _mm256_loadu_si256(reinterpret_cast<const __m256i*>(c.in[2][1] + w));
        const __m256i out0 = lut_tree(c.lut[0][0] + w, a0, a1, b0, b1, c0, c1);
        const __m256i out1 = lut_tree(c.lut[0][1] + w, a0, a1, b0, b1, c0, c1);
        _mm256_storeu_si256(reinterpret_cast<__m256i*>(c.state[0] + w), out0);
        _mm256_storeu_si256(reinterpret_cast<__m256i*>(c.state[1] + w), out1);
    }
}

// --- mutation-parallel batch backend -------------------------------------

struct Avx2Kernel {
    static simd::Batch& batch() {
        static thread_local simd::Batch b;
        return b;
    }

    static Rating advance_base(Engine& engine) {
        for (;;) {
            const unsigned frame_error = score_frame_avx2(engine);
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
        __m256i& lo, __m256i& hi) {
        while (head) {
            const simd::WireFix& fix = b.wire[head - 1];
            head = fix.next >= 0 ? static_cast<unsigned>(fix.next) + 1 : 0;
            const uint8_t* alt = now[fix.alt];
            lo = _mm256_blendv_epi8(
                lo, _mm256_loadu_si256(reinterpret_cast<const __m256i*>(alt)),
                _mm256_loadu_si256(reinterpret_cast<const __m256i*>(fix.mask_bytes[0])));
            hi = _mm256_blendv_epi8(
                hi, _mm256_loadu_si256(reinterpret_cast<const __m256i*>(alt + 32)),
                _mm256_loadu_si256(reinterpret_cast<const __m256i*>(fix.mask_bytes[1])));
        }
    }

    // Full-width (64-lane) tick. WIRING selects the production path: no LUT
    // fixups and a branch that skips patching clean neurons entirely.
    template <bool WIRING>
    static inline __attribute__((always_inline)) void tick_full(simd::Batch& b) {
        const WalkState& base = *b.base_state;
        const uint8_t (*now)[simd::LANES] = b.now;
        uint8_t (*wip)[simd::LANES] = b.wip;
        const __m256i fifteen = _mm256_set1_epi8(15);
        // 16-entry multiply tables: a trit is 0..2, so vpshufb replaces the
        // add chains for 3*t1 and 9*t2.
        const __m256i mul3 = _mm256_set1_epi64x(0x15120F0C09060300LL);
        const __m256i mul9 = _mm256_set1_epi64x(0x3F362D241B120900LL);
        const uint32_t* wiring = base.wiring;
        const unsigned* wire_head = b.wire_head;
        const unsigned* lut_head = b.lut_head;

        for (unsigned n = 0; n < POPULATION; ++n) {
            const unsigned* w = wiring + n * NEIGHBORS;
            const unsigned* wh = wire_head + n * NEIGHBORS;

            __m256i a0, a1, a2, b0, b1, b2;
            if (WIRING && !b.dirty_neurons[n]) {
                const unsigned s0 = w[0], s1 = w[1], s2 = w[2];
                a0 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s0]));
                b0 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s0] + 32));
                a1 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s1]));
                b1 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s1] + 32));
                a2 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s2]));
                b2 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s2] + 32));
            } else {
                const unsigned s0 = w[0];
                a0 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s0]));
                b0 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s0] + 32));
                patch_slot(b, now, wh[0], a0, b0);
                const unsigned s1 = w[1];
                a1 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s1]));
                b1 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s1] + 32));
                patch_slot(b, now, wh[1], a1, b1);
                const unsigned s2 = w[2];
                a2 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s2]));
                b2 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s2] + 32));
                patch_slot(b, now, wh[2], a2, b2);
            }

            const __m256i tl = _mm256_broadcastsi128_si256(
                _mm_loadu_si128(reinterpret_cast<const __m128i*>(b.tab + n * 32)));
            const __m256i th = _mm256_broadcastsi128_si256(
                _mm_loadu_si128(reinterpret_cast<const __m128i*>(b.tab + n * 32 + 16)));

            const __m256i idx0 = _mm256_add_epi8(
                a0, _mm256_add_epi8(_mm256_shuffle_epi8(mul3, a1),
                                    _mm256_shuffle_epi8(mul9, a2)));
            const __m256i idx1 = _mm256_add_epi8(
                b0, _mm256_add_epi8(_mm256_shuffle_epi8(mul3, b1),
                                    _mm256_shuffle_epi8(mul9, b2)));
            __m256i out0 = _mm256_blendv_epi8(
                _mm256_shuffle_epi8(tl, idx0), _mm256_shuffle_epi8(th, idx0),
                _mm256_cmpgt_epi8(idx0, fifteen));
            __m256i out1 = _mm256_blendv_epi8(
                _mm256_shuffle_epi8(tl, idx1), _mm256_shuffle_epi8(th, idx1),
                _mm256_cmpgt_epi8(idx1, fifteen));
            if (!WIRING) {
                for (unsigned k = 0; k < 2; ++k) {
                    const __m256i idx = k ? idx1 : idx0;
                    __m256i out = k ? out1 : out0;
                    for (unsigned h = lut_head[n]; h;) {
                        const simd::LutFix& fix = b.lut[h - 1];
                        h = fix.next >= 0 ? static_cast<unsigned>(fix.next) + 1 : 0;
                        const __m256i eq = _mm256_cmpeq_epi8(
                            idx, _mm256_set1_epi8(static_cast<char>(fix.entry)));
                        const __m256i m = _mm256_and_si256(
                            eq, _mm256_loadu_si256(
                                    reinterpret_cast<const __m256i*>(fix.mask_bytes[k])));
                        out = _mm256_blendv_epi8(
                            out, _mm256_set1_epi8(static_cast<char>(fix.value)), m);
                    }
                    if (k) {
                        out1 = out;
                    } else {
                        out0 = out;
                    }
                }
            }
            _mm256_storeu_si256(reinterpret_cast<__m256i*>(wip[n]), out0);
            _mm256_storeu_si256(reinterpret_cast<__m256i*>(wip[n] + 32), out1);
        }
        b.now = wip;
        b.wip = const_cast<uint8_t (*)[simd::LANES]>(now);
    }

    // Half-width (32-lane) wiring tick: one vector per neuron. Only lanes
    // 0..31 are advanced; the caller keeps the rest of the batch inactive.
    static inline __attribute__((always_inline)) void tick_half(simd::Batch& b) {
        const WalkState& base = *b.base_state;
        const uint8_t (*now)[simd::LANES] = b.now;
        uint8_t (*wip)[simd::LANES] = b.wip;
        const __m256i fifteen = _mm256_set1_epi8(15);
        const __m256i mul3 = _mm256_set1_epi64x(0x15120F0C09060300LL);
        const __m256i mul9 = _mm256_set1_epi64x(0x3F362D241B120900LL);
        const uint32_t* wiring = base.wiring;
        const unsigned* wire_head = b.wire_head;

        for (unsigned n = 0; n < POPULATION; ++n) {
            const unsigned* w = wiring + n * NEIGHBORS;
            const unsigned* wh = wire_head + n * NEIGHBORS;
            __m256i a0, a1, a2;
            if (!b.dirty_neurons[n]) {
                const unsigned s0 = w[0], s1 = w[1], s2 = w[2];
                a0 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s0]));
                a1 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s1]));
                a2 = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s2]));
            } else {
                __m256i* rows[NEIGHBORS] = {&a0, &a1, &a2};
                for (unsigned r = 0; r < NEIGHBORS; ++r) {
                    const unsigned s = w[r];
                    *rows[r] = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[s]));
                    for (unsigned h = wh[r]; h;) {
                        const simd::WireFix& fix = b.wire[h - 1];
                        h = fix.next >= 0 ? static_cast<unsigned>(fix.next) + 1 : 0;
                        *rows[r] = _mm256_blendv_epi8(
                            *rows[r],
                            _mm256_loadu_si256(reinterpret_cast<const __m256i*>(now[fix.alt])),
                            _mm256_loadu_si256(
                                reinterpret_cast<const __m256i*>(fix.mask_bytes[0])));
                    }
                }
            }
            const __m256i tl = _mm256_broadcastsi128_si256(
                _mm_loadu_si128(reinterpret_cast<const __m128i*>(b.tab + n * 32)));
            const __m256i th = _mm256_broadcastsi128_si256(
                _mm_loadu_si128(reinterpret_cast<const __m128i*>(b.tab + n * 32 + 16)));
            const __m256i idx0 = _mm256_add_epi8(
                a0, _mm256_add_epi8(_mm256_shuffle_epi8(mul3, a1),
                                    _mm256_shuffle_epi8(mul9, a2)));
            const __m256i out0 = _mm256_blendv_epi8(
                _mm256_shuffle_epi8(tl, idx0), _mm256_shuffle_epi8(th, idx0),
                _mm256_cmpgt_epi8(idx0, fifteen));
            _mm256_storeu_si256(reinterpret_cast<__m256i*>(wip[n]), out0);
        }
        b.now = wip;
        b.wip = const_cast<uint8_t (*)[simd::LANES]>(now);
    }

    static void tick(simd::Batch& b) {
        if (b.mode == MODE_WIRING) {
            if (b.active_lanes <= 32) {
                tick_half(b);
            } else {
                tick_full<true>(b);
            }
        } else {
            tick_full<false>(b);
        }
    }
};

}  // namespace

unsigned score_frame_avx2(Engine& engine) {
    build_caches(engine);
    load_state(engine.cur.initial);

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
        tick_bitsliced();
        if (state_trit(control) != TRIT_UNKNOWN) {
            if (counter >= engine.shift && state_trit(output) != targets[counter]) {
                ++failures;
            }
            ++counter;
        }
    }
    engine.ticks_ += ticks;
    return failures;
}

Rating compute_from_current_avx2(Engine& engine, unsigned l, uint64_t k, uint8_t mode) {
    return simd::run_walk<Avx2Kernel>(engine, l, k, mode);
}

}  // namespace gp

#pragma GCC pop_options

#else

namespace gp {
unsigned score_frame_avx2(Engine& engine) { return score_frame_scalar(engine); }
Rating compute_from_current_avx2(Engine& engine, unsigned, uint64_t, uint8_t) {
    return Rating::worst();
}
}  // namespace gp

#endif
