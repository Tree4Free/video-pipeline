#!/usr/bin/env bash
# Tests select-runner.sh with fixtures and a fake `gh` (runs on Linux and macOS).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/../select-runner.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$tmp/bin"
export GITHUB_REPOSITORY="Tree4Free/video-pipeline"
export GITHUB_OUTPUT="$tmp/output"
export GITHUB_STEP_SUMMARY="$tmp/summary"
export GH_FAKE_DIR="$tmp"

# run <fixture-name|-> [VAR=value ...]: runs the script, sets $log; $tmp/output and $tmp/summary hold the results.
run() {
  local fixture="$1"
  shift
  : >"$GITHUB_OUTPUT"
  : >"$GITHUB_STEP_SUMMARY"
  local -a envs=(MODE=auto "LABELS_AMD64=self-hosted,Linux,X64" LABELS_ARM64= ARM64_FALLBACK=ubuntu-24.04-arm EVENT_NAME=push)
  [ "$fixture" = "-" ] || envs+=("RUNNERS_FILE=$tmp/$fixture.json")
  log="$(env "${envs[@]}" "$@" "$script" 2>&1)" || fail "script exited non-zero: $log"
}

# out_is <key> <json>: compares an output value as JSON.
out_is() {
  local value
  value="$(sed -n "s/^$1=//p" "$GITHUB_OUTPUT")"
  [ "$(jq -c . <<<"$value")" = "$2" ] || fail "output $1: expected $2, got $value"
}
kind_is() { [ "$(sed -n "s/^$1_kind=//p" "$GITHUB_OUTPUT")" = "$2" ] || fail "kind $1: expected $2"; }
summary_has() { grep -qF -- "$1" "$GITHUB_STEP_SUMMARY" || fail "summary lacks: $1"; }
log_has() { grep -qF -- "$1" <<<"$log" || fail "log lacks: $1"; }
log_lacks() { if grep -qF -- "$1" <<<"$log"; then fail "log must not contain: $1"; fi; }

runner() { # runner <status> <busy> <label>...
  local status="$1" busy="$2"
  shift 2
  jq -nc --arg s "$status" --argjson b "$busy" '$ARGS.positional | {status: $s, busy: $b, labels: map({name: .})}' --args "$@"
}
fixture() { # fixture <name> <runner-json>...
  local name="$1"
  shift
  printf '%s\n' "$@" | jq -sc '{total_count: length, runners: .}' >"$tmp/$name.json"
}

fixture idle "$(runner online false self-hosted Linux X64)"
fixture busy "$(runner online true self-hosted Linux X64)"
fixture offline "$(runner offline false self-hosted Linux X64)"
fixture arm-only "$(runner online false self-hosted Linux ARM64)"
fixture lowercase "$(runner online false self-hosted linux x64)"
fixture several "$(runner offline false self-hosted Linux X64)" "$(runner online true self-hosted Linux X64)" "$(runner online false self-hosted Linux X64)"
fixture both "$(runner online false self-hosted Linux X64)" "$(runner online false self-hosted Linux ARM64 vp)"
echo "not json" >"$tmp/invalid-json.json"

# --- no lookup needed ---
run - MODE=github
out_is amd64 '"ubuntu-24.04"'; out_is arm64 '"ubuntu-24.04-arm"'; kind_is amd64 github
summary_has "forced"

run - MODE=self-hosted
out_is amd64 '["self-hosted","Linux","X64"]'; kind_is amd64 self-hosted
out_is arm64 '"ubuntu-24.04-arm"'; kind_is arm64 github
summary_has "nicht konfiguriert"

run - MODE=auto GH_TOKEN=
out_is amd64 '"ubuntu-24.04"'; summary_has "kein Token"

run - MODE=self-hosted EVENT_NAME=pull_request
out_is amd64 '"ubuntu-24.04"'; kind_is amd64 github; summary_has "pull_request"

run - MODE=bogus GH_TOKEN=
log_has "Unknown IMAGES_RUNNER_MODE"; out_is amd64 '"ubuntu-24.04"'; summary_has "kein Token"

run - MODE=self-hosted 'LABELS_AMD64=self-hosted,"x"'
log_has "::warning::"; out_is amd64 '"ubuntu-24.04"'; summary_has "ungueltige Labels"

run - MODE=self-hosted LABELS_AMD64=
kind_is amd64 github; summary_has "nicht konfiguriert"

# --- lookup via fixture ---
run idle GH_TOKEN=secret-token
out_is amd64 '["self-hosted","Linux","X64"]'; kind_is amd64 self-hosted; summary_has "| online |"
out_is arm64 '"ubuntu-24.04-arm"'

run busy GH_TOKEN=secret-token
kind_is amd64 self-hosted; summary_has "beschaeftigt"

run offline GH_TOKEN=secret-token
out_is amd64 '"ubuntu-24.04"'; summary_has "offline/nicht gefunden"

run arm-only GH_TOKEN=secret-token
kind_is amd64 github

run lowercase GH_TOKEN=secret-token
kind_is amd64 self-hosted

run several GH_TOKEN=secret-token
kind_is amd64 self-hosted; summary_has "| online |"

run both GH_TOKEN=secret-token LABELS_ARM64=self-hosted,Linux,ARM64
out_is arm64 '["self-hosted","Linux","ARM64"]'; kind_is arm64 self-hosted; kind_is amd64 self-hosted

run idle GH_TOKEN=secret-token LABELS_ARM64=self-hosted,Linux,ARM64
out_is arm64 '"ubuntu-24.04-arm"'; kind_is arm64 github

run idle GH_TOKEN=secret-token ARM64_FALLBACK=ubuntu-24.04
out_is arm64 '"ubuntu-24.04"'

run idle GH_TOKEN=secret-token EVENT_NAME=pull_request
kind_is amd64 github

run invalid-json GH_TOKEN=secret-token
out_is amd64 '"ubuntu-24.04"'; out_is arm64 '"ubuntu-24.04-arm"'; summary_has "API-Fehler"; log_has "::warning::"

# --- lookup via fake gh (error, hang, success), token must never be printed ---
cat >"$tmp/bin/gh" <<'STUB'
#!/usr/bin/env bash
case "${GH_FAKE:-}" in
  fail) echo "HTTP 401 for $GH_TOKEN" >&2; exit 1 ;;
  hang) sleep 30 ;;
  ok) cat "$GH_FAKE_DIR/idle.json" ;;
esac
STUB
chmod +x "$tmp/bin/gh"
export PATH="$tmp/bin:$PATH"

run - GH_TOKEN=secret-token GH_FAKE=fail
out_is amd64 '"ubuntu-24.04"'; summary_has "API-Fehler"; log_lacks "secret-token"

start="$(date +%s)"
run - GH_TOKEN=secret-token GH_FAKE=hang API_TIMEOUT=2
[ $(($(date +%s) - start)) -lt 20 ] || fail "timeout did not apply"
out_is amd64 '"ubuntu-24.04"'; summary_has "API-Fehler"

run - GH_TOKEN=secret-token GH_FAKE=ok
kind_is amd64 self-hosted; log_lacks "secret-token"

echo "OK"
