# syntax=docker/dockerfile:1

FROM rust:1.88-bookworm AS builder

WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY migrations ./migrations
COPY templates ./templates
COPY static ./static
COPY src ./src

RUN cargo build --release --locked

FROM debian:bookworm-slim AS runtime

RUN mkdir -p /data /music

COPY --from=builder /build/target/release/my-buddy-matt /usr/local/bin/my-buddy-matt

ENV MUSIC_DIR=/music \
    DATA_DIR=/data \
    PORT=8080

VOLUME ["/data"]
EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/my-buddy-matt"]
