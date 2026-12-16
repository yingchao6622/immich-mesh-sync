FROM --platform=$BUILDPLATFORM mirror.gcr.io/library/rust:1-trixie AS builder
ARG TARGETARCH
ARG BUILDARCH
ARG CARGO_BUILD_JOBS=""
WORKDIR /app

RUN set -eux; \
    PKGS="cmake"; \
    if [ "$BUILDARCH" != "$TARGETARCH" ] && [ "$TARGETARCH" = "arm64" ]; then \
      PKGS="$PKGS gcc-aarch64-linux-gnu libc6-dev-arm64-cross"; \
    fi; \
    apt-get update && apt-get install -y --no-install-recommends $PKGS && rm -rf /var/lib/apt/lists/*

RUN set -eux; \
    if [ "$BUILDARCH" != "$TARGETARCH" ] && [ "$TARGETARCH" = "arm64" ]; then \
      rustup target add aarch64-unknown-linux-gnu; \
      echo "aarch64-unknown-linux-gnu" > /tmp/rust_target; \
    else \
      echo "" > /tmp/rust_target; \
    fi

COPY Cargo.toml Cargo.lock ./
RUN set -eux; \
    JOBS="${CARGO_BUILD_JOBS:-default}"; \
    unset CARGO_BUILD_JOBS; \
    mkdir -p src && echo 'fn main() {}' > src/main.rs; \
    RUST_TARGET="$(cat /tmp/rust_target)"; \
    if [ -n "$RUST_TARGET" ]; then \
      CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
      AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
      CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
      cargo build --release --locked --target "$RUST_TARGET" -j "$JOBS" || true; \
    else \
      cargo build --release --locked -j "$JOBS" || true; \
    fi; \
    rm -rf src

COPY src ./src
RUN set -eux; \
    JOBS="${CARGO_BUILD_JOBS:-default}"; \
    unset CARGO_BUILD_JOBS; \
    touch src/lib.rs src/main.rs; \
    RUST_TARGET="$(cat /tmp/rust_target)"; \
    if [ -n "$RUST_TARGET" ]; then \
      CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
      AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
      CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
      cargo build --release --locked --target "$RUST_TARGET" -j "$JOBS"; \
      cp "target/$RUST_TARGET/release/coordinator" /usr/local/bin/coordinator; \
    else \
      cargo build --release --locked -j "$JOBS"; \
      cp target/release/coordinator /usr/local/bin/coordinator; \
    fi

FROM mirror.gcr.io/library/debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata libheif-examples && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /usr/local/bin/coordinator /usr/local/bin/coordinator

ENV BIND_ADDR=0.0.0.0:8090
ENV DATA_DIR=/data
EXPOSE 8090
VOLUME ["/data"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD ["/usr/local/bin/coordinator", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/coordinator"]
