#!/usr/bin/env bash
# Verifies that the asset names the installers resolve match the release.
#
# Offline (no arguments): checks that install.sh, install.ps1 and the release
# workflow all derive the same asset names from a tag.
#
#   packaging/check-release-assets.sh
#
# Release: pass the tag and either a directory of built assets or the published
# release. Every expected CPU and CUDA asset (CUDA is required when the `cuda`
# Cargo feature exists) must be present, listed in SHA256SUMS with a 64-hex
# hash, and --check-urls additionally proves the raw download resolves.
#
#   packaging/check-release-assets.sh --tag v1.2.3 --assets-dir assets
#   packaging/check-release-assets.sh --tag v1.2.3 --check-urls
#
# Asset names are not re-invented here: they are expanded from the naming line
# in install.sh, which must stay byte-identical (modulo shell/PowerShell
# variable spelling) to install.ps1 and the literal names in release.yml.
#
# Exit status is non-zero on any divergence.

set -euo pipefail

REPO="${GITHUB_REPOSITORY:-glyph-pool/miner}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TAG=""
CUDA="auto"
CHECK_URLS=0
ASSETS_DIR=""
ASSETS_FILE=""
SUMS_FILE=""

usage() {
  cat <<'EOF'
Usage: check-release-assets.sh [options]

Options:
  --tag <tag>          Release tag to verify (v1.2.3, v1.2.3-beta.N, ...).
  --repo <owner/name>  GitHub repository (default: glyph-pool/miner).
  --assets-dir <dir>   Verify built files in <dir> instead of the GitHub API.
                       <dir>/SHA256SUMS is used as the checksum file.
  --assets-file <f>    One asset name per line; optional second tab-separated
                       field is the download URL (enables --check-urls).
  --sums-file <f>      Checksum file to verify (default: release SHA256SUMS).
  --cuda auto|yes|no   Whether CUDA assets must exist (default: auto, from the
                       `cuda` Cargo feature in Cargo.toml).
  --check-urls         HEAD every expected raw download and require HTTP 200.
  -h, --help           Show this help.

With no --tag, only the installer/release.yml naming contract is checked.
EOF
}

fail() {
  printf '::error::check-release-assets: %s\n' "$*" >&2
  exit 1
}

note() {
  printf 'check-release-assets: %s\n' "$*"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --tag) [ "$#" -ge 2 ] || fail "--tag requires a value"; TAG="$2"; shift 2 ;;
    --tag=*) TAG="${1#*=}"; shift ;;
    --repo) [ "$#" -ge 2 ] || fail "--repo requires a value"; REPO="$2"; shift 2 ;;
    --repo=*) REPO="${1#*=}"; shift ;;
    --assets-dir) [ "$#" -ge 2 ] || fail "--assets-dir requires a value"; ASSETS_DIR="$2"; shift 2 ;;
    --assets-dir=*) ASSETS_DIR="${1#*=}"; shift ;;
    --assets-file) [ "$#" -ge 2 ] || fail "--assets-file requires a value"; ASSETS_FILE="$2"; shift 2 ;;
    --assets-file=*) ASSETS_FILE="${1#*=}"; shift ;;
    --sums-file) [ "$#" -ge 2 ] || fail "--sums-file requires a value"; SUMS_FILE="$2"; shift 2 ;;
    --sums-file=*) SUMS_FILE="${1#*=}"; shift ;;
    --cuda) [ "$#" -ge 2 ] || fail "--cuda requires a value"; CUDA="$2"; shift 2 ;;
    --cuda=*) CUDA="${1#*=}"; shift ;;
    --check-urls) CHECK_URLS=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) fail "unknown option '$1' (see --help)" ;;
  esac
done

case "$CUDA" in
  auto|yes|no) ;;
  *) fail "--cuda must be auto, yes or no (got '$CUDA')" ;;
esac

tmp="$(mktemp -d "${TMPDIR:-/tmp}/check-release-assets.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

# --- installer naming contract -------------------------------------------------

install_sh="$ROOT/packaging/install.sh"
install_ps1="$ROOT/packaging/install.ps1"
release_yml="$ROOT/.github/workflows/release.yml"

[ -f "$install_sh" ] || fail "missing $install_sh"
[ -f "$install_ps1" ] || fail "missing $install_ps1"
[ -f "$release_yml" ] || fail "missing $release_yml"

