# Build from the repository root:
#   docker build -f packages/server/Dockerfile -t snapbolt-server .

# ── Build stage ───────────────────────────────────────────────────────────────
FROM rust:1-alpine AS builder

# musl-dev for static linking; gcc/make for libwebp-sys (C). No OpenSSL needed (rustls).
RUN apk add --no-cache musl-dev gcc make

WORKDIR /app

# Extra cargo features for snapbolt-server (benchmark experiments only, e.g. mimalloc).
ARG CARGO_FEATURES=""

# Copy every workspace manifest first so dependency builds are cached.
COPY Cargo.toml Cargo.lock ./
COPY packages/core/Cargo.toml     packages/core/Cargo.toml
COPY packages/server/Cargo.toml   packages/server/Cargo.toml
COPY packages/cli/Cargo.toml      packages/cli/Cargo.toml
COPY packages/snapbolt/Cargo.toml packages/snapbolt/Cargo.toml

# Stub sources so the dependency layer compiles without the real code.
RUN mkdir -p packages/core/src packages/server/src packages/cli/src packages/snapbolt/src && \
    echo "pub fn stub() {}" > packages/core/src/lib.rs && \
    echo "fn main() {}"     > packages/server/src/main.rs && \
    echo ""                 > packages/server/src/lib.rs && \
    echo "pub fn stub() {}" > packages/cli/src/lib.rs && \
    echo "pub fn stub() {}" > packages/snapbolt/src/lib.rs && \
    cargo build --release --locked -p snapbolt-server ${CARGO_FEATURES:+--features "$CARGO_FEATURES"} && \
    rm -rf packages/core/src packages/server/src

# Real sources; touch so cargo rebuilds them instead of reusing the stubs.
COPY packages/core/src   packages/core/src
COPY packages/server/src packages/server/src
RUN touch packages/core/src/lib.rs packages/server/src/lib.rs packages/server/src/main.rs && \
    cargo build --release --locked -p snapbolt-server ${CARGO_FEATURES:+--features "$CARGO_FEATURES"}

# ── Runtime stage ─────────────────────────────────────────────────────────────
FROM alpine:3.20

RUN apk add --no-cache ca-certificates && \
    adduser -D -H -u 10001 snapbolt

COPY --from=builder /app/target/release/snapbolt-server /usr/local/bin/snapbolt-server

USER snapbolt
EXPOSE 3000
ENV PORT=3000

ENTRYPOINT ["snapbolt-server"]
