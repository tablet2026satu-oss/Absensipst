# Manual Instalasi — Panel VPS aaPanel (Node Project & Multi-Sekolah)

Aplikasi **Absensi SMK Face AI** sudah dilengkapi skrip khusus untuk **aaPanel** (`scripts/setup-school.sh` dan `scripts/auto-update.sh`), mendukung **multi-sekolah/multi-domain** dalam 1 VPS dengan user non-root `www`.

---

## 1. Persiapan di aaPanel

1. Masuk ke **aaPanel -> App Store**, pastikan terpasang:
   - **Nginx** (disarankan)
   - **Node.js Version Manager**: pasang **Node.js v22.18+ atau v24 LTS** dan jadikan versi CLI default (*Set Default*).
   - *(Opsional untuk Face AI)* **Docker Manager** (atau ikuti cara compile native Rust di [`INSTALL_NODEJS.md`](INSTALL_NODEJS.md)).
2. Pastikan port firewall VPS hanya membuka `80`, `443`, dan `22` (port internal aplikasi seperti `3001` & `8001` otomatis bind ke `127.0.0.1`).

---

## 2. Upload / Clone Project & Jalankan `setup-school.sh`

Masuk ke terminal SSH VPS:

```bash
mkdir -p /www/wwwroot/absensi.sekolah.sch.id
git clone <URL_REPO_ANDA> /www/wwwroot/absensi.sekolah.sch.id
cd /www/wwwroot/absensi.sekolah.sch.id

# Pasang dependensi Node.js
npm install --no-audit --no-fund

# Jalankan setup otomatis (otomatis pilih port kosong 3001+, buat .env, build dist/, set owner www:www)
bash scripts/setup-school.sh --domain absensi.sekolah.sch.id --aapanel-name absensi-sekolah
```

Catat **Port Terpilih** yang dicetak skrip di akhir output (misalnya `3001`).

> Jika Docker terpasang di VPS, `setup-school.sh` otomatis menjalankan container companion `docker-compose.face.yml` untuk Face AI di port `8001`. Jika tidak memakai Docker, jalankan `face-service-rs` via `systemd` (lihat [`INSTALL_NODEJS.md`](INSTALL_NODEJS.md)).

---

## 3. Tambah Node Project di Dashboard aaPanel

1. Buka **aaPanel -> Website -> Node project -> Add Node Project**:
   - **Path**: `/www/wwwroot/absensi.sekolah.sch.id`
   - **Name**: `absensi-sekolah` (samakan dengan `--aapanel-name`)
   - **Run opt**: `start` *(menjalankan `node server.ts`)*
   - **Port**: `3001` *(sesuai Port Terpilih dari skrip)*
   - **Node version**: `v24.x` (atau `v22.18+`)
   - **Run user**: `www` *(JANGAN `root`)*
   - **Domain**: isi `absensi.sekolah.sch.id`
   - **Mapping**: **Centang / Aktifkan** agar aaPanel otomatis membuat Reverse Proxy Nginx yang benar (tidak perlu edit manual).
2. Klik **Submit / Confirm** dan pastikan status project **Running**.
3. Klik nama project -> tab **SSL** -> pasang **Let's Encrypt** dan aktifkan **Force HTTPS**.
4. Pastikan konfigurasi Nginx aaPanel mendukung **WebSocket** (`Upgrade` & `Connection "upgrade"`) serta `client_max_body_size 30M;` agar upload foto/Excel & stream WebSocket kiosk lancar.

---

## 4. Aktifkan Auto-Update GitHub (Opsional)

Jika ingin aplikasi memperbarui kode otomatis tiap 1 jam dari GitHub (aman untuk SQLite karena ada backup pre-update):

```bash
cd /www/wwwroot/absensi.sekolah.sch.id
sudo bash scripts/auto-update.sh --install-cron --manager aapanel
```

Cek status auto-update kapan saja:

```bash
bash scripts/auto-update.sh --status
```

---

## 5. Verifikasi

```bash
curl -s http://127.0.0.1:3001/api/health
```

Lalu buka `https://absensi.sekolah.sch.id/` di browser untuk menyelesaikan **Setup Awal Admin**.
