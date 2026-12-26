#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DOCKERFILE="${DOCKERFILE:-Dockerfile}"
MAX_WARM_SECONDS="${MAX_WARM_SECONDS:-300}"
MIN_SPEEDUP_PERCENT="${MIN_SPEEDUP_PERCENT:-20}"
RUN_ID="$$-$(date +%s)"
IMAGE="${IMAGE:-my-buddy-matt:cache-check-$RUN_ID}"
WORKDIR="$(mktemp -d)"
CONTEXT="$WORKDIR/context"
CONTAINER=""
RUNTIME_PORT=""
mkdir -p "$CONTEXT"

cleanup() {
  if [[ -n "$CONTAINER" ]]; then
    docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
  fi
  if [[ "${KEEP_IMAGES:-0}" != "1" ]]; then
    docker image rm -f "$IMAGE" >/dev/null 2>&1 || true
  fi
  rm -rf "$WORKDIR"
}
trap cleanup EXIT

# Modify a disposable context, never the contributor's checkout.
tar --exclude=.git --exclude=target -C "$ROOT" -cf - . | tar -C "$CONTEXT" -xf -

if [[ "${FORCE_STANDARD_BUILDER:-0}" == "1" ]] || ! docker buildx version >/dev/null 2>&1; then
  BUILD=(docker build)
  BUILDER="standard"
  export DOCKER_BUILDKIT=0
else
  BUILD=(docker buildx build --load --progress=plain)
  BUILDER="buildx"
fi

DEPENDENCY_COMMAND="cargo build --release --locked"
APPLICATION_COMMAND="cargo clean --release -p my-buddy-matt"
LAST_SECONDS=0
LAST_LOG=""

run_build() {
  local name="$1"
  local no_cache="$2"
  local started status
  local cache_args=()

  if [[ "$no_cache" == "1" ]]; then
    cache_args=(--no-cache)
  fi

  LAST_LOG="$WORKDIR/$name.log"
  echo "==> $name ($BUILDER builder)"
  started="$SECONDS"
  set +e
  "${BUILD[@]}" \
    -f "$CONTEXT/$DOCKERFILE" \
    -t "$IMAGE" \
    "${cache_args[@]}" \
    "$CONTEXT" 2>&1 | tee "$LAST_LOG"
  status=${PIPESTATUS[0]}
  set -e
  LAST_SECONDS=$((SECONDS - started))

  if [[ "$status" -ne 0 ]]; then
    echo "Build $name failed with status $status" >&2
    return "$status"
  fi
  echo "==> $name completed in ${LAST_SECONDS}s"
}

