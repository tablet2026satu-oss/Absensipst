# Manual Instalasi — Node.js Server Standalone (Linux VPS Tanpa Docker)

Panduan ini menjelaskan cara menjalankan **Absensi SMK Face AI** langsung di server Linux berbasis **Node.js (`v22.18+` / `v24 LTS`)** tanpa Docker, menggunakan **PM2** atau **systemd** — termasuk opsi menjalankan engine Face AI `face-service-rs` secara native di Linux.

---

## 1. Persyaratan Sistem

- OS Linux: Ubuntu 22.04/24.04, Debian 12, atau AlmaLinux/Rocky 9
- **Node.js `>= v22.18.0` (Disarankan `v24 LTS`)** — wajib karena aplikasi memakai `node:sqlite` dan native TypeScript execution (`node server.ts`).
- `git`, `curl`, `openssl`, `nginx`
- **Opsional untuk Face AI RTSP Native**: `rustup` / `cargo` + `ffmpeg` + `pkg-config` + `libssl-dev` + `g++`

---

## 2. Install Node.js 24 LTS & Tools Dasar

### Ubuntu / Debian
```bash
sudo apt-get update
sudo apt-get install -y curl git openssl build-essential ffmpeg nginx
curl -fsSL https://deb.nodesource.com/setup_24.x | sudo -E bash -
sudo apt-get install -y nodejs
node -v   # Pastikan >= v22.18 atau v24.x
```

### AlmaLinux / Rocky Linux
```bash
sudo dnf install -y curl git openssl gcc-c++ make nginx
curl -fsSL https://rpm.nodesource.com/setup_24.x | sudo bash -
sudo dnf install -y nodejs
node -v
```

---

## 3. Clone Project & Build Aplikasi Web Node.js

```bash
sudo mkdir -p /var/www/absensi-smk
sudo chown -R "$USER":"$USER" /var/www/absensi-smk
git clone <URL_REPO_ANDA> /var/www/absensi-smk
cd /var/www/absensi-smk

# Install dependensi & build frontend (dist/)
npm install --no-audit --no-fund
npm run build
```

Buat direktori data & token internal:

```bash
mkdir -p data/snapshots data/tts_cache data/backups data/secrets storage/wa_auth storage/secrets
chmod 700 data data/secrets storage/secrets
openssl rand -hex 48 > data/secrets/internal_token
chmod 600 data/secrets/internal_token
```

Buat file `.env` di `/var/www/absensi-smk/.env`:

```env
NODE_ENV="production"
TZ="Asia/Jakarta"
HOST="127.0.0.1"
PORT="3000"
APP_URL="https://absensi.sekolah.sch.id"
DATA_DIR="./data"
WA_STORAGE_DIR="./storage"
INTERNAL_TOKEN_FILE="./data/secrets/internal_token"
FACE_PORT="8001"
FACE_SERVICE_URL="http://127.0.0.1:8001"
WEB_BACKEND_URL="http://127.0.0.1:3000"
WA_GATEWAY_AUTO_SPAWN="0"
WA_NODE_FALLBACK="1"
```

---

## 4. Menjalankan Engine Face AI (`face-service-rs`) — Tanpa Docker

Jika Anda membutuhkan deteksi wajah kamera RTSP + enrollment/perbandingan wajah, kompilasi binary native Rust satu kali:

```bash
# Install Rust compiler (hanya perlu saat build)
sudo apt-get install -y pkg-config libssl-dev g++ nasm ca-certificates libgomp1
curl https://sh.rustup.rs -sSf | sh -s -- -y
source "$HOME/.cargo/env"

# Build binary release face-service-rs
cd /var/www/absensi-smk/services/face-service-rs
cargo build --release
mkdir -p /var/www/absensi-smk/bin
cp target/release/face-service-rs /var/www/absensi-smk/bin/face-service-rs
strip /var/www/absensi-smk/bin/face-service-rs
chmod +x /var/www/absensi-smk/bin/face-service-rs
```

> **Mode Node.js Only (Tanpa Kamera AI):** Jika server hanya dipakai untuk input manual/Excel, `/hadir`, `/ortu`, dan WhatsApp Gateway, Anda boleh melewati langkah 4 ini. Server Node.js tetap berjalan normal.

---

## 5. Menjalankan Server dengan PM2 atau systemd

### Pilihan 1: Menggunakan PM2 (Praktis)

```bash
sudo npm install -g pm2
cd /var/www/absensi-smk

# 1. Jalankan Node.js Web Server
pm2 start npm --name "absensi-web" -- start

# 2. (Jika pakai kamera RTSP AI) Jalankan binary face-service-rs
pm2 start /var/www/absensi-smk/bin/face-service-rs \
  --name "absensi-face-ai" \
  --cwd /var/www/absensi-smk

pm2 save
pm2 startup
```

### Pilihan 2: Menggunakan systemd (Produksi Native Linux)

Buat `/etc/systemd/system/absensi-web.service`:

```ini
[Unit]
Description=Absensi SMK Face AI - Node.js Web Server
After=network.target

[Service]
Type=simple
WorkingDirectory=/var/www/absensi-smk
EnvironmentFile=/var/www/absensi-smk/.env
ExecStart=/usr/bin/node /var/www/absensi-smk/server.ts
Restart=always
RestartSec=3

[Install]
WantedBy=multi-user.target
```

Jika menggunakan kamera AI, buat juga `/etc/systemd/system/absensi-face-ai.service`:

```ini
[Unit]
Description=Absensi SMK Face AI - Rust Face Service
After=network.target absensi-web.service

[Service]
Type=simple
WorkingDirectory=/var/www/absensi-smk
EnvironmentFile=/var/www/absensi-smk/.env
Environment="MEDIAPIPE_MODEL_DIR=/var/www/absensi-smk/models/mediapipe_arcface"
Environment="BLAZEFACE_FULL_RANGE=1"
ExecStart=/var/www/absensi-smk/bin/face-service-rs
Restart=always
RestartSec=3

[Install]
WantedBy=multi-user.target
```

Aktifkan service:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now absensi-web
sudo systemctl enable --now absensi-face-ai   # jika memakai Face AI
```

---

## 6. Reverse Proxy Nginx + SSL & Verifikasi

Konfigurasi `/etc/nginx/sites-available/absensi.conf`:

```nginx
server {
    listen 80;
    server_name absensi.sekolah.sch.id;
    client_max_body_size 30M;

    location / {
        proxy_pass http://127.0.0.1:3000;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_read_timeout 300s;
    }
}
```

Aktifkan & pasang SSL:

```bash
sudo ln -sf /etc/nginx/sites-available/absensi.conf /etc/nginx/sites-enabled/
sudo nginx -t && sudo systemctl reload nginx
sudo certbot --nginx -d absensi.sekolah.sch.id
```

Cek kesehatan service:

```bash
curl -s http://127.0.0.1:3000/api/health
curl -s http://127.0.0.1:8001/health   # jika Face AI aktif
```
