#!/usr/bin/env bash
# Builds the embedded Python runtime with the hash worker for aarch64-apple-darwin. macOS only.
#
# Output prefix: ${VP_PYTHON_PREFIX:-macos-app/build/python}
#   python/            relocatable CPython (python-build-standalone) with vp-hash-service + pdqhash
#   licenses/python/   license texts of CPython and all installed distributions
#   SOURCES-python.txt pinned runtime source and `pip freeze`
#
# Two layers: the runtime plus third-party packages are cached (stamp = hash of the build inputs,
# also the CI cache key); the local hash_service package is reinstalled on every run.
#
# Only the dependencies the worker needs are installed (see hasher-requirements.py): no vpdq, no
# faiss-cpu. Build-time tools: Xcode command line tools only (pdqhash builds with Apple clang if
# there is no wheel). The environment is scrubbed so Homebrew is never picked up.
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "build-python.sh runs on macOS only" >&2
  exit 1
fi

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(dirname "$(dirname "$here")")"
# shellcheck source=macos-app/scripts/versions.env
source "$here/versions.env"

prefix="${VP_PYTHON_PREFIX:-$repo/macos-app/build/python}"
mkdir -p "$prefix"
prefix="$(cd "$prefix" && pwd)"
py="$prefix/python/bin/python3"
service="$repo/python/hash-service"
# Build commit (#367): the embedded Python has no git, so hash_service.build_info reads this file.
# It is written only for the final local-package install and removed again (also on failure).
commit_file="$service/src/hash_service/BUILD_COMMIT"

# Everything pip and the compiler see: system tools only, no Homebrew.
clean_env() {
  env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME="$HOME" TMPDIR="${TMPDIR:-/tmp}" \
    MACOSX_DEPLOYMENT_TARGET="$MACOSX_DEPLOYMENT_TARGET" ARCHFLAGS="-arch arm64" \
    PIP_DISABLE_PIP_VERSION_CHECK=1 PIP_NO_INPUT=1 "$@"
}

stamp="$(cat "$here/versions.env" "$here/build-python.sh" "$here/hasher-requirements.py" \
  "$service/pyproject.toml" | shasum -a 256 | awk '{print $1}')"

if [[ ! -f "$prefix/.stamp" || "$(cat "$prefix/.stamp")" != "$stamp" ]]; then
  if [[ "$PBS_SHA256" == "UNVERIFIED" ]]; then
    tmp="$(mktemp -d)"
    curl -fsSL "$PBS_URL" -o "$tmp/python.tar.gz"
    echo "error: PBS_SHA256 is UNVERIFIED in versions.env; actual: $(shasum -a 256 "$tmp/python.tar.gz" | awk '{print $1}')" >&2
    rm -rf "$tmp"
    exit 1
  fi
  rm -rf "${prefix:?}/python" "${prefix:?}/licenses" "${prefix:?}/SOURCES-python.txt" "${prefix:?}/.stamp"
  work="$(mktemp -d)"
  trap 'rm -rf "$work" "$commit_file"' EXIT

  curl -fsSL "$PBS_URL" -o "$work/python.tar.gz"
  echo "$PBS_SHA256  $work/python.tar.gz" | shasum -a 256 -c -
  tar -xzf "$work/python.tar.gz" -C "$prefix" # unpacks to $prefix/python

  # Third-party packages: base dependencies of the service plus the worker's native ones.
  # Installing the local package pulls in its dependencies; it is removed again so the cached
  # layer holds third-party code only (the local package is reinstalled below).
  # Read with the embedded interpreter: no host Python >= 3.11 needed for tomllib (the macOS
  # system python3 is 3.9) and no bash 4 `mapfile` (the runner's /bin/bash is 3.2).
  reqs="$(clean_env "$py" -I "$here/hasher-requirements.py")"
  extra=()
  while IFS= read -r line; do
    if [[ -n "$line" ]]; then extra+=("$line"); fi
  done <<<"$reqs"
  if [[ ${#extra[@]} -eq 0 ]]; then
    echo "error: hasher-requirements.py listed no packages" >&2
    exit 1
  fi
  clean_env "$py" -m pip install --no-cache-dir --no-compile "$service" "${extra[@]}"
  clean_env "$py" -m pip uninstall -y vp-hash-service

  # Trim what a headless worker never uses.
  for d in test idlelib tkinter turtledemo ensurepip; do
    rm -rf "$prefix"/python/lib/python3.*/"$d"
  done
  rm -f "$prefix"/python/lib/python3.*/lib-dynload/_tkinter*
  rm -rf "$prefix"/python/lib/tcl* "$prefix"/python/lib/tk* "$prefix"/python/lib/itcl*

  echo "$stamp" >"$prefix/.stamp.new"
  mv "$prefix/.stamp.new" "$prefix/.stamp"
fi

# Local package (always): no dependencies, no pip cache. Python must never write into the signed
# bundle, so precompile .pyc now (the app starts Python with -B).
trap 'rm -rf "${work:-}" "$commit_file"' EXIT
if [[ -n "${VP_GIT_COMMIT:-}" ]]; then
  printf '%s' "$VP_GIT_COMMIT" >"$commit_file"
fi
clean_env "$py" -m pip install --no-deps --no-cache-dir --force-reinstall --no-compile "$service"
rm -f "$commit_file"
clean_env "$py" -m compileall -q -j0 "$prefix/python/lib"

# Licenses and sources.
lic="$prefix/licenses/python"
rm -rf "$lic" "$prefix/SOURCES-python.txt"
mkdir -p "$lic"
cpython_license="$(find "$prefix/python" -maxdepth 3 -name 'LICENSE.txt' -print -quit)"
if [[ -n "$cpython_license" ]]; then
  cp "$cpython_license" "$lic/CPython-LICENSE.txt"
else
  echo "warning: CPython LICENSE.txt not found in the runtime" >&2
fi
clean_env "$py" -I - "$lic" <<'PY'
import shutil
import sys
from importlib import metadata
from pathlib import Path

out = Path(sys.argv[1])
for dist in metadata.distributions():
    name = dist.metadata["Name"]
    for f in dist.files or []:
        base = f.name.upper()
        if base.startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE")):
            target = out / f"{name}-{f.name}"
            shutil.copyfile(dist.locate_file(f), target)
PY
{
  echo "Embedded Python runtime"
  echo "  python-build-standalone release $PBS_RELEASE (CPython $PYTHON_VERSION)"
  echo "  $PBS_URL"
  echo "  sha256 $PBS_SHA256"
  echo
  echo "Installed packages (pip freeze):"
  clean_env "$py" -m pip freeze --all
} >"$prefix/SOURCES-python.txt"
echo "python ready: $prefix/python"
