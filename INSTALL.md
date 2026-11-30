# Panduan Instalasi & Arsitektur — Absensi SMK Face AI (Full-Rust Docker)

Aplikasi **Absensi SMK Face AI** dikemas sebagai **Full-Rust All-in-One Docker Image** (`absensi-smk-face-ai:latest`) yang bersih, cepat, dan siap produksi tanpa dependency server Node.js monolitik.

## Arsitektur Komponen di Dalam Container

Ketiga service internal berjalan otomatis di bawah `supervisord`:

| Komponen | Teknologi | Port Internal | Fungsi |
| --- | --- | --- | --- |
| **Web, API, WebSocket & SQLite** (`absensi-backend-rs`) | Rust + Axum + SQLite WAL + React/Vite static bundle | `80` (di-map ke host via `HOST_PORT`, default `3080`) | Seluruh API, auth/RBAC, absensi, jadwal, portal `/hadir` & `/ortu`, Kiosk `/call`, RTSP FFmpeg probe/preview, backup `.sqlite.gz`. |
| **Engine Face AI 512-D** (`rust-face-service` / `face-service-rs`) | Native Rust (`ort` ONNX Runtime + Retina H.264 + OpenH264) | `127.0.0.1:8001` | Deteksi & tracking wajah dari stream RTSP CCTV secara real-time. Model **MediaPipe BlazeFace + FaceLandmark 468 + ArcFace W600K R50 (512-D)** sudah **tertanam di dalam image**. |
| **WhatsApp Web Multi-Akun** (`wa-sidecar`) | Node.js 24 minimal + `@whiskeysockets/baileys` | `127.0.0.1:8003` | Sidecar ringan khusus QR scan & pengiriman pesan WA multi-nomor Round-Robin (tanpa Chromium/Python). |
| **Audio TTS & Jaringan** | Piper TTS Indonesia + FFmpeg + `ping` / `dig` / `curl` | — | Pengumuman suara kiosk offline Bahasa Indonesia, RTSP probe/preview, serta utilitas jaringan & koneksi internet penuh. |

---

## Panduan Langkah demi Langkah

1. **[Manual Docker Build & Menjalankan Container (`docs/INSTALL_DOCKER.md`)](docs/INSTALL_DOCKER.md)** *(Utama)*
   - Cara konfigurasi file `.env` yang siap jalan dari `.env.example`.
   - Cara `docker build` sampai menghasilkan image siap pakai (termasuk menyimpan build log ke file & transfer `docker save`/`load`).
   - Cara menjalankan container via `docker compose up -d` maupun `docker run`.
   - Cara verifikasi Face AI (`rust-face-service`), `ping`, koneksi internet, dan kamera RTSP CCTV.

2. **[Manual Panel Docker: Portainer, Coolify & Dokploy (`docs/INSTALL_PORTAINER_COOLIFY_DOKPLOY.md`)](docs/INSTALL_PORTAINER_COOLIFY_DOKPLOY.md)**
   - Panduan deploy stack berbasis `Dockerfile` / `docker-compose.yml` di panel Docker modern.

3. **[Buku Panduan Penggunaan Aplikasi (`MANUAL.md`)](MANUAL.md)**
   - Panduan operasional lengkap untuk Admin, Guru BK, Guru Piket, Setup Kamera RTSP, WhatsApp Gateway, dan Portal Orang Tua.

---

## Rekomendasi Spesifikasi Server

| Kebutuhan | Minimal (1–2 Kamera) | Rekomendasi Produksi (2–6 Kamera RTSP 1080p) |
| --- | --- | --- |
| **OS Host** | Ubuntu 22.04 / 24.04 atau Debian 12 | Ubuntu 24.04 LTS / Debian 12 (`x86_64` atau `arm64`) |
| **Docker** | Docker Engine `>= 24.x` + Compose v2 | Docker Engine `>= 26.x` + BuildKit |
| **CPU** | 2 vCPU | 4–8 vCPU (x86_64 AVX2 untuk ArcFace 512-D cepat) |
| **RAM** | 2 GB (plus 2 GB swap saat build Rust) | 4–8 GB |
| **Disk** | 20 GB SSD | 40 GB+ SSD (kuota snapshot dibatasi otomatis maks 10 GB) |
