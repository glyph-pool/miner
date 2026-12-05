// bpp9000 production constants for the CUDA device build.
//
// The .cu is compiled to PTX without a host compiler, so it cannot include
// bpp9000.hpp (std::vector/std::string). These values are guarded by
// static_asserts in abi.cpp against gp::* in bpp9000.hpp, so a drift fails the
// ordinary C++ build instead of silently changing the GPU walk.
#pragma once

#define GPU_POPULATION 1024u
#define GPU_LUT_SIZE 27u
#define GPU_WINDOW_WIDTH (24u * 365u)          // 8760
#define GPU_MUTATIONS 1000u
#define GPU_MAX_CHANGES_PER_STEP 10u
#define GPU_MAX_TICKS 100000u
#define GPU_LINKS (GPU_POPULATION * 3u)        // 3072
#define GPU_NEURON_COUNT GPU_POPULATION
#define GPU_LUT_CELLS (GPU_NEURON_COUNT * GPU_LUT_SIZE)  // 27648
#define GPU_MUTATION_SEEDS (GPU_MUTATIONS * GPU_MAX_CHANGES_PER_STEP)  // 10000
#define GPU_ANN_BYTES (GPU_LINKS * 2u + GPU_NEURON_COUNT + GPU_LUT_CELLS)  // 34816
#define GPU_INVALID_ERROR 0xFFFFFFFFu
#define GPU_TRIT_UNKNOWN 2u
#define GPU_MODE_START 1u
#define GPU_MODE_WIRING 2u
#define GPU_MODE_LUT 3u
