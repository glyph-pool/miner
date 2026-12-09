#!/bin/sh
# Glyph Pool miner installer.
# Downloads a verified binary from GitHub Releases without requiring root.
set -eu

CHANNEL="stable"
VERSION=""
PREFIX="${PREFIX:-$HOME/.local/bin}"
DRY_RUN=0
BASE_URL="${GLYPH_MINER_RELEASES_BASE_URL:-https://github.com/glyph-pool/miner/releases}"

usage() {
  cat <<'EOF'
glyph-miner install.sh

Usage:
  install.sh [options]

Options:
  --channel <name>   stable | beta | nightly (default: stable)
  --version <ver>    Install a pinned version, e.g. 0.1.0 or v0.1.0
  --prefix <dir>     Install directory (default: ${PREFIX:-$HOME/.local/bin})
  --dry-run          Print the resolved source and destination; no network, no writes
  --help             Show this help

The installer detects linux x64/arm64 and darwin arm64, downloads the binary and
SHA256SUMS, verifies SHA-256, and atomically installs <prefix>/glyph-miner (0755).
It never uses sudo. Re-running is idempotent and preserves the config file and
stored Rig ID.

Channel switching:
  install.sh --channel beta

Pinned rollback:
  install.sh --version 0.1.0

Advanced:
  GLYPH_MINER_RELEASES_BASE_URL  Release base URL (default GitHub Releases)
EOF
}

die() {
  printf 'glyph-miner install: %s\n' "$*" >&2
  exit 1
}

have() {
  command -v "$1" >/dev/null 2>&1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --channel)
      [ "$#" -ge 2 ] || die "--channel requires a value"
      CHANNEL="$2"
      shift 2
      ;;
    --channel=*)
      CHANNEL="${1#*=}"
      shift
      ;;
    --version)
      [ "$#" -ge 2 ] || die "--version requires a value"
      VERSION="$2"
      shift 2
      ;;
    --version=*)
      VERSION="${1#*=}"
      shift
      ;;
    --prefix)
      [ "$#" -ge 2 ] || die "--prefix requires a value"
      PREFIX="$2"
      shift 2
      ;;
    --prefix=*)
      PREFIX="${1#*=}"
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      die "unknown argument: $1 (use --help)"
      ;;
  esac
done

case "$CHANNEL" in
  stable|beta|nightly) ;;
  *) die "unsupported channel: $CHANNEL (use stable, beta, or nightly)" ;;
esac

[ -n "$PREFIX" ] || die "--prefix must not be empty"

if [ -n "$VERSION" ]; then
  VERSION="${VERSION#v}"
  case "$VERSION" in
    *[!0-9A-Za-z.+-]*) die "invalid version: $VERSION" ;;
    [0-9]*.[0-9]*.[0-9]*) ;;
    *) die "version must look like 0.1.0 or 0.1.0-beta.1" ;;
  esac
fi

OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS:$ARCH" in
  Linux:x86_64|Linux:amd64) PLATFORM="linux-x64" ;;
  Linux:aarch64|Linux:arm64) PLATFORM="linux-arm64" ;;
  Darwin:arm64|Darwin:aarch64) PLATFORM="darwin-arm64" ;;
  *) die "unsupported platform: $OS/$ARCH (supported: linux x64, linux arm64, darwin arm64)" ;;
esac

ASSET="glyph-miner-$PLATFORM"
if [ -n "$VERSION" ]; then
  RELEASE_URL="$BASE_URL/download/v$VERSION"
  VERSION_LABEL="$VERSION"
else
  case "$CHANNEL" in
    stable) RELEASE_URL="$BASE_URL/latest/download" ;;
    *) RELEASE_URL="$BASE_URL/download/$CHANNEL" ;;
  esac
  VERSION_LABEL="latest $CHANNEL"
fi
BINARY_URL="$RELEASE_URL/$ASSET"
SUMS_URL="$RELEASE_URL/SHA256SUMS"
DESTINATION="$PREFIX/glyph-miner"

if [ "$DRY_RUN" -eq 1 ]; then
  printf 'glyph-miner installer (dry run)\n'
  printf '  platform   %s (%s/%s)\n' "$PLATFORM" "$OS" "$ARCH"
  printf '  channel    %s\n' "$CHANNEL"
  printf '  version    %s\n' "$VERSION_LABEL"
  printf '  source     %s\n' "$BINARY_URL"
  printf '  checksum   %s\n' "$SUMS_URL"
  printf '  install    %s\n' "$DESTINATION"
  printf '  mode       0755\n'
  printf 'nothing downloaded; nothing written\n'
  exit 0
fi

if have curl; then
  download() {
    curl -fsSL --retry 2 --connect-timeout 15 -o "$2" "$1"
  }
elif have wget; then
  download() {
    wget -q -O "$2" "$1"
  }
else
  die "curl or wget is required"
fi

if have sha256sum; then
  sha256_file() {
    sha256sum "$1" | awk '{print $1}'
  }
elif have shasum; then
  sha256_file() {
    shasum -a 256 "$1" | awk '{print $1}'
  }
else
  die "sha256sum or shasum is required"
fi

mkdir -p "$PREFIX" || die "cannot create $PREFIX"
[ -w "$PREFIX" ] || die "$PREFIX is not writable; choose --prefix or fix permissions (no sudo is used)"

TEMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/glyph-miner-install.XXXXXX")" || die "cannot create a temporary directory"
STAGE="$(mktemp "$PREFIX/.glyph-miner.XXXXXX")" || die "cannot create a staging file in $PREFIX"
cleanup() {
  rm -rf "$TEMP_DIR"
  if [ -n "${STAGE:-}" ]; then rm -f "$STAGE"; fi
}
trap cleanup EXIT HUP INT TERM

printf 'fetching %s (%s)\n' "$VERSION_LABEL" "$PLATFORM"
download "$BINARY_URL" "$STAGE" || die "cannot download $BINARY_URL"
download "$SUMS_URL" "$TEMP_DIR/SHA256SUMS" || die "cannot download $SUMS_URL"

EXPECTED="$(awk -v name="$ASSET" '$2 == name { print tolower($1); exit }' "$TEMP_DIR/SHA256SUMS")"
[ -n "$EXPECTED" ] || die "SHA256SUMS does not list $ASSET"
ACTUAL="$(sha256_file "$STAGE" | tr '[:upper:]' '[:lower:]')"
[ "$EXPECTED" = "$ACTUAL" ] || die "SHA-256 mismatch for $ASSET (expected $EXPECTED, got $ACTUAL)"

chmod 0755 "$STAGE"
mv -f "$STAGE" "$DESTINATION"
STAGE=""

printf 'installed glyph-miner %s\n' "$VERSION_LABEL"
printf '  binary %s\n' "$DESTINATION"
printf '  source %s\n' "$BINARY_URL"
printf '  sha256 %s\n' "$ACTUAL"
REPORTED="$("$DESTINATION" --version 2>/dev/null || true)"
if [ -n "$REPORTED" ]; then
  printf '  version %s\n' "$REPORTED"
fi

case ":$PATH:" in
  *":$PREFIX:"*) ;;
  *)
    printf '\n%s is not on PATH. Add it:\n  export PATH="%s:$PATH"\n' "$PREFIX" "$PREFIX"
    ;;
esac
