#!/usr/bin/env bash
# Chooses the `runs-on` value per platform for the Images workflow (#413): the self-hosted runner if it is
# online, else a GitHub-hosted runner. Every failure ends in the GitHub-hosted fallback, never in an abort.
#
# Environment:
#   MODE            auto | github | self-hosted (unknown value: warning, treated as auto)
#   LABELS_AMD64    comma-separated labels of the self-hosted amd64 runner (empty: none)
#   LABELS_ARM64    comma-separated labels of a self-hosted arm64 runner (empty: none)
#   ARM64_FALLBACK  GitHub-hosted runner for arm64 (default ubuntu-24.04-arm)
#   EVENT_NAME      github.event_name; pull_request always selects GitHub-hosted
#   GH_TOKEN        optional token that may read the repository's runners (mode auto only; never printed)
#   GITHUB_REPOSITORY, GITHUB_OUTPUT, GITHUB_STEP_SUMMARY
#   RUNNERS_FILE    tests only: API response (JSON documents, one per page) instead of the API call
#   API_TIMEOUT     seconds for the API call (default 30)
set -euo pipefail

mode="${MODE:-auto}"
labels_amd64="${LABELS_AMD64:-}"
labels_arm64="${LABELS_ARM64:-}"
arm64_fallback="${ARM64_FALLBACK:-ubuntu-24.04-arm}"
event="${EVENT_NAME:-}"
token="${GH_TOKEN:-}"
out="${GITHUB_OUTPUT:-/dev/stdout}"
summary="${GITHUB_STEP_SUMMARY:-/dev/null}"
api_timeout="${API_TIMEOUT:-30}"
label_re='^[A-Za-z0-9._-]+$'

warn() { echo "::warning::$*"; }

case "$mode" in
  auto | github | self-hosted) ;;
  *)
    warn "Unknown IMAGES_RUNNER_MODE, using auto."
    mode=auto
    ;;
esac

if ! [[ "$arm64_fallback" =~ $label_re ]]; then
  warn "Invalid ARM64_RUNNER value, using ubuntu-24.04-arm."
  arm64_fallback="ubuntu-24.04-arm"
fi

# Normalizes a comma-separated label list into a JSON array in $parsed; returns 1 if a label is invalid.
parsed="[]"
parse_labels() {
  local raw="$1" item
  local -a items=()
  parsed="[]"
  raw="${raw//[[:space:]]/}"
  [ -n "$raw" ] || return 0
  IFS=',' read -r -a items <<<"$raw"
  for item in "${items[@]}"; do
    [[ "$item" =~ $label_re ]] || return 1
  done
  parsed="$(jq -nc '$ARGS.positional' --args "${items[@]}")"
}

# The runner list is fetched once, only if some platform needs the check.
runners="[]"
api_failed=0
fetch_runners() {
  local raw rc=0
  raw="$(mktemp)"
  if [ -n "${RUNNERS_FILE:-}" ]; then
    cat "$RUNNERS_FILE" >"$raw" || rc=1
  else
    timeout "$api_timeout" gh api --paginate "repos/${GITHUB_REPOSITORY}/actions/runners?per_page=100" \
      >"$raw" 2>/dev/null || rc=1
  fi
  if [ "$rc" -eq 0 ]; then
    runners="$(jq -sc '[.[] | .runners[] | {status, busy, labels: [.labels[].name | ascii_downcase]}]' "$raw" 2>/dev/null)" || rc=1
  fi
  rm -f "$raw"
  if [ "$rc" -ne 0 ]; then
    api_failed=1
    runners="[]"
    warn "Runner status lookup failed (API error, timeout or invalid response); using GitHub-hosted runners."
  fi
}

# decide <platform> <labels-csv> <github-runs-on>; sets $runs_on (JSON), $kind, $reason.
runs_on=""
kind=""
reason=""
decide() {
  local platform="$1" csv="$2" gh_runner="$3" want idle busy
  kind="github"
  runs_on="$(jq -nc --arg r "$gh_runner" '$r')"
  if [ "$event" = "pull_request" ]; then
    reason="pull_request"
    return 0
  fi
  if [ "$mode" = "github" ]; then
    reason="forced"
    return 0
  fi
  if ! parse_labels "$csv"; then
    reason="ungueltige Labels"
    warn "Invalid characters in the ${platform} runner labels; using the GitHub-hosted runner."
    return 0
  fi
  if [ "$parsed" = "[]" ]; then
    reason="nicht konfiguriert"
    return 0
  fi
  local labels="$parsed"
  if [ "$mode" = "self-hosted" ]; then
    kind="self-hosted"
    runs_on="$labels"
    reason="forced"
    return 0
  fi
  if [ -z "$token" ]; then
    reason="kein Token"
    return 0
  fi
  if [ "$api_failed" -eq 1 ]; then
    reason="API-Fehler"
    return 0
  fi
  want="$(jq -c 'map(ascii_downcase)' <<<"$labels")"
  idle="$(jq --argjson want "$want" '[.[] | select(.status == "online" and (.busy | not) and (. as $r | all($want[]; . as $w | $r.labels | index($w) != null)))] | length' <<<"$runners")"
  busy="$(jq --argjson want "$want" '[.[] | select(.status == "online" and .busy and (. as $r | all($want[]; . as $w | $r.labels | index($w) != null)))] | length' <<<"$runners")"
  if [ "$idle" -gt 0 ]; then
    kind="self-hosted"
    runs_on="$labels"
    reason="online"
  elif [ "$busy" -gt 0 ]; then
    # Waiting briefly for the only runner beats shifting every second run to paid GitHub minutes.
    kind="self-hosted"
    runs_on="$labels"
    reason="online, beschaeftigt - wartet"
  else
    reason="offline/nicht gefunden"
  fi
}

# Fetch only when a decision depends on it.
if [ "$mode" = "auto" ] && [ "$event" != "pull_request" ] && [ -n "$token" ]; then
  if { parse_labels "$labels_amd64" && [ "$parsed" != "[]" ]; } || { parse_labels "$labels_arm64" && [ "$parsed" != "[]" ]; }; then
    fetch_runners
  fi
fi

{
  echo "### Runner-Auswahl (Modus: ${mode})"
  echo
  echo "| Plattform | runs-on | Art | Grund |"
  echo "|---|---|---|---|"
} >>"$summary"

for platform in amd64 arm64; do
  if [ "$platform" = "amd64" ]; then
    decide amd64 "$labels_amd64" "ubuntu-24.04"
  else
    decide arm64 "$labels_arm64" "$arm64_fallback"
  fi
  {
    echo "${platform}=${runs_on}"
    echo "${platform}_kind=${kind}"
  } >>"$out"
  echo "| ${platform} | \`${runs_on}\` | ${kind} | ${reason} |" >>"$summary"
  echo "runner-selection: ${platform} -> ${runs_on} (${kind}; ${reason})"
done
