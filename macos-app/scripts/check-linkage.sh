#!/usr/bin/env bash
# Fails if a Mach-O file links anything outside /usr/lib and /System/Library
# (catches /opt/homebrew, /usr/local and @rpath).
#
# Usage: check-linkage.sh <dir>          (macOS: runs otool -L on every Mach-O file)
#        check-linkage.sh --from-file F  (reads `otool -L` output from F; for tests)
set -euo pipefail

# Reads `otool -L` output on stdin, prints offending dependencies.
bad_deps() {
  # Lines look like "\t/usr/lib/libSystem.B.dylib (compatibility ...)"; header lines end in ":".
  awk '/^[[:space:]]/ {print $1}' | grep -Ev '^(/usr/lib/|/System/Library/)' || true
}

if [[ "${1:-}" == "--from-file" ]]; then
  bad="$(bad_deps <"${2:?file required}")"
  if [[ -n "$bad" ]]; then
    echo "non-system dependencies:" >&2
    echo "$bad" >&2
    exit 1
  fi
  exit 0
fi

dir="${1:?usage: check-linkage.sh <dir> | --from-file <file>}"
status=0
while IFS= read -r -d '' f; do
  if file "$f" | grep -q 'Mach-O'; then
    bad="$(otool -L "$f" | bad_deps)"
    if [[ -n "$bad" ]]; then
      echo "$f links non-system libraries:" >&2
      echo "$bad" >&2
      status=1
    fi
  fi
done < <(find "$dir" -type f -print0)
[[ $status -eq 0 ]] && echo "linkage ok: $dir"
exit $status
