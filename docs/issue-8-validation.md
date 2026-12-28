# Issue #8 container build-cache validation

## Status and scope

Validated on 2026-12-27 at checkpoint
`9508e8cc64a71204cd0e93f5a230992765936f4f` on Linux/amd64 with Docker
29.1.3. The implementation was already integrated through commit `956abcf`;
this report records verification and does not change application or runtime
behavior.

- The standard Docker builder was exercised. `docker buildx version` reported
  `docker: unknown command: docker buildx`, so BuildKit cache mounts and an
  actual multi-architecture build were not run locally.
- All disposable contexts, databases, and Music directories were under
  `/tmp/opencode`; the streamed log was copied there as well. Containers and
  image tags had unique names and were removed after the checks. No live
  container, database, or volume was used, no real Music files were mounted,
  and nothing was pushed.
- Other workstream agents started using the host during the later verification
  builds. The first, no-op, and source-only measurements completed before that
  contention; later wall-clock values are diagnostic only, not benchmarks.

## Build-cache verification

Command:

```sh
TMPDIR=/tmp/opencode ENFORCE_TIMING=0 FORCE_STANDARD_BUILDER=1 \
  ./scripts/verify-container-build-cache.sh
```

Result: **passed**; the script ended with `All container build-cache checks
passed.` The streamed log was retained during validation as
`/tmp/opencode/issue-8-container-build-cache-standard.log`.

| Check | Seconds | Dependency step | Application step | Additional evidence |
|---|---:|---|---|---|
| Clean first build | 132 | executed | executed | Cold dependency/application layers; locked release build succeeded |
| No-op rebuild | 1 | cached | cached | Complete layer reuse |
| Source-only edit | 29 | cached | executed | `/healthz` contained the new source marker |
| Template edit | 42 | cached | executed | `/` contained the new template marker |
| Static edit | 102 | cached | executed | `/static/app.js` contained the new marker |
| Migration edit | 120 | cached | executed | Fresh database reported `"user_count":2` |
| Manifest edit | 613 | executed | executed | Locked build succeeded; preparation invalidated |
| Lockfile edit | 294 | executed | executed | Locked build succeeded; preparation invalidated |

The early, uncontended source-only sample met both local targets: **29 seconds
is under 300 seconds**, and the script reported a **79% reduction** for 29
versus 132 seconds (78.0% before its integer rounding), above the required
20%. Timing enforcement remained disabled (`ENFORCE_TIMING=0`); these
measurements are not a shared-CI gate. The later template, static,
migration, manifest, and lockfile checks establish cache behavior only; their
timings were contended and must not be used as performance targets.

## Container smoke and runtime image

Command (with a unique generated tag):

```sh
IMAGE="my-buddy-matt:issue-8-smoke-$(date +%s)-$$"
TMPDIR=/tmp/opencode IMAGE="$IMAGE" ./scripts/container-smoke-test.sh
```

Result: **passed** (`container smoke test passed`). This covered readiness,
Library scan completion, empty-Library pages, static assets, unchanged
read-only Music sentinel metadata, and default Host persistence across a
container restart. The disposable image was removed afterward.

A disposable container with temporary data and read-only Music mounts also
passed these runtime checks:

```sh
docker run --rm --name "$CONTAINER" --entrypoint /bin/sh \
  -v "$WORKDIR/data:/data" -v "$WORKDIR/music:/music:ro" \
  "$IMAGE" -c 'set -eu;
    test -x /usr/local/bin/my-buddy-matt;
    test ! -e /build;
    test ! -e /usr/local/cargo;
    ! command -v cargo >/dev/null 2>&1;
    ! command -v rustc >/dev/null 2>&1'
```

The application binary was present; the build directory, Cargo home, `cargo`,
and `rustc` were absent. Image inspection retained entrypoint
`["/usr/local/bin/my-buddy-matt"]` and volume `/data`. The initial clean build
and unmodified smoke build both produced image ID
`sha256:83a5d30169e619bdf38024a8ea653c8885f79f748e60eb4b71780ddd1f0db352`.

## Regression checks

| Command | Result |
|---|---|
| `cargo test --locked` | **158 passed, 0 failed, 1 ignored** (the explicit production-scale acceptance test) |
| `cargo fmt --all -- --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `bash -n scripts/verify-container-build-cache.sh scripts/container-smoke-test.sh` | Passed |

## Remaining verification boundary

Static inspection confirms that `.github/workflows/container.yml` still runs
`cargo test --locked`, selects `Dockerfile.buildkit`, publishes
`linux/amd64,linux/arm64`, and retains GitHub Actions cache inputs. Both
Dockerfiles still use `cargo build --release --locked`, and the runtime stage
still copies only the application binary onto `debian:bookworm-slim` with the
existing runtime essentials.

Actual BuildKit cache-mount reuse and amd64/arm64 publishing remain for the
existing BuildKit-enabled CI workflow; no remote or paid build service was
used for this validation.

## Current-candidate addendum — 2026-12-28

Candidate `39abbd08d52ad6a0f40328c6a3a168d5df7e59d1` (`39abbd0`, PR #26)
reran the existing standard-builder script with timing enforcement enabled:

```sh
TMPDIR=/tmp/opencode ENFORCE_TIMING=1 MAX_WARM_SECONDS=300 \
  MIN_SPEEDUP_PERCENT=20 FORCE_STANDARD_BUILDER=1 \
  ./scripts/verify-container-build-cache.sh
```

Result: **passed** (`All container build-cache checks passed`). The raw log is
`/tmp/opencode/issue-8-39abbd0-standard.log`.

| Check | Seconds | Result |
|---|---:|---|
| Clean first build | 158 | Dependency and application steps executed |
| No-op rebuild | 0 | Dependency and application steps cached |
| Source-only edit | 38 | Dependencies cached; application rebuilt; **76% speedup** |
| Template edit | 36 | Dependencies cached; application rebuilt |
| Static edit | 37 | Dependencies cached; application rebuilt |
| Migration edit | 36 | Dependencies cached; application rebuilt |
| Manifest edit | 155 | Correct dependency invalidation |
| Lockfile edit | 150 | Correct dependency invalidation |

The source-only result satisfies both maintainer targets: under 300 seconds
and at least 20% faster than the clean build. Hosted workflow run
`52367169937` also passed `cargo test --locked` on a clean GitHub runner.

**Remaining boundary:** the PR's multi-architecture publish job was skipped,
so actual BuildKit cache-mount reuse, amd64/arm64 publishing, GHA cache
cooperation, and a current-candidate container smoke/persistence run remain
unverified. They are not claimed as passing and are tracked in follow-up #29.
