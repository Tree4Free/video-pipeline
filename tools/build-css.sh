#!/usr/bin/env bash
# Builds crates/vp-web/assets/app.css from the templates with the standalone Tailwind CLI.
# The generated file is checked in, so building the server needs no Node or Tailwind.
#
#   tools/build-css.sh          rebuild app.css
#   tools/build-css.sh --check  fail if app.css is out of date (used by CI)
set -euo pipefail

VERSION="v4.3.5"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WEB="$ROOT/crates/vp-web"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/video-pipeline"

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) ASSET="tailwindcss-linux-x64" ;;
  Linux-aarch64) ASSET="tailwindcss-linux-arm64" ;;
  Darwin-arm64) ASSET="tailwindcss-macos-arm64" ;;
  Darwin-x86_64) ASSET="tailwindcss-macos-x64" ;;
  *) echo "unsupported platform $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

BIN="${TAILWINDCSS:-$CACHE/tailwindcss-$VERSION}"
if [[ ! -x "$BIN" ]]; then
  mkdir -p "$CACHE"
  curl -fsSL -o "$BIN.tmp" \
    "https://github.com/tailwindlabs/tailwindcss/releases/download/$VERSION/$ASSET"
  chmod +x "$BIN.tmp"
  mv "$BIN.tmp" "$BIN"
fi

OUT="$WEB/assets/app.css"
if [[ "${1:-}" == "--check" ]]; then
  TMP="$(mktemp)"
  trap 'rm -f "$TMP"' EXIT
  (cd "$WEB/assets" && "$BIN" -i input.css -o "$TMP" --minify)
  if ! cmp -s "$TMP" "$OUT"; then
    echo "crates/vp-web/assets/app.css is out of date: run tools/build-css.sh" >&2
    exit 1
  fi
  echo "app.css is up to date"
else
  (cd "$WEB/assets" && "$BIN" -i input.css -o "$OUT" --minify)
fi
