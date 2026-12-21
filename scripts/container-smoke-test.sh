#!/usr/bin/env bash
set -euo pipefail

IMAGE="${IMAGE:-my-buddy-matt:smoke}"
WORKDIR="$(mktemp -d)"
CONTAINER_1=""
CONTAINER_2=""

cleanup() {
  if [[ -n "$CONTAINER_1" ]]; then
    docker rm -f "$CONTAINER_1" >/dev/null 2>&1 || true
  fi
  if [[ -n "$CONTAINER_2" ]]; then
    docker rm -f "$CONTAINER_2" >/dev/null 2>&1 || true
  fi
  chmod -R u+w "$WORKDIR" >/dev/null 2>&1 || true
  rm -rf "$WORKDIR"
}
trap cleanup EXIT

if [[ "${SKIP_BUILD:-0}" != "1" ]]; then
  docker build -t "$IMAGE" .
fi

MUSIC_DIR="$WORKDIR/music"
DATA_DIR="$WORKDIR/data"
mkdir -p "$MUSIC_DIR" "$DATA_DIR"
printf 'original music file\n' > "$MUSIC_DIR/sentinel.txt"
chmod -R a-w "$MUSIC_DIR"

start_container() {
  local name="$1"
  docker run -d --name "$name" \
    -p 127.0.0.1::8080 \
    -v "$MUSIC_DIR:/music:ro" \
    -v "$DATA_DIR:/data" \
    "$IMAGE" >/dev/null
  local endpoint
  endpoint="$(docker port "$name" 8080/tcp | head -n 1)"
  echo "${endpoint##*:}"
}

wait_for_ready() {
  local container="$1"
  local endpoint
  for _ in $(seq 1 60); do
    endpoint="$(docker port "$container" 8080/tcp 2>/dev/null | head -n 1 || true)"
    if [[ -n "$endpoint" ]]; then
      local port="${endpoint##*:}"
      if curl -fsS "http://127.0.0.1:$port/healthz" >/dev/null 2>&1; then
        echo "$port"
        return 0
      fi
    fi
    sleep 0.5
  done
  docker logs "$container" >&2 || true
  echo "container did not become ready" >&2
  return 1
}

snapshot_music() {
  find "$MUSIC_DIR" -mindepth 1 -printf '%P %s %T@\n' | sort
}

MUSIC_BEFORE="$(snapshot_music)"

CONTAINER_1="matt-smoke-$$-1"
start_container "$CONTAINER_1" >/dev/null
PORT_1="$(wait_for_ready "$CONTAINER_1")"

PAGE="$(curl -fsS "http://127.0.0.1:$PORT_1/")"
grep -q "Your Library is empty" <<< "$PAGE"
grep -q "No playable Tracks" <<< "$PAGE"
grep -q 'id="player"' <<< "$PAGE"
curl -fsS "http://127.0.0.1:$PORT_1/static/htmx.min.js" >/dev/null
curl -fsS "http://127.0.0.1:$PORT_1/static/app.js" >/dev/null

STATUS_1="$(curl -fsS "http://127.0.0.1:$PORT_1/api/status")"
grep -q '"display_name":"Host"' <<< "$STATUS_1"
grep -q '"user_count":1' <<< "$STATUS_1"

test -f "$DATA_DIR/app.db"
MUSIC_AFTER="$(snapshot_music)"
if [[ "$MUSIC_BEFORE" != "$MUSIC_AFTER" ]]; then
  echo "music folder was modified" >&2
  exit 1
fi

docker rm -f "$CONTAINER_1" >/dev/null
CONTAINER_1=""

CONTAINER_2="matt-smoke-$$-2"
start_container "$CONTAINER_2" >/dev/null
PORT_2="$(wait_for_ready "$CONTAINER_2")"

STATUS_2="$(curl -fsS "http://127.0.0.1:$PORT_2/api/status")"
if [[ "$STATUS_1" != "$STATUS_2" ]]; then
  echo "Host User data did not persist across restart" >&2
  echo "before: $STATUS_1" >&2
  echo "after:  $STATUS_2" >&2
  exit 1
fi
curl -fsS "http://127.0.0.1:$PORT_2/" | grep -q "Your Library is empty"

echo "container smoke test passed"
