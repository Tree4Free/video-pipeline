#!/usr/bin/env bash
# Builds SvtAv1EncApp (SVT-AV1-Essential) natively on macOS (Apple Silicon).
# Usage: PREFIX=/opt/vp ./build-svtav1-essential.sh
# Optional: SVT_AV1_ESSENTIAL_LICENSE_DIR=<dir> copies LICENSE.md/PATENTS.md of the verified checkout there.
set -euo pipefail

# Keep in sync with deploy/docker/rust.Dockerfile (same source and version).
SVT_AV1_ESSENTIAL_REPO="${SVT_AV1_ESSENTIAL_REPO:-https://github.com/nekotrix/SVT-AV1-Essential.git}"
SVT_AV1_ESSENTIAL_VERSION="${SVT_AV1_ESSENTIAL_VERSION:-v4.3.1-Essential}"
SVT_AV1_ESSENTIAL_COMMIT="${SVT_AV1_ESSENTIAL_COMMIT:-9f7ebdc5ffbe3c135b223dd618d5155b43427703}"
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
# A tag can be moved; the commit cannot. Abort before building anything if they differ.
actual="$(git -C "$work/svt" rev-parse 'HEAD^{commit}')"
if [[ "$actual" != "$SVT_AV1_ESSENTIAL_COMMIT" ]]; then
  echo "error: $SVT_AV1_ESSENTIAL_VERSION resolves to $actual, expected pinned commit $SVT_AV1_ESSENTIAL_COMMIT" >&2
  exit 1
fi
if [[ -n "${SVT_AV1_ESSENTIAL_LICENSE_DIR:-}" ]]; then
  mkdir -p "$SVT_AV1_ESSENTIAL_LICENSE_DIR"
  cp "$work/svt/LICENSE.md" "$SVT_AV1_ESSENTIAL_LICENSE_DIR/SVT-AV1-Essential-LICENSE.md"
  cp "$work/svt/PATENTS.md" "$SVT_AV1_ESSENTIAL_LICENSE_DIR/SVT-AV1-Essential-PATENTS.md"
fi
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
