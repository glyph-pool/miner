#!/usr/bin/env bash
# Installs the HiveOS flight sheet payload. Run as root on the rig.
set -euo pipefail
src="$(cd "$(dirname "$0")" && pwd)"
# The release archive places the binary and scripts in the same directory;
# a development checkout may have them under glyphminer/.
if [[ -x "$src/glyph-pool-miner" ]]; then
  src_dir="$src"
else
  src_dir="$src/glyphminer"
fi
install -d /hive/miners/custom/glyphminer
install -m 0755 "$src_dir/glyph-pool-miner" /hive/miners/custom/glyphminer/
install -m 0644 "$src_dir/h-manifest.conf" /hive/miners/custom/glyphminer/
install -m 0755 "$src_dir/h-config.sh" "$src_dir/h-run.sh" \
  "$src_dir/h-stats.sh" /hive/miners/custom/glyphminer/
cat > /hive/miners/custom/glyphminer/glyphminer.conf <<'CONF'
GLYPH_POOL_GATEWAY=https://pool.glyphq.org/api
GLYPH_POOL_TOKEN=
GLYPH_POOL_WORKER_ID=
GLYPH_THREADS=1
CONF
chmod 0600 /hive/miners/custom/glyphminer/glyphminer.conf
echo "installed; add your worker token to /hive/miners/custom/glyphminer/glyphminer.conf"
