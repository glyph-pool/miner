#!/bin/sh
# Fetch the OpenTUI native archive that the `opentui` crate links against.
#
# OpenTUI's Rust crates do not build the native library; they read
# OPENTUI_LIB_DIR. `.cargo/config.toml` points that variable at
# target/opentui-native, and this script fills the directory with the pinned
# archive for the requested platform. Linux and Windows x64 only, matching the
# release matrix. Re-running is a no-op unless the pin or archive changes.
set -eu

VERSION="0.9.17"
BASE_URL="https://github.com/anomalyco/opentui/releases/download/v${VERSION}"
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
DEST="${OPENTUI_LIB_DIR:-$ROOT/target/opentui-native}"
PLATFORM=""
FORCE=0

usage() {
  cat <<'EOF'
Usage: scripts/fetch-opentui.sh [options]

Options:
  --platform <name>   linux-x64 | windows-x64 (default: host)
  --dest <dir>        Extract directory (default: target/opentui-native)
  --force             Re-extract even when the pinned archive is present
  --help              Show this help

Environment:
  OPENTUI_LIB_DIR     Overrides --dest and the default directory
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --platform)
      [ "$#" -ge 2 ] || { echo "fetch-opentui: --platform requires a value" >&2; exit 2; }
      PLATFORM="$2"
      shift 2
      ;;
    --platform=*)
      PLATFORM="${1#*=}"
      shift
      ;;
    --dest)
      [ "$#" -ge 2 ] || { echo "fetch-opentui: --dest requires a value" >&2; exit 2; }
      DEST="$2"
      shift 2
      ;;
    --dest=*)
      DEST="${1#*=}"
      shift
      ;;
    --force)
      FORCE=1
      shift
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      echo "fetch-opentui: unknown argument: $1 (use --help)" >&2
      exit 2
      ;;
  esac
done

if [ -z "$PLATFORM" ]; then
  os=$(uname -s 2>/dev/null || echo unknown)
  arch=$(uname -m 2>/dev/null || echo unknown)
  case "$os/$arch" in
    Linux/x86_64|Linux/amd64)
      PLATFORM="linux-x64"
      ;;
    MINGW*_NT-*/x86_64|MSYS_NT-*/x86_64|CYGWIN_NT-*/x86_64|Windows_NT/x86_64|Windows_NT/amd64)
      PLATFORM="windows-x64"
      ;;
    *)
      echo "fetch-opentui: unsupported host $os/$arch; pass --platform linux-x64 or --platform windows-x64" >&2
      exit 1
      ;;
  esac
fi

case "$PLATFORM" in
  linux-x64)
    ARCHIVE="opentui-native-v${VERSION}-linux-x64.zip"
    SHA256="1b0b60821192abe843acba8559d453c62ddfbdf11680c2cbdf6d34290039fb19"
    REQUIRED="opentui.h libopentui.a"
    ;;
  windows-x64)
    ARCHIVE="opentui-native-v${VERSION}-windows-x64.zip"
    SHA256="b8a641e9bcaba07156b724cb4ab78e4e5554a3bb1b020ec9fa0fd382b42c1426"
    REQUIRED="opentui.h opentui-static.lib"
    ;;
  *)
    echo "fetch-opentui: unsupported platform $PLATFORM (supported: linux-x64, windows-x64)" >&2
    exit 1
    ;;
esac

ARCHIVE_URL="$BASE_URL/$ARCHIVE"

if [ "$FORCE" -eq 0 ] && [ -f "$DEST/.opentui-version" ] &&
  [ "$(cat "$DEST/.opentui-version" 2>/dev/null || true)" = "$VERSION" ]; then
  complete=1
  for file in $REQUIRED; do
    [ -f "$DEST/$file" ] || complete=0
  done
  if [ "$complete" -eq 1 ]; then
    echo "OpenTUI $VERSION ($PLATFORM) already extracted at $DEST"
    exit 0
  fi
fi

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d ' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d ' ' -f1
  else
    echo "fetch-opentui: no sha256sum or shasum on PATH" >&2
    exit 1
  fi
}

fetch() {
  url="$1"
  out="$2"
  if command -v curl >/dev/null 2>&1; then
    curl --fail --silent --show-error --location --retry 3 --output "$out" "$url"
  elif command -v wget >/dev/null 2>&1; then
    wget --quiet --tries=3 --output-document="$out" "$url"
  else
    echo "fetch-opentui: no curl or wget on PATH" >&2
    exit 1
  fi
}

extract() {
  archive="$1"
  dir="$2"
  if command -v unzip >/dev/null 2>&1; then
    unzip -q "$archive" -d "$dir"
  elif command -v tar >/dev/null 2>&1 && tar -xf "$archive" -C "$dir" >/dev/null 2>&1; then
    # bsdtar (Windows runners) reads zip archives; GNU tar does not, so the
    # check above proves it worked.
    :
  elif command -v powershell.exe >/dev/null 2>&1; then
    # Git Bash on Windows has neither unzip nor a zip-capable tar in some
    # runner images; PowerShell is always present there.
    archive_win=$(cygpath -w "$archive" 2>/dev/null || printf '%s' "$archive")
    dir_win=$(cygpath -w "$dir" 2>/dev/null || printf '%s' "$dir")
    powershell.exe -NoProfile -NonInteractive -Command \
      "Expand-Archive -LiteralPath '$archive_win' -DestinationPath '$dir_win' -Force"
  else
    echo "fetch-opentui: need unzip, or a tar that reads zip archives, to extract $archive" >&2
    exit 1
  fi
}

tmp=$(mktemp -d "${TMPDIR:-/tmp}/glyph-opentui.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

archive="$tmp/$ARCHIVE"
echo "Downloading $ARCHIVE"
fetch "$ARCHIVE_URL" "$archive"

actual=$(sha256_file "$archive")
if [ "$actual" != "$SHA256" ]; then
  echo "fetch-opentui: SHA-256 mismatch for $ARCHIVE" >&2
  echo "  expected $SHA256" >&2
  echo "  actual   $actual" >&2
  exit 1
fi

mkdir "$tmp/extract"
extract "$archive" "$tmp/extract"
for file in $REQUIRED; do
  if [ ! -s "$tmp/extract/$file" ]; then
    echo "fetch-opentui: archive is missing $file" >&2
    exit 1
  fi
done
printf '%s\n' "$VERSION" > "$tmp/extract/.opentui-version"

# Replace the directory wholesale so switching platforms never leaves a
# static archive from the other target behind.
mkdir -p "$(dirname -- "$DEST")"
rm -rf "$DEST"
mv "$tmp/extract" "$DEST"

echo "Extracted OpenTUI $VERSION ($PLATFORM) to $DEST"
