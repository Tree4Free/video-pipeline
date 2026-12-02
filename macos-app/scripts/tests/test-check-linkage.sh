#!/usr/bin/env bash
# Tests check-linkage.sh --from-file against fixture otool outputs. Linux and macOS.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tool="$here/../check-linkage.sh"
fx="$here/fixtures"
fail=0

expect() { # expect <pass|fail> <fixture>
  if "$tool" --from-file "$fx/$2" >/dev/null 2>&1; then got=pass; else got=fail; fi
  if [[ "$got" != "$1" ]]; then
    echo "FAIL: $2 expected $1, got $got" >&2
    fail=1
  else
    echo "ok: $2 ($1)"
  fi
}

expect pass otool-system-only.txt
expect fail otool-homebrew.txt
expect fail otool-rpath.txt
expect fail otool-usr-local.txt
exit $fail
