// AVX-512 bpp9000 tick kernel.
//
// Same synchronous update as the scalar oracle. The LUT is expanded to one
// 32-bit value per entry so a single gather resolves 16 neurons; this avoids
// per-lane 64-bit variable shifts and keeps the kernel a drop-in tick path.
#include "bpp9000.hpp"

#include <cstring>

#if defined(__x86_64__) || defined(__i386__)
#include <immintrin.h>

#pragma GCC push_options
#pragma GCC target("avx512f,avx512bw,avx512vl")

namespace gp {
namespace {

inline void build_caches(Engine& engine) {
    for (std::size_t n = 0; n < NEURON_COUNT; ++n) {
        engine.avx512_slot[0][n] = engine.cur.wiring[n * 3 + 0];
        engine.avx512_slot[1][n] = engine.cur.wiring[n * 3 + 1];
        engine.avx512_slot[2][n] = engine.cur.wiring[n * 3 + 2];
        for (std::size_t e = 0; e < LUT_SIZE; ++e) {
            engine.avx512_lut[n * LUT_SIZE + e] =
                static_cast<uint32_t>(engine.cur.lut[n * LUT_SIZE + e] & 3);
        }
    }
    engine.neuron_prev[NEURON_COUNT] = 2;
    engine.neuron_prev[NEURON_COUNT + 1] = 2;
    engine.neuron_prev[NEURON_COUNT + 2] = 2;
    engine.neuron_prev[NEURON_COUNT + 3] = 2;
    engine.neuron_out[NEURON_COUNT] = 2;
    engine.neuron_out[NEURON_COUNT + 1] = 2;
    engine.neuron_out[NEURON_COUNT + 2] = 2;
    engine.neuron_out[NEURON_COUNT + 3] = 2;
}

inline __m512i gather_slot(const uint8_t* prev, const uint32_t* idx) {
    const __m512i raw = _mm512_i32gather_epi32(
        _mm512_loadu_si512(reinterpret_cast<const void*>(idx)),
        reinterpret_cast<const void*>(prev), 1);
    return _mm512_and_si512(raw, _mm512_set1_epi32(0xFF));
}

inline __m512i lut_index(__m512i t0, __m512i t1, __m512i t2, __m512i base) {
    const __m512i a = _mm512_add_epi32(t1, _mm512_slli_epi32(t1, 1));
    const __m512i b = _mm512_add_epi32(t2, _mm512_slli_epi32(t2, 3));
    return _mm512_add_epi32(
        base, _mm512_add_epi32(t0, _mm512_add_epi32(a, b)));
}

inline void store_sixteen(uint8_t* out, __m512i v) {
    const __m128i packed = _mm512_cvtepi32_epi8(v);
    _mm_storeu_si128(reinterpret_cast<__m128i*>(out), packed);
}

inline void tick_avx512(Engine& engine) {
    std::memcpy(engine.neuron_prev, engine.neuron_out, NEURON_COUNT);
    const __m512i base = _mm512_setr_epi32(
        0 * 27, 1 * 27, 2 * 27, 3 * 27, 4 * 27, 5 * 27, 6 * 27, 7 * 27,
        8 * 27, 9 * 27, 10 * 27, 11 * 27, 12 * 27, 13 * 27, 14 * 27, 15 * 27);
    for (std::size_t n = 0; n < NEURON_COUNT; n += 16) {
        const __m512i a0 = gather_slot(engine.neuron_prev, engine.avx512_slot[0] + n);
        const __m512i a1 = gather_slot(engine.neuron_prev, engine.avx512_slot[1] + n);
        const __m512i a2 = gather_slot(engine.neuron_prev, engine.avx512_slot[2] + n);
        const __m512i indices = lut_index(a0, a1, a2, base);
        const __m512i values = _mm512_i32gather_epi32(
            indices,
            reinterpret_cast<const void*>(engine.avx512_lut + n * LUT_SIZE), 4);
        store_sixteen(engine.neuron_out + n, values);
    }
}

}  // namespace

unsigned score_frame_avx512(Engine& engine) {
    build_caches(engine);
    std::memcpy(engine.neuron_out, engine.cur.initial, NEURON_COUNT);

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
        tick_avx512(engine);
        if (engine.neuron_out[control] != TRIT_UNKNOWN) {
            if (counter >= engine.shift && engine.neuron_out[output] != targets[counter]) {
                ++failures;
            }
            ++counter;
        }
    }
    engine.ticks_ += ticks;
    return failures;
}

}  // namespace gp

#pragma GCC pop_options

#else

namespace gp {
unsigned score_frame_avx512(Engine& engine) { return score_frame_scalar(engine); }
}  // namespace gp

#endif
