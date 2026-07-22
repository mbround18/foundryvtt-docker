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

FROM node:${NODE_VERSION}-alpine AS runtime

ARG CROC_VERSION=11.7.2
# Install only essential runtime packages; keep image minimal
RUN apk add --no-cache \
    curl \
    ca-certificates \
    bash \
    && update-ca-certificates || true \
    && curl -L https://github.com/schollz/croc/releases/download/v${CROC_VERSION}/croc_v${CROC_VERSION}_Linux-64bit.tar.gz \
    | tar -xz -C /usr/local/bin/ \
    && chmod +x /usr/local/bin/croc

# Copy the statically-built Rust binary and static assets as the existing non-root 'node' user
COPY --from=builder --chown=node:node /application/target/release/foundry-watcher /usr/local/bin/foundry-watcher
COPY --chown=node:node ./server/static /foundry-watcher/frontend

ENV APPLICATION_HOST="foundry.vtt" \
    APPLICATION_PORT="4444" \
    SSL_PROXY="true" \
    APPLICATION_DIR="/foundryvtt" \
    DATA_DIR="/foundrydata" \
    STATIC_FILES_DIR="/foundry-watcher/frontend" \
    SERVER_PORT="4444" \
    SERVER_HOST="0.0.0.0" \
    TARGET_DIR="/foundryvtt"

EXPOSE ${APPLICATION_PORT}

WORKDIR ${DATA_DIR}
# Create directories and set ownership in a single layer
RUN mkdir -p /foundryvtt /foundrydata /foundry-watcher/frontend \
    && chown -R node:node /foundry-watcher /foundryvtt /foundrydata \
    && chmod -R 755 /foundry-watcher /foundryvtt /foundrydata

# Run as the unprivileged node user (already present in official node images)
USER node

# Lightweight healthcheck using curl (curl present from apk)
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD curl -fsS "http://localhost:${SERVER_PORT:-4444}/" || exit 1

ENTRYPOINT ["/usr/local/bin/foundry-watcher"]
