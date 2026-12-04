#!/usr/bin/env bash
# Grep guard: fails on bash >= 4 and GNU-only constructs in the macOS scripts and workflows.
# The macOS runner's /bin/bash is 3.2 with a BSD userland; `#!/usr/bin/env bash` ends up there too
# unless Homebrew bash is installed. `bash -n` does not catch these (mapfile, ${x^^}), and bash 3.2
# may stop a script silently with exit 0 on a bad substitution, so this runs before any build.
#
# Usage: check-bash32.sh [FILE...]
#   Without arguments: macos-app/scripts/{,tests/}*.sh (except this file), deploy/macos/{,legacy/,tests/}*.sh
#   and .github/workflows/{macos-app,macos-encoder}.yml (scanned as whole files).
# VP_REPO_ROOT overrides the repository root (used by tests).
# A matching line is skipped if it is a comment or carries `# bash32-ok: <reason>`.
#
# Not detectable by grep, keep in mind during review: an empty array under `set -u` is an
# "unbound variable" error in bash 3.2. Use `${arr[@]+"${arr[@]}"}` or check `${#arr[@]}` first.
#
# This file itself must stay bash 3.2 / BSD compatible: POSIX ERE only (no \b, \s, -P).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="${VP_REPO_ROOT:-$(cd "$here/../.." && pwd)}"

# Placeholders: <W> = start of a word, <E> = end of a word, <C> = command position.
W='(^|[^A-Za-z0-9_])'
E='([^A-Za-z0-9_]|$)'
C='(^[[:space:]]*|[;&|(][[:space:]]*|(then|do|else)[[:space:]]+)'

