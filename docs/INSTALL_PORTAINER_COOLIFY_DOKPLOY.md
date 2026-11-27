# Manual Instalasi — Panel Docker VPS (Portainer, Coolify & Dokploy)

Panduan deploy **Absensi SMK Face AI** menggunakan panel manajemen Docker modern (**Portainer**, **Coolify**, dan **Dokploy**). Seluruh panel ini membuild `Dockerfile` All-in-One ramping (~500 MB) yang sudah mencakup Node.js 24, Built-in Baileys WA Web, Static FFmpeg, Rust Face AI, dan Piper TTS Indonesia.

---

## 1. Portainer (Stacks / Docker Compose)

1. Buka **Portainer -> Environments -> Stacks -> + Add stack**.
2. Beri nama stack, misalnya `absensi-smk`.
3. Pilih **Build method**: **Repository** (Git) atau **Web editor** (jika memakai image yang sudah dibuild di host):
   - Jika **Repository**:
     - **Repository URL**: URL repo GitHub/GitLab Anda
     - **Reference**: `refs/heads/main`
     - **Compose path**: `docker-compose.yml`
4. Tambahkan **Environment variables** (opsional):
   - `HOST_PORT=3080`
5. Klik **Deploy the stack**.
6. Volume persisten otomatis terpasang di folder host `./data` dan `./storage` (atau ganti ke named volumes `absensi_data:/app/data` dan `absensi_storage:/app/storage` bila memakai Portainer di Docker Swarm/remote host).
7. Arahkan Nginx/NPM (*Nginx Proxy Manager*) ke `http://<IP_HOST>:3080` dengan **Websockets Support ON** dan **Block Common Exploits** sesuai kebutuhan.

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
   - `TZ=Asia/Jakarta`
   - `NODE_ENV=production`
   - `PORT=80`
   - `APP_URL=https://absensi.sekolah.sch.id` *(sesuai domain Anda)*
5. Di tab **Domains**, isi `https://absensi.sekolah.sch.id` (Coolify Traefik otomatis mengurus SSL Let's Encrypt & WebSocket).
6. Buka tab **Healthcheck**:
   - Enabled: **Yes**
   - Path: `/api/health`
   - Port: `80`
7. Klik **Deploy**.

> **Penting:** Untuk akses kamera RTSP lokal sekolah dari VPS cloud, pastikan kamera RTSP dapat dijangkau lewat VPN/WireGuard/port forwarding ke container, atau deploy Coolify di server lokal sekolah (LAN).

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
4. Buka tab **Environment** dan isi:
   ```env
   TZ=Asia/Jakarta
   NODE_ENV=production
   PORT=80
   APP_URL=https://absensi.sekolah.sch.id
   ```
5. Buka tab **Domains**, tambah domain `absensi.sekolah.sch.id`, Container Port `80`, aktifkan **HTTPS (Let's Encrypt)**.
6. Klik **Deploy** dan pantau **Logs** hingga muncul server listening di port `80` dan healthcheck `/api/health` hijau.

---

## Tips Kamera RTSP Sekolah

- **Server di LAN Sekolah (On-Premise):** Gunakan mode `network_mode: host` (opsional di Docker Compose) bila kamera memakai multicast/subnet khusus, atau cukup bridge default jika kamera RTSP dapat diakses lewat IP LAN.
- **Server di Cloud VPS:** Gunakan tunnel **WireGuard / ZeroTier / Tailscale** dari router mikrotik sekolah ke VPS agar stream RTSP (`rtsp://...`) tetap terenkripsi dan stabil tanpa membuka port RTSP langsung ke internet publik.
