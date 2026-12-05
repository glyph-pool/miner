#!/bin/sh
# Glyph Pool miner installer.
#
#   curl -fsSL https://miner.glyphq.org/install.sh | sh
#   curl -fsSL https://miner.glyphq.org/install.sh | sh -s -- --channel beta
#
# The installer always verifies the SHA-256 checksum published by the release
# before replacing an existing binary. There is deliberately no flag to skip
# verification.
#
# Test hook: GLYPH_POOL_DOWNLOAD_BASE may point at a mock server. It is not a
# supported end-user option.

set -eu

BASE="${GLYPH_POOL_DOWNLOAD_BASE:-https://miner.glyphq.org}"
CHANNEL=""
VARIANT=""
DEVICE=""
PREFIX=""
VERSION=""
HIVEOS=0
UPDATE=0
ASSUME_EXPLICIT_CHANNEL=0
ASSUME_EXPLICIT_VARIANT=0
ASSUME_EXPLICIT_PREFIX=0
ASSUME_EXPLICIT_DEVICE=0

usage() {
  cat <<'EOF'
Glyph Pool miner installer

Usage: install.sh [options]

Options:
  --channel stable|beta|nightly  Release channel (default: stable)
  --variant cpu|cuda|auto        Binary variant (default: auto: cuda when an
                                 NVIDIA driver is usable, otherwise cpu)
  --device auto|cpu|gpu|both     Recorded for the miner's --device flag
  --version <tag>                Install a pinned release tag (e.g. v1.2.3)
  --prefix <dir>                 Install directory (default: /usr/local/bin
                                 for root, ${XDG_BIN_HOME:-$HOME/.local/bin}
                                 otherwise)
  --hiveos                       Install to /hive/miners/custom/glyph-pool-miner
                                 with HiveOS wrapper scripts
  --update                       Reinstall from the recorded install.json
  -h, --help                     Show this help

Checksums are always verified; there is no --no-verify.
EOF
}

die() {
  printf 'glyph-pool-miner installer: %s\n' "$*" >&2
  exit 1
}

note() {
  printf '%s\n' "$*"
}

need_value() {
  [ "$#" -ge 2 ] && [ -n "$2" ] || die "$1 requires a value"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --channel)
      need_value "$@"
      CHANNEL="$2"
      ASSUME_EXPLICIT_CHANNEL=1
      shift 2
      ;;
    --channel=*)
      CHANNEL="${1#*=}"
      ASSUME_EXPLICIT_CHANNEL=1
      shift
      ;;
    --variant)
      need_value "$@"
      VARIANT="$2"
      ASSUME_EXPLICIT_VARIANT=1
      shift 2
      ;;
    --variant=*)
      VARIANT="${1#*=}"
      ASSUME_EXPLICIT_VARIANT=1
      shift
      ;;
    --device)
      need_value "$@"
      DEVICE="$2"
      ASSUME_EXPLICIT_DEVICE=1
      shift 2
      ;;
    --device=*)
      DEVICE="${1#*=}"
      ASSUME_EXPLICIT_DEVICE=1
      shift
      ;;
    --version)
      need_value "$@"
      VERSION="$2"
      shift 2
      ;;
    --version=*)
      VERSION="${1#*=}"
      shift
      ;;
    --prefix)
      need_value "$@"
      PREFIX="$2"
      ASSUME_EXPLICIT_PREFIX=1
      shift 2
      ;;
    --prefix=*)
      PREFIX="${1#*=}"
      ASSUME_EXPLICIT_PREFIX=1
      shift
      ;;
    --hiveos)
      HIVEOS=1
      shift
      ;;
    --update)
      UPDATE=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --no-verify)
      die "--no-verify is not supported: release checksums are always verified"
      ;;
    *)
      die "unknown option '$1' (see --help)"
      ;;
  esac
done

case "$CHANNEL" in
  ""|stable|beta|nightly) ;;
  *) die "--channel must be stable, beta or nightly (got '$CHANNEL')" ;;
esac
case "$VARIANT" in
  ""|cpu|cuda|auto) ;;
  *) die "--variant must be cpu, cuda or auto (got '$VARIANT')" ;;
esac
case "$DEVICE" in
  ""|auto|cpu|gpu|both) ;;
  *) die "--device must be auto, cpu, gpu or both (got '$DEVICE')" ;;
esac
if [ -n "$VERSION" ]; then
  case "$VERSION" in
    v[0-9]*.[0-9]*.[0-9]*) ;;
    *) die "--version must be a release tag such as v1.2.3 (got '$VERSION')" ;;
  esac
