FROM rust:1.96-slim-bookworm AS builder

WORKDIR /app
COPY Cargo.toml ./
RUN mkdir -p src/routes \
    && echo 'pub fn stub() {}' > src/lib.rs \
    && echo 'fn main() {}' > src/main.rs \
    && cargo build --release \
    && rm -rf src

COPY src ./src
RUN touch src/lib.rs src/main.rs \
    && cargo test --release \
    && cargo build --release

FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
      curl ca-certificates tzdata ffmpeg \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /app/data /app/storage/secrets /app/storage/debug_detection

ENV TZ=Asia/Jakarta \
    HOST=0.0.0.0 \
    RUST_BACKEND_PORT=8080 \
    DATA_DIR=/app/data

WORKDIR /app
COPY --from=builder /app/target/release/absensi-backend-rs /usr/local/bin/absensi-backend-rs

EXPOSE 8080
CMD ["/usr/local/bin/absensi-backend-rs"]
