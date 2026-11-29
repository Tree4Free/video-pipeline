#!/usr/bin/env bash
# Builds SvtAv1EncApp (SVT-AV1-Essential) natively on macOS (Apple Silicon).
# Usage: PREFIX=/opt/vp ./build-svtav1-essential.sh
set -euo pipefail

# Keep in sync with deploy/docker/rust.Dockerfile (same source and version).
SVT_AV1_ESSENTIAL_REPO="${SVT_AV1_ESSENTIAL_REPO:-https://github.com/nekotrix/SVT-AV1-Essential.git}"
SVT_AV1_ESSENTIAL_VERSION="${SVT_AV1_ESSENTIAL_VERSION:-v4.3.1-Essential}"
PREFIX="${PREFIX:-/opt/vp}"

for tool in brew git cmake ninja nasm; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: '$tool' not found; run: brew install cmake ninja nasm git" >&2
    exit 1
  fi
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

git clone --depth 1 --branch "$SVT_AV1_ESSENTIAL_VERSION" "$SVT_AV1_ESSENTIAL_REPO" "$work/svt"
cmake -S "$work/svt" -B "$work/out" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DBUILD_SHARED_LIBS=OFF \
  -DBUILD_TESTING=OFF \
  -DBUILD_TOOLS=OFF \
  -DREPRODUCIBLE_BUILDS=ON
cmake --build "$work/out" --target SvtAv1EncApp

mkdir -p "$PREFIX/bin"
install -m 0755 "$work/svt/Bin/Release/SvtAv1EncApp" "$PREFIX/bin/SvtAv1EncApp"
"$PREFIX/bin/SvtAv1EncApp" --version
echo "installed: $PREFIX/bin/SvtAv1EncApp ($SVT_AV1_ESSENTIAL_VERSION)"