fi

case "$(uname -s)" in
  Linux) os=linux ;;
  *)
    die "unsupported operating system '$(uname -s)': releases exist for Linux and Windows only"
    ;;
esac
case "$(uname -m)" in
  x86_64|amd64) arch=x86_64 ;;
  aarch64|arm64)
    die "no aarch64 release is published yet; use an x86_64 host or build from source"
    ;;
  *)
    die "unsupported architecture '$(uname -m)': releases exist for x86_64 only"
    ;;
esac
platform="$os-$arch"

state_dir="${GLYPH_POOL_STATE_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/glyph-pool}"
install_json="$state_dir/install.json"

json_get_string() {
  # $1 key, $2 json
  printf '%s' "$2" | tr -d '\n\r' | sed -n 's/.*"'"$1"'"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1
}

json_get_number() {
  printf '%s' "$2" | tr -d '\n\r' | sed -n 's/.*"'"$1"'"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' | head -n 1
}

json_escape() {
  printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

json_object_for_key() {
  # Extract the flat `"<key>": { ... }` object from a minified manifest.
  printf '%s' "$2" | tr -d '\n\r' | sed -n 's/.*"'"$1"'"[[:space:]]*:[[:space:]]*{\([^}]*\)}.*/\1/p' | head -n 1
}

fetch_to() {
  # $1 url, $2 destination
  case "$1" in
    https://*)
      curl -fsSL --proto '=https' --tlsv1.2 --retry 3 --connect-timeout 15 \
        --max-time 300 -o "$2" "$1"
      ;;
    http://*)
      curl -fsSL --retry 3 --connect-timeout 15 --max-time 300 -o "$2" "$1"
      ;;
    *)
      die "refusing non-HTTP download URL '$1'"
      ;;
  esac
}

fetch_text() {
  case "$1" in
    https://*)
      curl -fsSL --proto '=https' --tlsv1.2 --retry 3 --connect-timeout 15 \
        --max-time 60 "$1"
      ;;
    http://*)
      curl -fsSL --retry 3 --connect-timeout 15 --max-time 60 "$1"
      ;;
    *)
      die "refusing non-HTTP URL '$1'"
      ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$1" | sed 's/.*= //'
  else
    die "no SHA-256 tool available (need sha256sum, shasum or openssl)"
  fi
}

detect_variant() {
  if command -v nvidia-smi >/dev/null 2>&1 && nvidia-smi -L >/dev/null 2>&1; then
    printf 'cuda\n'
  else
    printf 'cpu\n'
  fi
}

# Read the previous install before applying defaults so --update inherits it.
if [ "$UPDATE" -eq 1 ]; then
  [ -f "$install_json" ] || die "--update needs $install_json; run the installer normally first"
  previous="$(cat "$install_json")"
  [ "$ASSUME_EXPLICIT_CHANNEL" -eq 1 ] || CHANNEL="$(json_get_string channel "$previous")"
  [ "$ASSUME_EXPLICIT_VARIANT" -eq 1 ] || VARIANT="$(json_get_string variant "$previous")"
  [ "$ASSUME_EXPLICIT_PREFIX" -eq 1 ] || PREFIX="$(json_get_string prefix "$previous")"
  [ "$ASSUME_EXPLICIT_DEVICE" -eq 1 ] || DEVICE="$(json_get_string device "$previous")"
  [ -n "$CHANNEL" ] || die "install.json has no channel; pass --channel"
  [ -n "$VARIANT" ] || die "install.json has no variant; pass --variant"
fi

[ -n "$CHANNEL" ] || CHANNEL=stable
if [ -z "$VARIANT" ] || [ "$VARIANT" = auto ]; then
  VARIANT="$(detect_variant)"
  note "variant: $VARIANT (auto-detected)"
fi
asset_key="$platform-$VARIANT"

if [ "$HIVEOS" -eq 1 ] && [ "$ASSUME_EXPLICIT_PREFIX" -eq 0 ]; then
  target_dir="/hive/miners/custom/glyph-pool-miner"
elif [ -n "$PREFIX" ]; then
  target_dir="$PREFIX"
elif [ "$(id -u)" -eq 0 ]; then
  target_dir="/usr/local/bin"
else
  target_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
