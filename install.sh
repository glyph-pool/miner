#!/bin/sh
# Glyph Pool miner installer.
# Downloads a checksum-verified Bun binary and the matching native scorer
# library from GitHub Releases without requiring root. Installs both beside
# each other, keeps the previous pair for rollback, and never invokes sudo.
set -eu

CHANNEL="stable"
VERSION=""
PREFIX="${PREFIX:-}"
PREFIX_SET=0
DRY_RUN=0
ROLLBACK=0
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
  --dry-run          Print resolved sources, destinations, and cache; no network/writes
  --rollback         Restore the binary and scorer library from the previous install
  --no-sudo          Accepted for clarity; the installer never uses sudo
  --help             Show this help

Supported platforms: Linux x86_64, Linux aarch64, macOS arm64.

The installer downloads the miner binary and the matching scorer library, verifies
both SHA-256 values against SHA256SUMS, and stages both beside the destination:
  <prefix>/glyph-miner
  <prefix>/libglyph_scorer.so   (Linux)
  <prefix>/libglyph_scorer.dylib (macOS)
Each file is replaced by an atomic rename in the install directory; the previous
pair is kept as <file>.rollback for explicit rollback. Re-running is idempotent
and preserves config.toml and the stored Rig ID.

Channel switching:
  install.sh --channel beta

Pinned rollback:
  install.sh --version 0.1.0
  install.sh --rollback

Advanced:
  GLYPH_MINER_RELEASES_BASE_URL  Release base URL (default GitHub Releases)
  GLYPH_SCORER_LIB               Runtime-only library override (not used by install)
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
      PREFIX_SET=1
      shift 2
      ;;
    --prefix=*)
      PREFIX="${1#*=}"
      PREFIX_SET=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --rollback)
      ROLLBACK=1
      shift
      ;;
    --no-sudo)
      # Documented no-op: this installer never calls sudo.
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

while [ "${BASE_URL%/}" != "$BASE_URL" ]; do
  BASE_URL="${BASE_URL%/}"
done
[ -n "$BASE_URL" ] || die "GLYPH_MINER_RELEASES_BASE_URL must not be empty"

if [ "$PREFIX_SET" -eq 1 ] && [ -z "$PREFIX" ]; then
  die "--prefix must not be empty"
fi
if [ -z "$PREFIX" ]; then
  [ -n "${HOME:-}" ] || die "HOME is not set; pass --prefix"
  PREFIX="$HOME/.local/bin"
fi

if [ -n "$VERSION" ]; then
  VERSION="${VERSION#v}"
  case "$VERSION" in
    *[!0-9A-Za-z.+-]*) die "invalid version: $VERSION" ;;
  esac
  printf '%s\n' "$VERSION" | grep -Eq \
    '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-((0|[1-9][0-9]*|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*)(\.(0|[1-9][0-9]*|[0-9A-Za-z-]*[A-Za-z-][0-9A-Za-z-]*))*))?(\+([0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*))?$' \
    || die "version must be a semantic version like 0.1.0 or 0.1.0-beta.1: $VERSION"
fi

OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS:$ARCH" in
  Linux:x86_64|Linux:amd64)
    PLATFORM="linux-x64"
    LIB_EXT="so"
    ;;
  Linux:aarch64|Linux:arm64)
    PLATFORM="linux-arm64"
    LIB_EXT="so"
    ;;
  Darwin:arm64|Darwin:aarch64)
    PLATFORM="darwin-arm64"
    LIB_EXT="dylib"
    ;;
  Darwin:x86_64|Darwin:amd64)
    die "unsupported platform: macOS x86_64 (the miner publishes darwin-arm64 only; the scorer has a darwin-x64 library for future targets)"
    ;;
  *)
    die "unsupported platform: $OS/$ARCH (supported: linux x86_64, linux aarch64, macOS arm64)"
    ;;
esac

BINARY_ASSET="glyph-miner-$PLATFORM"
LIBRARY_ASSET="libglyph_scorer-$PLATFORM.$LIB_EXT"
LIBRARY_LOCAL="libglyph_scorer.$LIB_EXT"
DESTINATION="$PREFIX/glyph-miner"
LIBRARY_DESTINATION="$PREFIX/$LIBRARY_LOCAL"
BINARY_ROLLBACK="$DESTINATION.rollback"
LIBRARY_ROLLBACK="$LIBRARY_DESTINATION.rollback"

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
BINARY_URL="$RELEASE_URL/$BINARY_ASSET"
LIBRARY_URL="$RELEASE_URL/$LIBRARY_ASSET"
SUMS_URL="$RELEASE_URL/SHA256SUMS"

