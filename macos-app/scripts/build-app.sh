#!/usr/bin/env bash
# Builds VideoPipeline.app (arm64), signs it ad hoc, zips it and packs it into a disk image. macOS only.
#
# Output: macos-app/build/VideoPipeline.app, macos-app/build/VideoPipeline-macos-arm64.zip (used by the
# in-app updater) and macos-app/build/VideoPipeline-macos-arm64.dmg (drag-to-Applications installer)
# Bundles vp-encoder, SvtAv1EncApp, ffmpeg and ffprobe into Contents/Resources/bin, the embedded
# Python with the hash worker into Contents/Resources/python (plus license texts in
# Contents/Resources/licenses). Further components must be copied into Contents/Resources BEFORE
# the signing step below.
#
# Env: VP_TOOLS_PREFIX   prefix of the tool build (default macos-app/build/tools)
#      VP_PYTHON_PREFIX  prefix of the Python build (default macos-app/build/python)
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
dmg="$build/VideoPipeline-macos-arm64.dmg"

version="$(awk -F'"' '/^\[workspace.package\]/{f=1} f && /^version[[:space:]]*=/{print $2; exit}' "$repo/Cargo.toml")"
build_no="${GITHUB_RUN_NUMBER:-$(git -C "$repo" rev-list --count HEAD)}"

# Build commit for vp-encoder (build.rs, vp-build-info) and the embedded hash worker
# (build-python.sh writes BUILD_COMMIT); both report it in their heartbeat (#367).
if [[ -z "${VP_GIT_COMMIT:-}" ]]; then
  VP_GIT_COMMIT="$(git -C "$repo" rev-parse --short=12 HEAD)"
  if [[ -n "$(git -C "$repo" status --porcelain --untracked-files=no)" ]]; then
    VP_GIT_COMMIT="${VP_GIT_COMMIT}-dirty"
  fi
fi
export VP_GIT_COMMIT

# shellcheck source=macos-app/scripts/versions.env
source "$here/versions.env"
export MACOSX_DEPLOYMENT_TARGET
tools="${VP_TOOLS_PREFIX:-$build/tools}"
pyprefix="${VP_PYTHON_PREFIX:-$build/python}"
skip_tools="${VP_APP_SKIP_TOOLS:-0}"

swift build --package-path "$pkg" -c release --arch arm64 --product VideoPipeline
bin_dir="$(swift build --package-path "$pkg" -c release --arch arm64 --show-bin-path)"

rm -rf "$app" "$zip" "$dmg"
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

  # Embedded Python (layout must match BundleLayout.pythonRelativePath).
  VP_PYTHON_PREFIX="$pyprefix" "$here/build-python.sh"
  ditto "$pyprefix/python" "$app/Contents/Resources/python"
  mkdir -p "$app/Contents/Resources/licenses/python"
  cp "$pyprefix"/licenses/python/* "$app/Contents/Resources/licenses/python/"
  cat "$pyprefix/SOURCES-python.txt" >>"$app/Contents/Resources/licenses/SOURCES.txt"

  "$here/check-linkage.sh" --bundle-root "$app" "$app/Contents/Resources/python"

  # Sign inside-out: every embedded Mach-O (.so, .dylib, python3.x) first, then bin/*, then the app.
  while IFS= read -r -d '' f; do
    case "$(file -b "$f")" in
      *Mach-O*) codesign --force --sign - --timestamp=none "$f" ;;
    esac
  done < <(find "$app/Contents/Resources/python" -type f -print0)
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
ditto "$app" "$dmg_root/VideoPipeline.app"
ln -s /Applications "$dmg_root/Applications"
# hdiutil sometimes fails with "Resource busy" on CI runners; retry a few times.
attempt=1
until hdiutil create -volname "Video Pipeline" -srcfolder "$dmg_root" -fs HFS+ -format UDZO -ov "$dmg"; do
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
