FROM rust:1-bookworm AS builder
WORKDIR /app

COPY Cargo.toml ./
RUN mkdir -p src && echo 'fn main() {}' > src/main.rs
RUN cargo build --release || true
RUN rm -rf src

COPY src ./src
RUN touch src/lib.rs src/main.rs && cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/coordinator /usr/local/bin/coordinator

ENV BIND_ADDR=0.0.0.0:8090
ENV DATA_DIR=/data
EXPOSE 8090
VOLUME ["/data"]

ENTRYPOINT ["/usr/local/bin/coordinator"]
