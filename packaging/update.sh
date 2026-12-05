#!/bin/sh
# Update an existing Glyph Pool miner installation.
#
#   curl -fsSL https://miner.glyphq.org/update.sh | sh
#   curl -fsSL https://miner.glyphq.org/update.sh | sh -s -- --channel beta
#
# This fetches the current installer and runs it with --update, which reads
# ~/.config/glyph-pool/install.json and only replaces the binary after the
# release checksum matches.

set -eu

BASE="${GLYPH_POOL_DOWNLOAD_BASE:-https://miner.glyphq.org}"

tmp="$(mktemp "${TMPDIR:-/tmp}/glyph-pool-update.XXXXXX")" || {
  echo "glyph-pool-miner updater: cannot create a temporary file" >&2
  exit 1
}
cleanup() {
  rm -f "$tmp"
}
trap cleanup EXIT HUP INT TERM

case "$BASE" in
  https://*)
    curl -fsSL --proto '=https' --tlsv1.2 --retry 3 --connect-timeout 15 \
      --max-time 60 -o "$tmp" "$BASE/install.sh"
    ;;
  http://*)
    curl -fsSL --retry 3 --connect-timeout 15 --max-time 60 \
      -o "$tmp" "$BASE/install.sh"
    ;;
  *)
    echo "glyph-pool-miner updater: refusing non-HTTP base URL '$BASE'" >&2
    exit 1
    ;;
esac

exec sh "$tmp" --update "$@"
