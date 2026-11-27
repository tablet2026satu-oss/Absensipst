# Panduan Instalasi & Arsitektur — Absensi SMK Face AI

## Apakah Aplikasi Ini Bisa Berjalan di Node.js Server?

**YA, BISA!** Aplikasi utama **Absensi SMK Face AI** ditulis di TypeScript/Node.js dan dapat berjalan **langsung di Node.js Server (`>= v22.18` atau `v24 LTS`)** tanpa wajib menggunakan Docker.

Ringkasan komponen runtime saat dijalankan di server:

| Komponen | Teknologi | Berjalan di Node.js Server? | Keterangan |
| --- | --- | --- | --- |
| **Web, API, WebSocket & Database** | Node.js 22/24 + Express + `ws` + `node:sqlite` | **Ya (100% Native Node.js)** | Berjalan dengan `npm run build && npm start` (`node server.ts`). |
| **WhatsApp Web Multi-Akun** | `@whiskeysockets/baileys` | **Ya (Built-in di Node.js)** | Tidak membutuhkan Python, Selenium, ataupun browser Chromium. |
| **FFmpeg RTSP Preview/Probe** | `@ffmpeg-installer/ffmpeg` (static) atau `ffmpeg` sistem | **Ya** | Otomatis mendeteksi binary lokal/sistem. |
| **Engine Face AI 512-D** (`face-service-rs`) | Native binary Rust (`ort` + MediaPipe + ArcFace) | **Terpisah (Companion Service di port `8001`)** | Dapat dikompilasi & dijalankan langsung sebagai binary Linux (`systemd`/PM2) **tanpa Docker**, atau dijalankan via container `docker-compose.face.yml`. |
| **Piper TTS Offline** *(Opsional)* | Binary `piper` + model suara `id_ID` | **Opsional** | Jika tidak dipasang di server, kiosk tetap bersuara via Web Speech API browser. |

> **Catatan Penting:** Jika server Anda hanya menjalankan Node.js saja (tanpa `face-service-rs`), seluruh portal admin, absensi manual, import Excel, WhatsApp Gateway, `/hadir`, dan `/ortu` tetap berjalan normal; hanya proses **pengenalan wajah otomatis dari kamera RTSP** yang membutuhkan `face-service-rs` aktif di `FACE_SERVICE_URL` (`http://127.0.0.1:8001`).

---

## Pilih Panduan Instalasi Sesuai Lingkungan Anda

Setiap lingkungan memiliki panduan langkah demi langkah terpisah di folder `docs/`:

1. **[Docker & Docker Compose (`docs/INSTALL_DOCKER.md`)](docs/INSTALL_DOCKER.md)**
   - **Paling direkomendasikan** untuk instalasi cepat All-in-One (Node.js + Rust Face AI + FFmpeg + Piper TTS dalam 1 image ramping).
   - Juga mencakup mode terpisah (`docker-compose.face.yml`) untuk pendamping server Node.js.
2. **[Node.js Server Standalone — Tanpa Docker (`docs/INSTALL_NODEJS.md`)](docs/INSTALL_NODEJS.md)**
   - Panduan lengkap menjalankan aplikasi langsung di VPS Ubuntu/Debian/AlmaLinux dengan **Node.js 22/24 + PM2 / systemd**, lengkap dengan cara compile binary native `face-service-rs` tanpa Docker.
3. **[Panel VPS: aaPanel (`docs/INSTALL_AAPANEL.md`)](docs/INSTALL_AAPANEL.md)**
   - Panduan khusus pengguna **aaPanel** (Node Project, user `www`, Domain Mapping Nginx, script otomatis `scripts/setup-school.sh`, dan auto-update).
4. **[Panel VPS: CloudPanel, CyberPanel, cPanel & Plesk (`docs/INSTALL_CLOUDPANEL_CYBERPANEL_CPANEL.md`)](docs/INSTALL_CLOUDPANEL_CYBERPANEL_CPANEL.md)**
   - Panduan pengaturan Node.js app, Reverse Proxy + WebSocket, dan companion `face-service-rs` di masing-masing panel.
5. **[Panel Docker VPS: Portainer, Coolify & Dokploy (`docs/INSTALL_PORTAINER_COOLIFY_DOKPLOY.md`)](docs/INSTALL_PORTAINER_COOLIFY_DOKPLOY.md)**
   - Panduan deploy stack berbasis Git/Dockerfile di panel Docker modern beserta persistent volumes dan healthcheck.

---

## Rekomendasi Spesifikasi Server

| Kebutuhan | Minimal (1–2 Kamera / Tanpa AI) | Rekomendasi Produksi (2–6 Kamera RTSP 1080p) |
| --- | --- | --- |
| **OS** | Ubuntu 22.04 / 24.04 atau Debian 12 | Ubuntu 24.04 LTS / Debian 12 (x86_64) |
| **CPU** | 2 vCPU | 4–8 vCPU (x86_64 AVX2 untuk ArcFace 512-D cepat) |
| **RAM** | 2 GB | 4–8 GB |
| **Disk** | 20 GB SSD | 40 GB+ SSD (kuota snapshot dibatasi otomatis maks 10 GB) |
| **Node.js** | `>= v22.18.0` (atau `v24 LTS`) | `v24 LTS` |
