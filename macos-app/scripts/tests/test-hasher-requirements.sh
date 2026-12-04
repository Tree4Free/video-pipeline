#!/usr/bin/env bash
# Tests hasher-requirements.py against the real pyproject and a fixture. Linux and macOS.
set -euo pipefail
# A bash that stops silently (e.g. on a bash 4 construct under 3.2) must fail, not pass.
finished=0
rc=0
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
tool="$here/../hasher-requirements.py"
tmp="$(mktemp -d)"
trap 'rc=$?; rm -rf "$tmp"; if [[ $finished != 1 ]]; then echo "FAIL: test aborted early" >&2; exit 1; fi; exit $rc' EXIT

out="$(python3 "$tool")"
grep -qx 'pdqhash' <<<"$out" || { echo "FAIL: pdqhash missing" >&2; exit 1; }
if grep -Eq 'vpdq|faiss' <<<"$out"; then echo "FAIL: excluded package listed" >&2; exit 1; fi
echo "ok: real pyproject"

cat >"$tmp/pyproject.toml" <<'TOML'
[project]
name = "x"
version = "0"
[project.optional-dependencies]
hashing = ["pdqhash", "faiss-cpu>=1.16"]
TOML
if python3 "$tool" --pyproject "$tmp/pyproject.toml" >/dev/null 2>&1; then
  echo "FAIL: missing excluded name (vpdq) must fail" >&2
  exit 1
fi
echo "ok: stale exclusion detected"
finished=1
