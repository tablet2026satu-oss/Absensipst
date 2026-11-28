# ==============================================================================
# Stage 1: Build Rust Face Service (MediaPipe BlazeFace + FaceLandmark + ArcFace 512-D)
# ==============================================================================
FROM rust:1.96-slim-bookworm AS rust-builder
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends \
      pkg-config libssl-dev g++ nasm ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY services/face-service-rs/Cargo.toml ./Cargo.toml
COPY services/face-service-rs/src ./src
RUN cargo test --release \
    && cargo build --release \
    && mkdir -p /out \
    && cp /build/target/release/face-service-rs /out/face-service-rs \
    && (cp -a /build/target/release/libonnxruntime.so* /out/ 2>/dev/null || true) \
    && (strip /out/face-service-rs || true)

# ==============================================================================
# Stage 2: Build Frontend React + Vite Bundle
# ==============================================================================
FROM node:24-slim AS web-builder
WORKDIR /app
COPY package.json .npmrc* ./
RUN npm install --legacy-peer-deps --no-audit --no-fund
COPY index.html tsconfig.json vite.config.ts ./
COPY src ./src
COPY public ./public
RUN npm run build

# ==============================================================================
# Stage 3: Slim All-in-One Production Image
# (Node 24 + Built-in Baileys WA Web + Static FFmpeg + Rust ArcFace + Piper TTS)
# ==============================================================================
FROM node:24-bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive \
    TZ=Asia/Jakarta \
    NODE_ENV=production \
    PORT=80 \
    DATA_DIR=/app/data \
    WA_STORAGE_DIR=/app/storage \
    INTERNAL_TOKEN_FILE=/app/storage/secrets/internal_token \
    FACE_SERVICE_URL=http://127.0.0.1:8001 \
    WA_GATEWAY_AUTO_SPAWN=0 \
    WA_NODE_FALLBACK=1 \
    MEDIAPIPE_MODEL_DIR=/app/models/mediapipe_arcface \
    BLAZEFACE_FULL_RANGE=1 \
    PIPER_BIN=/usr/local/piper/piper \
    PIPER_MODEL=/app/models/piper/id_ID-news_tts-medium.onnx \
    LD_LIBRARY_PATH=/app/bin

WORKDIR /app

# 1. Runtime packages only (no Chromium, no Python, no X11/Mesa bloat)
RUN apt-get update && apt-get install -y --no-install-recommends \
      libgomp1 libstdc++6 supervisor curl openssl ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/*

# 2. Prepare persistent data, model & storage directories
RUN mkdir -p /app/models/mediapipe_arcface /app/models/piper /app/bin \
    /app/data/snapshots /app/data/tts_cache /app/data/backups \
    /app/storage/secrets /app/storage/wa_auth /app/storage/debug /var/log/supervisor

# 3. Install Node.js production dependencies & expose bundled static FFmpeg globally
COPY package.json .npmrc* ./
RUN npm install --omit=dev --legacy-peer-deps --no-audit --no-fund \
    && npm cache clean --force \
    && FFMPEG_BIN="$(node -e 'console.log(require("@ffmpeg-installer/ffmpeg").path)')" \
    && chmod +x "$FFMPEG_BIN" \
    && ln -sf "$FFMPEG_BIN" /usr/local/bin/ffmpeg

# 4. Pre-download Piper TTS binary (x86_64/arm64) & Indonesian voice model (offline TTS)
RUN ARCH="$(uname -m)"; \
    case "$ARCH" in \
      x86_64|amd64) PIPER_ARCH="x86_64" ;; \
      aarch64|arm64) PIPER_ARCH="aarch64" ;; \
      *) PIPER_ARCH="" ;; \
    esac; \
    if [ -n "$PIPER_ARCH" ]; then \
      curl -fsSL --retry 5 --retry-delay 3 --connect-timeout 30 \
        "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_linux_${PIPER_ARCH}.tar.gz" \
        | tar -xz -C /usr/local \
      && chmod +x /usr/local/piper/piper \
      && curl -fsSL --retry 5 --retry-delay 3 --connect-timeout 30 -o /app/models/piper/id_ID-news_tts-medium.onnx \
        https://huggingface.co/rhasspy/piper-voices/resolve/main/id/id_ID/news_tts/medium/id_ID-news_tts-medium.onnx \
      && curl -fsSL --retry 5 --retry-delay 3 --connect-timeout 30 -o /app/models/piper/id_ID-news_tts-medium.onnx.json \
        https://huggingface.co/rhasspy/piper-voices/resolve/main/id/id_ID/news_tts/medium/id_ID-news_tts-medium.onnx.json; \
    fi

# 5. Copy only runtime artifacts (stripped Rust binary, Vite dist/, server TS modules)
COPY --from=rust-builder /out/ /app/bin/
RUN chmod +x /app/bin/face-service-rs
COPY --from=web-builder /app/dist /app/dist
COPY server.ts favicon.ico ./
COPY src/types.ts ./src/types.ts
COPY src/lib ./src/lib
COPY src/server ./src/server
RUN rm -f /app/src/lib/*.test.ts
COPY docker/supervisord.conf /etc/supervisor/conf.d/supervisord.conf
COPY docker/entrypoint.sh /app/docker/entrypoint.sh
RUN chmod +x /app/docker/entrypoint.sh

VOLUME ["/app/data", "/app/storage"]
EXPOSE 80

HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
  CMD curl -sf http://127.0.0.1:80/api/health || exit 1

ENTRYPOINT ["/app/docker/entrypoint.sh"]
CMD ["/usr/bin/supervisord", "-n", "-c", "/etc/supervisor/conf.d/supervisord.conf"]
