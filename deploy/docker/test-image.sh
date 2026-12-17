#!/usr/bin/env bash
# Smoke test of a built image.
#   test-image.sh server <image> <commit>
#   test-image.sh worker <image> <commit>
set -euo pipefail

kind="${1:?kind (server|worker)}"
image="${2:?image}"
commit="${3:?commit}"
short="${commit:0:12}"

case "$kind" in
  server)
    version="$(docker run --rm "$image" --version)"
    echo "$version"
    grep -q "$short" <<<"$version" || { echo "the version does not name commit $short" >&2; exit 1; }
    docker run --rm --entrypoint ffprobe "$image" -hide_banner -version >/dev/null
    name="vp-smoke-$$"
    docker run -d --name "$name" -p 127.0.0.1:18080:8080 "$image" >/dev/null
    trap 'docker logs "$name" | tail -50; docker rm -f "$name" >/dev/null' EXIT
    for _ in $(seq 1 60); do
      if curl -fsS http://127.0.0.1:18080/health >/dev/null 2>&1; then break; fi
      sleep 1
    done
    grep -q '"status":"ok"' <<<"$(curl -fsS http://127.0.0.1:18080/health)"
    grep -q "Video Pipeline" <<<"$(curl -fsS http://127.0.0.1:18080/)"
    curl -fsS http://127.0.0.1:18080/static/app.css >/dev/null
    # The FAISS index came up (the dashboard reports it once it is built).
    for _ in $(seq 1 30); do
      if grep -q "Duplicate index: 0 videos" <<<"$(curl -fsS http://127.0.0.1:18080/)"; then break; fi
      sleep 1
    done
    grep -q "Duplicate index: 0 videos" <<<"$(curl -fsS http://127.0.0.1:18080/)"
    # Runs as the TrueNAS apps user.
    test "$(docker exec "$name" id -u)" = 568
    # The image's health check passes, also with a changed listen port.
    health="$(docker inspect --format '{{index .Config.Healthcheck.Test 3}}' "$image")"
    docker exec "$name" sh -c "$health"
    other="vp-smoke-port-$$"
    docker run -d --name "$other" -e VP_LISTEN=0.0.0.0:8888 "$image" >/dev/null
    trap 'docker logs "$name" | tail -50; docker rm -f "$name" "$other" >/dev/null' EXIT
    for _ in $(seq 1 60); do
      if docker exec "$other" sh -c "$health" 2>/dev/null; then break; fi
      sleep 1
    done
    docker exec "$other" sh -c "$health"
    ;;
  worker)
    version="$(docker run --rm "$image" --version)"
    echo "$version"
    grep -q "$short" <<<"$version" || { echo "the version does not name commit $short" >&2; exit 1; }
    docker run --rm --entrypoint ffmpeg "$image" -hide_banner -version >/dev/null
    ;;
  *)
    echo "unknown kind $kind" >&2
    exit 2
    ;;
esac
echo "smoke test passed: $kind"
