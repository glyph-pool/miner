// bpp9000 walk, device code only (compiled to PTX with `nvcc -ptx`).
//
// One thread block executes one complete walk: each neuron tick is spread over
// the block (1024 neurons, 512 threads, two neurons per thread) while the walk
// order (mutate -> frame -> rating -> shift) stays strictly sequential inside
// the block. Every value is an integer and every decision is deterministic, so
// the result is bit-identical to the scalar oracle.
//
// The host precomputes the parent/root network and the 1000x10 mutation seed
// table with the native engine (K12 + random2). The host also compares every
// produced network with the oracle before a candidate may be submitted.
//
// No host headers: this file must build with `nvcc -ptx` alone, on machines
// without a CUDA runtime, GPU or C++ host compiler.

#include "params.h"

namespace {

constexpr unsigned kThreads = 256;

// Working network. The 27-entry LUT of neuron n is packed as 2-bit fields in
// lut[n] (slot s occupies bits 2s..2s+1); every value is 0..2 like the reference.
struct State {
    unsigned short wiring[GPU_LINKS];
    unsigned char initial[GPU_NEURON_COUNT];
    unsigned long long lut[GPU_NEURON_COUNT];
};

static_assert(sizeof(State) == GPU_LINKS * sizeof(unsigned short) +
                                   GPU_NEURON_COUNT +
                                   GPU_NEURON_COUNT * sizeof(unsigned long long),
              "state layout");

// Static shared total: 2 states (30720) + 2 neuron buffers (2048) + scalars.
// Dropping the rollback copy leaves room for more resident blocks per SM.
__shared__ State s_cur;
__shared__ State s_best;
__shared__ unsigned char s_neuron_a[GPU_NEURON_COUNT];
__shared__ unsigned char s_neuron_b[GPU_NEURON_COUNT];
__shared__ unsigned int s_shift;
__shared__ unsigned int s_total_ticks;
__shared__ unsigned int s_limit;
__shared__ unsigned int s_rollback;
__shared__ unsigned int s_snapshot;
__shared__ unsigned int s_delta_count;
struct Delta {
    unsigned int type;
    unsigned int index;
    unsigned int old;
};
__shared__ Delta s_delta[GPU_MAX_CHANGES_PER_STEP];

struct Rating {
    unsigned int error;
    unsigned int shift;
};

__device__ __forceinline__ unsigned char lut_at(const unsigned long long* lut, unsigned n,
                                               unsigned slot) {
    return static_cast<unsigned char>((lut[n] >> (2u * slot)) & 3u);
}

__device__ __forceinline__ void lut_put(unsigned long long* lut, unsigned n, unsigned slot,
                                        unsigned char value) {
    const unsigned at = 2u * slot;
    lut[n] = (lut[n] & ~(3ULL << at)) | (static_cast<unsigned long long>(value) << at);
}

__device__ __forceinline__ bool rating_valid(Rating rating) {
    return rating.error != GPU_INVALID_ERROR;
}

// Reference `Rating::is_better_than`: higher shift wins, then lower error.
__device__ __forceinline__ bool better(Rating a, Rating b) {
    if (a.shift != b.shift) {
        return a.shift > b.shift;
    }
    return a.error < b.error;
}

__device__ __forceinline__ void copy_state(State* dst, const State* src) {
    for (unsigned i = threadIdx.x; i < GPU_LINKS; i += kThreads) {
        dst->wiring[i] = src->wiring[i];
    }
    for (unsigned i = threadIdx.x; i < GPU_NEURON_COUNT; i += kThreads) {
        dst->initial[i] = src->initial[i];
    }
    for (unsigned i = threadIdx.x; i < GPU_NEURON_COUNT; i += kThreads) {
        dst->lut[i] = src->lut[i];
    }
}

// Reference `Engine::mutate`. Only thread 0 applies mutations; the caller
// brackets the call with block barriers.
// Reference `Engine::mutate`. Only thread 0 applies mutations; each change is
// recorded so a rejected step can be undone without copying a whole network.
__device__ void mutate(unsigned int mode, unsigned long long seed_value) {
    const unsigned slot = s_delta_count++;
    Delta* d = &s_delta[slot];
    d->type = mode;
    if (mode == GPU_MODE_START) {
        const unsigned long long delta = seed_value & 1ULL;
        const unsigned n = static_cast<unsigned>((seed_value >> 1) % GPU_NEURON_COUNT);
        d->index = n;
        d->old = s_cur.initial[n];
        s_cur.initial[n] =
            static_cast<unsigned char>((static_cast<unsigned long long>(s_cur.initial[n]) + 1 +
                                        delta) %
                                       3);
    } else if (mode == GPU_MODE_WIRING) {
        const unsigned flat = static_cast<unsigned>(seed_value % GPU_LINKS);
        unsigned int target =
            static_cast<unsigned int>((seed_value / GPU_LINKS) % GPU_POPULATION);
        const unsigned int previous = s_cur.wiring[flat];
        while (target == previous) {
            target = (target + 1) % GPU_POPULATION;
        }
        d->index = flat;
        d->old = previous;
        s_cur.wiring[flat] = static_cast<unsigned short>(target);
    } else if (mode == GPU_MODE_LUT) {
        const unsigned long long delta = seed_value & 1ULL;
        const unsigned flat = static_cast<unsigned>((seed_value >> 1) % GPU_LUT_CELLS);
        const unsigned n = flat / GPU_LUT_SIZE;
        const unsigned cell = flat % GPU_LUT_SIZE;
        d->index = flat;
        d->old = lut_at(s_cur.lut, n, cell);
        const unsigned char value = static_cast<unsigned char>(
            (static_cast<unsigned long long>(d->old) + 1 + delta) % 3);
        lut_put(s_cur.lut, n, cell, value);
    }
}

__device__ void undo_mutations(unsigned int count) {
    for (unsigned i = count; i > 0; --i) {
        const Delta d = s_delta[i - 1];
        if (d.type == GPU_MODE_START) {
            s_cur.initial[d.index] = static_cast<unsigned char>(d.old);
        } else if (d.type == GPU_MODE_WIRING) {
            s_cur.wiring[d.index] = static_cast<unsigned short>(d.old);
        } else if (d.type == GPU_MODE_LUT) {
            const unsigned n = d.index / GPU_LUT_SIZE;
            const unsigned cell = d.index % GPU_LUT_SIZE;
            lut_put(s_cur.lut, n, cell, static_cast<unsigned char>(d.old));
        }
    }
}

__device__ unsigned int score_frame(const unsigned char* targets, unsigned int control,
                                    unsigned int output, unsigned int max_failures) {
    const unsigned tid = threadIdx.x;
    const unsigned n0 = tid;
    const unsigned n1 = tid + 256;
    const unsigned n2 = tid + 512;
    const unsigned n3 = tid + 768;
    s_neuron_a[n0] = s_cur.initial[n0];
    s_neuron_a[n1] = s_cur.initial[n1];
    s_neuron_a[n2] = s_cur.initial[n2];
    s_neuron_a[n3] = s_cur.initial[n3];
    __syncthreads();

    unsigned short w[4][3];
    unsigned long long lut[4];
    const unsigned ns[4] = {n0, n1, n2, n3};
    for (unsigned j = 0; j < 4; ++j) {
        const unsigned base = 3u * ns[j];
        w[j][0] = s_cur.wiring[base];
        w[j][1] = s_cur.wiring[base + 1];
        w[j][2] = s_cur.wiring[base + 2];
        lut[j] = s_cur.lut[ns[j]];
    }

    unsigned char* prev = s_neuron_a;
    unsigned char* next = s_neuron_b;
    const unsigned int shift = s_shift;
    const unsigned int stop = shift + GPU_WINDOW_WIDTH;
    unsigned int ticks = 0;
    unsigned int counter = 0;
    unsigned int failures = 0;
    while (counter < stop) {
        ticks += 1;
        if (ticks >= GPU_MAX_TICKS) {
            if (tid == 0) {
                s_total_ticks += ticks;
            }
            return GPU_INVALID_ERROR;
        }
        #pragma unroll
        for (unsigned j = 0; j < 4; ++j) {
            const unsigned slot =
                prev[w[j][0]] + 3u * prev[w[j][1]] + 9u * prev[w[j][2]];
            next[ns[j]] = static_cast<unsigned char>((lut[j] >> (2u * slot)) & 3u);
        }
        __syncthreads();
        if (next[control] != GPU_TRIT_UNKNOWN) {
            if (counter >= shift && next[output] != targets[counter]) {
                failures += 1;
                if (failures > max_failures) {
                    if (tid == 0) {
                        s_total_ticks += ticks;
                    }
                    return max_failures + 1;
                }
            }
            counter += 1;
        }
        unsigned char* swap = prev;
        prev = next;
        next = swap;
    }
    if (tid == 0) {
        s_total_ticks += ticks;
    }
    return failures;
}

// Reference `Engine::advance_shift`.
__device__ Rating advance_shift(unsigned int advance_threshold, unsigned int shift_limit,
                                const unsigned char* targets, unsigned int control,
                                unsigned int output, unsigned int max_failures) {
    for (;;) {
        const unsigned int failure =
            score_frame(targets, control, output, max_failures);
        if (failure > advance_threshold) {
            return Rating{failure, s_shift};
        }
        if (s_shift >= shift_limit) {
            return Rating{failure, s_shift};
        }
        if (threadIdx.x == 0) {
            s_shift += 1;
        }
        __syncthreads();
    }
}

// Reference `Engine::compute_from_current`.
__device__ Rating compute_from_current(unsigned int shift_limit, unsigned int l, unsigned int k,
                                       unsigned int mode, const unsigned long long* seeds,
                                       unsigned int advance_threshold,
                                       const unsigned char* targets, unsigned int control,
                                       unsigned int output) {
    const unsigned tid = threadIdx.x;
    Rating cur = advance_shift(advance_threshold, shift_limit, targets, control, output,
                               GPU_INVALID_ERROR - 1u);
    Rating best = cur;
    copy_state(&s_best, &s_cur);
    __syncthreads();

    for (unsigned step = 0; step < GPU_MUTATIONS; ++step) {
        const unsigned int prev_shift = s_shift;
        if (tid == 0) {
            s_delta_count = 0;
            for (unsigned i = 0; i < l; ++i) {
                const unsigned index =
                    (step * GPU_MAX_CHANGES_PER_STEP + i) % GPU_MUTATION_SEEDS;
                mutate(mode, seeds[index]);
            }
        }
        __syncthreads();

        if (tid == 0) {
            // Branch and bound: in exploit steps a frame that already has more
            // failures than `cur` (and than the advance threshold) cannot be
            // better. Explore steps stay exact so the search can cross valleys.
            s_limit = (step < k)
                          ? (GPU_INVALID_ERROR - 1u)
                          : (cur.error > advance_threshold ? cur.error : advance_threshold);
        }
        __syncthreads();
        const Rating r =
            advance_shift(advance_threshold, shift_limit, targets, control, output, s_limit);
        if (tid == 0) {
            s_rollback = 0;
            s_snapshot = 0;
            if (step < k) {
                if (rating_valid(r) && r.error >= cur.error) {
                    cur = r;
                } else {
                    s_rollback = 1;
                }
            } else {
                if (rating_valid(r) && !better(cur, r)) {
                    cur = r;
                } else {
                    s_rollback = 1;
                }
                if (rating_valid(cur) && !better(best, cur)) {
                    best = cur;
                    s_snapshot = 1;
                }
            }
        }
        __syncthreads();
        if (s_rollback != 0) {
            if (tid == 0) {
                undo_mutations(s_delta_count);
                s_shift = prev_shift;
            }
        }
        if (s_snapshot != 0) {
            copy_state(&s_best, &s_cur);
        }
        __syncthreads();
    }

    if (tid == 0) {
        s_shift = best.shift;
    }
    __syncthreads();
    return best;
}

}  // namespace

