#!/usr/bin/env bash
# Migration helper (#284): stops and removes the old launchd services of the encoder and hash worker
# (installed by deploy/macos/legacy/install.sh) and prints the non-secret settings to carry over
# into the Video Pipeline app. Idempotent; never deletes anything outside the plists unless --purge.
#
# Usage: uninstall-launchd.sh [--system] [--dry-run] [--purge [--yes]]
#   --system    also stop and remove the LaunchDaemons (/Library/LaunchDaemons); needs sudo.
#               Without it, system plists are only reported.
#   --dry-run   print what would happen, change nothing
#   --purge     additionally remove /opt/vp and /var/lib/vp after confirmation (typing "yes")
#   --yes       confirm --purge without asking
#
# Test overrides (environment): LAUNCHCTL, PGREP, VP_LEGACY_PREFIX (default /opt/vp), HOME,
# VP_LAUNCHDAEMONS_DIR (default /Library/LaunchDaemons), VP_LEGACY_STATE_DIR (default /var/lib/vp),
# VP_UNINSTALL_ALLOW_NON_DARWIN=1 (skips the macOS check).
set -euo pipefail

LAUNCHCTL="${LAUNCHCTL:-launchctl}"
PGREP="${PGREP:-pgrep}"
PREFIX="${VP_LEGACY_PREFIX:-/opt/vp}"
WORKDIR_PARENT="${VP_LEGACY_STATE_DIR:-/var/lib/vp}"
DAEMON_DIR="${VP_LAUNCHDAEMONS_DIR:-/Library/LaunchDaemons}"
LABELS=(com.tree4free.vp.encoder com.tree4free.vp.hash-worker)
SHOWN_KEYS=(VP_NATS_URL VP_NATS_CA_FILE VP_NATS_USER VP_STORAGE_ROOT VP_WORKDIR VP_INSTANCE RUST_LOG VP_LOG_LEVEL)

SYSTEM=0 DRY=0 PURGE=0 YES=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --system) SYSTEM=1 ;;
    --dry-run) DRY=1 ;;
    --purge) PURGE=1 ;;
    --yes) YES=1 ;;
    *) echo "unknown option: $1" >&2; exit 64 ;;
  esac
  shift
done

if [ "${VP_UNINSTALL_ALLOW_NON_DARWIN:-0}" != 1 ] && [ "$(uname -s)" != Darwin ]; then
  echo "error: macOS only" >&2
  exit 1
fi
if [ "$SYSTEM" = 1 ] && [ "$(id -u)" != 0 ]; then
  echo "error: --system needs sudo" >&2
  exit 1
fi

run() {
  if [ "$DRY" = 1 ]; then
    echo "[dry-run] $*"
  else
    "$@"
  fi
}

# Prints KEY=VALUE for the non-secret keys of an env file. The file is parsed, never sourced.
show_env_file() {
  local file="$1" line key value shown pw_set=0
  [ -r "$file" ] || return 0
  echo "Settings in $file:"
  shown=0
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line#"${line%%[![:space:]]*}"}"
    case "$line" in '' | '#'*) continue ;; esac
    line="${line#export }"
    key="${line%%=*}"
    [ "$key" != "$line" ] || continue
    value="${line#*=}"
    value="${value%\"}"; value="${value#\"}"
    value="${value%\'}"; value="${value#\'}"
    if [ "$key" = VP_NATS_PASSWORD ]; then
      if [ -n "$value" ] && [ "$value" != CHANGE_ME ]; then pw_set=1; fi
      continue
    fi
    for k in "${SHOWN_KEYS[@]}"; do
      if [ "$k" = "$key" ]; then
        echo "  $key=$value"
        shown=1
      fi
    done
  done < "$file"
  [ "$shown" = 1 ] || echo "  (none of the usual settings found)"
  if [ "$pw_set" = 1 ]; then
    echo "  VP_NATS_PASSWORD is set - enter it in the app's Settings (value not shown)"
  fi
}

remove_domain() {
  local domain="$1" dir="$2" label plist found=0
  for label in "${LABELS[@]}"; do
    plist="$dir/$label.plist"
    [ -e "$plist" ] || continue
    found=1
    echo "Stopping and removing $label ($plist)"
    # bootout fails when the job is not loaded; that is fine.
    if [ "$DRY" = 1 ]; then
      echo "[dry-run] $LAUNCHCTL bootout $domain/$label"
    else
      "$LAUNCHCTL" bootout "$domain/$label" >/dev/null 2>&1 || true
    fi
    run rm -f "$plist"
  done
  [ "$found" = 1 ] || echo "No plists in $dir."
}

echo "== Settings to carry over into the app =="
show_env_file "$PREFIX/etc/vp.env"
show_env_file "$PREFIX/etc/vp-hash.env"
echo

echo "== User services (LaunchAgents) =="
remove_domain "gui/$(id -u)" "$HOME/Library/LaunchAgents"
echo

echo "== System services (LaunchDaemons) =="
if [ "$SYSTEM" = 1 ]; then
  remove_domain system "$DAEMON_DIR"
else
  for label in "${LABELS[@]}"; do
    if [ -e "$DAEMON_DIR/$label.plist" ]; then
      echo "Found $DAEMON_DIR/$label.plist - run again with: sudo $0 --system"
    fi
  done
fi
echo

if [ "$DRY" != 1 ]; then
  if running="$("$PGREP" -fl 'vp-encoder|hash_service|vp-hash-service' 2>/dev/null)" && [ -n "$running" ]; then
    echo "warning: related processes still running (stop them before starting the app):" >&2
    echo "$running" >&2
  else
    echo "No old encoder or hash worker process is running."
  fi
  echo
fi

if [ "$PURGE" = 1 ]; then
  echo "== Purge =="
  echo "This removes $PREFIX (including the env files with the old passwords) and $WORKDIR_PARENT."
  echo "Enter the passwords in the app first."
  answer=""
  if [ "$YES" = 1 ]; then
    answer=yes
  elif [ "$DRY" != 1 ]; then
    printf 'Type "yes" to continue: '
    read -r answer || answer=""
  fi
  if [ "$DRY" = 1 ]; then
    echo "[dry-run] rm -rf $PREFIX $WORKDIR_PARENT"
  elif [ "$answer" = yes ]; then
    rm -rf "$PREFIX" "$WORKDIR_PARENT"
    echo "Removed $PREFIX and $WORKDIR_PARENT."
  else
    echo "Not confirmed, nothing removed."
  fi
  echo
fi

echo "Log files are not removed. Old logs:"
echo "  $HOME/Library/Logs/vp"
echo "  /var/log/vp"
echo "Next: install the app and enter the settings above, see deploy/macos/README.md."
