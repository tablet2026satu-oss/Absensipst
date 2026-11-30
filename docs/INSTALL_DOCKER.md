# Manual Docker Build & Menjalankan Aplikasi — Absensi SMK Face AI (Full-Rust)

Panduan ini menjelaskan langkah lengkap mulai dari menyiapkan `.env`, melakukan **Docker build sampai menjadi image** (`absensi-smk-face-ai:latest`), menjalankan container dengan **Docker Compose** maupun **`docker run`**, hingga memverifikasi Face AI, RTSP CCTV, `ping`, dan akses internet.

---

## 1. Prasyarat di Server / VPS

Pastikan Docker Engine dan plugin `docker compose` v2 sudah terpasang:

```bash
curl -fsSL https://get.docker.com | sh
sudo systemctl enable --now docker
docker --version
docker compose version
```

> **Catatan RAM saat Build Rust:** Jika VPS memiliki RAM `<= 2 GB`, tambahkan swap `2–4 GB` agar kompilasi Cargo (`--release` + LTO) tidak terkena OOM:
> ```bash
> sudo fallocate -l 4G /swapfile && sudo chmod 600 /swapfile && sudo mkswap /swapfile && sudo swapon /swapfile
> ```

---

## 2. Siapkan Folder Data & Konfigurasi `.env` (Opsional untuk Expert)

> **Langsung Jadi Tanpa `.env`:** Seluruh environment bawaan (`TZ`, `RUST_BACKEND_PORT`, `DATA_DIR`, `WA_STORAGE_DIR`, `INTERNAL_TOKEN_FILE`, `FACE_SERVICE_URL`, `WA_GATEWAY_URL`, path model ONNX & Piper) **tetap tertanam dan terisi otomatis** di `Dockerfile` + `docker/entrypoint.sh`. Anda tidak wajib membuat `.env` untuk menjalankan aplikasi.

Masuk ke direktori project dan buat folder persisten terlebih dahulu:

```bash
cd /opt/Absensipst   # sesuaikan dengan folder repo Anda
mkdir -p data storage
```

Jika Anda (expert) ingin mengkustomisasi port atau variabel runtime secara manual, salin `.env.example` menjadi `.env`:

```bash
cp .env.example .env
```

Isi referensi `.env` yang siap jalan:

```env
BIND_HOST=0.0.0.0
HOST_PORT=3080
TZ=Asia/Jakarta
RUST_BACKEND_PORT=80
RUST_LOG=absensi_backend_rs=info
DATA_DIR=/app/data
WA_STORAGE_DIR=/app/storage
STATIC_DIST_DIR=/app/dist
INTERNAL_TOKEN_FILE=/app/storage/secrets/internal_token
FACE_SERVICE_URL=http://127.0.0.1:8001
FACE_PORT=8001
WEB_BACKEND_URL=http://127.0.0.1:80
WA_GATEWAY_URL=http://127.0.0.1:8003
WA_SIDECAR_HOST=127.0.0.1
WA_SIDECAR_PORT=8003
BLAZEFACE_FULL_RANGE=0
MEDIAPIPE_MODEL_DIR=/app/models/mediapipe_arcface
MEDIAPIPE_DETECTOR_ONNX=/app/models/mediapipe_arcface/blazeface_short_range.onnx
MEDIAPIPE_LANDMARK_ONNX=/app/models/mediapipe_arcface/face_landmark_192.onnx
ARCFACE_ONNX=/app/models/mediapipe_arcface/w600k_r50.onnx
PIPER_BIN=/usr/local/piper/piper
PIPER_MODEL=/app/models/piper/id_ID-news_tts-medium.onnx
```

- Gunakan `BIND_HOST=0.0.0.0` jika ingin akses langsung lewat `http://<IP_SERVER>:3080`.
- Gunakan `BIND_HOST=127.0.0.1` jika memakai Reverse Proxy Nginx/Caddy di host yang sama.

---

## 3. Manual Docker Build Sampai Jadi Image

Dockerfile root memiliki **4 stage** otomatis:
1. **`backend-builder`**: `cargo test --release` + build `absensi-backend-rs`
2. **`face-builder`**: `cargo test --release` + build `face-service-rs` + `libonnxruntime.so`
3. **`web-builder`**: build frontend React + Vite ke `/app/dist`
4. **Runtime Final (`node:24-bookworm-slim`)**: install `ffmpeg`, `supervisor`, `iputils-ping`, `dnsutils`, `curl`, `ca-certificates`, `wa-sidecar`, unduh otomatis **model ONNX MediaPipe BlazeFace + FaceMesh + ArcFace 512-D** dan **Piper TTS Indonesia**.

