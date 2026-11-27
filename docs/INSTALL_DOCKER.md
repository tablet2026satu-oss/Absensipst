# Manual Instalasi — Docker & Docker Compose

Panduan ini membahas dua skenario Docker:
1. **Mode All-in-One (`Dockerfile` + `docker-compose.yml`)** — Satu container ramping berisi Node.js Web Server + Built-in Baileys WA + Static FFmpeg + Rust Face AI + Piper TTS.
2. **Mode Hybrid Companion (`docker-compose.face.yml`)** — Hanya menjalankan **Rust Face AI (`face-service-rs`)** di Docker, sementara aplikasi Node.js dijalankan terpisah di host/panel (aaPanel, PM2, CloudPanel, dll.).

---

## Prasyarat

- Linux VPS / Server (Ubuntu 22.04/24.04 atau Debian 12)
- Docker Engine `>= 24.x` dan plugin `docker compose` v2

Instalasi cepat Docker di Ubuntu/Debian (jika belum ada):

```bash
curl -fsSL https://get.docker.com | sh
sudo systemctl enable --now docker
docker compose version
```

---

## Opsi A — Instalasi All-in-One (Disarankan)

### 1. Clone Repositori

```bash
git clone <URL_REPO_ANDA> absensi-smk
cd absensi-smk
```

### 2. Siapkan Folder Data Persisten

Pastikan folder `./data` dan `./storage` ada sebelum container berjalan:

```bash
mkdir -p data storage
```

### 3. Build & Jalankan Container

Secara default `docker-compose.yml` memetakan port container `80` ke `127.0.0.1:3080` (ubah lewat variabel `HOST_PORT` jika perlu):

```bash
# Jalankan di port lokal 3080 (untuk dibelakang Nginx/Caddy/Cloudflare Tunnel)
docker compose up -d --build
```

Jika ingin langsung ekspos ke port lain (misal `HOST_PORT=8080`):

```bash
HOST_PORT=8080 docker compose up -d --build
```

> **Catatan Build Pertama Kali:** Stage 1 akan mengompilasi `face-service-rs` (Rust release + LTO) dan mengunduh model Piper TTS Indonesia. Build berikutnya sangat cepat karena memanfaatkan Docker layer cache dan `.dockerignore`.

### 4. Verifikasi Container Sehat

```bash
docker compose ps
docker compose logs -f --tail=100
curl -s http://127.0.0.1:3080/api/health
```

Jika status `healthy` dan `/api/health` mengembalikan JSON `ok: true`, lanjutkan buka domain/IP di browser untuk mengisi **Setup Awal Sekolah**.

---

## Opsi B — Pasang Reverse Proxy Nginx + SSL (Domain Sekolah)

Jika container bind ke `127.0.0.1:3080`, arahkan Nginx ke port tersebut (wajib sertakan header WebSocket):

```nginx
server {
    listen 80;
    server_name absensi.smkn1.sch.id;
    client_max_body_size 30M;

    location / {
        proxy_pass http://127.0.0.1:3080;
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

Pasang SSL gratis Let's Encrypt:

```bash
sudo apt install -y certbot python3-certbot-nginx
sudo certbot --nginx -d absensi.smkn1.sch.id
```

---

## Opsi C — Mode Hybrid (`docker-compose.face.yml`)

Gunakan file `docker-compose.face.yml` **hanya** jika Node.js server Anda dijalankan langsung di host (PM2/systemd/aaPanel) dan Anda hanya ingin membungkus service Rust Face AI di Docker.

Pastikan file `.env` pada folder project sudah memuat `PORT`, `FACE_PORT=8001`, dan `DATA_DIR=./data`, lalu jalankan:

```bash
docker compose -f docker-compose.face.yml up -d --build
curl -s http://127.0.0.1:8001/health
```

---

## Pembaruan (Update) & Backup

### Update Versi Terbaru

```bash
git pull origin main
docker compose up -d --build
docker image prune -f
```

### Backup Manual Data Penting

Semua database SQLite, foto snapshot, dan sesi WhatsApp tersimpan di `./data` dan `./storage`:

```bash
tar -czf backup-absensi-$(date +%F).tar.gz data/ storage/
```
