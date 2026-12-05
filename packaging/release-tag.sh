#!/usr/bin/env bash
# Computes and (for workflow_dispatch) pushes the next release tag.
#
# Inputs:
#   EVENT_NAME       workflow_dispatch or push
#   INPUT_BUMP       patch|minor|major (dispatch only)
#   INPUT_CHANNEL    stable|beta|nightly (dispatch only)
#   RUN_NUMBER       GitHub run number (nightly uniqueness)
#   RUN_ATTEMPT      GitHub run attempt (nightly re-run uniqueness)
#   REF_NAME         existing tag for a tag push
#   GITHUB_OUTPUT    optional key=value output file
#
# Outputs (stdout and GITHUB_OUTPUT):
#   tag, version, channel, prerelease
#
# A tag pushed here uses GITHUB_TOKEN in CI, which does not trigger another
# workflow run, so the release workflow is not recursive.

set -euo pipefail

EVENT_NAME="${EVENT_NAME:-push}"
INPUT_BUMP="${INPUT_BUMP:-patch}"
INPUT_CHANNEL="${INPUT_CHANNEL:-stable}"
RUN_NUMBER="${RUN_NUMBER:-0}"
RUN_ATTEMPT="${RUN_ATTEMPT:-1}"
REF_NAME="${REF_NAME:-}"

emit() {
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    printf '%s=%s\n' "$1" "$2" >> "$GITHUB_OUTPUT"
  fi
  printf '%s=%s\n' "$1" "$2"
}

fail() {
  printf '::error::%s\n' "$*" >&2
  exit 1
}

latest_stable() {
  git tag -l 'v*' | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -1 || true
}

latest_prerelease_base() {
  # v<X.Y.Z>-<channel>.* -> X.Y.Z, newest by version sort
  git tag -l "v*-$1.*" \
    | sed -nE "s/^v([0-9]+\.[0-9]+\.[0-9]+)-$1\..*/\1/p" \
    | sort -V | tail -1 || true
}

tag_exists() {
  git rev-parse -q --verify "refs/tags/$1" >/dev/null 2>&1
}

validate_tag() {
  [[ "$1" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-(beta\.[0-9]+|nightly\..+))?$ ]] \
    || fail "invalid release tag '$1'; expected v1.2.3, v1.2.3-beta.N or v1.2.3-nightly.*"
}

derive_channel() {
  case "$1" in
    *-beta.*) printf 'beta\n' ;;
    *-nightly.*) printf 'nightly\n' ;;
    *) printf 'stable\n' ;;
  esac
}

if [[ "$EVENT_NAME" == "workflow_dispatch" ]]; then
  case "$INPUT_BUMP" in
    patch|minor|major) ;;
    *) fail "invalid bump '$INPUT_BUMP'" ;;
  esac
  case "$INPUT_CHANNEL" in
    stable|beta|nightly) ;;
    *) fail "invalid channel '$INPUT_CHANNEL'" ;;
  esac

  base_tag="$(latest_stable)"
  [[ -n "$base_tag" ]] || base_tag="v0.0.0"
  IFS=. read -r major minor patch <<< "${base_tag#v}"
  case "$INPUT_BUMP" in
    major) major=$((major + 1)); minor=0; patch=0 ;;
    minor) minor=$((minor + 1)); patch=0 ;;
    patch) patch=$((patch + 1)) ;;
  esac
  base="$major.$minor.$patch"

  # Never publish a prerelease below an existing prerelease of the same
  # channel (for example a beta cut from an already-bumped base).
  if [[ "$INPUT_CHANNEL" != "stable" ]]; then
    prerelease_base="$(latest_prerelease_base "$INPUT_CHANNEL")"
    if [[ "$INPUT_CHANNEL" == "nightly" ]]; then
      beta_base="$(latest_prerelease_base beta)"
      if [[ -n "$beta_base" ]] \
         && [[ "$(printf '%s\n%s\n' "$prerelease_base" "$beta_base" | sort -V | tail -1)" == "$beta_base" ]]; then
        prerelease_base="$beta_base"
      fi
    fi
    if [[ -n "$prerelease_base" ]] \
       && [[ "$(printf '%s\n%s\n' "$base" "$prerelease_base" | sort -V | tail -1)" == "$prerelease_base" ]]; then
      base="$prerelease_base"
      IFS=. read -r major minor patch <<< "$base"
    fi
  fi

  case "$INPUT_CHANNEL" in
    stable)
      tag="v$base"
      while tag_exists "$tag"; do
        patch=$((patch + 1))
        tag="v$major.$minor.$patch"
      done
      ;;
    beta)
      last="$(git tag -l "v$base-beta.*" \
        | sed -nE 's/^.*-beta\.([0-9]+)$/\1/p' \
        | sort -n | tail -1 || true)"
      number="${last:-0}"
      tag="v$base-beta.$((number + 1))"
      while tag_exists "$tag"; do
        number=$((number + 1))
        tag="v$base-beta.$number"
      done
      ;;
    nightly)
      stamp="$(date -u +%Y%m%d)"
      tag="v$base-nightly.$stamp.$RUN_NUMBER"
      if tag_exists "$tag"; then
        tag="$tag.$RUN_ATTEMPT"
      fi
      suffix=1
      while tag_exists "$tag"; do
        tag="v$base-nightly.$stamp.$RUN_NUMBER.$RUN_ATTEMPT.$suffix"
        suffix=$((suffix + 1))
      done
      ;;
  esac

  validate_tag "$tag"
  git config user.name "github-actions[bot]"
  git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
  git tag -a "$tag" -m "Glyph Pool miner $tag"
  git push origin "refs/tags/$tag"
  printf 'created and pushed %s\n' "$tag"
else
  tag="$REF_NAME"
  validate_tag "$tag"
  tag_exists "$tag" || fail "tag $tag does not exist"
fi

version="${tag#v}"
channel="$(derive_channel "$tag")"
case "$channel" in
  stable) prerelease=false ;;
  *) prerelease=true ;;
esac

emit tag "$tag"
emit version "$version"
emit channel "$channel"
emit prerelease "$prerelease"
