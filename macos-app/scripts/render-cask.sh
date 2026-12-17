#!/usr/bin/env bash
# Writes the Homebrew cask for Video Pipeline Worker.app from macos-app/homebrew/video-pipeline-worker.rb.in.
#
# Usage: render-cask.sh <version> <build> <zip> <output.rb>
#   version  app version (CFBundleShortVersionString), e.g. 0.1.0
#   build    build number (CFBundleVersion, the CI run number)
#   zip      VideoPipelineWorker-macos-arm64.zip of that build; its SHA-256 goes into the cask
#
# Env: VP_CASK_URL  download URL to use instead of the GitHub release asset (CI tests install
#                   from a file:// URL)
set -euo pipefail

if [[ $# -ne 4 ]]; then
  echo "usage: $0 <version> <build> <zip> <output.rb>" >&2
  exit 2
fi
version="$1" build="$2" zip="$3" out="$4"

[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "invalid version: $version" >&2; exit 1; }
[[ "$build" =~ ^[0-9]+$ ]] || { echo "invalid build number: $build" >&2; exit 1; }

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
template="$(dirname "$here")/homebrew/video-pipeline-worker.rb.in"

if command -v sha256sum >/dev/null; then
  sha="$(sha256sum "$zip" | awk '{print $1}')"
else
  sha="$(shasum -a 256 "$zip" | awk '{print $1}')"
fi

# Must match the tag and asset name of the `release` job in .github/workflows/macos-app.yml.
# shellcheck disable=SC2016 # Ruby interpolation, not shell
default_url='https://github.com/Tree4Free/video-pipeline/releases/download/worker-app-v#{version.csv.first}-build.#{version.csv.second}/VideoPipelineWorker-macos-arm64.zip'
url="${VP_CASK_URL:-$default_url}"

mkdir -p "$(dirname "$out")"
sed -e "s|@VERSION@|$version|" -e "s|@BUILD@|$build|" -e "s|@SHA256@|$sha|" -e "s|@URL@|$url|" \
  "$template" >"$out"
echo "Wrote $out ($version, build $build)" >&2
