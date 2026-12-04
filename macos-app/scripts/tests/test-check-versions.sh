#!/usr/bin/env bash
# Tests check-versions.sh against a fixture repo layout. Linux and macOS.
set -euo pipefail
# A bash that stops silently (e.g. on a bash 4 construct under 3.2) must fail, not pass.
finished=0
rc=0
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tool="$here/../check-versions.sh"
fail=0

root="$(mktemp -d)"
trap 'rc=$?; rm -rf "$root"; if [[ $finished != 1 ]]; then echo "FAIL: test aborted early" >&2; exit 1; fi; exit $rc' EXIT
mkdir -p "$root/deploy/docker" "$root/deploy/macos" "$root/macos-app/scripts"
echo 'ARG SVT_AV1_ESSENTIAL_VERSION=v1.2.3-Essential' >"$root/deploy/docker/rust.Dockerfile"
# shellcheck disable=SC2016 # literal ${...} is the expected file content
echo 'SVT_AV1_ESSENTIAL_VERSION="${SVT_AV1_ESSENTIAL_VERSION:-v1.2.3-Essential}"' >"$root/deploy/macos/build-svtav1-essential.sh"
cp "$tool" "$root/macos-app/scripts/check-versions.sh"

good=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef

# write_env <ffmpeg_sha> [svt_version]
write_env() {
  cat >"$root/macos-app/scripts/versions.env" <<ENV
FFMPEG_SHA256=$1
DAV1D_SHA256=$good
OPUS_SHA256=$good
PBS_SHA256=$good
SVT_AV1_ESSENTIAL_VERSION=${2:-v1.2.3-Essential}
ENV
}

# expect <pass|fail> <name> <ffmpeg_sha> [svt_version]
expect() {
  local want="$1" name="$2" got
  shift 2
  write_env "$@"
  if VP_REPO_ROOT="$root" "$root/macos-app/scripts/check-versions.sh" >/dev/null 2>&1; then got=pass; else got=fail; fi
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: $name expected $want, got $got" >&2
    fail=1
  else
    echo "ok: $name ($want)"
  fi
}

expect pass valid "$good"
expect fail unverified UNVERIFIED
expect fail too-short "${good:0:63}"
expect fail too-long "${good}0"
expect fail uppercase "$(printf '%s' "$good" | tr '[:lower:]' '[:upper:]')"
expect fail empty ""
expect fail svt-mismatch "$good" v9.9.9-Essential

finished=1
exit $fail
