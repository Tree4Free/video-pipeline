#!/usr/bin/env bash
# Builds VideoPipeline.app (arm64), signs it ad hoc and zips it. macOS only.
#
# Output: macos-app/build/VideoPipeline.app and macos-app/build/VideoPipeline-macos-arm64.zip
# Extension point: bundled tools (vp-encoder, ffmpeg, python, ...) must be copied into
# Contents/Resources BEFORE the signing step below.
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "build-app.sh runs on macOS only" >&2
  exit 1
fi

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
pkg="$(dirname "$here")"
repo="$(dirname "$pkg")"
build="$pkg/build"
app="$build/VideoPipeline.app"
zip="$build/VideoPipeline-macos-arm64.zip"

version="$(awk -F'"' '/^\[workspace.package\]/{f=1} f && /^version[[:space:]]*=/{print $2; exit}' "$repo/Cargo.toml")"
build_no="${GITHUB_RUN_NUMBER:-$(git -C "$repo" rev-list --count HEAD)}"

swift build --package-path "$pkg" -c release --arch arm64 --product VideoPipeline
bin_dir="$(swift build --package-path "$pkg" -c release --arch arm64 --show-bin-path)"

rm -rf "$app" "$zip"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin_dir/VideoPipeline" "$app/Contents/MacOS/VideoPipeline"
sed -e "s/@VERSION@/$version/" -e "s/@BUILD@/$build_no/" \
  "$pkg/Resources/Info.plist" >"$app/Contents/Info.plist"

plutil -lint "$app/Contents/Info.plist"
ui_element="$(/usr/libexec/PlistBuddy -c 'Print :LSUIElement' "$app/Contents/Info.plist")"
if [[ "$ui_element" != "true" ]]; then
  echo "LSUIElement must be true, got: $ui_element" >&2
  exit 1
fi

codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict --verbose=2 "$app"

ditto -c -k --keepParent "$app" "$zip"
echo "Built $zip"
