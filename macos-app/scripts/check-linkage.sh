#!/usr/bin/env bash
# Fails if a Mach-O file links anything outside /usr/lib and /System/Library
# (catches /opt/homebrew, /usr/local and unresolved @rpath).
#
# With --bundle-root <root> (the .app), @loader_path/..., @executable_path/... and @rpath/...
# dependencies are also allowed if they resolve to an existing file inside <root>:
#   @loader_path      relative to the directory of the inspected file
#   @executable_path  relative to <root>/Contents/Resources/python/bin (the only executable that
#                     loads Python modules)
#   @rpath            any file with that basename inside <root> (approximation; the runtime check
#                     with DYLD_PRINT_LIBRARIES in CI is the real guard)
# A file's own install name (dylibs) is ignored.
#
# Usage: check-linkage.sh [--bundle-root <root>] <dir>   (macOS: runs otool -L on every Mach-O file)
#        check-linkage.sh [--bundle-root <root>] [--file-path <p>] [--self-id <id>] --from-file <F>
#          (reads `otool -L` output from F; for tests; <p> stands in for the inspected file)
set -euo pipefail

bundle_root=""
file_path=""
self_id=""
from_file=""
dir=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --bundle-root) bundle_root="${2:?--bundle-root needs a value}"; shift 2 ;;
    --file-path) file_path="${2:?--file-path needs a value}"; shift 2 ;;
    --self-id) self_id="${2:?--self-id needs a value}"; shift 2 ;;
    --from-file) from_file="${2:?--from-file needs a value}"; shift 2 ;;
    -*) echo "unknown option: $1" >&2; exit 2 ;;
    *) dir="$1"; shift ;;
  esac
done
if [[ -z "$from_file" && -z "$dir" ]]; then
  echo "usage: check-linkage.sh [--bundle-root <root>] <dir> | --from-file <file>" >&2
  exit 2
fi
if [[ -n "$bundle_root" ]]; then
  bundle_root="$(cd "$bundle_root" && pwd -P)"
fi

# inside_root <path>: true if <path> exists and lies inside the bundle root.
inside_root() {
  local p="$1" d
  [[ -e "$p" ]] || return 1
  d="$(cd "$(dirname "$p")" && pwd -P)"
  [[ "$d" == "$bundle_root" || "$d" == "$bundle_root"/* ]]
}

# allowed_in_bundle <dep> <file>: true if an @-relative dependency resolves inside the bundle.
allowed_in_bundle() {
  local dep="$1" file="$2"
  [[ -n "$bundle_root" ]] || return 1
  case "$dep" in
    @loader_path/*) inside_root "$(dirname "$file")/${dep#@loader_path/}" ;;
    @executable_path/*) inside_root "$bundle_root/Contents/Resources/python/bin/${dep#@executable_path/}" ;;
    @rpath/*)
      local found
      found="$(find "$bundle_root" -name "$(basename "$dep")" -print -quit)"
      [[ -n "$found" ]]
      ;;
    *) return 1 ;;
  esac
}

# Reads `otool -L` output on stdin, prints offending dependencies.
# $1 = inspected file, $2 = its own install name (may be empty).
bad_deps() {
  local file="$1" id="$2" dep
  # Lines look like "\t/usr/lib/libSystem.B.dylib (compatibility ...)"; header lines end in ":".
  while IFS= read -r dep; do
    [[ -n "$id" && "$dep" == "$id" ]] && continue
    case "$dep" in /usr/lib/* | /System/Library/*) continue ;; esac
    allowed_in_bundle "$dep" "$file" && continue
    echo "$dep"
  done < <(awk '/^[[:space:]]/ {print $1}')
}

report() { # report <label> <bad>
  echo "$1 links non-system libraries:" >&2
  echo "$2" >&2
}

if [[ -n "$from_file" ]]; then
  bad="$(bad_deps "${file_path:-$from_file}" "$self_id" <"$from_file")"
  if [[ -n "$bad" ]]; then
    echo "non-system dependencies:" >&2
    echo "$bad" >&2
    exit 1
  fi
  exit 0
fi

status=0
while IFS= read -r -d '' f; do
  case "$(file -b "$f")" in *Mach-O*) is_macho=1 ;; *) is_macho=0 ;; esac
  if [[ $is_macho == 1 ]]; then
    id="$(otool -D "$f" 2>/dev/null | sed -n '2p')"
    bad="$(otool -L "$f" | bad_deps "$f" "$id")"
    if [[ -n "$bad" ]]; then
      report "$f" "$bad"
      status=1
    fi
  fi
done < <(find "$dir" -type f -print0)
[[ $status -eq 0 ]] && echo "linkage ok: $dir"
exit $status