fi
[ -n "$target_dir" ] || die "empty install directory"
case "$target_dir" in
  /*) ;;
  *) die "install directory must be an absolute path (got '$target_dir')" ;;
esac

if [ -n "$VERSION" ]; then
  tag="$VERSION"
  version="${tag#v}"
  ext=""
  [ "$os" = windows ] && ext=".exe"
  asset="glyph-pool-miner-$tag-$platform-$VARIANT$ext"
  checksum_url="$BASE/$tag/SHA256SUMS"
  download_url="$BASE/$tag/$platform/$VARIANT"
else
  manifest_url="$BASE/channels/$CHANNEL.json"
  manifest="$(fetch_text "$manifest_url")" || die "cannot fetch $manifest_url"
  version="$(json_get_string version "$manifest")"
  tag="$(json_get_string tag "$manifest")"
  [ -n "$tag" ] || die "channel $CHANNEL has no published release yet"
  asset_json="$(json_object_for_key "$asset_key" "$manifest")"
  if [ -z "$asset_json" ]; then
    if [ "$VARIANT" = cuda ]; then
      die "release $tag has no $asset_key asset (CUDA builds may not have shipped yet); rerun with --variant cpu"
    fi
    die "release $tag has no $asset_key asset"
  fi
  asset="$(json_get_string filename "$asset_json")"
  download_url="$(json_get_string url "$asset_json")"
  expected_sha="$(json_get_string sha256 "$asset_json")"
  expected_size="$(json_get_number size "$asset_json")"
  [ -n "$asset" ] && [ -n "$download_url" ] && [ -n "$expected_sha" ] \
    || die "malformed manifest for $asset_key"
fi

if [ "$UPDATE" -eq 1 ] && [ -n "${previous:-}" ]; then
  installed_version="$(json_get_string version "$previous")"
  installed_variant="$(json_get_string variant "$previous")"
  if [ "$VERSION" = "" ] && [ "$installed_version" = "$version" ] \
     && [ "$installed_variant" = "$VARIANT" ] \
     && [ -x "$target_dir/glyph-pool-miner" ]; then
    note "glyph-pool-miner $version ($VARIANT) is already installed in $target_dir"
    exit 0
  fi
fi

if [ -n "$VERSION" ]; then
  sums_file="$(mktemp)"
  trap 'rm -f "$sums_file"' EXIT HUP INT TERM
  fetch_to "$checksum_url" "$sums_file" || die "cannot fetch $checksum_url"
  expected_sha="$(awk -v f="$asset" '$2 == f || $2 == "*" f { print $1; exit }' "$sums_file")"
  [ -n "$expected_sha" ] || die "$tag/SHA256SUMS has no entry for $asset"
  rm -f "$sums_file"
  trap - EXIT HUP INT TERM
  expected_size=""
fi

tmpdir="$(mktemp -d "${TMPDIR:-/tmp}/glyph-pool-install.XXXXXX")" \
  || die "cannot create a temporary directory"
cleanup() {
  rm -rf "$tmpdir"
  if [ -n "${tmp_bin:-}" ]; then
    rm -f "$tmp_bin"
  fi
}
trap cleanup EXIT HUP INT TERM

download="$tmpdir/$asset"
note "downloading $tag $asset_key"
fetch_to "$download_url" "$download" || die "download failed: $download_url"

actual_sha="$(sha256_of "$download")"
if [ "$actual_sha" != "$expected_sha" ]; then
  die "checksum mismatch for $asset: expected $expected_sha, got $actual_sha"
fi
# size 0 means the manifest could not determine it; the SHA-256 is authoritative.
if [ -n "${expected_size:-}" ] && [ "$expected_size" -gt 0 ] 2>/dev/null; then
  actual_size="$(wc -c < "$download" | tr -d ' ')"
  [ "$actual_size" = "$expected_size" ] \
    || die "size mismatch for $asset: expected $expected_size, got $actual_size"
fi
note "checksum verified: $actual_sha"

mkdir -p "$target_dir" 2>/dev/null || true
if [ ! -d "$target_dir" ] || [ ! -w "$target_dir" ]; then
  die "cannot write $target_dir; rerun as root or pass --prefix <writable-dir>"
fi

dest="$target_dir/glyph-pool-miner"
tmp_bin="$target_dir/.glyph-pool-miner.tmp.$$"
cp "$download" "$tmp_bin"
chmod 0755 "$tmp_bin"
mv -f "$tmp_bin" "$dest"
note "installed $dest"

mkdir -p "$state_dir"
chmod 0700 "$state_dir" 2>/dev/null || true
device_json="$(json_escape "$DEVICE")"
prefix_json="$(json_escape "$target_dir")"
cat > "$install_json.tmp.$$" <<EOF
{
  "channel": "$CHANNEL",
  "version": "$version",
  "tag": "$tag",
  "variant": "$VARIANT",
  "device": "$device_json",
  "platform": "$platform",
  "prefix": "$prefix_json",
  "filename": "$asset",
  "sha256": "$actual_sha",
  "installed_at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
EOF
chmod 0644 "$install_json.tmp.$$"
mv -f "$install_json.tmp.$$" "$install_json"

if [ "$HIVEOS" -eq 1 ]; then
  hive_dir="$target_dir"
  device_arg=""
  if [ -n "$DEVICE" ]; then
    device_arg="--device $DEVICE"
  fi

  cat > "$hive_dir/h-config.sh" <<'EOF'
#!/usr/bin/env bash
# HiveOS sources this before h-run.sh. Secrets stay in the wallet store.
set -euo pipefail
[[ -f /hive-config/wallet.conf ]] && source /hive-config/wallet.conf
: "${GLYPH_POOL_GATEWAY:=https://pool.glyphq.org/api}"
: "${GLYPH_THREADS:=1}"
: "${GLYPH_DEVICE:=}"
export GLYPH_POOL_GATEWAY GLYPH_POOL_TOKEN GLYPH_POOL_WORKER_ID GLYPH_THREADS GLYPH_DEVICE
EOF

  cat > "$hive_dir/h-run.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cd "\$(dirname "\$0")"
source ./h-config.sh
if [[ -n "\${GLYPH_DEVICE:-}" ]]; then
  exec ./glyph-pool-miner --gateway "\$GLYPH_POOL_GATEWAY" --threads "\$GLYPH_THREADS" --device "\$GLYPH_DEVICE" --no-tui
else
  exec ./glyph-pool-miner --gateway "\$GLYPH_POOL_GATEWAY" --threads "\$GLYPH_THREADS" --no-tui
fi
EOF

  cat > "$hive_dir/h-stats.sh" <<'EOF'
#!/usr/bin/env bash
# HiveOS calls this periodically.
set -euo pipefail
stats="${GLYPH_STATS_FILE:-/run/glyph-pool-miner.stats.json}"
if [[ -s "$stats" ]]; then
  cat "$stats"
else
  echo '{"hs":0,"temp":0,"fan":0,"uptime":0}'
fi
EOF

  cat > "$hive_dir/run.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
exec "$(dirname "$0")/glyph-pool-miner" "$@"
EOF

  cat > "$hive_dir/h-manifest.conf" <<'EOF'
CUSTOM_NAME="glyph-pool-miner"
CUSTOM_CONFIG_FILENAME="glyph-pool-miner.conf"
CUSTOM_TEMPLATE="GLYPH_POOL_GATEWAY=https://pool.glyphq.org/api\nGLYPH_POOL_TOKEN=\nGLYPH_POOL_WORKER_ID=\nGLYPH_THREADS=1\nGLYPH_DEVICE=\n"
CUSTOM_MINER="glyph-pool-miner"
EOF

  if [ ! -f "$hive_dir/glyph-pool-miner.conf" ]; then
    cat > "$hive_dir/glyph-pool-miner.conf" <<EOF
GLYPH_POOL_GATEWAY=https://pool.glyphq.org/api
GLYPH_POOL_TOKEN=
GLYPH_POOL_WORKER_ID=
GLYPH_THREADS=1
GLYPH_DEVICE=$DEVICE
EOF
    chmod 0600 "$hive_dir/glyph-pool-miner.conf"
  fi
  chmod 0755 "$hive_dir/h-run.sh" "$hive_dir/h-stats.sh" "$hive_dir/run.sh"
  chmod 0644 "$hive_dir/h-config.sh" "$hive_dir/h-manifest.conf"
fi

note ""
note "glyph-pool-miner $version ($platform-$VARIANT) installed to $target_dir/glyph-pool-miner"
note "channel: $CHANNEL; update with: install.sh --update"
case ":$PATH:" in
  *":$target_dir:"*) ;;
  *) note "add to PATH: export PATH=\"$target_dir:\$PATH\"" ;;
esac

device_hint=""
if [ -n "$DEVICE" ]; then
  device_hint=" --device $DEVICE"
fi
if [ "$HIVEOS" -eq 1 ]; then
  note "next: edit $target_dir/glyph-pool-miner.conf, then run $target_dir/run.sh"
else
  note "next: glyph-pool-miner --gateway https://pool.glyphq.org/api$device_hint"
fi
