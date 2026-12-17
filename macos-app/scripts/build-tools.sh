#!/usr/bin/env bash
# Builds ffmpeg and ffprobe for aarch64-apple-darwin (LGPL, VideoToolbox decoding, dav1d for
# AV1), the tools vp-hash-worker uses to decode videos. macOS only.
#
# Output prefix: ${VP_TOOLS_PREFIX:-macos-app/build/tools}
#   bin/{ffmpeg,ffprobe}, licenses/*
# Idempotent: skipped when $prefix/.stamp matches the hash of the build inputs
# (this hash is also the CI cache key).
#
# Build-time Homebrew deps only: nasm meson ninja pkg-config.
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "build-tools.sh runs on macOS only" >&2
  exit 1
fi

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(dirname "$(dirname "$here")")"
# shellcheck source=macos-app/scripts/versions.env
source "$here/versions.env"
export MACOSX_DEPLOYMENT_TARGET

prefix="${VP_TOOLS_PREFIX:-$repo/macos-app/build/tools}"
mkdir -p "$prefix"
prefix="$(cd "$prefix" && pwd)"

stamp="$(cat "$here/versions.env" "$here/build-tools.sh" | shasum -a 256 | awk '{print $1}')"
if [[ -f "$prefix/.stamp" && "$(cat "$prefix/.stamp")" == "$stamp" ]]; then
  echo "tools up to date ($prefix)"
  exit 0
fi

for tool in nasm meson ninja pkg-config; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "error: '$tool' not found; run: brew install nasm meson ninja pkg-config" >&2
    exit 1
  }
done

rm -rf "${prefix:?}/bin" "${prefix:?}/deps" "${prefix:?}/licenses" "${prefix:?}/.stamp"
mkdir -p "$prefix/bin" "$prefix/licenses"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
jobs="$(sysctl -n hw.ncpu)"

fetch() { # fetch <name> <url> <sha256> -> extracts to $work/<name>
  local name="$1" url="$2" sha="$3" file="$work/$1.tarball"
  if [[ "$sha" == "UNVERIFIED" ]]; then
    echo "error: SHA-256 for $name is UNVERIFIED in versions.env" >&2
    exit 1
  fi
  curl -fsSL "$url" -o "$file"
  echo "$sha  $file" | shasum -a 256 -c -
  mkdir -p "$work/$name"
  tar -xf "$file" -C "$work/$name" --strip-components=1
}

fetch dav1d "$DAV1D_URL" "$DAV1D_SHA256"
fetch ffmpeg "$FFMPEG_URL" "$FFMPEG_SHA256"

deps="$prefix/deps"

# dav1d (BSD-2-Clause): AV1 decoding
meson setup "$work/dav1d-build" "$work/dav1d" --default-library=static --buildtype=release \
  -Denable_tools=false -Denable_tests=false --prefix="$deps" --libdir=lib
ninja -C "$work/dav1d-build" install

# ffmpeg (LGPL-2.1+; no --enable-gpl, no --enable-nonfree). Only our private deps are visible to
# pkg-config and --disable-autodetect keeps everything else (Homebrew, SDL, xz, ...) out.
# --extra-libs=-liconv: with --disable-autodetect, configure only probes iconv in libc and never
# tries -liconv; on macOS iconv is the system library /usr/lib/libiconv.2.dylib.
(
  cd "$work/ffmpeg"
  PKG_CONFIG_LIBDIR="$deps/lib/pkgconfig" ./configure \
    --prefix="$prefix" \
    --cc=clang --arch=arm64 \
    --enable-static --disable-shared \
    --pkg-config-flags=--static \
    --disable-autodetect \
    --enable-videotoolbox --enable-audiotoolbox \
    --enable-zlib --enable-bzlib --enable-iconv --extra-libs=-liconv \
    --enable-libdav1d \
    --disable-ffplay --disable-doc --disable-network \
    --extra-cflags="-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET" \
    --extra-ldflags="-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET"
  make -j"$jobs"
  make install
)

lic="$prefix/licenses"
cp "$work/ffmpeg/COPYING.LGPLv2.1" "$lic/FFmpeg-COPYING.LGPLv2.1"
cp "$work/ffmpeg/LICENSE.md" "$lic/FFmpeg-LICENSE.md"
cp "$work/dav1d/COPYING" "$lic/dav1d-COPYING"
{
  echo "Bundled third-party tools (sources for LGPL/BSD components)"
  echo
  echo "FFmpeg $FFMPEG_VERSION  $FFMPEG_URL  sha256=$FFMPEG_SHA256"
  echo "dav1d $DAV1D_VERSION  $DAV1D_URL  sha256=$DAV1D_SHA256"
  echo
  echo "ffmpeg configuration:"
  "$prefix/bin/ffmpeg" -hide_banner -buildconf
} >"$lic/SOURCES.txt"

printf '%s' "$stamp" >"$prefix/.stamp"
echo "tools built in $prefix"
