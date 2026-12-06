// bpp9000 walk, device code only (compiled to PTX with `nvcc -ptx`).
//
// One thread block executes one complete walk: each neuron tick is spread over
// the block (1024 neurons, 256 threads, four neurons per thread) while the walk
// order (mutate -> frame -> rating -> shift) stays strictly sequential inside
// the block. Every value is an integer and every decision is deterministic, so
// the result is bit-identical to the scalar oracle.
//
// Two properties of the reference walk shape the kernel:
//
//   * `advance_shift` re-runs the frame from tick 0 for every shift it tries.
//     The network evolution does not depend on the shift, so a single tick
//     stream answers every shift: the failures of window [s, s+WINDOW) roll
//     into [s+1, s+1+WINDOW) by dropping one counted tick and adding one. The
//     kernel therefore simulates one stream per advance_shift call and keeps a
//     ring of the window's mismatch bits, instead of replaying WINDOW ticks per
//     shift. Scores are identical; the tick count is far lower.
//   * A rejected step restores the network it had before the mutations. Only
//     the `l` mutations (<= 10) changed it, so an undo log replaces the full
//     copy of the previous network.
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
constexpr unsigned kRingWords = (GPU_WINDOW_WIDTH + 31u) / 32u;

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

// Static shared total: 1 network (15360) + 2 neuron buffers (2048) + mismatch
// ring (1096) + undo log (80) + scalars. ~18.6 KiB leaves room for five
// resident blocks per SM on sm_86 (100 KiB shared).
__shared__ State s_cur;
__shared__ unsigned char s_neuron_a[GPU_NEURON_COUNT];
__shared__ unsigned char s_neuron_b[GPU_NEURON_COUNT];
__shared__ unsigned int s_ring[kRingWords];
__shared__ unsigned int s_shift;
__shared__ unsigned int s_total_ticks;
__shared__ unsigned int s_failures;
__shared__ unsigned int s_rollback;
__shared__ unsigned int s_snapshot;
__shared__ unsigned int s_delta_count;

