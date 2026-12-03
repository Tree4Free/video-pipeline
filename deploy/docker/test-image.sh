#!/usr/bin/env bash
# Smoke-Tests für ein gebautes Service-Image (lokal und in .github/workflows/images.yml).
#
#   deploy/docker/test-image.sh <service> <image> [<erwarteter-commit>]
#
# <erwarteter-commit>: optional, der per Build-Arg VP_GIT_COMMIT übergebene Commit (voll oder
#   kurz). Ohne Angabe wird nur geprüft, dass ein Commit im Image steht (Label, Web-UI).
#
# <service>: analyzer | encoder | sorter | catalog | hash-service
#
# Geprüft wird: Start des Binaries (`--version`), feste UID/GID, Größe der Rust-Images ohne FFmpeg,
# vorhandene Werkzeuge (ffmpeg/ffprobe/SvtAv1EncApp) samt kurzem Test-Encode,
# importierbare Hash-Bibliotheken, VAAPI-Unterstützung von FFmpeg, die Web-UI im Catalog-Image samt
# eingebettetem Commit und das Label org.opencontainers.image.revision (alle Images) sowie der
# Build-Commit im Hash-Service-Paket (#367).
# Der Hash-Service wird nur per `--version`/`--help` geprüft (kein NATS im Smoke-Test).
set -euo pipefail

service="${1:?Aufruf: test-image.sh <service> <image>}"
image="${2:?Aufruf: test-image.sh <service> <image>}"
expected_commit="${3:-}"
if [[ -n "$expected_commit" && ! "$expected_commit" =~ ^[0-9a-f]{7,40}$ ]]; then
  echo "Ungültiger Commit: ${expected_commit}" >&2
  exit 2
fi

# Feste UID/GID (Design-Doc 11.1, Berechtigungen); per Build-Arg VP_UID/VP_GID änderbar.
expected_user="${VP_UID:-568}:${VP_GID:-568}"
# Obergrenze für Rust-Images ohne FFmpeg (Akzeptanzkriterium Issue #7).
max_static_bytes=$((50 * 1024 * 1024))

failures=0
pass() { printf '  ok    %s\n' "$1"; }
fail() { printf '  FEHLER %s\n' "$1" >&2; failures=$((failures + 1)); }

check() {
  local name="$1"
  shift
  local out
  if out="$("$@" 2>&1)"; then
    pass "$name"
  else
    fail "$name"
    printf '%s\n' "$out" | sed 's/^/        /' >&2
  fi
}

# Prüft, dass ein Befehl erfolgreich ist und die Ausgabe ein Muster enthält.
check_output() {
  local name="$1" pattern="$2"
  shift 2
  local out
  if out="$("$@" 2>&1)" && grep -qE -- "$pattern" <<<"$out"; then
    pass "$name"
  else
    fail "$name (erwartet: /$pattern/)"
    printf '%s\n' "$out" | sed 's/^/        /' >&2
  fi
}

run() { docker run --rm "$@"; }

echo "Teste ${service}: ${image}"

user="$(docker image inspect -f '{{.Config.User}}' "$image")"
if [[ "$user" == "$expected_user" ]]; then
  pass "läuft als ${expected_user}"
else
  fail "Image-User ist '${user}', erwartet '${expected_user}'"
fi

