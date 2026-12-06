#include "bpp9000.hpp"

#include "gpu/params.h"
#include "k12.h"

#include <array>
#include <cstdio>
#include <cstring>
#include <map>
#include <memory>
#include <mutex>

// The CUDA device build cannot include this header (its PTX build has no host
// compiler); params.h mirrors the layout constants. A drift fails every build.
static_assert(gp::POPULATION == GPU_POPULATION, "gpu params drift: population");
static_assert(gp::LUT_SIZE == GPU_LUT_SIZE, "gpu params drift: lut size");
static_assert(gp::WINDOW_WIDTH == GPU_WINDOW_WIDTH, "gpu params drift: window");
static_assert(gp::MUTATIONS == GPU_MUTATIONS, "gpu params drift: mutations");
static_assert(gp::MAX_CHANGES_PER_STEP == GPU_MAX_CHANGES_PER_STEP,
              "gpu params drift: changes per step");
static_assert(gp::MAX_TICKS == GPU_MAX_TICKS, "gpu params drift: max ticks");
static_assert(gp::LINKS == GPU_LINKS, "gpu params drift: links");
static_assert(gp::NEURON_COUNT == GPU_NEURON_COUNT, "gpu params drift: neurons");
static_assert(gp::LUT_CELLS == GPU_LUT_CELLS, "gpu params drift: lut cells");
static_assert(gp::MUTATION_SEEDS == GPU_MUTATION_SEEDS, "gpu params drift: seeds");
static_assert(gp::ANN_BYTES == GPU_ANN_BYTES, "gpu params drift: ann bytes");
static_assert(gp::INVALID_ERROR == GPU_INVALID_ERROR, "gpu params drift: invalid");
static_assert(gp::TRIT_UNKNOWN == GPU_TRIT_UNKNOWN, "gpu params drift: unknown trit");
static_assert(gp::MODE_START == GPU_MODE_START, "gpu params drift: mode start");
static_assert(gp::MODE_WIRING == GPU_MODE_WIRING, "gpu params drift: mode wiring");
static_assert(gp::MODE_LUT == GPU_MODE_LUT, "gpu params drift: mode lut");

