#!/bin/sh
set -eu

NAME=${APP_CONTAINER_NAME:-my-buddy-matt-nas}
APP_IMAGE=${APP_IMAGE:-my-buddy-matt:essentia}
DATA_VOLUME=${DATA_VOLUME:-my-buddy-matt-nas-data}
RUNTIME_ROOT=${ENRICHMENT_RUNTIME_ROOT:-"$HOME/.local/share/my-buddy-matt/essentia"}
MUSIC_SOURCE=${MUSIC_SOURCE:-/mnt/nas-music}
APP_PORT=${APP_PORT:-8888}
PUBLISH_PORT=${PUBLISH_PORT:-$APP_PORT}
APP_BASE_URL=${APP_BASE_URL:-http://127.0.0.1:$APP_PORT}
ENRICHMENT_POLL_SECONDS=${ENRICHMENT_POLL_SECONDS:-1}
EXPECTED_AUTHORITIES=${EXPECTED_AUTHORITIES:-'127.0.0.1:8888,localhost:8888,[::1]:8888,dev-server:8888,dev-server.local:8888,100.126.54.84:8888,10.10.10.21:8888'}
SITE_PACKAGES="$RUNTIME_ROOT/venv/lib/python3.12/site-packages"

if [ ! -d "$SITE_PACKAGES/essentia" ] || [ ! -d "$SITE_PACKAGES/numpy" ] || [ ! -d "$RUNTIME_ROOT/models" ]; then
    echo "WARNING: missing pinned runtime at $RUNTIME_ROOT; expected venv/lib/python3.12/site-packages and models/. The app will start, but Enrichment will report a setup failure." >&2
fi
if ! docker image inspect "$APP_IMAGE" >/dev/null 2>&1; then
    echo "Missing app image $APP_IMAGE; build it before running this launcher." >&2
    exit 1
fi
if docker container inspect "$NAME" >/dev/null 2>&1; then
    echo "Container $NAME already exists; preserve and rename it before recreating." >&2
    exit 1
fi

# The app and Enrichment supervisor are both inside this container. Only the
# pinned Python packages and models are mounted, read-only; host /usr, /lib,
# /lib64, the repository, and the Docker socket are never mounted.
docker run -d --pull=never \
  --name "$NAME" \
  --restart unless-stopped \
  -p "$PUBLISH_PORT:$APP_PORT" \
  -e PORT="$APP_PORT" \
  -e MUSIC_DIR=/music \
  -e DATA_DIR=/data \
  -e EXPECTED_AUTHORITIES="$EXPECTED_AUTHORITIES" \
  -e APP_BASE_URL="$APP_BASE_URL" \
  -e ENRICHMENT_POLL_SECONDS="$ENRICHMENT_POLL_SECONDS" \
  -e ENRICHMENT_OPT_OUT_FILE=/data/enrichment/opt-out \
  -v "$RUNTIME_ROOT":/opt/essentia:ro \
  -v "$MUSIC_SOURCE":/music:ro \
  -v "$DATA_VOLUME":/data \
  "$APP_IMAGE"