// One applied mutation, recorded so a rejected step can undo it exactly.
struct Delta {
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

__device__ __forceinline__ unsigned int ring_get(unsigned int slot) {
    return (s_ring[slot >> 5] >> (slot & 31)) & 1u;
}

__device__ __forceinline__ void ring_set(unsigned int slot, unsigned int value) {
    const unsigned int word = slot >> 5;
    const unsigned int bit = 1u << (slot & 31);
    if (value != 0) {
        s_ring[word] |= bit;
    } else {
        s_ring[word] &= ~bit;
    }
}

// Copy the working network into the job's output slot. Called on the initial
// rating and after every improvement, so the last write is the best network.
__device__ __forceinline__ void store_state(unsigned char* dst) {
    for (unsigned i = threadIdx.x; i < GPU_LINKS; i += kThreads) {
        const unsigned short value = s_cur.wiring[i];
        dst[2 * i] = static_cast<unsigned char>(value & 0xFF);
        dst[2 * i + 1] = static_cast<unsigned char>(value >> 8);
    }
    for (unsigned n = threadIdx.x; n < GPU_NEURON_COUNT; n += kThreads) {
        dst[GPU_LINKS * 2 + n] = s_cur.initial[n];
        const unsigned base = GPU_LINKS * 2 + GPU_NEURON_COUNT + n * GPU_LUT_SIZE;
        for (unsigned j = 0; j < GPU_LUT_SIZE; ++j) {
            dst[base + j] = lut_at(s_cur.lut, n, j);
        }
    }
}

// Reference `Engine::mutate`. Only thread 0 applies mutations; every change is
// recorded so a rejected step can be undone without copying the whole network.
__device__ void mutate(unsigned int mode, unsigned long long seed_value) {
    const unsigned slot = s_delta_count++;
    Delta* const delta = &s_delta[slot];
    if (mode == GPU_MODE_START) {
        const unsigned long long change = seed_value & 1ULL;
        const unsigned n = static_cast<unsigned>((seed_value >> 1) % GPU_NEURON_COUNT);
        delta->index = n;
        delta->old = s_cur.initial[n];
        s_cur.initial[n] =
            static_cast<unsigned char>((static_cast<unsigned long long>(s_cur.initial[n]) + 1 +
                                        change) %
                                       3);
    } else if (mode == GPU_MODE_WIRING) {
        const unsigned flat = static_cast<unsigned>(seed_value % GPU_LINKS);
        unsigned int target =
            static_cast<unsigned int>((seed_value / GPU_LINKS) % GPU_POPULATION);
        const unsigned int previous = s_cur.wiring[flat];
        while (target == previous) {
            target = (target + 1) % GPU_POPULATION;
        }
        delta->index = flat;
        delta->old = previous;
        s_cur.wiring[flat] = static_cast<unsigned short>(target);
    } else if (mode == GPU_MODE_LUT) {
        const unsigned long long change = seed_value & 1ULL;
        const unsigned flat = static_cast<unsigned>((seed_value >> 1) % GPU_LUT_CELLS);
        const unsigned n = flat / GPU_LUT_SIZE;
        const unsigned cell = flat % GPU_LUT_SIZE;
        const unsigned char old = lut_at(s_cur.lut, n, cell);
        const unsigned char value = static_cast<unsigned char>(
            (static_cast<unsigned long long>(old) + 1 + change) % 3);
        delta->index = flat;
        delta->old = old;
        lut_put(s_cur.lut, n, cell, value);
    }
}

// Restore the network to the state before this step's mutations.
__device__ void undo_mutations(unsigned int mode, unsigned int count) {
    for (unsigned i = count; i > 0; --i) {
        const Delta delta = s_delta[i - 1];
        if (mode == GPU_MODE_START) {
            s_cur.initial[delta.index] = static_cast<unsigned char>(delta.old);
        } else if (mode == GPU_MODE_WIRING) {
            s_cur.wiring[delta.index] = static_cast<unsigned short>(delta.old);
        } else if (mode == GPU_MODE_LUT) {
            const unsigned n = delta.index / GPU_LUT_SIZE;
            const unsigned cell = delta.index % GPU_LUT_SIZE;
            lut_put(s_cur.lut, n, cell, static_cast<unsigned char>(delta.old));
        }
    }
}

// Reference `Engine::advance_shift`: evaluate the frame at the current shift,
// advance while it stays within `advance_threshold`, and return the first rating
// that fails (or the shift limit).
//
// The reference restarts the simulation from tick 0 for each shift. This
// simulates one continuous tick stream and slides the failure window by one
// counted tick per shift, which produces the same failure count for every shift
// with a tiny fraction of the ticks.
__device__ Rating advance_shift(unsigned int advance_threshold, unsigned int shift_limit,
                                const unsigned char* targets, unsigned int control,
                                unsigned int output) {
    const unsigned tid = threadIdx.x;
    const unsigned n0 = tid;
    const unsigned n1 = tid + 256;
    const unsigned n2 = tid + 512;
    const unsigned n3 = tid + 768;
    s_neuron_a[n0] = s_cur.initial[n0];
    s_neuron_a[n1] = s_cur.initial[n1];
    s_neuron_a[n2] = s_cur.initial[n2];
    s_neuron_a[n3] = s_cur.initial[n3];
    if (tid == 0) {
        s_failures = 0;
    }
    __syncthreads();

    // wiring/lut are constant for the whole call, so cache this thread's four
    // neurons in registers once.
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
    unsigned int shift = s_shift;
    unsigned int counter = 0;
    unsigned int ticks = 0;

    // Fill the window at the starting shift: counted ticks [shift, shift+WINDOW).
    const unsigned int first_stop = shift + GPU_WINDOW_WIDTH;
    while (counter < first_stop) {
        ticks += 1;
        if (ticks >= GPU_MAX_TICKS) {
            if (tid == 0) {
                s_total_ticks += ticks;
                s_shift = shift;
            }
            __syncthreads();
            return Rating{GPU_INVALID_ERROR, shift};
        }
        #pragma unroll
        for (unsigned j = 0; j < 4; ++j) {
            const unsigned slot =
                prev[w[j][0]] + 3u * prev[w[j][1]] + 9u * prev[w[j][2]];
            next[ns[j]] = static_cast<unsigned char>((lut[j] >> (2u * slot)) & 3u);
        }
        __syncthreads();
        if (next[control] != GPU_TRIT_UNKNOWN) {
            if (tid == 0 && counter >= shift) {
                const unsigned int mismatch = next[output] != targets[counter];
                s_failures += mismatch;
                ring_set(counter % GPU_WINDOW_WIDTH, mismatch);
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
    __syncthreads();

    for (;;) {
        const unsigned int failure = s_failures;
        if (failure > advance_threshold || shift >= shift_limit) {
            if (tid == 0) {
                s_shift = shift;
            }
            __syncthreads();
            return Rating{failure, shift};
        }
        shift += 1;
        // One more counted tick: slide the window forward by one position.
        for (;;) {
            ticks += 1;
            if (ticks >= GPU_MAX_TICKS) {
                if (tid == 0) {
                    s_total_ticks += ticks;
                    s_shift = shift;
                }
                __syncthreads();
                return Rating{GPU_INVALID_ERROR, shift};
            }
            #pragma unroll
            for (unsigned j = 0; j < 4; ++j) {
                const unsigned slot =
                    prev[w[j][0]] + 3u * prev[w[j][1]] + 9u * prev[w[j][2]];
                next[ns[j]] = static_cast<unsigned char>((lut[j] >> (2u * slot)) & 3u);
            }
            __syncthreads();
            if (next[control] != GPU_TRIT_UNKNOWN) {
                if (tid == 0) {
                    const unsigned int mismatch = next[output] != targets[counter];
                    const unsigned int slot = counter % GPU_WINDOW_WIDTH;
                    const unsigned int dropped = ring_get(slot);
                    s_failures = s_failures + mismatch - dropped;
                    ring_set(slot, mismatch);
                }
                counter += 1;
                unsigned char* swap = prev;
                prev = next;
                next = swap;
                break;
            }
            unsigned char* swap = prev;
            prev = next;
            next = swap;
        }
        if (tid == 0) {
            s_total_ticks += ticks;
        }
        __syncthreads();
    }
}

// Reference `Engine::compute_from_current`.
__device__ Rating compute_from_current(unsigned int shift_limit, unsigned int l, unsigned int k,
                                       unsigned int mode, const unsigned long long* seeds,
                                       unsigned int advance_threshold,
                                       const unsigned char* targets, unsigned int control,
                                       unsigned int output, unsigned char* dst) {
    const unsigned tid = threadIdx.x;
    Rating cur = advance_shift(advance_threshold, shift_limit, targets, control, output);
    Rating best = cur;
    store_state(dst);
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

        const Rating r =
            advance_shift(advance_threshold, shift_limit, targets, control, output);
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
                undo_mutations(mode, s_delta_count);
                s_shift = prev_shift;
            }
        }
        // A rejected step that does not beat `best` still re-snapshots `cur`
        // (the reference does this too), so the undo of the previous block and
        // the best-network export meet here: export only after the undo is
        // visible to every thread.
        __syncthreads();
        if (s_snapshot != 0) {
            store_state(dst);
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
extern "C" __global__ void __launch_bounds__(256, 5) walk_kernel(const unsigned char* __restrict__ jobs_ann,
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
    unsigned char* dst = out_ann + static_cast<unsigned long long>(job) * GPU_ANN_BYTES;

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
                                             advance_threshold, targets, control, output, dst);

    unsigned int* result = out_fields + job * 4u;
    if (tid == 0) {
        result[0] = best.error;
        result[1] = best.shift;
        result[2] = rating_valid(best) ? 1u : 0u;
        result[3] = s_total_ticks;
    }
}