// One block per job. Layout (all device buffers):
//   jobs_ann    count * 34816
//   job_fields  count * 6 u32 { shift_limit, parent_shift, l, k, mode, reserved }
//   job_seeds   count * 10000 u64
//   out_ann     count * 34816
//   out_fields  count * 4 u32 { error, shift, valid, ticks }
extern "C" __global__ void __launch_bounds__(256, 2) walk_kernel(const unsigned char* __restrict__ jobs_ann,
                                       const unsigned int* __restrict__ job_fields,
                                       const unsigned long long* __restrict__ job_seeds,
                                       unsigned char* __restrict__ out_ann,
                                       unsigned int* __restrict__ out_fields,
                                       const unsigned char* __restrict__ targets,
                                       unsigned int control, unsigned int output,
                                       unsigned int advance_threshold) {
    const unsigned tid = threadIdx.x;
    const unsigned job = blockIdx.x;
    const unsigned char* ann = jobs_ann + static_cast<unsigned long long>(job) * GPU_ANN_BYTES;
    const unsigned int* fields = job_fields + job * 6u;
    const unsigned long long* seeds =
        job_seeds + static_cast<unsigned long long>(job) * GPU_MUTATION_SEEDS;

    for (unsigned i = tid; i < GPU_LINKS; i += kThreads) {
        s_cur.wiring[i] = static_cast<unsigned short>(ann[2 * i]) |
                          (static_cast<unsigned short>(ann[2 * i + 1]) << 8);
    }
    for (unsigned n = tid; n < GPU_NEURON_COUNT; n += kThreads) {
        s_cur.initial[n] = ann[GPU_LINKS * 2 + n];
        const unsigned base = GPU_LINKS * 2 + GPU_NEURON_COUNT + n * GPU_LUT_SIZE;
        unsigned long long packed = 0;
        for (unsigned j = 0; j < GPU_LUT_SIZE; ++j) {
            packed |= static_cast<unsigned long long>(ann[base + j]) << (2u * j);
        }
        s_cur.lut[n] = packed;
    }
    if (tid == 0) {
        s_shift = fields[1];
        s_total_ticks = 0;
    }
    __syncthreads();

    const Rating best = compute_from_current(fields[0], fields[2], fields[3], fields[4], seeds,
                                             advance_threshold, targets, control, output);

    unsigned char* dst = out_ann + static_cast<unsigned long long>(job) * GPU_ANN_BYTES;
    unsigned int* result = out_fields + job * 4u;
    if (tid == 0) {
        result[0] = best.error;
        result[1] = best.shift;
        result[2] = rating_valid(best) ? 1u : 0u;
        result[3] = s_total_ticks;
    }
    for (unsigned i = tid; i < GPU_LINKS; i += kThreads) {
        const unsigned short value = s_best.wiring[i];
        dst[2 * i] = static_cast<unsigned char>(value & 0xFF);
        dst[2 * i + 1] = static_cast<unsigned char>(value >> 8);
    }
    for (unsigned n = tid; n < GPU_NEURON_COUNT; n += kThreads) {
        dst[GPU_LINKS * 2 + n] = s_best.initial[n];
        const unsigned base = GPU_LINKS * 2 + GPU_NEURON_COUNT + n * GPU_LUT_SIZE;
        for (unsigned j = 0; j < GPU_LUT_SIZE; ++j) {
            dst[base + j] = lut_at(s_best.lut, n, j);
        }
    }
}
