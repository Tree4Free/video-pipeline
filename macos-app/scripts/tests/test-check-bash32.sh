#!/usr/bin/env bash
# Tests check-bash32.sh against fixtures and the real repository. Linux and macOS, bash 3.2 safe.
set -euo pipefail
# A bash that stops silently must fail, not pass.
finished=0
rc=0
trap 'rc=$?; if [[ $finished != 1 ]]; then echo "FAIL: test aborted early" >&2; exit 1; fi; exit $rc' EXIT
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tool="$here/../check-bash32.sh"
fx="$here/fixtures"
fail=0

# Bad fixture: exit 1, one finding per non-comment line, every rule fires at least once.
want="$(grep -vc '^#' "$fx/bash32-bad.txt")"
if out="$("$tool" "$fx/bash32-bad.txt" 2>&1)"; then
  echo "FAIL: bad fixture passed" >&2
  fail=1
else
  got="$(grep -c 'bash32-bad.txt:[0-9]*: ' <<<"$out" || true)"
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: bad fixture: expected $want findings, got $got" >&2
    echo "$out" >&2
    fail=1
  else
    echo "ok: bad fixture ($got findings)"
  fi
  names="$(sed -n 's/^\([A-Za-z0-9-]*\)@@.*/\1/p' "$tool")"
  while IFS= read -r name; do
    if ! grep -q ": $name: " <<<"$out"; then
      echo "FAIL: rule $name has no hit in the bad fixture" >&2
      fail=1
    fi
  done <<<"$names"
fi

# Good fixture: exit 0, no findings.
if out="$("$tool" "$fx/bash32-good.txt" 2>&1)"; then
  echo "ok: good fixture"
else
  echo "FAIL: good fixture has findings" >&2
  echo "$out" >&2
  fail=1
fi

# The real repository is clean.
if out="$("$tool" 2>&1)"; then
  echo "ok: repository ($out)"
else
  echo "FAIL: repository has findings" >&2
  echo "$out" >&2
  fail=1
fi

finished=1
exit $fail
