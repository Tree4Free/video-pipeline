#!/usr/bin/env bash
# Tests check-linkage.sh --from-file against fixture otool outputs. Linux and macOS.
set -euo pipefail
# A bash that stops silently (e.g. on a bash 4 construct under 3.2) must fail, not pass.
finished=0
rc=0
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tool="$here/../check-linkage.sh"
fx="$here/fixtures"
fail=0

# expect <pass|fail> <fixture> [extra check-linkage.sh options...]
expect() {
  local want="$1" fixture="$2" got
  shift 2
  if "$tool" "$@" --from-file "$fx/$fixture" >/dev/null 2>&1; then got=pass; else got=fail; fi
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: $fixture $* expected $want, got $got" >&2
    fail=1
  else
    echo "ok: $fixture $* ($want)"
  fi
}

# Bundle tree for --bundle-root cases.
root="$(mktemp -d)"
trap 'rc=$?; rm -rf "$root"; if [[ $finished != 1 ]]; then echo "FAIL: test aborted early" >&2; exit 1; fi; exit $rc' EXIT
py="$root/Contents/Resources/python"
site="$py/lib/python3.13/site-packages"
mkdir -p "$py/bin" "$site/numpy/_core" "$site/numpy.libs"
mkdir -p "$py/lib"
touch "$site/numpy.libs/libscipy_openblas.dylib" "$py/lib/libpython3.13.dylib"
so="$site/numpy/_core/_multiarray_umath.so"

expect pass otool-system-only.txt
expect fail otool-homebrew.txt
expect fail otool-rpath.txt
expect fail otool-usr-local.txt

# A dylib's own install name is ignored; other non-system deps still count.
expect pass otool-dylib-self-id.txt --self-id '@executable_path/../lib/libpython3.13.dylib'
expect fail otool-dylib-self-id.txt
# @loader_path / @executable_path only with --bundle-root and only if the target exists inside it.
expect pass otool-loader-path-inside.txt --bundle-root "$root" --file-path "$so"
expect fail otool-loader-path-inside.txt --file-path "$so"
expect fail otool-loader-path-missing.txt --bundle-root "$root" --file-path "$so"
expect pass otool-dylib-self-id.txt --bundle-root "$root" --file-path "$py/bin/python3"
expect fail otool-rpath.txt --bundle-root "$root"
expect fail otool-homebrew-python.txt --bundle-root "$root" --file-path "$py/bin/python3.13"
expect fail otool-homebrew.txt --bundle-root "$root"
finished=1
exit $fail
