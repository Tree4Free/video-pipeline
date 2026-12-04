#!/usr/bin/env bash
# Builds the bundled native tools for aarch64-apple-darwin: ffmpeg/ffprobe (LGPL, VideoToolbox,
# dav1d, opus) and SvtAv1EncApp (SVT-AV1-Essential). macOS only.
#
# Output prefix: ${VP_TOOLS_PREFIX:-macos-app/build/tools}
#   bin/{ffmpeg,ffprobe,SvtAv1EncApp}, licenses/*
# Idempotent: skipped when $prefix/.stamp matches the hash of the build inputs
# (this hash is also the CI cache key).
#
# Build-time Homebrew deps only: nasm meson ninja cmake pkg-config.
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

stamp="$(cat "$here/versions.env" "$here/build-tools.sh" "$repo/deploy/macos/build-svtav1-essential.sh" |
  shasum -a 256 | awk '{print $1}')"
if [[ -f "$prefix/.stamp" && "$(cat "$prefix/.stamp")" == "$stamp" ]]; then
  echo "tools up to date ($prefix)"
  exit 0
fi

for tool in nasm meson ninja cmake pkg-config git; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "error: '$tool' not found; run: brew install nasm meson ninja cmake pkg-config" >&2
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
    curl -fsSL "$url" -o "$file"
    echo "error: SHA-256 for $name is UNVERIFIED in versions.env; actual: $(shasum -a 256 "$file" | awk '{print $1}')" >&2
    exit 1
  fi
  curl -fsSL "$url" -o "$file"
  echo "$sha  $file" | shasum -a 256 -c -
  mkdir -p "$work/$name"
  tar -xf "$file" -C "$work/$name" --strip-components=1
}

fetch dav1d "$DAV1D_URL" "$DAV1D_SHA256"
fetch opus "$OPUS_URL" "$OPUS_SHA256"
fetch ffmpeg "$FFMPEG_URL" "$FFMPEG_SHA256"

deps="$prefix/deps"

# dav1d (BSD-2-Clause): AV1 decoding for ffmpeg/ffprobe
meson setup "$work/dav1d-build" "$work/dav1d" --default-library=static --buildtype=release \
  -Denable_tools=false -Denable_tests=false --prefix="$deps" --libdir=lib
ninja -C "$work/dav1d-build" install

# opus (BSD-3-Clause): libopus audio encoder
cmake -S "$work/opus" -B "$work/opus-build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
  -DBUILD_SHARED_LIBS=OFF -DOPUS_BUILD_PROGRAMS=OFF -DOPUS_BUILD_TESTING=OFF \
  -DCMAKE_INSTALL_PREFIX="$deps" -DCMAKE_INSTALL_LIBDIR=lib
cmake --build "$work/opus-build" --target install

# ffmpeg (LGPL-2.1+; no --enable-gpl, no --enable-nonfree). Only our private deps are visible to
# pkg-config and --disable-autodetect keeps everything else (Homebrew, SDL, xz, ...) out.
# --extra-libs=-liconv: with --disable-autodetect, FFmpeg's configure only probes iconv in libc
# (libc_iconv path, see "Funny iconv installations" in FFmpeg 8.0.1 configure) and never tries
# -liconv. On macOS iconv lives in /usr/lib/libiconv.2.dylib (system library, allowed by
# check-linkage.sh), so without the flag mpegts.o/decode.o fail to link with undefined _iconv*.
# iconv is kept for -sub_charenc (non-UTF-8 text subtitles) and non-UTF-8 DVB names in MPEG-TS.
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
    --enable-libdav1d --enable-libopus \
    --disable-ffplay --disable-doc --disable-network \
    --extra-cflags="-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET" \
    --extra-ldflags="-mmacosx-version-min=$MACOSX_DEPLOYMENT_TARGET"
  make -j"$jobs"
  make install
)

# SvtAv1EncApp: reuse the existing script (same repo and version as the Docker image)
PREFIX="$prefix" SVT_AV1_ESSENTIAL_VERSION="$SVT_AV1_ESSENTIAL_VERSION" \
  "$repo/deploy/macos/build-svtav1-essential.sh"

# License texts and source references
lic="$prefix/licenses"
cp "$work/ffmpeg/COPYING.LGPLv2.1" "$lic/FFmpeg-COPYING.LGPLv2.1"
cp "$work/ffmpeg/LICENSE.md" "$lic/FFmpeg-LICENSE.md"
cp "$work/dav1d/COPYING" "$lic/dav1d-COPYING"
cp "$work/opus/COPYING" "$lic/opus-COPYING"
git clone --depth 1 --branch "$SVT_AV1_ESSENTIAL_VERSION" \
  https://github.com/nekotrix/SVT-AV1-Essential.git "$work/svt"
cp "$work/svt/LICENSE.md" "$lic/SVT-AV1-Essential-LICENSE.md"
cp "$work/svt/PATENTS.md" "$lic/SVT-AV1-Essential-PATENTS.md"
{
  echo "Bundled third-party tools (sources for LGPL/BSD components)"
  echo
  echo "FFmpeg $FFMPEG_VERSION  $FFMPEG_URL  sha256=$FFMPEG_SHA256"
  echo "dav1d $DAV1D_VERSION  $DAV1D_URL  sha256=$DAV1D_SHA256"
  echo "opus $OPUS_VERSION  $OPUS_URL  sha256=$OPUS_SHA256"
  echo "SVT-AV1-Essential $SVT_AV1_ESSENTIAL_VERSION  https://github.com/nekotrix/SVT-AV1-Essential"
  echo
  echo "ffmpeg configuration:"
  "$prefix/bin/ffmpeg" -hide_banner -buildconf
} >"$lic/SOURCES.txt"

printf '%s' "$stamp" >"$prefix/.stamp"
echo "tools built in $prefix"
