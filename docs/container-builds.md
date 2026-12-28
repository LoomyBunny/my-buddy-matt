# Container build caching

The container has three logical parts: dependency preparation, application
compilation, and the unchanged `debian:bookworm-slim` runtime. All
Cargo builds use `--locked` and the existing release profile.

## Fast incremental builds

Use the default Dockerfile for both BuildKit and the standard Docker builder:

```sh
docker build -t my-buddy-matt:dev .
```

The `dependencies` stage copies only `Cargo.toml` and `Cargo.lock`, builds a
placeholder application to compile third-party crates, and then runs
`cargo clean --release -p my-buddy-matt`. This leaves a dependency-only target
directory and removes the placeholder binary. The separate `application` stage
inherits that stage (including Cargo's registry sources and dependency-only
target), overlays all real source, templates, static assets, and migrations,
cleans only the local package to rule out stale mtimes, and compiles the real
binary. The runtime stage copies only from `application`, so it cannot publish
the placeholder.

Consequently:

- Source, template, static asset, and migration edits reuse the dependency
  stage and rebuild the application with the changed embedded input.
- Manifest and lockfile edits invalidate dependency preparation. Cargo still
  determines which crates actually need recompilation.
- A no-op build reuses the final image.
- Deleting Docker's build cache is always safe; the next build simply performs
  a clean dependency build. No manual Cargo cache cleanup is needed.

## Optional BuildKit cache mounts

BuildKit users and CI can select `Dockerfile.buildkit` to persist the Cargo
registry, git checkout, and target directory as cache mounts:

```sh
docker buildx build --load -f Dockerfile.buildkit -t my-buddy-matt:dev .
```

Except for the explicitly copied final binary, cache mount contents are not
baked into either builder or runtime images. The application stage inherits the
dependency stage to enforce build order, cleans only the local package before
compiling, and copies the real binary out of the mount for the runtime stage.
This prevents a persistent target directory from accepting stale source mtimes.
Target mounts are keyed by `TARGETPLATFORM`, so concurrent amd64 and arm64
builds do not share architecture-specific artifacts. The registry and git mounts use locked sharing
for safe concurrent access.

The default `Dockerfile` deliberately has no `RUN --mount` instructions. This
preserves standard-builder compatibility; use `Dockerfile.buildkit` only when
BuildKit is available. The container publish workflow selects the BuildKit
variant and retains its GitHub Actions cache and `linux/amd64,linux/arm64`
platforms.

## Repeatable verification

Run:

```sh
./scripts/verify-container-build-cache.sh
```

The script uses a disposable copy of the repository and never edits the
checkout. It streams builder logs and checks:

1. A clean first build (a unique manifest comment forces a cold dependency
   layer) and a no-op rebuild with cached dependency and application steps.
2. A source-only edit, requiring a cached dependency step, an executed
   application step, and a runtime health response containing the source
   marker. Timings are reported; optional gates default to a warm build no
   slower than 300 seconds and at least a 20% speedup over the clean build.
3. Template, static asset, and migration edits, each requiring dependency-step
   reuse, application execution, and a runtime marker. The migration check uses
   a fresh database and verifies its added Member through `/api/status`.
4. Manifest and lockfile edits, each requiring both dependency and application
   steps to execute and the locked build to succeed.

Cache outcomes come from the standard builder's `Using cache`/`Running in` log
markers or BuildKit's `CACHED`/`DONE` markers, not unstable exported image IDs.
Wall-clock gates are opt-in to avoid flakes from pulls and shared-machine load:

```sh
ENFORCE_TIMING=1 MAX_WARM_SECONDS=600 MIN_SPEEDUP_PERCENT=10 \
  ./scripts/verify-container-build-cache.sh
```

The script uses `docker buildx build --load` when buildx is installed and
`docker build` otherwise. Set `FORCE_STANDARD_BUILDER=1` to exercise the
standard builder explicitly. Set `KEEP_IMAGES=1` to retain the uniquely tagged
final image for inspection. `DOCKERFILE` and `IMAGE` can also be overridden; the
clean first-build check is intended for the standard `Dockerfile`, not the
persistent-mount variant.

After building any image, run the unchanged end-to-end regression check:

```sh
SKIP_BUILD=1 IMAGE=my-buddy-matt:dev ./scripts/container-smoke-test.sh
```

The 2026-12-27 standard-builder results, local timing sample, and remaining
BuildKit/multi-architecture verification boundary are recorded in
[Issue #8 validation](issue-8-validation.md).