sh_pattern="$(sed -n 's/^[[:space:]]*asset="\(glyph-pool-miner-[^"]*\)"[[:space:]]*$/\1/p' "$install_sh" | head -n 1)"
ps_pattern="$(sed -n 's/^[[:space:]]*\$assetName = "\(glyph-pool-miner-[^"]*\)"[[:space:]]*$/\1/p' "$install_ps1" | head -n 1)"
[ -n "$sh_pattern" ] || fail "cannot find the asset naming line in packaging/install.sh"
[ -n "$ps_pattern" ] || fail "cannot find the asset naming line in packaging/install.ps1"

# PowerShell spells two placeholders differently; everything else must match.
ps_normalized="$(
  printf '%s' "$ps_pattern" |
    sed -e 's/\$Variant/$VARIANT/g' -e 's/\$extension/$ext/g'
)"
[ "$sh_pattern" = "$ps_normalized" ] || fail \
  "install.sh and install.ps1 asset names diverged: '$sh_pattern' vs '$ps_normalized'"

render_name() {
  # $1 tag, $2 platform, $3 variant
  local tag="$1" platform="$2" variant="$3" ext="" name="$sh_pattern"
  [ "$platform" = "windows-x86_64" ] && ext=".exe"
  name="${name//\$tag/$tag}"
  name="${name//\$platform/$platform}"
  name="${name//\$VARIANT/$variant}"
  name="${name//\$ext/$ext}"
  printf '%s\n' "$name"
}

expected_names() {
  # $1 tag, $2 no_cuda (1 to omit CUDA variants)
  local tag="$1" no_cuda="${2:-0}" platform variant
  for platform in linux-x86_64 windows-x86_64; do
    for variant in cpu cuda; do
      if [ "$variant" = "cuda" ] && [ "$no_cuda" = "1" ]; then
        continue
      fi
      render_name "$tag" "$platform" "$variant"
    done
  done
}

compare_sets() {
  # $1 label, $2 expected file, $3 actual file
  local label="$1" expected="$2" actual="$3" missing extra
  missing="$(comm -23 "$expected" "$actual")"
  extra="$(comm -13 "$expected" "$actual")"
  if [ -n "$missing" ] || [ -n "$extra" ]; then
    [ -z "$missing" ] || printf 'missing %s:\n%s\n' "$label" "$missing" >&2
    [ -z "$extra" ] || printf 'unexpected %s:\n%s\n' "$label" "$extra" >&2
    fail "$label diverge from the installer asset naming"
  fi
}

dummy_tag="v0.0.0"
expected_names "$dummy_tag" 0 | sort -u > "$tmp/expected-static"
grep -oE 'asset="glyph-pool-miner-[^"]*"' "$release_yml" |
  sed -e 's/^asset="//' -e 's/"$//' \
      -e "s/\${{ needs.prepare.outputs.tag }}/$dummy_tag/g" |
  sort -u > "$tmp/workflow-static"
[ -s "$tmp/workflow-static" ] || fail "cannot find asset naming lines in .github/workflows/release.yml"
compare_sets "release workflow asset names" "$tmp/expected-static" "$tmp/workflow-static"

if [ -z "$TAG" ]; then
  [ -z "$ASSETS_DIR" ] && [ -z "$ASSETS_FILE" ] && [ -z "$SUMS_FILE" ] || \
    fail "--tag is required with --assets-dir/--assets-file/--sums-file"
  note "installer, PowerShell installer and release workflow name assets consistently"
  exit 0
fi

case "$TAG" in
  v[0-9]*.[0-9]*.[0-9]*) ;;
  *) fail "invalid release tag '$TAG'" ;;
esac
if ! printf '%s\n' "$TAG" | grep -qE '^v[0-9]+\.[0-9]+\.[0-9]+(-(beta\.[0-9]+|nightly\..+))?$'; then
  fail "invalid release tag '$TAG'; expected v1.2.3, v1.2.3-beta.N or v1.2.3-nightly.*"
fi

if [ "$CUDA" = "auto" ]; then
  if grep -qE '^[[:space:]]*cuda[[:space:]]*=' "$ROOT/Cargo.toml"; then
    CUDA=yes
  else
    CUDA=no
  fi
fi
no_cuda=0
[ "$CUDA" = "no" ] && no_cuda=1

expected_names "$TAG" "$no_cuda" | sort -u > "$tmp/expected"

# --- actual names and checksum file -------------------------------------------

if [ -n "$ASSETS_DIR" ] && [ -n "$ASSETS_FILE" ]; then
  fail "use --assets-dir or --assets-file, not both"
fi

if [ -n "$ASSETS_DIR" ]; then
  [ -d "$ASSETS_DIR" ] || fail "asset directory '$ASSETS_DIR' does not exist"
  find "$ASSETS_DIR" -maxdepth 1 -type f -printf '%f\n' | sort -u > "$tmp/actual-all"
  : > "$tmp/urls"
  if [ -z "$SUMS_FILE" ] && [ -f "$ASSETS_DIR/SHA256SUMS" ]; then
    SUMS_FILE="$ASSETS_DIR/SHA256SUMS"
  fi
elif [ -n "$ASSETS_FILE" ]; then
  [ -f "$ASSETS_FILE" ] || fail "asset list '$ASSETS_FILE' does not exist"
  awk -F'\t' 'NF { print $1; if (NF >= 2) print $1 "\t" $2 }' "$ASSETS_FILE" |
    sort -u > "$tmp/assets-tsv"
  cut -f1 "$tmp/assets-tsv" | sort -u > "$tmp/actual-all"
  cut -f1,2 "$tmp/assets-tsv" | grep -F $'\t' > "$tmp/urls" || true
else
  command -v jq >/dev/null 2>&1 || fail "jq is required to read the GitHub API"
  release_json="$tmp/release.json"
  if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
    fetched=0
    for _attempt in 1 2 3 4 5; do
      if gh api "repos/$REPO/releases/tags/$TAG" > "$release_json" 2>"$tmp/gh.err"; then
        fetched=1
        break
      fi
      sleep 3
    done
    if [ "$fetched" -ne 1 ]; then
      cat "$tmp/gh.err" >&2
      fail "cannot read release $TAG from $REPO"
    fi
  else
    # A just-published release can take a moment to appear in the API.
    fetched=0
    for _attempt in 1 2 3 4 5; do
      if curl -fsSL --retry 2 --connect-timeout 15 --max-time 60 \
        -H 'Accept: application/vnd.github+json' \
        -H 'User-Agent: glyph-pool-miner-release-check' \
        "https://api.github.com/repos/$REPO/releases/tags/$TAG" > "$release_json"; then
        fetched=1
        break
      fi
      sleep 3
    done
    [ "$fetched" -eq 1 ] || fail "cannot read release $TAG from $REPO (does the tag exist?)"
  fi
  jq -r '.assets[] | [.name, .browser_download_url] | @tsv' "$release_json" |
    sort -u > "$tmp/assets-tsv"
  cut -f1 "$tmp/assets-tsv" | sort -u > "$tmp/actual-all"
  cut -f1,2 "$tmp/assets-tsv" | grep -F $'\t' > "$tmp/urls" || true
fi

# Only miner executables are compared; unrelated release attachments are fine.
grep -E '^glyph-pool-miner-' "$tmp/actual-all" > "$tmp/actual" || true
compare_sets "release assets" "$tmp/expected" "$tmp/actual"

grep -qx 'SHA256SUMS' "$tmp/actual-all" || fail "release $TAG has no SHA256SUMS asset"

if [ -z "$SUMS_FILE" ]; then
  curl -fsSL --retry 3 --connect-timeout 15 --max-time 60 \
    "https://github.com/$REPO/releases/download/$TAG/SHA256SUMS" > "$tmp/sums" || \
    fail "cannot fetch $TAG/SHA256SUMS"
  SUMS_FILE="$tmp/sums"
fi
[ -f "$SUMS_FILE" ] || fail "checksum file '$SUMS_FILE' does not exist"

# --- checksums -----------------------------------------------------------------

bad=0
while IFS= read -r name; do
  [ -n "$name" ] || continue
  hash="$(awk -v f="$name" '$2 == f || $2 == "*" f { print $1; exit }' "$SUMS_FILE")"
  if [ -z "$hash" ]; then
    printf '::error::check-release-assets: %s has no SHA256SUMS entry\n' "$name" >&2
    bad=1
  elif ! printf '%s\n' "$hash" | grep -qE '^[0-9a-f]{64}$'; then
    printf '::error::check-release-assets: %s has an invalid SHA-256: %s\n' "$name" "$hash" >&2
    bad=1
  fi
done < "$tmp/expected"
[ "$bad" -eq 0 ] || fail "release assets and SHA256SUMS diverge"

# A stale checksum entry for a file that was never uploaded is divergence too.
awk '{ print ($2 ~ /^\*/) ? substr($2, 2) : $2 }' "$SUMS_FILE" |
  grep -E '^glyph-pool-miner-' | sort -u > "$tmp/sums-names" || true
compare_sets "SHA256SUMS entries" "$tmp/expected" "$tmp/sums-names"

# --- raw download availability ---------------------------------------------------

if [ "$CHECK_URLS" -eq 1 ]; then
  [ -s "$tmp/urls" ] || fail "--check-urls needs asset download URLs (API or --assets-file)"
  while IFS=$'\t' read -r name url; do
    [ -n "$name" ] && [ -n "$url" ] || continue
    code=""
    for _attempt in 1 2 3 4 5; do
      code="$(curl -sSL -o /dev/null -w '%{http_code}' --retry 2 --connect-timeout 15 --max-time 60 "$url" || true)"
      [ "$code" = "200" ] && break
      sleep 3
    done
    if [ "$code" != "200" ]; then
      fail "$name is not downloadable: HTTP ${code:-error} from $url"
    fi
    note "downloadable: $name"
  done < "$tmp/urls"
fi

note "release $TAG has every expected asset (CUDA: $CUDA) with matching checksums"
