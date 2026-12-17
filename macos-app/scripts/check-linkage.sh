#!/usr/bin/env bash
# Fails if a Mach-O file links anything outside /usr/lib and /System/Library
# (catches /opt/homebrew, /usr/local and @rpath): the bundled programs must run on a Mac
# without Homebrew.
#
# Usage: check-linkage.sh <dir>                 (macOS: runs otool -L on every Mach-O file)
#        check-linkage.sh --from-file <otool-output>   (for tests, also on Linux)
set -euo pipefail

# Reads `otool -L` output on stdin, prints offending dependencies.
bad_deps() {
  local dep
  # Lines look like "\t/usr/lib/libSystem.B.dylib (compatibility ...)"; header lines end in ":".
  while IFS= read -r dep; do
    case "$dep" in /usr/lib/* | /System/Library/*) continue ;; esac
    echo "$dep"
  done < <(awk '/^[[:space:]]/ {print $1}')
}

if [[ "${1:-}" == "--from-file" ]]; then
  bad="$(bad_deps <"${2:?--from-file needs a file}")"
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
  case "$(file -b "$f")" in *Mach-O*) ;; *) continue ;; esac
  bad="$(otool -L "$f" | bad_deps)"
  if [[ -n "$bad" ]]; then
    echo "$f links non-system libraries:" >&2
    echo "$bad" >&2
    status=1
  fi
done < <(find "$dir" -type f -print0)
[[ $status -eq 0 ]] && echo "linkage ok: $dir"
exit $status
