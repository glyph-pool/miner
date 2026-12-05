#!/usr/bin/env bash
# HiveOS sources this before h-run.sh. Keep the user's secret in the HiveOS
# wallet/config store, never in a public shell history.
set -euo pipefail
[[ -f /hive-config/wallet.conf ]] && source /hive-config/wallet.conf
: "${GLYPH_POOL_GATEWAY:=https://pool.glyphq.org/api}"
: "${GLYPH_THREADS:=1}"
export GLYPH_POOL_GATEWAY GLYPH_POOL_TOKEN GLYPH_POOL_WORKER_ID GLYPH_THREADS