if [ -n "${XDG_CACHE_HOME:-}" ] && [ "${XDG_CACHE_HOME#/}" != "$XDG_CACHE_HOME" ]; then
  CACHE_ROOT="$XDG_CACHE_HOME"
elif [ -n "${HOME:-}" ]; then
  CACHE_ROOT="$HOME/.cache"
else
  CACHE_ROOT=""
fi
if [ -n "$CACHE_ROOT" ]; then
  CACHE_LIBRARY="$CACHE_ROOT/glyph-pool/scorer/$LIBRARY_LOCAL"
else
  CACHE_LIBRARY="(HOME is not set)"
fi

if [ "$ROLLBACK" -eq 1 ]; then
  if [ "$DRY_RUN" -eq 1 ]; then
    printf 'glyph-miner installer rollback (dry run)\n'
    printf '  binary     %s -> %s\n' "$BINARY_ROLLBACK" "$DESTINATION"
    printf '  library    %s -> %s\n' "$LIBRARY_ROLLBACK" "$LIBRARY_DESTINATION"
    printf 'nothing restored; no network used\n'
    exit 0
  fi
  [ -f "$BINARY_ROLLBACK" ] || die "no rollback binary at $BINARY_ROLLBACK; use --version to reinstall a pinned release"
  [ -f "$LIBRARY_ROLLBACK" ] || die "no rollback scorer library at $LIBRARY_ROLLBACK; refusing to restore a mismatched pair"
  [ -w "$PREFIX" ] || die "$PREFIX is not writable; choose --prefix or fix permissions (no sudo is used)"
  mv -f "$BINARY_ROLLBACK" "$DESTINATION" || die "cannot restore $DESTINATION"
  mv -f "$LIBRARY_ROLLBACK" "$LIBRARY_DESTINATION" || die "cannot restore $LIBRARY_DESTINATION"
  printf 'rolled back glyph-miner\n'
  printf '  binary  %s\n' "$DESTINATION"
  printf '  library %s\n' "$LIBRARY_DESTINATION"
  exit 0
fi

if [ "$DRY_RUN" -eq 1 ]; then
  printf 'glyph-miner installer (dry run)\n'
  printf '  platform   %s (%s/%s)\n' "$PLATFORM" "$OS" "$ARCH"
  printf '  channel    %s\n' "$CHANNEL"
  printf '  version    %s\n' "$VERSION_LABEL"
  printf '  binary     %s\n' "$BINARY_URL"
  printf '  library    %s\n' "$LIBRARY_URL"
  printf '  checksum   %s\n' "$SUMS_URL"
  printf '  install    %s\n' "$DESTINATION"
  printf '  install    %s\n' "$LIBRARY_DESTINATION"
  printf '  mode       0755 (binary), 0755 (library); existing modes preserved on update\n'
  printf '  rollback   %s, %s\n' "$BINARY_ROLLBACK" "$LIBRARY_ROLLBACK"
  printf '  cache      %s\n' "$CACHE_LIBRARY"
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

file_mode() {
  if stat -c '%a' "$1" >/dev/null 2>&1; then
    stat -c '%a' "$1"
  else
    stat -f '%Lp' "$1"
  fi
}

mkdir -p "$PREFIX" || die "cannot create $PREFIX"
[ -w "$PREFIX" ] || die "$PREFIX is not writable; choose --prefix or fix permissions (no sudo is used)"

TEMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/glyph-miner-install.XXXXXX")" || die "cannot create a temporary directory"
BINARY_STAGE="$(mktemp "$PREFIX/.glyph-miner.XXXXXX")" || die "cannot create a staging file in $PREFIX"
LIBRARY_STAGE="$(mktemp "$PREFIX/.glyph-scorer.XXXXXX")" || die "cannot create a library staging file in $PREFIX"
cleanup() {
  rm -rf "$TEMP_DIR"
  if [ -n "${BINARY_STAGE:-}" ]; then rm -f "$BINARY_STAGE"; fi
  if [ -n "${LIBRARY_STAGE:-}" ]; then rm -f "$LIBRARY_STAGE"; fi
  return 0
}
trap cleanup EXIT HUP INT TERM

BINARY_MODE=0755
LIBRARY_MODE=0755
if [ -f "$DESTINATION" ]; then
  BINARY_MODE="$(file_mode "$DESTINATION")"
