#!/usr/bin/env bash
# Tests uninstall-launchd.sh with stub launchctl/pgrep and a temporary HOME (runs on Linux and macOS).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/../uninstall-launchd.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
assert_contains() { grep -qF -- "$2" <<<"$1" || fail "expected output to contain: $2"; }
assert_not_contains() { if grep -qF -- "$2" <<<"$1"; then fail "output must not contain: $2"; fi; }

export HOME="$tmp/home"
export VP_LEGACY_PREFIX="$tmp/opt-vp"
export VP_LEGACY_STATE_DIR="$tmp/var-lib-vp"
export VP_UNINSTALL_ALLOW_NON_DARWIN=1
export LAUNCHCTL="$tmp/launchctl"
export PGREP="$tmp/pgrep"
calls="$tmp/launchctl.log"
uid="$(id -u)"

cat > "$LAUNCHCTL" <<STUB
#!/usr/bin/env bash
echo "\$*" >> "$calls"
exit 3
STUB
printf '#!/usr/bin/env bash\nexit 1\n' > "$PGREP"
chmod +x "$LAUNCHCTL" "$PGREP"

labels=(com.tree4free.vp.encoder com.tree4free.vp.hash-worker)
setup() {
  rm -rf "$HOME" "$VP_LEGACY_PREFIX" "$VP_LEGACY_STATE_DIR"
  : > "$calls"
  mkdir -p "$HOME/Library/LaunchAgents" "$VP_LEGACY_PREFIX/etc" "$VP_LEGACY_STATE_DIR/encoder"
  for l in "${labels[@]}"; do : > "$HOME/Library/LaunchAgents/$l.plist"; done
  cat > "$VP_LEGACY_PREFIX/etc/vp.env" <<ENV
# comment
VP_NATS_URL=tls://nas.local:4222
VP_NATS_CA_FILE="/opt/vp/etc/nats-ca.pem"
export VP_NATS_USER=encoder
VP_NATS_PASSWORD=s3cr3t-do-not-print
VP_STORAGE_ROOT=/Volumes/videos
VP_INSTANCE=macmini
VP_FFMPEG=/opt/homebrew/bin/ffmpeg
\$(touch $tmp/sourced)
ENV
}

# 1. Normal run: bootout for both labels, plists gone, settings shown, no password.
setup
out="$("$script" 2>&1)"
for l in "${labels[@]}"; do
  grep -qxF "bootout gui/$uid/$l" "$calls" || fail "missing bootout for $l"
  [ ! -e "$HOME/Library/LaunchAgents/$l.plist" ] || fail "plist not removed: $l"
done
assert_contains "$out" "VP_NATS_URL=tls://nas.local:4222"
assert_contains "$out" "VP_NATS_CA_FILE=/opt/vp/etc/nats-ca.pem"
assert_contains "$out" "VP_NATS_USER=encoder"
assert_contains "$out" "VP_STORAGE_ROOT=/Volumes/videos"
assert_contains "$out" "VP_INSTANCE=macmini"
assert_contains "$out" "VP_NATS_PASSWORD is set"
assert_not_contains "$out" "s3cr3t-do-not-print"
assert_not_contains "$out" "VP_FFMPEG"
[ ! -e "$tmp/sourced" ] || fail "env file was sourced"
[ -d "$VP_LEGACY_PREFIX" ] || fail "prefix removed without --purge"

# 2. Second run is a no-op and succeeds.
"$script" >/dev/null 2>&1 || fail "second run failed"
[ -d "$VP_LEGACY_PREFIX" ] || fail "prefix removed without --purge (second run)"

# 3. --dry-run changes nothing.
setup
out="$("$script" --dry-run 2>&1)"
assert_contains "$out" "[dry-run]"
[ ! -s "$calls" ] || fail "dry run called launchctl"
for l in "${labels[@]}"; do
  [ -e "$HOME/Library/LaunchAgents/$l.plist" ] || fail "dry run removed plist: $l"
done

# 4. System plists are only reported without --system, and removed with it (when running as root).
setup
mkdir -p "$tmp/daemons"
: > "$tmp/daemons/${labels[0]}.plist"
out="$(VP_LAUNCHDAEMONS_DIR="$tmp/daemons" "$script" 2>&1)"
assert_contains "$out" "--system"
[ -e "$tmp/daemons/${labels[0]}.plist" ] || fail "system plist removed without --system"
if [ "$(id -u)" = 0 ]; then
  VP_LAUNCHDAEMONS_DIR="$tmp/daemons" "$script" --system >/dev/null 2>&1 || fail "--system run failed"
  [ ! -e "$tmp/daemons/${labels[0]}.plist" ] || fail "system plist not removed with --system"
  grep -qxF "bootout system/${labels[0]}" "$calls" || fail "missing system bootout"
fi
if [ "$(id -u)" != 0 ]; then
  if VP_LAUNCHDAEMONS_DIR="$tmp/daemons" "$script" --system >/dev/null 2>&1; then fail "--system without root accepted"; fi
fi

# 5. --purge without --yes and without input does not delete.
setup
"$script" --purge </dev/null >/dev/null 2>&1 || fail "purge run failed"
[ -d "$VP_LEGACY_PREFIX" ] || fail "purge without confirmation removed prefix"
[ -d "$VP_LEGACY_STATE_DIR" ] || fail "purge without confirmation removed state dir"

# 6. --purge --yes deletes.
setup
"$script" --purge --yes >/dev/null 2>&1 || fail "purge --yes failed"
[ ! -e "$VP_LEGACY_PREFIX" ] || fail "prefix still there after --purge --yes"
[ ! -e "$VP_LEGACY_STATE_DIR" ] || fail "state dir still there after --purge --yes"

# 7. Running processes are reported.
setup
printf '#!/usr/bin/env bash\necho "123 vp-encoder"\nexit 0\n' > "$PGREP"
out="$("$script" 2>&1)"
assert_contains "$out" "still running"

# 8. Unknown option.
if "$script" --bogus >/dev/null 2>&1; then fail "unknown option accepted"; fi

echo "ok"