namespace gp {

// Mutation-parallel walk kernels (avx2.cpp / avx512.cpp). They take over the
// whole 1000-step walk; the per-frame entry points stay for parent rating.
Rating compute_from_current_avx2(Engine& engine, unsigned l, uint64_t k, uint8_t mode);
Rating compute_from_current_avx512(Engine& engine, unsigned l, uint64_t k, uint8_t mode);

// One immutable random2 pool per mining seed. The reference core builds one
// pool per epoch/seed and shares it read-only; every engine scoring that epoch
// points at the same bytes instead of rebuilding and retaining 512 MiB each.
struct Pool {
    // Uninitialised on purpose: build_pool writes every byte.
    std::unique_ptr<uint8_t[]> bytes{new uint8_t[POOL_BYTES]};
};

namespace {

void store64(uint8_t* out, uint64_t value) { std::memcpy(out, &value, sizeof(value)); }

uint32_t load_u32(const uint8_t* p) {
    uint32_t v;
    std::memcpy(&v, p, sizeof(v));
    return v;
}

uint64_t load_u64(const uint8_t* p) {
    uint64_t v;
    std::memcpy(&v, p, sizeof(v));
    return v;
}

}  // namespace

bool avx2_available() {
#if defined(__x86_64__) || defined(__i386__)
    __builtin_cpu_init();
    return __builtin_cpu_supports("avx2") != 0;
#else
    return false;
#endif
}

bool avx512_available() {
#if defined(__x86_64__) || defined(__i386__)
    // The AVX-512 kernels use VBMI (vpermb/vpermi2b), GFNI (bit transpose),
    // and VL; F+BW alone (Skylake-X) is not enough.
    __builtin_cpu_init();
    return __builtin_cpu_supports("avx512f") != 0 &&
           __builtin_cpu_supports("avx512bw") != 0 &&
           __builtin_cpu_supports("avx512vl") != 0 &&
           __builtin_cpu_supports("avx512vbmi") != 0 &&
           __builtin_cpu_supports("gfni") != 0;
#else
    return false;
#endif
}

void k12_digest(const uint8_t* data, std::size_t len, uint8_t* out, std::size_t out_len) {
    KangarooTwelve(data, static_cast<unsigned int>(len), out, static_cast<unsigned int>(out_len));
}

void build_pool(const uint8_t seed[32], uint8_t* pool) {
    uint8_t state[200] = {0};
    std::memcpy(state, seed, 32);
    for (std::size_t off = 0; off < POOL_BYTES; off += sizeof(state)) {
        KeccakP1600_Permute_12rounds(state);
        std::memcpy(pool + off, state, sizeof(state));
    }
}

namespace {

// Build the pool at most once per seed per process. The weak entry means a
// seed's pool is released with its last engine instead of pinning 512 MiB.
std::shared_ptr<const Pool> shared_pool(const uint8_t seed[32]) {
    static std::mutex mutex;
    static std::map<std::array<uint8_t, 32>, std::weak_ptr<const Pool>> cache;
    std::array<uint8_t, 32> key;
    std::memcpy(key.data(), seed, sizeof(key));
    std::lock_guard<std::mutex> lock(mutex);
    const auto found = cache.find(key);
    if (found != cache.end()) {
        if (std::shared_ptr<const Pool> live = found->second.lock()) {
            return live;
        }
    }
    auto pool = std::make_shared<Pool>();
    build_pool(seed, pool->bytes.get());
    cache[key] = pool;
    return pool;
}

}  // namespace

void random2(const uint8_t seed[32], const uint8_t* pool, uint8_t* out, std::size_t out_len) {
    uint32_t x[8];
    std::memcpy(x, seed, sizeof(x));
    const std::size_t padded = ((out_len + 63) / 64) * 64;
    std::size_t pos = 0;
    for (std::size_t segment = 0; segment < padded / 64; ++segment) {
        for (unsigned i = 0; i < 8; ++i) {
            const uint32_t base = (x[i] >> 3) >> 3;
            const uint32_t m = x[i] & 63;
            const uint64_t u0 = load_u64(pool + static_cast<std::size_t>(base) * 8);
            const uint64_t u1 = load_u64(pool + (static_cast<std::size_t>(base) + 1) * 8);
            const uint64_t value = (m == 0) ? u0 : ((u0 >> m) | (u1 << (64 - m)));
            if (pos + 8 <= out_len) {
                store64(out + pos, value);
            } else if (pos < out_len) {
                uint8_t tail[8];
                store64(tail, value);
                std::memcpy(out + pos, tail, out_len - pos);
            }
            pos += 8;
            x[i] = x[i] * 1664525u + 1013904223u;  // u32 wrap
        }
    }
}

unsigned changes_per_step(const uint8_t nonce[32]) { return nonce[1] & 0x0F; }

uint8_t mode_of(const uint8_t nonce[32]) { return static_cast<uint8_t>((nonce[1] >> 4) & 0x03); }

bool is_canonical_nonce(const uint8_t nonce[32], bool ant) {
    const unsigned l = nonce[1] & 0x0F;
    const uint8_t mode = static_cast<uint8_t>((nonce[1] >> 4) & 0x03);
    const bool common = nonce[0] == 1 && l >= 1 && l <= MAX_CHANGES_PER_STEP &&
                        mode == MODE_WIRING && (nonce[1] & 0xC0) == 0;
    if (!common) {
        return false;
    }
    return ant ? nonce[2] <= MUTATIONS : nonce[2] == 0;
}

bool config_is_valid(const Config& config, std::string* error) {
    if (config.population != POPULATION) {
        *error = "population threshold " + std::to_string(config.population) +
                 " does not match this build (" + std::to_string(POPULATION) + ")";
        return false;
    }
    if (config.advance_threshold >= WINDOW_WIDTH) {
        *error = "advance threshold must be below the window width";
        return false;
    }
    if (config.solution_threshold <= config.advance_threshold ||
        config.solution_threshold >= WINDOW_WIDTH) {
        *error = "solution threshold must sit between the advance threshold and the window width";
        return false;
    }
    if (config.shift_limit < 1 || config.shift_limit > SHIFT_CAP) {
        *error = "shift limit must be in 1..=" + std::to_string(SHIFT_CAP);
        return false;
    }
    return true;
}

Engine::Engine(const uint8_t seed[32], EngineKind kind, const Config& config)
    : kind_(kind), config_(config) {
    if (kind_ == EngineKind::Auto) {
        // Widest exact kernel this CPU can run: AVX-512 (VBMI+GFNI) when
        // available, else AVX2, else the scalar oracle.
        if (avx512_available()) {
            kind_ = EngineKind::Avx512;
        } else if (avx2_available()) {
            kind_ = EngineKind::Avx2;
        } else {
            kind_ = EngineKind::Scalar;
        }
    }
    if (kind_ == EngineKind::Avx512 && !avx512_available()) {
        kind_ = avx2_available() ? EngineKind::Avx2 : EngineKind::Scalar;
    }
    if (kind_ == EngineKind::Avx2 && !avx2_available()) {
        kind_ = EngineKind::Scalar;
    }
    pool_ = shared_pool(seed);
    derive_control_output(seed);
    targets_.assign(SEQUENCE_LENGTH, 0);
}

Engine::~Engine() = default;

const uint8_t* Engine::pool_data() const { return pool_->bytes.get(); }

const char* Engine::kernel_name() const {
    switch (kind_) {
        case EngineKind::Avx512: return "avx512";
        case EngineKind::Avx2: return "avx2";
        default: return "scalar";
    }
}

void Engine::derive_control_output(const uint8_t digest[32]) {
    uint8_t seed_hash[32];
    k12_digest(digest, 32, seed_hash, 32);
    uint64_t material[8] = {0};
    random2(seed_hash, pool_data(), reinterpret_cast<uint8_t*>(material), sizeof(material));
    control_ = static_cast<uint32_t>(material[0] % POPULATION);
    uint32_t output = static_cast<uint32_t>(material[1] % POPULATION);
    if (output == control_) {
        output = (output + 1) % POPULATION;
    }
    output_ = output;
}

bool Engine::load_task(const std::string& path, std::string* error) {
    FILE* file = std::fopen(path.c_str(), "rb");
    if (file == nullptr) {
        *error = "cannot open task file";
        return false;
    }
    uint8_t header[96];
    if (std::fread(header, 1, sizeof(header), file) != sizeof(header)) {
        std::fclose(file);
        *error = "task file shorter than its header";
        return false;
    }
    const uint32_t magic = load_u32(header);
    const uint32_t version = load_u32(header + 4);
    const uint32_t num_input = load_u32(header + 8);
    const uint32_t num_output = load_u32(header + 12);
    const uint64_t num_pairs = load_u64(header + 16);
    const uint32_t population = load_u32(header + 24);
    const uint32_t neighbors = load_u32(header + 28);
    const uint8_t* data_hash = header + 64;

    if (magic != 0x5454554CU || version != 1) {
        std::fclose(file);
        *error = "unexpected task magic or version";
        return false;
    }
    if (num_input != INPUT_NEURONS || num_output != OUTPUT_NEURONS || num_pairs < SEQUENCE_LENGTH) {
        std::fclose(file);
        *error = "task dimensions do not match the production bpp9000 parameters";
        return false;
    }
    const unsigned long long topo_bytes =
        (static_cast<unsigned long long>(num_input) + num_output + 1 +
         static_cast<unsigned long long>(population) * neighbors) *
        sizeof(uint32_t);
    const unsigned long long in_bytes = (num_input + 4) / 5;
    const unsigned long long out_bytes = (num_output + 4) / 5;
    const unsigned long long row_bytes = in_bytes + out_bytes;
    const unsigned long long data_bytes = static_cast<unsigned long long>(SEQUENCE_LENGTH) * row_bytes;

    std::vector<uint8_t> data(static_cast<std::size_t>(data_bytes));
    if (std::fseek(file, static_cast<long>(sizeof(header) + topo_bytes), SEEK_SET) != 0 ||
        std::fread(data.data(), 1, data.size(), file) != data.size()) {
        std::fclose(file);
        *error = "task data block is truncated";
        return false;
    }
    std::fclose(file);

    uint8_t digest[32];
    k12_digest(data.data(), data.size(), digest, 32);
    if (std::memcmp(digest, data_hash, 32) != 0) {
        *error = "task data hash mismatch";
        return false;
    }

    std::vector<uint8_t> targets(SEQUENCE_LENGTH);
    for (unsigned t = 0; t < SEQUENCE_LENGTH; ++t) {
        const uint8_t* row = data.data() + static_cast<std::size_t>(t) * row_bytes;
        for (unsigned long long b = 0; b < row_bytes; ++b) {
            if (row[b] >= 243) {
                *error = "task data carries an invalid base-3 byte";
                return false;
            }
        }
        targets[t] = static_cast<uint8_t>(row[in_bytes] % 3);
    }
    targets_ = std::move(targets);
    return true;
}

bool Engine::load_targets(const uint8_t* targets, std::size_t count, std::string* error) {
    if (count > SEQUENCE_LENGTH) {
        *error = "target count exceeds the sequence length";
        return false;
    }
    targets_.assign(SEQUENCE_LENGTH, 0);
    std::memcpy(targets_.data(), targets, count);
    return true;
}

void Engine::derive_root_material(const uint8_t seed[32], RootMaterial& root) {
    uint8_t root_hash[32];
    k12_digest(seed, 32, root_hash, 32);
    random2(root_hash, pool_data(), reinterpret_cast<uint8_t*>(&root), sizeof(root));
}

void Engine::apply_root_material(const RootMaterial& root) {
    for (std::size_t i = 0; i < LUT_CELLS; ++i) {
        cur.lut[i] = static_cast<uint8_t>(root.lut[i] % 3);
    }
    for (std::size_t n = 0; n < NEURON_COUNT; ++n) {
        cur.initial[n] = static_cast<uint8_t>(root.start[n] % 3);
    }
    for (std::size_t i = 0; i < LINKS; ++i) {
        cur.wiring[i] = static_cast<uint32_t>(root.wire[i] % POPULATION);
    }
}

void Engine::derive_mutation_seeds(const uint8_t pubkey[32], const uint8_t nonce[32],
                                   const uint8_t* anchor_tick_digest) {
    mutation_seeds_into(pubkey, nonce, anchor_tick_digest, mutation_seed);
}

void Engine::export_mutation_seeds(const uint8_t pubkey[32], const uint8_t nonce[32],
                                   const uint8_t* anchor_tick_digest, uint64_t* out) {
    mutation_seeds_into(pubkey, nonce, anchor_tick_digest, out);
}

void Engine::export_targets(uint8_t* out) const {
    std::memcpy(out, targets_.data(), SEQUENCE_LENGTH);
}

void Engine::mutation_seeds_into(const uint8_t pubkey[32], const uint8_t nonce[32],
                                 const uint8_t* anchor_tick_digest, uint64_t* out) {
    uint8_t combined[96] = {0};
    std::memcpy(combined, pubkey, 32);
    std::memcpy(combined + 32, nonce, 32);
    combined[32] = 0;
    combined[33] = 0;
    combined[34] = 0;
    unsigned combined_size = 64;
    if (anchor_tick_digest != nullptr) {
        std::memcpy(combined + 64, anchor_tick_digest, 32);
        combined_size = 96;
    }
    uint8_t search_hash[32];
    k12_digest(combined, combined_size, search_hash, 32);
    random2(search_hash, pool_data(), reinterpret_cast<uint8_t*>(out),
            sizeof(uint64_t) * MUTATION_SEEDS);
}

void Engine::derive_root_ann(const uint8_t pubkey[32], Ann& out) {
    RootMaterial root;
    derive_root_material(pubkey, root);
    apply_root_material(root);
    // compact()
    for (std::size_t i = 0; i < LINKS; ++i) {
        out.neighbor[i] = static_cast<uint16_t>(cur.wiring[i]);
    }
    std::memcpy(out.initial, cur.initial, sizeof(out.initial));
    std::memcpy(out.lut, cur.lut, sizeof(out.lut));
}

void Engine::derive_root_ann_digest(const uint8_t pubkey[32], uint8_t digest[32]) {
    Ann ann;
    derive_root_ann(pubkey, ann);
    k12_digest(ann.lut, sizeof(ann.lut), digest, 32);
}

void Engine::expand(const Ann& ann) {
    for (std::size_t i = 0; i < LINKS; ++i) {
        cur.wiring[i] = ann.neighbor[i];
    }
    std::memcpy(cur.initial, ann.initial, sizeof(cur.initial));
    std::memcpy(cur.lut, ann.lut, sizeof(cur.lut));
}

void Engine::mutate(uint8_t mode, uint64_t seed_value) {
    if (mode == MODE_START) {
        const uint64_t delta = seed_value & 1ULL;
        const uint64_t n = (seed_value >> 1) % NEURON_COUNT;
        cur.initial[n] = static_cast<uint8_t>((cur.initial[n] + 1 + delta) % 3);
    } else if (mode == MODE_WIRING) {
        const uint64_t flat_slot = seed_value % LINKS;
        uint32_t target = static_cast<uint32_t>((seed_value / LINKS) % POPULATION);
        const uint32_t previous = cur.wiring[flat_slot];
        while (target == previous) {
            target = (target + 1) % POPULATION;
        }
        cur.wiring[flat_slot] = target;
    } else if (mode == MODE_LUT) {
        const uint64_t delta = seed_value & 1ULL;
        const uint64_t flat = (seed_value >> 1) % LUT_CELLS;
        cur.lut[flat] = static_cast<uint8_t>((cur.lut[flat] + 1 + delta) % 3);
    }
}

void Engine::snapshot_prev() {
    std::memcpy(prev.initial, cur.initial, sizeof(prev.initial));
    std::memcpy(prev.wiring, cur.wiring, sizeof(prev.wiring));
    std::memcpy(prev.lut, cur.lut, sizeof(prev.lut));
}

void Engine::rollback_prev() {
    std::memcpy(cur.initial, prev.initial, sizeof(cur.initial));
    std::memcpy(cur.wiring, prev.wiring, sizeof(cur.wiring));
    std::memcpy(cur.lut, prev.lut, sizeof(cur.lut));
}

void Engine::snapshot_best() {
    std::memcpy(best.initial, cur.initial, sizeof(best.initial));
    std::memcpy(best.wiring, cur.wiring, sizeof(best.wiring));
    std::memcpy(best.lut, cur.lut, sizeof(best.lut));
}

void Engine::apply_best(Ann* out) {
    // Leave the best network in the working state and report it when asked.
    std::memcpy(cur.initial, best.initial, sizeof(cur.initial));
    std::memcpy(cur.wiring, best.wiring, sizeof(cur.wiring));
    std::memcpy(cur.lut, best.lut, sizeof(cur.lut));
    if (out != nullptr) {
        for (std::size_t i = 0; i < LINKS; ++i) {
            out->neighbor[i] = static_cast<uint16_t>(best.wiring[i]);
        }
        std::memcpy(out->initial, best.initial, sizeof(out->initial));
        std::memcpy(out->lut, best.lut, sizeof(out->lut));
    }
}

unsigned score_frame_scalar(Engine& engine) {
    for (std::size_t n = 0; n < NEURON_COUNT; ++n) {
        engine.neuron_out[n] = engine.cur.initial[n];
    }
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
        std::memcpy(engine.neuron_prev, engine.neuron_out, NEURON_COUNT);
        for (std::size_t n = 0; n < NEURON_COUNT; ++n) {
            const uint64_t t0 = engine.neuron_prev[engine.cur.wiring[n * 3 + 0]];
            const uint64_t t1 = engine.neuron_prev[engine.cur.wiring[n * 3 + 1]];
            const uint64_t t2 = engine.neuron_prev[engine.cur.wiring[n * 3 + 2]];
            engine.neuron_out[n] = engine.cur.lut[n * LUT_SIZE + (t0 + 3 * t1 + 9 * t2)];
        }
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

Rating Engine::advance_shift() {
    for (;;) {
        unsigned frame_error;
        if (kind_ == EngineKind::Avx512) {
            frame_error = score_frame_avx512(*this);
        } else if (kind_ == EngineKind::Avx2) {
            frame_error = score_frame_avx2(*this);
        } else {
            frame_error = score_frame_scalar(*this);
        }
        if (frame_error > config_.advance_threshold) {
            return Rating{frame_error, static_cast<uint32_t>(shift)};
        }
        if (shift >= shift_limit) {
            return Rating{frame_error, static_cast<uint32_t>(shift)};
        }
        ++shift;
    }
}

Rating Engine::compute_from_current(unsigned l, uint64_t k, uint8_t mode) {
    if (l >= 1 && l <= MAX_CHANGES_PER_STEP && mode >= MODE_START && mode <= MODE_LUT) {
        if (kind_ == EngineKind::Avx512) {
            return compute_from_current_avx512(*this, l, k, mode);
        }
        if (kind_ == EngineKind::Avx2) {
            return compute_from_current_avx2(*this, l, k, mode);
        }
    }
    Rating cur = advance_shift();
    Rating best = cur;
    snapshot_best();

    for (uint64_t s = 0; s < MUTATIONS; ++s) {
        snapshot_prev();
        const uint64_t prev_shift = shift;

        for (unsigned i = 0; i < l; ++i) {
            // Canonical walks carry l <= 10; the reference reads the same padded
            // 1000*10 seed table, so a larger l aliases into later steps. Clamp
            // the index instead of reading past the table.
            const uint64_t idx = (s * MAX_CHANGES_PER_STEP + i) % MUTATION_SEEDS;
            mutate(mode, mutation_seed[idx]);
        }

        const Rating r = advance_shift();

        if (s < k) {
            if (r.valid() && r.error_worse_or_equal(cur)) {
                cur = r;
            } else {
                rollback_prev();
                shift = prev_shift;
            }
        } else {
            if (r.valid() && r.is_not_worse_than(cur)) {
                cur = r;
            } else {
                rollback_prev();
                shift = prev_shift;
            }
            if (cur.valid() && cur.is_not_worse_than(best)) {
                best = cur;
                snapshot_best();
            }
        }
    }

    shift = best.shift;
    return best;
}

Rating Engine::compute_score(const uint8_t pubkey[32], const uint8_t nonce[32], Ann* best_ann) {
    const unsigned l = changes_per_step(nonce);
    const uint8_t mode = mode_of(nonce);

    RootMaterial root;
    derive_root_material(pubkey, root);
    derive_mutation_seeds(pubkey, nonce, nullptr);
    apply_root_material(root);

    shift = 0;
    shift_limit = config_.shift_limit;
    const Rating rating = compute_from_current(l, 0, mode);
    apply_best(best_ann);
    return rating;
}

Rating Engine::rating_from_parent(const Ann& parent, uint32_t parent_shift, uint32_t limit) {
    if (limit < 1 || limit > config_.shift_limit || parent_shift > limit) {
        return Rating::worst();
    }
    expand(parent);
    if (control_ >= POPULATION || output_ >= POPULATION || control_ == output_) {
        return Rating::worst();
    }
    for (std::size_t i = 0; i < LINKS; ++i) {
        if (cur.wiring[i] >= POPULATION) {
            return Rating::worst();
        }
    }
    shift = parent_shift;
    shift_limit = limit;
    return advance_shift();
}

Rating Engine::compute_score_from_parent(const Ann& parent, uint32_t parent_shift,
                                         const uint8_t pubkey[32], const uint8_t nonce[32],
                                         const uint8_t anchor[32], uint32_t limit,
                                         Ann* best_ann) {
    if (!is_canonical_nonce(nonce, true) || limit > config_.shift_limit || parent_shift > limit) {
        return Rating::worst();
    }
    shift_limit = limit;

    expand(parent);
    if (control_ >= POPULATION || output_ >= POPULATION || control_ == output_) {
        return Rating::worst();
    }
    for (std::size_t i = 0; i < LINKS; ++i) {
        if (cur.wiring[i] >= POPULATION) {
            return Rating::worst();
        }
    }
    derive_mutation_seeds(pubkey, nonce, anchor);

    const unsigned l = changes_per_step(nonce);
    const uint64_t k = nonce[2];
    const uint8_t mode = mode_of(nonce);

    shift = parent_shift;
    const Rating rating = compute_from_current(l, k, mode);
    apply_best(best_ann);
    return rating;
}

}  // namespace gp
