#!/usr/bin/env bash
# CUDA parity test runner.
#
# Skips cleanly (exit 0) when the CUDA toolkit or a visible GPU is missing, so
# CI without a GPU stays green. One GPU is enough; the test replays a golden
# root-child walk and a parent-child walk against the scalar oracle.
set -euo pipefail

if ! command -v nvcc >/dev/null 2>&1 \
    && [ -z "${CUDA_PATH:-}" ] \
    && [ -z "${CUDA_HOME:-}" ] \
    && [ -z "${GLYPH_CUDA_NVCC:-}" ]; then
    echo "gpu-test: nvcc/CUDA toolkit not found; skipping"
    exit 0
fi
if ! command -v nvidia-smi >/dev/null 2>&1 || ! nvidia-smi -L >/dev/null 2>&1; then
    echo "gpu-test: no visible NVIDIA GPU; skipping"
    exit 0
fi

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
exec cargo test --features cuda --test gpu_parity -- --test-threads=2 --nocapture "$@"
