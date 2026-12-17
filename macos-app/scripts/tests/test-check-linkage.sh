#!/usr/bin/env bash
# Tests check-linkage.sh against recorded `otool -L` outputs (runs on Linux too).
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
check="$here/../check-linkage.sh"
failures=0

expect() { # expect pass|fail <fixture>
  local want="$1" fixture="$2" got
  if "$check" --from-file "$here/fixtures/$fixture" 2>/dev/null; then got=pass; else got=fail; fi
  if [[ "$got" == "$want" ]]; then
    echo "ok: $fixture ($want)"
  else
    echo "FAIL: $fixture: expected $want, got $got" >&2
    failures=$((failures + 1))
  fi
}

expect pass otool-system-only.txt
expect fail otool-homebrew.txt
expect fail otool-usr-local.txt
expect fail otool-rpath.txt
exit "$failures"
