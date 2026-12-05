#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
source ./h-config.sh
exec ./glyph-pool-miner \
  --gateway "${GLYPH_POOL_GATEWAY}" \
  --threads "${GLYPH_THREADS}" \
  --no-tui
