// C ABI for the bpp9000 scoring engine. Rust owns leases, I/O and scheduling;
// the engine owns the walk and shares one immutable pool per seed across every
// engine in the process, allocating nothing else after init.
#include "bpp9000.hpp"

#include <cstdio>
#include <cstring>
#include <memory>

extern "C" {

struct gpm_result {
    uint32_t error;
    uint32_t shift;
    uint64_t ticks;
    uint8_t ann[gp::ANN_BYTES];
};

struct gpm_config {
    uint32_t advance_threshold;
    uint32_t population;
    uint32_t solution_threshold;
    uint32_t shift_limit;
};

struct gpm_engine {
    std::unique_ptr<gp::Engine> eng;
};

int gpm_avx2_available(void) { return gp::avx2_available() ? 1 : 0; }
int gpm_avx512_available(void) { return gp::avx512_available() ? 1 : 0; }

gpm_engine* gpm_engine_new(const uint8_t* seed, const char* task_path, int engine_kind,
                           const gpm_config* raw_config, char* error, size_t error_len) {
    try {
        if (raw_config == nullptr) {
            if (error != nullptr && error_len > 0) {
                std::snprintf(error, error_len, "engine config is required");
            }
            return nullptr;
        }
        const gp::Config config{raw_config->advance_threshold, raw_config->population,
                                raw_config->solution_threshold, raw_config->shift_limit};
        std::string config_error;
        if (!gp::config_is_valid(config, &config_error)) {
            if (error != nullptr && error_len > 0) {
                std::snprintf(error, error_len, "%s", config_error.c_str());
            }
            return nullptr;
        }
        gp::EngineKind kind = gp::EngineKind::Auto;
        if (engine_kind == 1) {
            kind = gp::EngineKind::Scalar;
        } else if (engine_kind == 2) {
            kind = gp::EngineKind::Avx2;
        } else if (engine_kind == 3) {
            kind = gp::EngineKind::Avx512;
        } else if (engine_kind != 0) {
            if (error != nullptr && error_len > 0) {
                std::snprintf(error, error_len, "unknown engine kind %d", engine_kind);
            }
            return nullptr;
        }
        auto* handle = new gpm_engine();
        handle->eng = std::unique_ptr<gp::Engine>(new gp::Engine(seed, kind, config));
        if (task_path != nullptr) {
            std::string message;
            if (!handle->eng->load_task(task_path, &message)) {
                if (error != nullptr && error_len > 0) {
                    std::snprintf(error, error_len, "%s", message.c_str());
                }
                delete handle;
                return nullptr;
            }
        }
        return handle;
    } catch (const std::exception& ex) {
        if (error != nullptr && error_len > 0) {
            std::snprintf(error, error_len, "%s", ex.what());
        }
        return nullptr;
    }
}

void gpm_engine_free(gpm_engine* handle) { delete handle; }

int gpm_engine_kind(const gpm_engine* handle) {
    if (handle->eng->kind() == gp::EngineKind::Avx512) {
        return 3;
    }
    return handle->eng->kind() == gp::EngineKind::Avx2 ? 2 : 1;
}

void gpm_engine_config_read(const gpm_engine* handle, gpm_config* out) {
    const gp::Config& config = handle->eng->config();
    out->advance_threshold = config.advance_threshold;
    out->population = config.population;
    out->solution_threshold = config.solution_threshold;
    out->shift_limit = config.shift_limit;
}

int gpm_engine_load_targets(gpm_engine* handle, const uint8_t* targets, size_t count,
                            char* error, size_t error_len) {
    std::string message;
    if (!handle->eng->load_targets(targets, count, &message)) {
        if (error != nullptr && error_len > 0) {
            std::snprintf(error, error_len, "%s", message.c_str());
        }
        return 0;
    }
    return 1;
}

int gpm_engine_root(gpm_engine* handle, const uint8_t* pubkey, uint8_t* ann_out) {
    gp::Ann ann;
    handle->eng->derive_root_ann(pubkey, ann);
    std::memcpy(ann_out, &ann, sizeof(ann));
    return 1;
}

int gpm_engine_root_digest(gpm_engine* handle, const uint8_t* pubkey, uint8_t* digest) {
    handle->eng->derive_root_ann_digest(pubkey, digest);
    return 1;
}

void gpm_engine_mutation_seeds(gpm_engine* handle, const uint8_t* pubkey, const uint8_t* nonce,
                               const uint8_t* anchor_or_null, uint64_t* out) {
    handle->eng->export_mutation_seeds(pubkey, nonce, anchor_or_null, out);
}

int gpm_engine_targets(gpm_engine* handle, uint8_t* out, size_t capacity) {
    if (out == nullptr || capacity < gp::SEQUENCE_LENGTH) {
        return 0;
    }
    handle->eng->export_targets(out);
    return 1;
}

void gpm_engine_control_output(gpm_engine* handle, uint32_t* control, uint32_t* output) {
    if (control != nullptr) {
        *control = handle->eng->control_index();
    }
    if (output != nullptr) {
        *output = handle->eng->output_index();
    }
}

int gpm_engine_score(gpm_engine* handle, const uint8_t* pubkey, const uint8_t* nonce,
                     gpm_result* result) {
    gp::Ann ann;
    const gp::Rating rating = handle->eng->compute_score(pubkey, nonce, &ann);
    result->error = rating.error;
    result->shift = rating.shift;
    result->ticks = handle->eng->ticks();
    std::memcpy(result->ann, &ann, sizeof(ann));
    return rating.valid() ? 1 : 0;
}

int gpm_engine_score_from_parent(gpm_engine* handle, const uint8_t* parent_ann,
                                 uint32_t parent_shift, const uint8_t* pubkey,
                                 const uint8_t* nonce, const uint8_t* anchor, uint32_t limit,
                                 gpm_result* result) {
    gp::Ann parent;
    std::memcpy(&parent, parent_ann, sizeof(parent));
    gp::Ann ann;
    const gp::Rating rating = handle->eng->compute_score_from_parent(
        parent, parent_shift, pubkey, nonce, anchor, limit, &ann);
    result->error = rating.error;
    result->shift = rating.shift;
    result->ticks = handle->eng->ticks();
    std::memcpy(result->ann, &ann, sizeof(ann));
    return rating.valid() ? 1 : 0;
}

int gpm_engine_parent_rating(gpm_engine* handle, const uint8_t* parent_ann,
                             uint32_t parent_shift, uint32_t limit, gpm_result* result) {
    gp::Ann parent;
    std::memcpy(&parent, parent_ann, sizeof(parent));
    const gp::Rating rating = handle->eng->rating_from_parent(parent, parent_shift, limit);
    std::memset(result, 0, sizeof(*result));
    result->error = rating.error;
    result->shift = rating.shift;
    result->ticks = handle->eng->ticks();
    return rating.valid() ? 1 : 0;
}

void gpm_ann_digest(const uint8_t* ann, uint8_t* out32) {
    gp::k12_digest(ann, gp::ANN_BYTES, out32, 32);
}

uint32_t gpm_ann_bytes(void) { return static_cast<uint32_t>(gp::ANN_BYTES); }

}  // extern "C"
