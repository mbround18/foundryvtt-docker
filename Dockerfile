ARG RUST_VERSION=1.97.1
ARG NODE_VERSION=26
FROM rust:${RUST_VERSION}-alpine AS builder

# Build provenance: passed in via --build-arg from CI (GitHub Actions already
# exposes these as GITHUB_SHA/GITHUB_REF_NAME/GITHUB_REPOSITORY). The build
# context excludes .git (.dockerignore), so server/build.rs can't read git
# directly here - it relies on these instead, baking them into the binary at
# compile time and surfacing them at GET /api/v1/info.
ARG GITHUB_SHA=unknown
ARG GITHUB_REF_NAME=unknown
ARG GITHUB_REPOSITORY=unknown
ENV GITHUB_SHA=${GITHUB_SHA} \
    GITHUB_REF_NAME=${GITHUB_REF_NAME} \
    GITHUB_REPOSITORY=${GITHUB_REPOSITORY}

WORKDIR /application

COPY Cargo.toml Cargo.lock ./
COPY server/Cargo.toml server/

RUN apk add --no-cache \
    musl-dev \
    build-base \
    openssl-dev \
    pkgconfig \
    curl \
    bash \
    cmake


RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo fetch

COPY . .

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    rustup target add x86_64-unknown-linux-musl && \
    cargo build --release --target x86_64-unknown-linux-musl \
    && mv target/x86_64-unknown-linux-musl/release/foundry-watcher target/release/foundry-watcher

FROM node:${NODE_VERSION}-trixie-slim AS runtime

# Pick up Debian security fixes released after the base image was built.
RUN apt-get update \
    && apt-get upgrade -y --no-install-recommends \
    && rm -rf /var/lib/apt/lists/*

# Final image is distroless (no package manager or shell). Keep it minimal.
# Copy the statically-built Rust binary and static assets into the image.
COPY --from=builder /application/target/release/foundry-watcher /usr/local/bin/foundry-watcher
COPY ./server/static /foundry-watcher/frontend

ENV APPLICATION_HOST="foundry.vtt" \
    APPLICATION_PORT="4444" \
    SSL_PROXY="false" \
    APPLICATION_DIR="/foundryvtt" \
    DATA_DIR="/foundrydata" \
    STATIC_FILES_DIR="/foundry-watcher/frontend" \
    SERVER_PORT="4444" \
    SERVER_HOST="0.0.0.0" \
    TARGET_DIR="/foundryvtt"

EXPOSE ${APPLICATION_PORT}

# Use a conventional working dir; volumes will typically be mounted here in production
WORKDIR ${DATA_DIR}

# Distroless images lack curl/shell so avoid HEALTHCHECK that requires them.
# Rely on external probes or orchestration health checks instead.

# The distroless nodejs image runs as a non-root user by default; ensure binary is executable
# (COPY preserves mode from the build context or builder stage).

ENTRYPOINT ["/usr/local/bin/foundry-watcher"]
