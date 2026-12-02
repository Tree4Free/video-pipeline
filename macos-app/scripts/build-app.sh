#!/usr/bin/env bash
# Builds VideoPipeline.app (arm64), signs it ad hoc and zips it. macOS only.
#
# Output: macos-app/build/VideoPipeline.app and macos-app/build/VideoPipeline-macos-arm64.zip
# Bundles vp-encoder, SvtAv1EncApp, ffmpeg and ffprobe into Contents/Resources/bin (plus license
# texts in Contents/Resources/licenses). Further components (python, ...) must be copied into
# Contents/Resources BEFORE the signing step below.
#
# Env: VP_TOOLS_PREFIX   prefix of the tool build (default macos-app/build/tools)
#      VP_APP_SKIP_TOOLS=1  app-only build for quick local UI work (CI never sets this)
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

# shellcheck source=macos-app/scripts/versions.env
source "$here/versions.env"
export MACOSX_DEPLOYMENT_TARGET
tools="${VP_TOOLS_PREFIX:-$build/tools}"
skip_tools="${VP_APP_SKIP_TOOLS:-0}"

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

if [[ "$skip_tools" != "1" ]]; then
  cargo build --release --locked -p vp-encoder --target aarch64-apple-darwin \
    --manifest-path "$repo/Cargo.toml"
  VP_TOOLS_PREFIX="$tools" "$here/build-tools.sh"

  # Layout must match BundleLayout.binRelativePath (VideoPipelineCore).
  mkdir -p "$app/Contents/Resources/bin" "$app/Contents/Resources/licenses"
  install -m 0755 "$(cargo metadata --format-version 1 --no-deps --manifest-path "$repo/Cargo.toml" |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')/aarch64-apple-darwin/release/vp-encoder" \
    "$app/Contents/Resources/bin/vp-encoder"
  for t in ffmpeg ffprobe SvtAv1EncApp; do
    install -m 0755 "$tools/bin/$t" "$app/Contents/Resources/bin/$t"
  done
  cp "$tools"/licenses/* "$app/Contents/Resources/licenses/"

  "$here/check-linkage.sh" "$app/Contents/Resources/bin"

  # Sign inside-out: embedded binaries first, then the app.
  for f in "$app/Contents/Resources/bin/"*; do
    codesign --force --sign - --timestamp=none "$f"
  done
fi

codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict --verbose=2 "$app"

ditto -c -k --keepParent "$app" "$zip"
echo "Built $zip"
