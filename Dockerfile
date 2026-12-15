# ==============================================================================
# Stage 1: Build Rust Axum Backend (absensi-backend-rs)
# ==============================================================================
FROM rust:1.96-slim-bookworm AS backend-builder
WORKDIR /build-backend
COPY services/backend-rs/Cargo.toml ./Cargo.toml
RUN mkdir -p src/routes \
    && echo 'pub fn stub() {}' > src/lib.rs \
    && echo 'fn main() {}' > src/main.rs \
    && cargo build --release \
    && rm -rf src
COPY services/backend-rs/src ./src
RUN touch src/lib.rs src/main.rs \
    && cargo test --release \
    && cargo build --release \
    && (strip /build-backend/target/release/absensi-backend-rs || true)

# ==============================================================================
# Stage 2: Build Rust Face AI Service (MediaPipe BlazeFace + FaceMesh + ArcFace 512-D)
# ==============================================================================
FROM rust:1.96-slim-bookworm AS face-builder
WORKDIR /build-face
RUN apt-get update && apt-get install -y --no-install-recommends \
      pkg-config libssl-dev g++ nasm ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY services/face-service-rs/Cargo.toml ./Cargo.toml
COPY services/face-service-rs/src ./src
RUN cargo generate-lockfile \
    && cargo update -p pretty-hex --precise 0.4.2 \
    && (cargo update -p ort-sys --precise 2.0.0-rc.10 || true) \
    && cargo test --release \
    && cargo build --release \
    && mkdir -p /out \
    && cp /build-face/target/release/face-service-rs /out/face-service-rs \
    && (cp -a /build-face/target/release/libonnxruntime.so* /out/ 2>/dev/null || true) \
    && (strip /out/face-service-rs || true)

# ==============================================================================
# Stage 3: Build Frontend React + Vite Bundle (dist/)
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
# Stage 4: Clean Full-Rust Production Image (+ Baileys WA Sidecar & Baked ONNX Models)
# ==============================================================================
FROM node:24-bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive \
    TZ=Asia/Jakarta \
    HOST=0.0.0.0 \
    RUST_BACKEND_PORT=80 \
    RUST_LOG=absensi_backend_rs=info,face_service_rs=info \
    DATA_DIR=/app/data \
    DATA_MAX_BYTES_GB=20 \
    OV_CACHE_DIR=/app/data/ov_cache \
    WA_STORAGE_DIR=/app/storage \
    STATIC_DIST_DIR=/app/dist \
    INTERNAL_TOKEN_FILE=/app/storage/secrets/internal_token \
    FACE_SERVICE_URL=http://127.0.0.1:8001 \
    FACE_PORT=8001 \
    WEB_BACKEND_URL=http://127.0.0.1:80 \
    WA_GATEWAY_URL=http://127.0.0.1:8003 \
    WA_SIDECAR_HOST=127.0.0.1 \
    WA_SIDECAR_PORT=8003 \
    MEDIAPIPE_MODEL_DIR=/app/models/mediapipe_arcface \
    SCRFD_DETECTOR_ONNX=/app/models/mediapipe_arcface/det_10g.onnx \
    MEDIAPIPE_DETECTOR_ONNX=/app/models/mediapipe_arcface/blazeface_short_range.onnx \
    MEDIAPIPE_LANDMARK_ONNX=/app/models/mediapipe_arcface/face_landmark_192.onnx \
    ARCFACE_ONNX=/app/models/mediapipe_arcface/w600k_r50.onnx \
    BLAZEFACE_FULL_RANGE=0 \
    PIPER_BIN=/usr/local/piper/piper \
    PIPER_MODEL=/app/models/piper/id_ID-news_tts-medium.onnx \
    OMP_NUM_THREADS=2 \
    OPENBLAS_NUM_THREADS=1 \
    MKL_NUM_THREADS=2 \
    LD_LIBRARY_PATH=/app/bin:/usr/lib/x86_64-linux-gnu:/opt/intel/openvino/runtime/lib/intel64

WORKDIR /app

