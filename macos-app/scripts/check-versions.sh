#!/usr/bin/env bash
# Fails if the SVT-AV1-Essential version differs between versions.env, the
# Dockerfile and the macOS build script. Runs on Linux and macOS.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
# shellcheck source=macos-app/scripts/versions.env
source "$here/versions.env"

docker_v="$(sed -n 's/^ARG SVT_AV1_ESSENTIAL_VERSION=//p' "$repo/deploy/docker/rust.Dockerfile")"
# shellcheck disable=SC2016 # literal ${...} in the sed pattern
script_v="$(sed -n 's/^SVT_AV1_ESSENTIAL_VERSION="\${SVT_AV1_ESSENTIAL_VERSION:-\(.*\)}"$/\1/p' "$repo/deploy/macos/build-svtav1-essential.sh")"

status=0
for pair in "rust.Dockerfile:$docker_v" "build-svtav1-essential.sh:$script_v"; do
  name="${pair%%:*}"
  value="${pair#*:}"
  if [[ "$value" != "$SVT_AV1_ESSENTIAL_VERSION" ]]; then
    echo "SVT-AV1-Essential version mismatch: versions.env=$SVT_AV1_ESSENTIAL_VERSION, $name='$value'" >&2
    status=1
  fi
done
for var in FFMPEG_SHA256 DAV1D_SHA256 OPUS_SHA256 PBS_SHA256; do
  if [[ "${!var}" == "UNVERIFIED" ]]; then
    echo "warning: $var is still UNVERIFIED in versions.env" >&2
  fi
done
[[ $status -eq 0 ]] && echo "versions ok ($SVT_AV1_ESSENTIAL_VERSION)"
exit $status