# name@@ERE@@hint
# (Read via a plain here-doc: bash 3.2 mis-parses unbalanced parentheses in a here-doc inside $(...).)
IFS= read -r -d '' rules <<'RULES' || true
mapfile@@<W>(mapfile|readarray)<E>@@read with: while IFS= read -r line; do ...; done <<<"$var"
case-modification@@\$\{[A-Za-z_][A-Za-z0-9_]*(\[[^]]*\])?(\^|,)@@use tr '[:lower:]' '[:upper:]'
declare-A-n-g@@<W>(declare|local|typeset)[[:space:]]+-[A-Za-z]*[Ang]@@no associative arrays, namerefs or declare -g in bash 3.2
redirect-append-both@@&>>@@use >>file 2>&1
pipe-stderr@@\|&@@use 2>&1 |
case-continue-test@@;;&@@no ;;& in bash 3.2
case-fallthrough@@([^;]|^);&[[:space:]]*($|#)@@no ;& in bash 3.2
coproc@@<W>coproc<E>@@no coproc in bash 3.2
wait-n@@<W>wait[[:space:]]+-n<E>@@no wait -n in bash 3.2
shopt-4@@<W>shopt[[:space:]]+-s[[:space:]]+[^#]*(globstar|lastpipe|autocd)@@shopt option needs bash 4
param-transform@@\$\{[A-Za-z_][A-Za-z0-9_]*@[QEPAaKk]\}@@no ${x@Q} in bash 3.2
test-v@@\[\[[[:space:]]+-v[[:space:]]@@use [[ -n "${x+set}" ]]
bash4-variables@@<W>(EPOCHSECONDS|EPOCHREALTIME|BASHPID)<E>@@use date +%s or $$
brace-step@@\{[0-9]+\.\.[0-9]+\.\.[0-9]+\}@@use seq or a while loop
negative-index@@\[-[0-9]+\]@@use ${arr[${#arr[@]}-1]}
printf-time@@printf[^|;]*%\([^)]*\)T@@use date
sed-i-no-suffix@@<W>sed([[:space:]]+-[A-Za-z]+)*[[:space:]]+-i([[:space:]]|$)@@GNU/BSD differ: use sed -i.bak and remove the backup, or write to a temp file
readlink-f@@<W>readlink[[:space:]]+-[A-Za-z]*f@@use cd/pwd
realpath@@<W>realpath<E>@@use cd/pwd
date-d@@<W>date[[:space:]]+([^|;&#]*[[:space:]])?-d([[:space:]]|$)@@BSD date uses -j -f
grep-P@@<W>e?grep[[:space:]]+([^|;&#]*[[:space:]])?-[A-Za-z]*P@@BSD grep has no -P; use -E
stat-c@@<W>stat[[:space:]]+([^|;&#]*[[:space:]])?-c([[:space:]]|$)@@BSD stat uses -f
checksum-tools@@<W>(sha[0-9]+sum|md5sum)<E>@@use shasum -a 256
timeout@@(^|[;&|(][[:space:]]*|[[:space:]])timeout[[:space:]]+[0-9]@@no timeout(1) on macOS
xargs-r@@<W>xargs[[:space:]]+([^|;&#]*[[:space:]])?(-r<E>|--no-run-if-empty)@@GNU xargs only
find-printf@@<W>find[[:space:]][^|;&#]*-printf<E>@@use -print or -exec stat
install-D@@<C>install[[:space:]]+([^|;&#]*[[:space:]])?-[A-Za-z]*D@@use mkdir -p plus install
sort-V@@<W>sort[[:space:]]+([^|;&#]*[[:space:]])?-[A-Za-z]*V@@BSD sort has no -V on older macOS
nproc@@<W>nproc<E>@@use sysctl -n hw.ncpu
base64-w@@<W>base64[[:space:]]+([^|;&#]*[[:space:]])?-w@@BSD base64 has no -w
tac@@<W>tac<E>@@use tail -r
head-negative@@<W>head[[:space:]]+-n[[:space:]]*-[0-9]@@BSD head has no negative counts
gnu-long-options@@<C>(cp|mv|ln|rm|mkdir|mktemp|touch|chmod|du|df)[[:space:]]+(-[A-Za-z]+[[:space:]]+)*--[a-z]@@BSD coreutils lack GNU long options
RULES

files=()
if [[ $# -gt 0 ]]; then
  files=("$@")
else
  for f in "$repo"/macos-app/scripts/*.sh "$repo"/macos-app/scripts/tests/*.sh \
    "$repo"/deploy/macos/*.sh "$repo"/deploy/macos/legacy/*.sh "$repo"/deploy/macos/tests/*.sh \
    "$repo"/.github/workflows/macos-app.yml "$repo"/.github/workflows/macos-encoder.yml; do
    [[ -f "$f" ]] || continue
    [[ "$(basename "$f")" == "check-bash32.sh" ]] && continue
    files+=("$f")
  done
fi

hits=0
for f in ${files[@]+"${files[@]}"}; do
  shown="${f#"$repo"/}"
  while IFS= read -r rule; do
    [[ -n "$rule" ]] || continue
    name="${rule%%@@*}"
    rest="${rule#*@@}"
    ere="${rest%%@@*}"
    hint="${rest#*@@}"
    ere="${ere//<W>/$W}"
    ere="${ere//<E>/$E}"
    ere="${ere//<C>/$C}"
    out="$(grep -nE -e "$ere" "$f" || true)"
    [[ -n "$out" ]] || continue
    while IFS= read -r m; do
      lineno="${m%%:*}"
      text="${m#*:}"
      case "$text" in
        *"# bash32-ok:"*) continue ;;
      esac
      stripped="${text#"${text%%[![:space:]]*}"}"
      case "$stripped" in
        "#"*) continue ;;
      esac
      echo "$shown:$lineno: $name: $stripped  (hint: $hint)" >&2
      hits=$((hits + 1))
    done <<<"$out"
  done <<<"$rules"
done

if [[ $hits -gt 0 ]]; then
  echo "bash32: $hits finding(s); the macOS runner has bash 3.2 and a BSD userland" >&2
  exit 1
fi
echo "bash32 ok (${#files[@]} files)"
