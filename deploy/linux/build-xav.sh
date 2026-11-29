#!/usr/bin/env bash
# Builds xav on Linux x86-64 (AVX2) with the upstream build script at a pinned commit.
# Usage: PREFIX=/usr/local deploy/linux/build-xav.sh
# Result: $PREFIX/bin/xav. See docs/encoder/xav.md for what was verified.
#
# The upstream build.sh installs packages with pacman/dnf (sudo/doas), installs a Rust nightly
# toolchain via rustup and clones its dependencies into ~/.local/src. Read it before running.
set -euo pipefail

XAV_REPO="${XAV_REPO:-https://github.com/emrakyz/xav}"
XAV_COMMIT="${XAV_COMMIT:-b4664ed3487e5df178ed4fd939d471c028b45232}"
PREFIX="${PREFIX:-/usr/local}"
SRC="${SRC:-$(mktemp -d)/xav}"

[[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]] || {
    echo "xav's build.sh supports Linux x86-64 only (found $(uname -s)/$(uname -m))." >&2
    exit 1
}

git clone "$XAV_REPO" "$SRC"
git -C "$SRC" checkout --detach "$XAV_COMMIT"
cd "$SRC"

# Non-interactive preset: no target quality (no GPU), SVT-AV1-Essential, no extra encoders.
./build.sh static_notq essential ""

install -D -m 0755 "target/x86_64-unknown-linux-gnu/release/xav" "$PREFIX/bin/xav"
echo "Installed $PREFIX/bin/xav"
"$PREFIX/bin/xav" -h | sed 's/\x1b\[[0-9;]*m//g' | grep -E '^(XAV|SVT-AV1):' || true
