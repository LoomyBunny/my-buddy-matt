# syntax=docker/dockerfile:1

# This file intentionally uses only standard Dockerfile instructions so the
# legacy Docker builder can reuse the dependency stage too. BuildKit users can
# select Dockerfile.buildkit for persistent Cargo registry and target caches.
FROM rust:1-bookworm AS dependencies

WORKDIR /build

# Only manifests are copied as project inputs at this stage. The placeholder
# binary is removed before use, leaving a dependency-only target directory.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && printf 'fn main() {}\n' > src/main.rs
RUN cargo build --release --locked \
    && cargo clean --release -p my-buddy-matt \
    && test ! -e target/release/my-buddy-matt

FROM dependencies AS application

WORKDIR /build

# Inherit the manifests, Cargo registry, and dependency-only target directory,
# then overlay every real compile-time input. Source, template, static asset,
# and migration changes therefore invalidate only this stage; the runtime stage
# below can never copy the placeholder binary.
COPY migrations ./migrations
COPY templates ./templates
COPY static ./static
COPY src ./src

# Clean only the local package as well, so older checkout mtimes can never make
# Cargo reuse placeholder objects or stale embedded inputs.
RUN cargo clean --release -p my-buddy-matt \
    && cargo build --release --locked

FROM python:3.12-slim-bookworm AS runtime

# curl is used only by explicit MusicBrainz User actions; tests inject mocks.
# FFmpeg is used by Essentia for EBU R128 loudness. Python loads the pinned,
# read-only runtime mounted at /opt/essentia; no host OS directories are mounted.
RUN apt-get update \
    && apt-get install -y --no-install-recommends curl ca-certificates ffmpeg \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data /music /opt/my-buddy-matt

COPY --from=application /build/target/release/my-buddy-matt /usr/local/bin/my-buddy-matt
COPY scripts/essentia_batch.py scripts/essentia_container.py scripts/essentia_service.py /opt/my-buddy-matt/

ENV MUSIC_DIR=/music \
    DATA_DIR=/data \
    PORT=8080 \
    PYTHONUNBUFFERED=1 \
    PYTHONPATH=/opt/essentia/venv/lib/python3.12/site-packages \
    MODELS_DIR=/opt/essentia/models \
    ENRICHMENT_OUTPUT_DIR=/data/enrichment/output \
    ENRICHMENT_LOG_PATH=/data/enrichment/essentia.log

VOLUME ["/data"]
EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/python", "/opt/my-buddy-matt/essentia_container.py"]