case "$service" in
  analyzer | encoder | sorter)
    # Der Service braucht NATS und endet sonst nach dem Verbindungs-Timeout; `--version`
    # prüft, dass das Binary im Image startet (der echte Start ist in den Smoke-Tests, #84).
    check_output "Binary startet" "vp-${service} " run "$image" --version
    ;;
  catalog)
    # Ohne VP_CATALOG_PASSWORD_HASH muss der Server bewusst abbrechen.
    if out="$(run "$image" 2>&1)"; then
      fail "Start ohne VP_CATALOG_PASSWORD_HASH wird abgelehnt"
    elif grep -q "VP_CATALOG_PASSWORD_HASH" <<<"$out"; then
      pass "Start ohne VP_CATALOG_PASSWORD_HASH wird abgelehnt"
    else
      fail "Start ohne Hash bricht nicht mit klarer Meldung ab"
      printf '%s\n' "$out" | sed 's/^/        /' >&2
    fi
    check_output "hash-password erzeugt argon2-Hash" '^[$]argon2id[$]' \
      bash -c "printf 'geheim\n' | docker run --rm -i '$image' hash-password"
    # Die Web-UI ist im Image (distroless: keine Shell, deshalb docker create + cp).
    cid="$(docker create "$image")"
    check_output "Web-UI im Image (index.html)" "<html" \
      docker cp "${cid}:/usr/share/vp/web/index.html" -
    # Der Commit steckt im Bundle (Vite `define`, 12 Zeichen).
    ui_pattern='[0-9a-f]{12}'
    [[ -n "$expected_commit" ]] && ui_pattern="${expected_commit:0:12}"
    check_output "Web-UI enthält den Build-Commit" "$ui_pattern" \
      bash -c "docker cp '${cid}:/usr/share/vp/web' - | tar -xO | grep -aoE -m1 '${ui_pattern}' || true"
    docker rm -f "$cid" >/dev/null
    check_output "VP_CATALOG_WEB_DIR zeigt auf die Web-UI" '^VP_CATALOG_WEB_DIR=/usr/share/vp/web$' \
      docker image inspect -f '{{range .Config.Env}}{{println .}}{{end}}' "$image"
    ;;
  hash-service)
    # Die Rollen verbinden sich beim Start mit NATS (und der Matcher braucht /state): ein echter Start
    # gehört in die E2E-Tests (#49/#173), nicht in den Image-Smoke-Test ohne Broker.
    check_output "Binary startet (--version)" "^vp-hash-service " run "$image" --version
    check_output "Rollen worker und matcher bekannt" "[{]worker,matcher[}]" run "$image" --help
    check_output "Standardrolle ist worker" '^\["worker"\]$' \
      docker image inspect -f '{{json .Config.Cmd}}' "$image"
    if run "$image" unbekannt >/dev/null 2>&1; then
      fail "unbekannte Rolle wird abgelehnt"
    else
      pass "unbekannte Rolle wird abgelehnt"
    fi
    check "vpdq, pdqhash, faiss importierbar" \
      run --entrypoint python "$image" -c 'import faiss, numpy, pdqhash, vpdq'
    # Der Build-Commit steckt als Datei im Wheel (BUILD_COMMIT, #367), 12 Zeichen.
    build_pattern='^([0-9a-f]{7,12}(-dirty)?|unknown)$'
    [[ -n "$expected_commit" ]] && build_pattern="^${expected_commit:0:12}$"
    check_output "Build-Commit im Paket (hash_service.build_info)" "$build_pattern" \
      run --entrypoint python "$image" -c 'from hash_service.build_info import commit; print(commit())'
    ;;
  *)
    echo "Unbekannter Service: ${service}" >&2
    exit 2
    ;;
esac

# Label org.opencontainers.image.revision (Build-Arg VP_GIT_COMMIT) aller Images.
label_pattern='^[0-9a-f]{7,40}$'
[[ -n "$expected_commit" ]] && label_pattern="^${expected_commit}"
check_output "Label org.opencontainers.image.revision" "$label_pattern" \
  docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$image"

case "$service" in
  catalog)
    size="$(docker image inspect -f '{{.Size}}' "$image")"
    if ((size < max_static_bytes)); then
      pass "Image-Größe $((size / 1024 / 1024)) MB < 50 MB"
    else
      fail "Image-Größe $((size / 1024 / 1024)) MB >= 50 MB"
    fi
    if run --entrypoint ffprobe "$image" -version >/dev/null 2>&1; then
      fail "enthält kein FFmpeg"
    else
      pass "enthält kein FFmpeg"
    fi
    ;;
  analyzer | encoder | sorter | hash-service)
    check_output "ffprobe vorhanden" "ffprobe version" run --entrypoint ffprobe "$image" -version
    check_output "ffmpeg vorhanden" "ffmpeg version" run --entrypoint ffmpeg "$image" -version
    ;;
esac

case "$service" in
  encoder | hash-service)
    check_output "ffmpeg mit VAAPI" "vaapi" run --entrypoint ffmpeg "$image" -hide_banner -hwaccels
    ;;
esac

if [[ "$service" == "encoder" ]]; then
  check_output "SvtAv1EncApp vorhanden" "SVT-AV1" run --entrypoint SvtAv1EncApp "$image" --version
  # Kurzer Test-Encode wie im Encoder-Profil (Design-Doc 6.3): FFmpeg -> y4m -> SvtAv1EncApp.
  check "Test-Encode über Pipe" run --entrypoint sh "$image" -euc '
    ffmpeg -v error -f lavfi -i testsrc2=size=320x180:rate=25 -frames:v 10 \
      -pix_fmt yuv420p10le -strict -1 -f yuv4mpegpipe - \
      | SvtAv1EncApp -i stdin --speed faster -b /tmp/out.ivf >/dev/null 2>&1
    test -s /tmp/out.ivf
    ffprobe -v error -select_streams v:0 -show_entries stream=codec_name -of csv=p=0 /tmp/out.ivf \
      | grep -qx av1'
fi

if ((failures > 0)); then
  echo "${failures} Prüfung(en) fehlgeschlagen" >&2
  exit 1
fi
echo "Alle Prüfungen bestanden"
