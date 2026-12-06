// Mutation-parallel bpp9000 walk (64 candidate steps per batch).
//
// Every lane is one mutation step applied to the same base network. A batch
// assumes all 64 steps are rejected, evaluates them side by side, then resolves
// them in step order: the first lane the walk's accept test takes wins, its
// mutations are replayed once through the real state, and the batch restarts
// from the new base. This is the public reference scorer's fast path
// (score_bpp9000.h, computeScoreFromCurrentSimd) without its neutral-step
// folding and run-shape narrowing: those skip work, they do not change a
// rating, so evaluating every step directly stays exact.
//
// State is one trit byte per (neuron, lane): 64 KiB per buffer. The backends
// differ only in `Kernel::tick` and `Kernel::advance_base`.
#pragma once

#include "bpp9000.hpp"

#include <algorithm>
#include <cstdint>
#include <cstring>

#if defined(__SSE2__)
#include <emmintrin.h>
#endif

namespace gp {
namespace simd {

constexpr unsigned LANES = 64;

// Lanes whose control trit is known this tick. SSE2 is the x86 baseline, so
// this needs no per-function target attribute at the call site.
inline uint64_t known_lane_mask(const uint8_t* ctrl) {
#if defined(__SSE2__)
    const __m128i unknown = _mm_set1_epi8(static_cast<char>(TRIT_UNKNOWN));
    uint64_t packed = 0;
    for (unsigned w = 0; w < 4; ++w) {
        const uint32_t m = static_cast<uint32_t>(_mm_movemask_epi8(_mm_cmpeq_epi8(
            _mm_loadu_si128(reinterpret_cast<const __m128i*>(ctrl + 16 * w)), unknown)));
        packed |= static_cast<uint64_t>(m) << (16 * w);
    }
    return ~packed;
#else
    uint64_t known = 0;
    for (unsigned lane = 0; lane < LANES; ++lane) {
        if (ctrl[lane] != TRIT_UNKNOWN) {
            known |= 1ULL << lane;
        }
    }
    return known;
#endif
}
constexpr unsigned MAX_FIX = LANES * MAX_CHANGES_PER_STEP;
constexpr unsigned RING_WORDS = (SHIFT_CAP + WINDOW_WIDTH) / 64 + 1;

static_assert(LANES == 64, "lane masks are 64-bit");
static_assert(POPULATION == 1024 && LUT_SIZE == 27, "batch tables assume the production network");

struct WireFix {
    uint16_t alt;
    int32_t next;
    uint64_t lane_mask;
    alignas(32) uint8_t mask_bytes[2][32];
};

struct LutFix {
    uint8_t entry;
    uint8_t value;
    int32_t next;
    uint64_t lane_mask;
    alignas(32) uint8_t mask_bytes[2][32];
};

struct Batch {
    alignas(64) uint8_t cur[POPULATION][LANES];
    alignas(64) uint8_t next[POPULATION][LANES];
    // tab[n * 32 + e] = LUT value of entry e (0..26); 32-byte stride keeps the
    // table in L1 while a 64-byte vector load can address any entry.
    alignas(64) uint8_t tab[POPULATION * 32 + 64];

    uint32_t wire_head[LINKS];
    WireFix wire[MAX_FIX];
    unsigned wire_count;

    uint32_t lut_head[POPULATION];
    LutFix lut[MAX_FIX];
    unsigned lut_count;

    int lane_count[LANES];
    unsigned lane_sum[LANES];
    uint64_t lane_bits[LANES];
    uint64_t ring[LANES][RING_WORDS];
    uint8_t sliding[LANES];
    uint8_t done[LANES];
    uint8_t accept[LANES];
    unsigned lane_err[LANES];
    unsigned lane_shift[LANES];

    // Ping-pong state pointers and the base network a batch mutates.
    const WalkState* base_state;
    uint8_t (*now)[LANES];
    uint8_t (*wip)[LANES];

    // Mutation mode of this batch; wiring batches carry only wire fixups.
    uint8_t mode;
    // Neurons whose wiring differs for at least one lane this batch.
    uint8_t dirty_neurons[POPULATION];
    // Batch width for this run, 1..LANES.
    unsigned active_lanes;
};

// Small (slot, value) map for one lane's at most ten mutations.
struct TinyMap {
    uint32_t key[MAX_CHANGES_PER_STEP];
    uint32_t val[MAX_CHANGES_PER_STEP];
    unsigned size;

