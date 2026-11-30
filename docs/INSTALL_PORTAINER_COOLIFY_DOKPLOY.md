# Manual Instalasi — Panel Docker VPS (Portainer, Coolify & Dokploy)

Panduan deploy **Absensi SMK Face AI** menggunakan panel manajemen Docker modern (**Portainer**, **Coolify**, dan **Dokploy**). Seluruh panel ini membuild `Dockerfile` Full-Rust All-in-One (`absensi-backend-rs` + `face-service-rs` + `wa-sidecar` + Model ONNX MediaPipe/ArcFace + Piper TTS + FFmpeg + `ping`/`dnsutils`).

---

## 1. Portainer (Stacks / Docker Compose)

1. Buka **Portainer -> Environments -> Stacks -> + Add stack**.
2. Beri nama stack, misalnya `absensi-smk`.
3. Pilih **Build method**: **Repository** (Git):
   - **Repository URL**: URL repo GitHub/GitLab Anda
   - **Reference**: `refs/heads/main`
   - **Compose path**: `docker-compose.yml`
4. Tambahkan **Environment variables** (atau unggah isi `.env.example`):
   - `BIND_HOST=0.0.0.0`
   - `HOST_PORT=3080`
   - `TZ=Asia/Jakarta`
   - `BLAZEFACE_FULL_RANGE=0`
5. Klik **Deploy the stack**.
6. Volume persisten otomatis terpasang di `./data` (`/app/data`) dan `./storage` (`/app/storage`).
7. Arahkan Nginx/NPM (*Nginx Proxy Manager*) ke `http://<IP_HOST>:3080` dengan **Websockets Support ON**.

---

## 2. Coolify (Dockerfile + Persistent Storage)

1. Di dashboard **Coolify**, klik **+ New Resource -> Public/Private Repository**.
2. Pilih repo Git Anda, lalu konfigurasi:
   - **Build Pack**: `Dockerfile`
   - **Dockerfile Location**: `/Dockerfile`
   - **Port Exposes**: `80`
3. Buka tab **Storages (Persistent Volumes)** dan WAJIB tambahkan 2 mount:
   - Volume 1: Name `absensi-data` -> Destination Path: `/app/data`
   - Volume 2: Name `absensi-storage` -> Destination Path: `/app/storage`
4. Buka tab **Environment Variables**, pastikan minimal:
   ```env
   TZ=Asia/Jakarta
   HOST=0.0.0.0
   RUST_BACKEND_PORT=80
   RUST_LOG=absensi_backend_rs=info
   BLAZEFACE_FULL_RANGE=0
   ```
5. Di tab **Domains**, isi `https://absensi.sekolah.sch.id` (Coolify Traefik otomatis mengurus SSL Let's Encrypt & WebSocket).
6. Buka tab **Healthcheck**:
   - Enabled: **Yes**
   - Path: `/api/health`
   - Port: `80`
7. Klik **Deploy**.

---

## 3. Dokploy (Docker Compose / Dockerfile)

1. Di **Dokploy**, buat **Project** baru -> **Create Service -> Application** (atau **Compose**).
2. Jika memilih **Application (Dockerfile)**:
   - **Provider**: GitHub / Git
   - **Build Type**: `Dockerfile` (`./Dockerfile`)
   - **Container Port**: `80`
3. Buka tab **Advanced -> Volumes** dan tambahkan:
   - Type `Volume` -> Volume Name `absensi_data` -> Mount Path `/app/data`
   - Type `Volume` -> Volume Name `absensi_storage` -> Mount Path `/app/storage`
4. Buka tab **Environment** dan isi sesuai `.env.example`:
   ```env
   TZ=Asia/Jakarta
   HOST=0.0.0.0
   RUST_BACKEND_PORT=80
   RUST_LOG=absensi_backend_rs=info
   BLAZEFACE_FULL_RANGE=0
   ```
5. Buka tab **Domains**, tambah domain `absensi.sekolah.sch.id`, Container Port `80`, aktifkan **HTTPS (Let's Encrypt)**.
6. Klik **Deploy** dan pantau **Logs** hingga ketiga service (`absensi-backend-rs`, `wa-sidecar`, `rust-face-service`) berjalan dan healthcheck `/api/health` hijau.

---

## Tips Kamera RTSP & Jaringan Sekolah

- **Server di LAN Sekolah (On-Premise):** Gunakan `network_mode: host` di Compose bila kamera RTSP berada di VLAN/subnet lokal khusus.
- **Server di Cloud VPS:** Gunakan tunnel **WireGuard / ZeroTier / Tailscale** dari router sekolah ke VPS agar stream RTSP (`rtsp://...`) tetap aman tanpa membuka port RTSP langsung ke internet publik.