### Opsi A — Build Image dengan `docker build` (Menyimpan Log ke File)

```bash
DOCKER_BUILDKIT=1 docker build \
  --progress=plain \
  -t absensi-smk-face-ai:latest \
  . 2>&1 | tee docker-build.log
```

Cek hasil image yang sudah jadi:

```bash
docker images absensi-smk-face-ai:latest
```

### Opsi B — Build Melalui Docker Compose

```bash
docker compose build --progress=plain 2>&1 | tee docker-build.log
```

### (Opsional) Export & Pindahkan Image ke Server Lain Tanpa Build Ulang

```bash
# Simpan image menjadi file arsip terkompresi
docker save absensi-smk-face-ai:latest | gzip > absensi-smk-face-ai-latest.tar.gz

# Di server tujuan, muat ulang image
gunzip -c absensi-smk-face-ai-latest.tar.gz | docker load
```

---

## 4. Manual Menjalankan di Docker

### Cara 1 — Menggunakan `docker compose` (Disarankan)

```bash
docker compose up -d
```

Jika ingin membuild ulang sekaligus menjalankan:

```bash
docker compose up -d --build
```

Perintah manajemen harian:

```bash
docker compose ps
docker compose logs -f --tail=100
docker compose restart
docker compose down
```

### Cara 2 — Menggunakan `docker run` Langsung (dari Image yang Sudah Jadi)

```bash
docker run -d \
  --name absensi-smk-face-ai \
  --restart unless-stopped \
  --env-file .env \
  -p "${HOST_PORT:-3080}:80" \
  -v "$(pwd)/data:/app/data" \
  -v "$(pwd)/storage:/app/storage" \
  --dns 1.1.1.1 \
  --dns 8.8.8.8 \
  absensi-smk-face-ai:latest
```

> **Tips Kamera RTSP di LAN / VLAN Khusus:** Jika IP kamera CCTV sekolah tidak dapat dijangkau dari network bridge default Docker, tambahkan `network_mode: host` di `docker-compose.yml` (dan hapus bagian `ports:`), atau jalankan `docker run` dengan flag `--network host` (backend otomatis listen di `PORT=80` atau ubah `RUST_BACKEND_PORT=3080` di `.env`).

---

## 5. Verifikasi Semua Layanan, Face AI, `ping` & Internet

Setelah container berjalan (`Up`):

### A. Cek Semua Service Internal (`supervisord`)

```bash
docker exec -it absensi-smk-face-ai supervisorctl status
```

Pastikan ketiga service berstatus `RUNNING`:
- `absensi-backend-rs` -> `RUNNING`
- `wa-sidecar` -> `RUNNING`
- `rust-face-service` -> `RUNNING`

### B. Cek Health Backend & Engine Face AI (512-D)

```bash
curl -s http://127.0.0.1:3080/api/health
docker exec -it absensi-smk-face-ai curl -s http://127.0.0.1:8001/health
```

Pastikan output Face AI mengembalikan `"ok": true` dan `"dims": 512`.

### C. Cek `ping`, DNS & Koneksi Internet dari Dalam Container

Image sudah dibekali `iputils-ping`, `dnsutils`, `curl`, dan `ca-certificates`:

```bash
docker exec -it absensi-smk-face-ai ping -c 3 1.1.1.1
docker exec -it absensi-smk-face-ai ping -c 3 google.com
docker exec -it absensi-smk-face-ai curl -I https://api.whatsapp.com
```

### D. Cek Model ONNX & FFmpeg RTSP

```bash
docker exec -it absensi-smk-face-ai ls -lh /app/models/mediapipe_arcface/
docker exec -it absensi-smk-face-ai ffmpeg -version | head -n 2
```

---

## 6. Pasang Reverse Proxy Nginx + SSL (Opsional untuk Domain Sekolah)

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

Aktifkan HTTPS:

```bash
sudo apt install -y certbot python3-certbot-nginx
sudo certbot --nginx -d absensi.smkn1.sch.id
```

---

## 7. Backup & Pembaruan (Update)

### Backup Data & Session WhatsApp

```bash
tar -czf backup-absensi-$(date +%F).tar.gz data/ storage/ .env
```

### Update ke Versi Terbaru

```bash
git pull origin main
docker compose up -d --build
docker image prune -f
```
