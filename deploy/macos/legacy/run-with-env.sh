#!/usr/bin/env bash
# DEPRECATED (#284): fallback until the macOS app is verified (#286); use the app, see deploy/macos/README.md. Removed in #308.
# Loads the env file (default /opt/vp/etc/vp.env) and replaces itself with the given command.
# launchd does not read env files, so the plists start services through this wrapper.
set -euo pipefail

env_file="${VP_ENV_FILE:-/opt/vp/etc/vp.env}"
if [ ! -r "$env_file" ]; then
  echo "error: env file not readable: $env_file" >&2
  exit 78
fi
set -a
# shellcheck source=/dev/null
. "$env_file"
set +a

[ "$#" -ge 1 ] || { echo "usage: run-with-env.sh <command> [args...]" >&2; exit 64; }
exec "$@"
