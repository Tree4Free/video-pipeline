#!/usr/bin/env bash
# Tries to build xav on macOS/ARM at a pinned commit. NOT VERIFIED (see docs/encoder/xav.md):
# upstream's build.sh is Linux-only and src/platform/ has implementations for Linux and Windows
# only, so a compile error in `platform` is expected. Run it on the Mac Mini and record the
# result in docs/encoder/xav.md ("Result on the Mac Mini / Linux").
# Usage: PREFIX="$HOME/.local" deploy/macos/build-xav.sh
set -euo pipefail

XAV_REPO="${XAV_REPO:-https://github.com/emrakyz/xav}"
XAV_COMMIT="${XAV_COMMIT:-b4664ed3487e5df178ed4fd939d471c028b45232}"
PREFIX="${PREFIX:-$HOME/.local}"
SRC="${SRC:-$(mktemp -d)/xav}"

[[ "$(uname -s)" == Darwin ]] || { echo "macOS only." >&2; exit 1; }
command -v brew >/dev/null || { echo "Homebrew is required." >&2; exit 1; }

# Prerequisites named by upstream's build.sh/build.rs: nasm, clang/llvm, FFMS2, SVT-AV1.
brew install nasm llvm ffms2 svt-av1 pkgconf
command -v rustup >/dev/null || brew install rustup
rustup toolchain install nightly --component rust-src

git clone "$XAV_REPO" "$SRC"
git -C "$SRC" checkout --detach "$XAV_COMMIT"
cd "$SRC"

# Without vship/cuda (no GPU target quality), without the other encoders.
cargo +nightly build --release --no-default-features --features svt-essential 2>&1 | tee build.log

install -d "$PREFIX/bin"
install -m 0755 target/release/xav "$PREFIX/bin/xav"
echo "Installed $PREFIX/bin/xav"
"$PREFIX/bin/xav" -h || true
