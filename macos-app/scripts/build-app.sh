#!/usr/bin/env bash
# Builds Video Pipeline Worker.app (arm64) with the bundled vp-hash-worker, ffmpeg and ffprobe, signs it
# ad hoc, zips it and packs it into a disk image. macOS only.
#
# Output: macos-app/build/Video Pipeline Worker.app, VideoPipelineWorker-macos-arm64.zip and
#         VideoPipelineWorker-macos-arm64.dmg (drag-to-Applications installer)
#
# Env: VP_TOOLS_PREFIX     prefix of the ffmpeg build (default macos-app/build/tools)
#      VP_APP_SKIP_TOOLS=1 app-only build for quick local UI work (CI never sets this)
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "build-app.sh runs on macOS only" >&2
  exit 1
fi

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
pkg="$(dirname "$here")"
repo="$(dirname "$pkg")"
build="$pkg/build"
app="$build/Video Pipeline Worker.app"
zip="$build/VideoPipelineWorker-macos-arm64.zip"
dmg="$build/VideoPipelineWorker-macos-arm64.dmg"

version="$(awk -F'"' '/^\[workspace.package\]/{f=1} f && /^version[[:space:]]*=/{print $2; exit}' "$repo/Cargo.toml")"
build_no="${GITHUB_RUN_NUMBER:-$(git -C "$repo" rev-list --count HEAD)}"

# shellcheck source=macos-app/scripts/versions.env
source "$here/versions.env"
export MACOSX_DEPLOYMENT_TARGET
tools="${VP_TOOLS_PREFIX:-$build/tools}"
skip_tools="${VP_APP_SKIP_TOOLS:-0}"

swift build --package-path "$pkg" -c release --arch arm64 --product VideoPipelineWorker
bin_dir="$(swift build --package-path "$pkg" -c release --arch arm64 --show-bin-path)"

rm -rf "$app" "$zip" "$dmg"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin_dir/VideoPipelineWorker" "$app/Contents/MacOS/VideoPipelineWorker"
sed -e "s/@VERSION@/$version/" -e "s/@BUILD@/$build_no/" \
  "$pkg/Resources/Info.plist" >"$app/Contents/Info.plist"

plutil -lint "$app/Contents/Info.plist"
cp "$pkg/Resources/AppIcon.icns" "$app/Contents/Resources/AppIcon.icns"
ui_element="$(/usr/libexec/PlistBuddy -c 'Print :LSUIElement' "$app/Contents/Info.plist")"
if [[ "$ui_element" != "true" ]]; then
  echo "LSUIElement must be true, got: $ui_element" >&2
  exit 1
fi

if [[ "$skip_tools" != "1" ]]; then
  cargo build --release --locked -p vp-hash-worker --target aarch64-apple-darwin \
    --manifest-path "$repo/Cargo.toml"
  VP_TOOLS_PREFIX="$tools" "$here/build-tools.sh"

  # Layout must match BundleLayout (HashWorkerCore).
  mkdir -p "$app/Contents/Resources/bin" "$app/Contents/Resources/licenses"
  target_dir="$(cargo metadata --format-version 1 --no-deps --manifest-path "$repo/Cargo.toml" |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
  install -m 0755 "$target_dir/aarch64-apple-darwin/release/vp-hash-worker" \
    "$app/Contents/Resources/bin/vp-hash-worker"
  for t in ffmpeg ffprobe; do
    install -m 0755 "$tools/bin/$t" "$app/Contents/Resources/bin/$t"
  done
  cp "$tools"/licenses/* "$app/Contents/Resources/licenses/"

  "$here/check-linkage.sh" "$app/Contents/Resources/bin"

  # Sign inside-out: the bundled programs first, then the app.
  for f in "$app/Contents/Resources/bin/"*; do
    codesign --force --sign - --timestamp=none "$f"
  done
fi

codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict --verbose=2 "$app"

ditto -c -k --keepParent "$app" "$zip"
echo "Built $zip"

# Disk image: the app plus a link to /Applications for drag-and-drop installation.
dmg_root="$(mktemp -d)"
ditto "$app" "$dmg_root/Video Pipeline Worker.app"
ln -s /Applications "$dmg_root/Applications"
# hdiutil sometimes fails with "Resource busy" on CI runners; retry a few times.
attempt=1
until hdiutil create -volname "Video Pipeline Worker" -srcfolder "$dmg_root" -fs HFS+ -format UDZO -ov "$dmg"; do
  if [[ "$attempt" -ge 5 ]]; then
    echo "hdiutil create failed $attempt times" >&2
    exit 1
  fi
  attempt=$((attempt + 1))
  sleep 5
done
rm -rf "$dmg_root"
hdiutil verify "$dmg"
echo "Built $dmg"