fi
if [ -f "$LIBRARY_DESTINATION" ]; then
  LIBRARY_MODE="$(file_mode "$LIBRARY_DESTINATION")"
fi

printf 'fetching %s (%s)\n' "$VERSION_LABEL" "$PLATFORM"
download "$BINARY_URL" "$BINARY_STAGE" || die "cannot download $BINARY_URL"
download "$LIBRARY_URL" "$LIBRARY_STAGE" || die "cannot download $LIBRARY_URL"
download "$SUMS_URL" "$TEMP_DIR/SHA256SUMS" || die "cannot download $SUMS_URL"

verify_staged() {
  name="$1"
  path="$2"
  expected="$(awk -v name="$name" '$2 == name { print tolower($1); exit }' "$TEMP_DIR/SHA256SUMS")"
  [ -n "$expected" ] || die "SHA256SUMS does not list $name"
  actual="$(sha256_file "$path" | tr '[:upper:]' '[:lower:]')"
  [ "$expected" = "$actual" ] || die "SHA-256 mismatch for $name (expected $expected, got $actual)"
  printf '%s' "$actual"
}

BINARY_SHA="$(verify_staged "$BINARY_ASSET" "$BINARY_STAGE")"
LIBRARY_SHA="$(verify_staged "$LIBRARY_ASSET" "$LIBRARY_STAGE")"
chmod "$BINARY_MODE" "$BINARY_STAGE"
chmod "$LIBRARY_MODE" "$LIBRARY_STAGE"

# Keep the previous pair for explicit rollback. Copies, not renames, so a
# failure below still has the installed files in place until the final rename.
if [ -f "$DESTINATION" ]; then
  cp -p "$DESTINATION" "$BINARY_ROLLBACK" || die "cannot back up $DESTINATION"
fi
if [ -f "$LIBRARY_DESTINATION" ]; then
  cp -p "$LIBRARY_DESTINATION" "$LIBRARY_ROLLBACK" || die "cannot back up $LIBRARY_DESTINATION"
fi

if ! mv -f "$BINARY_STAGE" "$DESTINATION"; then
  die "cannot install $DESTINATION"
fi
BINARY_STAGE=""
if ! mv -f "$LIBRARY_STAGE" "$LIBRARY_DESTINATION"; then
  if [ -f "$BINARY_ROLLBACK" ]; then
    cp -p "$BINARY_ROLLBACK" "$DESTINATION" || true
  fi
  die "cannot install $LIBRARY_DESTINATION; restored the previous binary"
fi
LIBRARY_STAGE=""

REPORTED="$("$DESTINATION" --version 2>/dev/null || true)"
if [ -n "$VERSION" ] && [ "$REPORTED" != "glyph-miner $VERSION" ]; then
  if [ -f "$BINARY_ROLLBACK" ]; then
    cp -p "$BINARY_ROLLBACK" "$DESTINATION" || true
  else
    rm -f "$DESTINATION"
  fi
  if [ -f "$LIBRARY_ROLLBACK" ]; then
    cp -p "$LIBRARY_ROLLBACK" "$LIBRARY_DESTINATION" || true
  else
    rm -f "$LIBRARY_DESTINATION"
  fi
  if [ -f "$BINARY_ROLLBACK" ] || [ -f "$LIBRARY_ROLLBACK" ]; then
    outcome="previous install restored"
  else
    outcome="removed the failed install"
  fi
  die "installed binary reported '${REPORTED:-nothing}' (expected glyph-miner $VERSION); $outcome"
fi

printf 'installed glyph-miner %s\n' "$VERSION_LABEL"
printf '  binary  %s (mode %s)\n' "$DESTINATION" "$BINARY_MODE"
printf '  library %s (mode %s)\n' "$LIBRARY_DESTINATION" "$LIBRARY_MODE"
printf '  sha256  %s\n' "$BINARY_SHA"
printf '  sha256  %s\n' "$LIBRARY_SHA"
printf '  source  %s\n' "$RELEASE_URL"
printf '  cache   %s\n' "$CACHE_LIBRARY"
if [ -n "$REPORTED" ]; then
  printf '  version %s\n' "$REPORTED"
elif [ -z "$VERSION" ]; then
  printf '  warning installed binary did not report a version\n'
fi

case ":$PATH:" in
  *":$PREFIX:"*) ;;
  *)
    printf '\n%s is not on PATH. Add it:\n  export PATH="%s:$PATH"\n' "$PREFIX" "$PREFIX"
    ;;
esac
