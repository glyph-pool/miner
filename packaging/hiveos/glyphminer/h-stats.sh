#!/usr/bin/env bash
# HiveOS calls this periodically. The miner writes JSON cycle lines to stdout;
# the launcher tees the latest one into /run/glyphminer.stats.json.
set -euo pipefail
stats="${GLYPH_STATS_FILE:-/run/glyphminer.stats.json}"
if [[ -s "$stats" ]]; then
  cat "$stats"
else
  echo '{"hs":0,"temp":0,"fan":0,"uptime":0}'
fi
