#!/usr/bin/env bash
# Tests the pinned-commit check of build-svtav1-essential.sh without network: a local git repo
# stands in for upstream and stub tools replace brew/cmake/ninja/nasm. Runs on Linux and macOS.
set -euo pipefail
# A bash that stops silently (e.g. on a bash 4 construct under 3.2) must fail, not pass.
finished=0
rc=0
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/../build-svtav1-essential.sh"
tmp="$(mktemp -d)"
trap 'rc=$?; rm -rf "$tmp"; if [[ $finished != 1 ]]; then echo "FAIL: test aborted early" >&2; exit 1; fi; exit $rc' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

# Fixture "upstream" repo with a lightweight tag.
up="$tmp/upstream"
mkdir -p "$up"
git -C "$up" init -q
git -C "$up" config user.email test@example.invalid
git -C "$up" config user.name test
git -C "$up" config commit.gpgsign false
echo license >"$up/LICENSE.md"
echo patents >"$up/PATENTS.md"
git -C "$up" add .
git -C "$up" commit -q -m fixture
git -C "$up" tag vtest-Essential
real="$(git -C "$up" rev-parse 'HEAD^{commit}')"

# Stubs: cmake leaves a marker and fails, so the script stops right after the check.
stubs="$tmp/stubs"
marker="$tmp/cmake-called"
mkdir -p "$stubs"
for t in brew nasm ninja; do printf '#!/bin/sh\nexit 0\n' >"$stubs/$t"; done
printf '#!/bin/sh\ntouch "%s"\nexit 1\n' "$marker" >"$stubs/cmake"
chmod +x "$stubs"/*

# run <commit> <license_dir>; sets status and err
run() {
  rm -f "$marker"
  status=0
  PATH="$stubs:$PATH" PREFIX="$tmp/out" \
    SVT_AV1_ESSENTIAL_REPO="file://$up" SVT_AV1_ESSENTIAL_VERSION=vtest-Essential \
    SVT_AV1_ESSENTIAL_COMMIT="$1" SVT_AV1_ESSENTIAL_LICENSE_DIR="$2" \
    "$script" >/dev/null 2>"$tmp/err" || status=$?
  err="$(cat "$tmp/err")"
}

# Wrong commit: abort with a clear error before cmake runs, no licenses copied.
run 0000000000000000000000000000000000000000 "$tmp/lic-bad"
[[ $status -ne 0 ]] || fail "wrong commit must fail"
grep -qF "expected pinned commit" <<<"$err" || fail "missing error message: $err"
[[ ! -e "$marker" ]] || fail "cmake ran despite wrong commit"
[[ ! -e "$tmp/lic-bad" ]] || fail "licenses copied despite wrong commit"
echo "ok: wrong commit aborts before build"

# Right commit: check passes, cmake stub is reached (and fails by design), licenses are copied.
run "$real" "$tmp/lic-good"
[[ -e "$marker" ]] || fail "cmake not reached with correct commit: $err"
[[ "$(cat "$tmp/lic-good/SVT-AV1-Essential-LICENSE.md")" == license ]] || fail "LICENSE.md not copied"
[[ "$(cat "$tmp/lic-good/SVT-AV1-Essential-PATENTS.md")" == patents ]] || fail "PATENTS.md not copied"
echo "ok: correct commit passes the check"

finished=1
