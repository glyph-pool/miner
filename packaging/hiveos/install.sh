#!/usr/bin/env bash
# Installs the HiveOS flight sheet payload. Run as root on the rig.
set -euo pipefail
src="$(cd "$(dirname "$0")" && pwd)"
install -d /hive/miners/custom/glyphminer
install -m 0755 "$src/glyphminer/glyph-pool-miner" /hive/miners/custom/glyphminer/
install -m 0644 "$src/glyphminer/h-manifest.conf" /hive/miners/custom/glyphminer/
install -m 0755 "$src/glyphminer/h-config.sh" "$src/glyphminer/h-run.sh" \
  "$src/glyphminer/h-stats.sh" /hive/miners/custom/glyphminer/
cat > /hive/miners/custom/glyphminer/glyphminer.conf <<'CONF'
GLYPH_POOL_GATEWAY=https://pool.glyphq.org/api
GLYPH_POOL_TOKEN=
GLYPH_POOL_WORKER_ID=
GLYPH_THREADS=1
CONF
chmod 0600 /hive/miners/custom/glyphminer/glyphminer.conf
echo "installed; add your worker token to /hive/miners/custom/glyphminer/glyphminer.conf"