# Runtime libraries, FFmpeg, Supervisor, VA-API GPU drivers (AMD/Intel), dan tools jaringan/internet (ping, dig/nslookup, curl, ca-certificates)
RUN apt-get update && apt-get install -y --no-install-recommends \
      libgomp1 libstdc++6 supervisor curl openssl ca-certificates tzdata \
      ffmpeg iputils-ping dnsutils unzip gnupg \
    && (apt-get install -y --no-install-recommends libva2 libva-drm2 mesa-va-drivers || true) \
    && rm -rf /var/lib/apt/lists/*

# Opsional Intel OpenVINO CPU runtime (x86_64): mempercepat SCRFD via dlopen; fallback otomatis ke ONNXRuntime bila tidak tersedia
RUN ARCH="$(uname -m)"; \
    if [ "$ARCH" = "x86_64" ] || [ "$ARCH" = "amd64" ]; then \
      (curl -fsSL https://apt.repos.intel.com/intel-gpg-keys/GPG-PUB-KEY-INTEL-SW-PRODUCTS.PUB \
        | gpg --dearmor -o /usr/share/keyrings/openvino-archive-keyring.gpg \
      && echo "deb [signed-by=/usr/share/keyrings/openvino-archive-keyring.gpg] https://apt.repos.intel.com/openvino/2025 ubuntu22 main" \
        > /etc/apt/sources.list.d/intel-openvino-2025.list \
      && apt-get update \
      && apt-get install -y --no-install-recommends openvino-libraries-dev \
      && ldconfig \
      && rm -rf /var/lib/apt/lists/*) || echo "WARN: OpenVINO runtime tidak terpasang, menggunakan ONNXRuntime fallback"; \
    fi

RUN mkdir -p /app/models/mediapipe_arcface /app/models/piper /app/bin \
    /app/data/snapshots /app/data/.trash /app/data/ov_cache /app/data/tts_cache /app/data/backups /app/data/logs \
    /app/storage/secrets /app/storage/wa_auth /app/storage/debug /var/log/supervisor

# Standalone Baileys WA Web Sidecar dependencies
COPY services/wa-sidecar /app/wa-sidecar
RUN cd /app/wa-sidecar \
    && npm install --omit=dev --no-audit --no-fund \
    && npm cache clean --force

# Pre-download Face AI ONNX models (MediaPipe BlazeFace Short-Range + 468 FaceMesh + ArcFace W600K R50 512-D)
RUN curl -fsSL --retry 5 --retry-delay 3 --connect-timeout 30 \
      -o /app/models/mediapipe_arcface/blazeface_short_range.onnx \
      https://github.com/yakhyo/mediapipe-face-mesh-onnx/releases/download/weights/face_detection_short_range.onnx \
    && curl -fsSL --retry 5 --retry-delay 3 --connect-timeout 30 \
      -o /app/models/mediapipe_arcface/face_landmark_192.onnx \
      https://github.com/yakhyo/mediapipe-face-mesh-onnx/releases/download/weights/face_mesh_Nx3x192x192.onnx \
    && curl -fsSL --retry 5 --retry-delay 3 --connect-timeout 30 \
      -o /tmp/buffalo_l.zip \
      https://github.com/deepinsight/insightface/releases/download/v0.7/buffalo_l.zip \
    && unzip -o -j /tmp/buffalo_l.zip "*w600k_r50.onnx" "*det_10g.onnx" -d /app/models/mediapipe_arcface \
    && rm -f /tmp/buffalo_l.zip \
    && test -s /app/models/mediapipe_arcface/blazeface_short_range.onnx \
    && test -s /app/models/mediapipe_arcface/face_landmark_192.onnx \
    && test -s /app/models/mediapipe_arcface/det_10g.onnx \
    && test -s /app/models/mediapipe_arcface/w600k_r50.onnx

# Pre-download Piper TTS binary (x86_64/arm64) & Indonesian voice model (offline TTS)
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

# Copy Rust binaries, Vite static bundle & supervisor configuration
COPY --from=backend-builder /build-backend/target/release/absensi-backend-rs /usr/local/bin/absensi-backend-rs
COPY --from=face-builder /out/ /app/bin/
RUN chmod +x /usr/local/bin/absensi-backend-rs /app/bin/face-service-rs
COPY --from=web-builder /app/dist /app/dist
COPY favicon.ico ./favicon.ico
COPY docker/supervisord.conf /etc/supervisor/conf.d/supervisord.conf
COPY docker/entrypoint.sh /app/docker/entrypoint.sh
RUN chmod +x /app/docker/entrypoint.sh

VOLUME ["/app/data", "/app/storage"]
EXPOSE 80

HEALTHCHECK --interval=30s --timeout=5s --start-period=45s --retries=3 \
  CMD curl -sf http://127.0.0.1:80/api/health || exit 1

ENTRYPOINT ["/app/docker/entrypoint.sh"]
CMD ["/usr/bin/supervisord", "-n", "-c", "/etc/supervisor/conf.d/supervisord.conf"]