detect_step_state() {
  local log="$1"
  local stage="$2"
  local command="$3"

  if [[ "$BUILDER" == "buildx" ]]; then
    awk -v stage="$stage" -v command="$command" '
      index($0, "[" stage " ") && index($0, "] RUN ") && index($0, command) {
        found = 1
        match($0, /^#[0-9]+/)
        step = substr($0, RSTART, RLENGTH)
        if (index($0, "CACHED")) {
          state = "cached"
          exit
        }
        if (index($0, " DONE ") || index($0, "] DONE")) {
          state = "executed"
          exit
        }
        active = 1
        next
      }
      active && index($0, step " ") == 1 {
        if (index($0, "CACHED")) {
          state = "cached"
          exit
        }
        if (index($0, "DONE")) {
          state = "executed"
          exit
        }
      }
      END {
        if (state != "") print state
        else if (found) print "unknown"
        else print "missing"
      }
    ' "$log"
  else
    awk -v command="$command" '
      /^Step [0-9]+\/[0-9]+ : RUN / && index($0, ": RUN " command) {
        found = 1
        active = 1
        next
      }
      active && /^ ---> / {
        if (index($0, "Using cache")) state = "cached"
        else if (index($0, "Running in")) state = "executed"
        exit
      }
      END {
        if (state != "") print state
        else if (found) print "unknown"
        else print "missing"
      }
    ' "$log"
  fi
}

assert_step_state() {
  local log="$1"
  local stage="$2"
  local command="$3"
  local expected="$4"
  local label="$5"
  local actual
  actual="$(detect_step_state "$log" "$stage" "$command")"
  if [[ "$actual" != "$expected" ]]; then
    echo "$label: expected $stage step to be $expected, got $actual" >&2
    return 1
  fi
  echo "PASS: $label ($stage step $expected)"
}

assert_dependency_reused() {
  assert_step_state "$LAST_LOG" dependencies "$DEPENDENCY_COMMAND" cached "$1"
}

assert_application_rebuilt() {
  assert_step_state "$LAST_LOG" application "$APPLICATION_COMMAND" executed "$1"
}

start_runtime() {
  local name="$1"
  local runtime_dir="$WORKDIR/runtime-$name"
  local endpoint
  mkdir -p "$runtime_dir/music" "$runtime_dir/data"
  CONTAINER="matt-cache-check-$RUN_ID-$name"
  docker run -d --name "$CONTAINER" \
    -p 127.0.0.1::8080 \
    -v "$runtime_dir/music:/music:ro" \
    -v "$runtime_dir/data:/data" \
    "$IMAGE" >/dev/null

  for _ in $(seq 1 60); do
    endpoint="$(docker port "$CONTAINER" 8080/tcp 2>/dev/null | head -n 1 || true)"
    if [[ -n "$endpoint" ]]; then
      RUNTIME_PORT="${endpoint##*:}"
      if curl -fsS "http://127.0.0.1:$RUNTIME_PORT/healthz" >/dev/null 2>&1; then
        return 0
      fi
    fi
    sleep 0.5
  done
  docker logs "$CONTAINER" >&2 || true
  echo "Runtime for $name did not become ready" >&2
  return 1
}

stop_runtime() {
  docker rm -f "$CONTAINER" >/dev/null
  CONTAINER=""
  RUNTIME_PORT=""
}

check_http_marker() {
  local name="$1"
  local endpoint="$2"
  local marker="$3"
  local body
  start_runtime "$name"
  body="$(curl -fsS "http://127.0.0.1:$RUNTIME_PORT$endpoint")"
  if [[ "$body" != *"$marker"* ]]; then
    echo "$name runtime response did not contain the new marker: $marker" >&2
    return 1
  fi
  stop_runtime
  echo "PASS: $name runtime contains the new marker"
}

check_embedded_input() {
  local name="$1"
  local path="$2"
  local content="$3"
  local endpoint="$4"
  local marker="$5"
  printf '%s' "$content" >> "$CONTEXT/$path"
  run_build "$name" 0
  assert_dependency_reused "$name dependency reuse"
  assert_application_rebuilt "$name application rebuild"
  check_http_marker "$name" "$endpoint" "$marker"
}

# A unique valid manifest comment forces a cold dependency layer without
# --no-cache, which some standard builders do not populate for later builds.
printf '\n# Container build-cache verification run %s.\n' "$RUN_ID" >> "$CONTEXT/Cargo.toml"
echo "==> Creating a clean first build in $CONTEXT"
run_build first 0
FIRST_SECONDS="$LAST_SECONDS"
assert_step_state "$LAST_LOG" dependencies "$DEPENDENCY_COMMAND" executed "clean dependency build"
assert_step_state "$LAST_LOG" application "$APPLICATION_COMMAND" executed "clean application build"

run_build no-op 0
NO_OP_SECONDS="$LAST_SECONDS"
assert_dependency_reused "no-op build"
assert_step_state "$LAST_LOG" application "$APPLICATION_COMMAND" cached "no-op application reuse"
echo "PASS: no-op build reused dependency and application steps (${NO_OP_SECONDS}s)"

# Change only application source and prove the running binary contains it.
sed -i 's/^    "ok"$/    "ok-container-cache-source"/' "$CONTEXT/src/routes.rs"
grep -q 'ok-container-cache-source' "$CONTEXT/src/routes.rs"
run_build source-only 0
SOURCE_SECONDS="$LAST_SECONDS"
assert_dependency_reused "source-only build"
assert_application_rebuilt "source-only build"
check_http_marker source-only /healthz ok-container-cache-source

if (( FIRST_SECONDS > 0 )); then
  SPEEDUP_PERCENT=$((100 - (SOURCE_SECONDS * 100 / FIRST_SECONDS)))
else
  SPEEDUP_PERCENT=0
fi
echo "Source-only build: ${SOURCE_SECONDS}s; clean first build: ${FIRST_SECONDS}s; speedup: ${SPEEDUP_PERCENT}%"
if [[ "${ENFORCE_TIMING:-0}" == "1" ]]; then
  if (( FIRST_SECONDS == 0 )); then
    echo "Cannot enforce timing with a zero-second clean build" >&2
    exit 1
  fi
  if (( SOURCE_SECONDS > MAX_WARM_SECONDS )); then
    echo "Source-only build exceeded ${MAX_WARM_SECONDS}s" >&2
    exit 1
  fi
  if (( SPEEDUP_PERCENT < MIN_SPEEDUP_PERCENT )); then
    echo "Source-only build was less than ${MIN_SPEEDUP_PERCENT}% faster than the clean build" >&2
    exit 1
  fi
fi

check_embedded_input \
  template templates/base.html $'\n<!-- container-cache-template-marker -->\n' \
  / container-cache-template-marker
check_embedded_input \
  static static/app.js $'\n// container-cache-static-marker\n' \
  /static/app.js container-cache-static-marker
# A fresh database must contain the default Host plus this migration's Member.
check_embedded_input \
  migration migrations/0001_init.sql \
  $'\nINSERT INTO users (display_name, role) VALUES (\'Container Cache Verification\', \'member\');\n' \
  /api/status '"user_count":2'

printf '\n# Container build-cache verification.\n' >> "$CONTEXT/Cargo.toml"
run_build manifest-change 0
MANIFEST_SECONDS="$LAST_SECONDS"
assert_step_state "$LAST_LOG" dependencies "$DEPENDENCY_COMMAND" executed "manifest invalidation"
assert_application_rebuilt "manifest change"
echo "Manifest-change build time: ${MANIFEST_SECONDS}s"

printf '\n# Container build-cache verification.\n' >> "$CONTEXT/Cargo.lock"
run_build lockfile-change 0
LOCKFILE_SECONDS="$LAST_SECONDS"
assert_step_state "$LAST_LOG" dependencies "$DEPENDENCY_COMMAND" executed "lockfile invalidation"
assert_application_rebuilt "lockfile change"
echo "Lockfile-change build time: ${LOCKFILE_SECONDS}s"

echo "All container build-cache checks passed."