    void clear() { size = 0; }
    uint32_t get(uint32_t k, uint32_t fallback) const {
        for (unsigned i = 0; i < size; ++i) {
            if (key[i] == k) {
                return val[i];
            }
        }
        return fallback;
    }
    void set(uint32_t k, uint32_t v) {
        for (unsigned i = 0; i < size; ++i) {
            if (key[i] == k) {
                val[i] = v;
                return;
            }
        }
        key[size] = k;
        val[size] = v;
        ++size;
    }
};

inline void mask_bytes(uint64_t mask, uint8_t out[2][32]) {
    for (unsigned w = 0; w < 2; ++w) {
        const uint32_t bits = static_cast<uint32_t>(mask >> (32 * w));
        for (unsigned b = 0; b < 32; ++b) {
            out[w][b] = ((bits >> b) & 1U) ? 0xFF : 0x00;
        }
    }
}

inline void build_batch(Batch& b, const Engine& engine, uint64_t s0, unsigned n_lanes,
                        unsigned l, uint8_t mode) {
    const WalkState& base = engine.cur;
    std::memset(b.wire_head, 0, sizeof(b.wire_head));
    std::memset(b.lut_head, 0, sizeof(b.lut_head));
    b.wire_count = 0;
    b.lut_count = 0;

    for (unsigned n = 0; n < POPULATION; ++n) {
        std::memset(b.cur[n], base.initial[n], LANES);
    }

    TinyMap map;
    if (mode == MODE_START) {
        for (unsigned lane = 0; lane < n_lanes; ++lane) {
            map.clear();
            for (unsigned i = 0; i < l; ++i) {
                const uint64_t seed = engine.mutation_seed[(s0 + lane) * MAX_CHANGES_PER_STEP + i];
                const uint32_t n = static_cast<uint32_t>((seed >> 1) % POPULATION);
                const uint32_t delta = static_cast<uint32_t>(seed & 1ULL);
                const uint32_t prev = map.get(n, base.initial[n]);
                map.set(n, (prev + 1 + delta) % 3);
            }
            for (unsigned i = 0; i < map.size; ++i) {
                b.cur[map.key[i]][lane] = static_cast<uint8_t>(map.val[i]);
            }
        }
    } else if (mode == MODE_WIRING) {
        for (unsigned lane = 0; lane < n_lanes; ++lane) {
            map.clear();
            for (unsigned i = 0; i < l; ++i) {
                const uint64_t seed = engine.mutation_seed[(s0 + lane) * MAX_CHANGES_PER_STEP + i];
                const uint32_t slot = static_cast<uint32_t>(seed % LINKS);
                uint32_t target = static_cast<uint32_t>((seed / LINKS) % POPULATION);
                const uint32_t prev = map.get(slot, base.wiring[slot]);
                while (target == prev) {
                    target = (target + 1) % POPULATION;
                }
                map.set(slot, target);
            }
            for (unsigned i = 0; i < map.size; ++i) {
                const uint32_t slot = map.key[i];
                const unsigned head = b.wire_head[slot];
                WireFix& fix = b.wire[b.wire_count];
                fix.alt = static_cast<uint16_t>(map.val[i]);
                fix.next = head ? static_cast<int32_t>(head - 1) : -1;
                fix.lane_mask = 1ULL << lane;
                mask_bytes(fix.lane_mask, fix.mask_bytes);
                b.wire_head[slot] = ++b.wire_count;
            }
        }
    } else {
        for (unsigned lane = 0; lane < n_lanes; ++lane) {
            map.clear();
            for (unsigned i = 0; i < l; ++i) {
                const uint64_t seed = engine.mutation_seed[(s0 + lane) * MAX_CHANGES_PER_STEP + i];
                const uint32_t delta = static_cast<uint32_t>(seed & 1ULL);
                const uint32_t flat = static_cast<uint32_t>((seed >> 1) % LUT_CELLS);
                const uint32_t prev = map.get(flat, base.lut[flat]);
                map.set(flat, (prev + 1 + delta) % 3);
            }
            for (unsigned i = 0; i < map.size; ++i) {
                const uint32_t flat = map.key[i];
                const uint32_t n = flat / LUT_SIZE;
                const unsigned head = b.lut_head[n];
                LutFix& fix = b.lut[b.lut_count];
                fix.entry = static_cast<uint8_t>(flat % LUT_SIZE);
                fix.value = static_cast<uint8_t>(map.val[i]);
                fix.next = head ? static_cast<int32_t>(head - 1) : -1;
                fix.lane_mask = 1ULL << lane;
                mask_bytes(fix.lane_mask, fix.mask_bytes);
                b.lut_head[n] = ++b.lut_count;
            }
        }
    }

    b.base_state = &base;
    b.mode = mode;
    for (unsigned n = 0; n < POPULATION; ++n) {
        b.dirty_neurons[n] = (b.wire_head[n * NEIGHBORS] | b.wire_head[n * NEIGHBORS + 1] |
                              b.wire_head[n * NEIGHBORS + 2]) ? 1 : 0;
    }
    b.now = b.cur;
    b.wip = b.next;

    std::memset(b.tab, 0, sizeof(b.tab));
    for (unsigned n = 0; n < POPULATION; ++n) {
        for (unsigned e = 0; e < LUT_SIZE; ++e) {
            b.tab[n * 32 + e] = base.lut[n * LUT_SIZE + e];
        }
    }
}

inline void replay_mutation(WalkState& state, uint8_t mode, uint64_t seed) {
    if (mode == MODE_START) {
        const uint32_t delta = static_cast<uint32_t>(seed & 1ULL);
        const uint32_t n = static_cast<uint32_t>((seed >> 1) % POPULATION);
        state.initial[n] = static_cast<uint8_t>((state.initial[n] + 1 + delta) % 3);
    } else if (mode == MODE_WIRING) {
        const uint32_t slot = static_cast<uint32_t>(seed % LINKS);
        uint32_t target = static_cast<uint32_t>((seed / LINKS) % POPULATION);
        const uint32_t previous = state.wiring[slot];
        while (target == previous) {
            target = (target + 1) % POPULATION;
        }
        state.wiring[slot] = target;
    } else if (mode == MODE_LUT) {
        const uint32_t delta = static_cast<uint32_t>(seed & 1ULL);
        const uint32_t flat = static_cast<uint32_t>((seed >> 1) % LUT_CELLS);
        state.lut[flat] = static_cast<uint8_t>((state.lut[flat] + 1 + delta) % 3);
    }
}

// Runs one batch of ticks and resolves it in step order. Returns the accepted
// lane, or -1 when every lane is rejected. Ratings land in b.lane_err/shift.
template <class Kernel>
int run_batch(Batch& b, Engine& engine, uint64_t s0, unsigned n_lanes, uint64_t k,
              const Rating& cur) {
    const uint64_t f0 = engine.shift;
    const uint64_t limit = engine.shift_limit;
    const unsigned threshold = engine.config().advance_threshold;
    const uint8_t* targets = engine.targets();
    const uint32_t control = engine.control_;
    const uint32_t output = engine.output_;

    b.active_lanes = n_lanes;
    std::memset(b.lane_count, 0, sizeof(b.lane_count));
    std::memset(b.lane_sum, 0, sizeof(b.lane_sum));
    std::memset(b.lane_bits, 0, sizeof(b.lane_bits));
    std::memset(b.sliding, 0, sizeof(b.sliding));
    std::memset(b.done, 0, sizeof(b.done));
    std::memset(b.accept, 0, sizeof(b.accept));

    // A lane that cannot slide further and already exceeds this bound can never
    // be accepted (its first-window error only grows), so it stops early.
    const unsigned doom_bound =
        engine.config().advance_threshold > cur.error ? engine.config().advance_threshold : cur.error;
    const uint64_t lane_set = (n_lanes >= LANES) ? ~0ULL : ((1ULL << n_lanes) - 1ULL);
    uint64_t active = lane_set;
    uint64_t ticks = 0;

    for (;;) {
        if (ticks + 1 >= MAX_TICKS) {
            active = 0;
            break;
        }
        ++ticks;
        Kernel::tick(b);

        const uint8_t* ctrl = b.now[control];
        const uint8_t* out = b.now[output];
        uint64_t am = active & known_lane_mask(ctrl);
        while (am) {
            const unsigned lane = static_cast<unsigned>(__builtin_ctzll(am));
            am &= am - 1;
            const uint64_t step = s0 + lane;
            if (!b.sliding[lane] && step >= k && b.lane_sum[lane] > doom_bound) {
                // Rejected with certainty before its window ends: the error of
                // a non-sliding lane only grows from here.
                b.lane_err[lane] = b.lane_sum[lane];
                b.lane_shift[lane] = static_cast<unsigned>(f0);
                b.done[lane] = 1;
                b.accept[lane] = 0;
                active &= ~(1ULL << lane);
                continue;
            }
            const int abs_i = b.lane_count[lane]++;
            if (abs_i < static_cast<int>(f0)) {
                continue;
            }
            const unsigned rel = static_cast<unsigned>(abs_i) - static_cast<unsigned>(f0);
            const unsigned wrong = out[lane] != targets[abs_i] ? 1U : 0U;
            bool finish = false;
            unsigned frame = 0;
            if (b.sliding[lane]) {
                const unsigned gone = rel - WINDOW_WIDTH;
                const unsigned leaving = static_cast<unsigned>((b.ring[lane][gone >> 6] >> (gone & 63)) & 1ULL);
                b.lane_sum[lane] = b.lane_sum[lane] + wrong - leaving;
                frame = static_cast<unsigned>(f0) + rel + 1 - WINDOW_WIDTH;
                if (!(b.lane_sum[lane] <= threshold && frame < limit)) {
                    finish = true;
                }
            } else {
                b.lane_sum[lane] += wrong;
                if (rel + 1 == WINDOW_WIDTH) {
                    if (b.lane_sum[lane] <= threshold && f0 < limit) {
                        b.sliding[lane] = 1;
                    } else {
                        finish = true;
                        frame = static_cast<unsigned>(f0);
                    }
                }
            }
            b.lane_bits[lane] = (b.lane_bits[lane] >> 1) | (wrong ? (1ULL << 63) : 0ULL);
            if ((rel & 63U) == 63U) {
                b.ring[lane][rel >> 6] = b.lane_bits[lane];
            }
            if (finish) {
                const Rating r{b.lane_sum[lane], frame};
                b.lane_err[lane] = b.lane_sum[lane];
                b.lane_shift[lane] = frame;
                b.done[lane] = 1;
                b.accept[lane] = (step < k)
                    ? (r.valid() && r.error_worse_or_equal(cur)) ? 1 : 0
                    : (r.valid() && r.is_not_worse_than(cur)) ? 1 : 0;
                active &= ~(1ULL << lane);
            }
        }
        for (unsigned lane = 0; lane < n_lanes; ++lane) {
            if (!b.done[lane]) {
                break;
            }
            if (b.accept[lane]) {
                engine.ticks_ += ticks * n_lanes;
                return static_cast<int>(lane);
            }
        }
        if (active == 0) {
            break;
        }
    }
    engine.ticks_ += ticks * n_lanes;

    // A timed-out batch can still have decided lanes; resolve those before
    // reporting the undecided remainder invalid.
    for (unsigned lane = 0; lane < n_lanes; ++lane) {
        if (!b.done[lane]) {
            b.lane_err[lane] = INVALID_ERROR;
            b.lane_shift[lane] = 0;
            b.done[lane] = 1;
            b.accept[lane] = 0;
            continue;
        }
        if (b.accept[lane]) {
            return static_cast<int>(lane);
        }
    }
    return -1;
}

// The walk driver shared by both ISA backends.
template <class Kernel>
Rating run_walk(Engine& engine, unsigned l, uint64_t k, uint8_t mode) {
    Batch& b = Kernel::batch();

    Rating cur = Kernel::advance_base(engine);
    Rating best = cur;
    std::memcpy(engine.best.initial, engine.cur.initial, NEURON_COUNT);
    std::memcpy(engine.best.wiring, engine.cur.wiring, LINKS * sizeof(uint32_t));
    std::memcpy(engine.best.lut, engine.cur.lut, LUT_CELLS);

    uint64_t s = 0;
    // A batch that accepts in its first half is followed by a half-width batch:
    // a short batch halves the lane work a dense accept throws away.
    unsigned next_width = 32;
    while (s < MUTATIONS) {
        const unsigned width = next_width < LANES ? next_width : LANES;
        const unsigned n_lanes =
            static_cast<unsigned>(std::min<uint64_t>(width, MUTATIONS - s));
        build_batch(b, engine, s, n_lanes, l, mode);
        const int win = run_batch<Kernel>(b, engine, s, n_lanes, k, cur);
        if (win < 0) {
            next_width = LANES;
            s += n_lanes;
            continue;
        }
        const unsigned lane = static_cast<unsigned>(win);
        next_width = lane < 32 ? 32 : LANES;
        for (unsigned i = 0; i < l; ++i) {
            replay_mutation(engine.cur, mode,
                            engine.mutation_seed[(s + lane) * MAX_CHANGES_PER_STEP + i]);
        }
        const Rating r{b.lane_err[lane], b.lane_shift[lane]};
        engine.shift = r.shift;
        cur = r;
        if (s + lane >= k && cur.valid() && cur.is_not_worse_than(best)) {
            best = cur;
            std::memcpy(engine.best.initial, engine.cur.initial, NEURON_COUNT);
            std::memcpy(engine.best.wiring, engine.cur.wiring, LINKS * sizeof(uint32_t));
            std::memcpy(engine.best.lut, engine.cur.lut, LUT_CELLS);
        }
        s += lane + 1;
    }

    engine.shift = best.shift;
    return best;
}

}  // namespace simd
}  // namespace gp
