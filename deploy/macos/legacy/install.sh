#!/usr/bin/env bash
# DEPRECATED (#284): fallback until the macOS app is verified (#286); use the app, see deploy/macos/README.md. Removed in #308.
# Installs the native encoder and hash worker on macOS (Apple Silicon) as launchd services.
# Idempotent: can be re-run for updates. Does not touch secrets; env files are only created
# from the example if missing.
#
# Usage: install.sh [--system] [--encoder-binary PATH] [--no-brew] [--no-hash-worker] [--no-start]
#   --system           LaunchDaemons (/Library/LaunchDaemons, start at boot; needs sudo)
#                      instead of LaunchAgents (~/Library/LaunchAgents, start at login)
#   --encoder-binary   prebuilt vp-encoder (CI artifact); default: cargo build --release
set -euo pipefail

dep_msg="DEPRECATED (#284): fallback until the macOS app is verified (#286); use the app, see deploy/macos/README.md."
PREFIX="${PREFIX:-/opt/vp}"
WORKDIR_ENC="${VP_WORKDIR:-/var/lib/vp/encoder}"
SYSTEM=0 ENCODER_BIN="" BREW=1 HASH=1 START=1
while [ "$#" -gt 0 ]; do
  case "$1" in
    --system) SYSTEM=1 ;;
    --encoder-binary) ENCODER_BIN="${2:?missing path}"; shift ;;
    --no-brew) BREW=0 ;;
    --no-hash-worker) HASH=0 ;;
    --no-start) START=0 ;;
    *) echo "unknown option: $1" >&2; exit 64 ;;
  esac
  shift
done

echo "warning: $dep_msg" >&2
[ "$(uname -s)" = Darwin ] || { echo "error: macOS only" >&2; exit 1; }
[ "$(uname -m)" = arm64 ] || echo "warning: not Apple Silicon (arm64)" >&2

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
owner="${SUDO_USER:-$(id -un)}"
home_dir="$(eval echo "~$owner")"

if [ "$SYSTEM" = 1 ]; then
  [ "$(id -u)" = 0 ] || { echo "error: --system needs sudo" >&2; exit 1; }
  plist_dir=/Library/LaunchDaemons
  log_dir=/var/log/vp
  domain=system
  user_key="<key>UserName</key><string>$owner</string>"
else
  [ "$(id -u)" != 0 ] || { echo "error: run without sudo (LaunchAgent)" >&2; exit 1; }
  plist_dir="$home_dir/Library/LaunchAgents"
  log_dir="$home_dir/Library/Logs/vp"
  domain="gui/$(id -u)"
  user_key=""
fi

# Directories under $PREFIX and the work dir need to be writable for the service user.
as_root() { if [ -w "$(dirname "$1")" ] || [ "$(id -u)" = 0 ]; then "${@:2}"; else sudo "${@:2}"; fi; }
for d in "$PREFIX" "$PREFIX/bin" "$PREFIX/etc" "$WORKDIR_ENC" "$log_dir"; do
  as_root "$d" mkdir -p "$d"
  as_root "$d" chown "$owner" "$d"
done

if [ "$BREW" = 1 ]; then
  command -v brew >/dev/null || { echo "error: Homebrew missing (https://brew.sh)" >&2; exit 1; }
  if [ "$(id -u)" = 0 ]; then
    sudo -u "$owner" brew install ffmpeg cmake ninja nasm pkgconf python@3.13
  else
    brew install ffmpeg cmake ninja nasm pkgconf python@3.13
  fi
fi

# --- Encoder binary and SVT-AV1-Essential ---
if [ -z "$ENCODER_BIN" ]; then
  ( cd "$repo" && cargo build --release -p vp-encoder )
  ENCODER_BIN="$repo/target/release/vp-encoder"
fi
install -m 0755 "$ENCODER_BIN" "$PREFIX/bin/vp-encoder"
if [ ! -x "$PREFIX/bin/SvtAv1EncApp" ]; then
  PREFIX="$PREFIX" "$here/../build-svtav1-essential.sh"
fi
install -m 0755 "$here/run-with-env.sh" "$PREFIX/bin/run-with-env.sh"

# --- Hash worker in venv ---
if [ "$HASH" = 1 ]; then
  py="$(command -v python3.13 || echo /opt/homebrew/bin/python3.13)"
  [ -x "$py" ] || { echo "error: python3.13 not found" >&2; exit 1; }
  [ -d "$PREFIX/venv" ] || "$py" -m venv "$PREFIX/venv"
  "$PREFIX/venv/bin/pip" install --upgrade pip
  "$PREFIX/venv/bin/pip" install --upgrade "$repo/python/hash-service[hashing]"
fi

# --- Env files (never overwritten, never containing real secrets) ---
[ -f "$PREFIX/etc/vp.env" ] || install -m 0600 "$here/vp.env.example" "$PREFIX/etc/vp.env"
if [ "$HASH" = 1 ] && [ ! -f "$PREFIX/etc/vp-hash.env" ]; then
  sed 's/^VP_NATS_USER=.*/VP_NATS_USER=hash-worker/' "$here/vp.env.example" > "$PREFIX/etc/vp-hash.env"
  chmod 0600 "$PREFIX/etc/vp-hash.env"
fi

# --- launchd ---
mkdir -p "$plist_dir"
services=(encoder)
[ "$HASH" = 1 ] && services+=(hash-worker)
for s in "${services[@]}"; do
  label="com.tree4free.vp.$s"
  plist="$plist_dir/$label.plist"
  sed -e "s#@PREFIX@#$PREFIX#g" -e "s#@LOG_DIR@#$log_dir#g" \
      -e "s#<!--@USER_KEY@-->#$user_key#" "$here/launchd/$label.plist" > "$plist"
  chmod 0644 "$plist"
  plutil -lint "$plist" >/dev/null
  if [ "$START" = 1 ]; then
    launchctl bootout "$domain/$label" 2>/dev/null || true
    launchctl bootstrap "$domain" "$plist"
    launchctl enable "$domain/$label"
  fi
done

echo "done. Edit $PREFIX/etc/vp.env (and vp-hash.env), then: launchctl kickstart -k $domain/com.tree4free.vp.encoder"
