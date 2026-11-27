# Manual Instalasi — CloudPanel, CyberPanel, cPanel & Plesk

Panduan pemasangan aplikasi **Absensi SMK Face AI** di panel VPS berbasis website/Node.js management (**CloudPanel**, **CyberPanel**, **cPanel**, dan **Plesk**).

> **Catatan Inti Semua Panel:**
> 1. Aplikasi membutuhkan **Node.js `>= v22.18` atau `v24 LTS`** (`node:sqlite` + native TypeScript).
> 2. Panel cukup bertugas menjalankan proses **Node.js web server** + **Reverse Proxy HTTPS/WebSocket**.
> 3. Untuk fitur kamera AI RTSP (`face-service-rs`), jalankan sebagai **companion service** di `127.0.0.1:8001` (via `systemd` native atau `docker-compose.face.yml`).

---

## 1. CloudPanel (Nginx + Node.js Site)

CloudPanel sangat cocok karena memakai Nginx murni dan mendukung Node.js LTS.

### Langkah Setup di CloudPanel
1. Login ke CloudPanel -> **+ Add Site** -> pilih **Create a Node.js Site**.
2. Isi:
   - **Domain Name**: `absensi.sekolah.sch.id`
   - **Node.js Version**: pilih **22 LTS** atau **24 LTS** (pastikan `node -v >= 22.18`)
   - **App Port**: `3000` (atau port unik mis. `3001`)
3. Masuk ke terminal SSH sebagai user site tersebut (mis. `su - absensi-user`), masuk ke folder site `htdocs/absensi.sekolah.sch.id`:
   ```bash
   git clone <URL_REPO_ANDA> .
   npm install --no-audit --no-fund
   npm run build
   mkdir -p data/snapshots data/tts_cache data/backups data/secrets storage/wa_auth
   ```
4. Buat `.env` (`PORT=3000`, `NODE_ENV=production`, `FACE_SERVICE_URL=http://127.0.0.1:8001`, `WA_GATEWAY_AUTO_SPAWN=0`, `WA_NODE_FALLBACK=1`).
5. Jalankan via **PM2** (di user site) atau **systemd** (lihat [`INSTALL_NODEJS.md`](INSTALL_NODEJS.md)):
   ```bash
   pm2 start npm --name "absensi-web" -- start
   pm2 save
   ```
6. Di CloudPanel -> **Site Settings -> SSL/TLS** -> **Actions -> New Let's Encrypt Certificate**.
7. Di tab **Vhost**, pastikan blok `location /` mengaktifkan WebSocket & limit upload:
   ```nginx
   client_max_body_size 30M;
   proxy_http_version 1.1;
   proxy_set_header Upgrade $http_upgrade;
   proxy_set_header Connection "upgrade";
   ```

---

## 2. CyberPanel (OpenLiteSpeed + Reverse Proxy)

CyberPanel menggunakan OpenLiteSpeed; cara paling stabil adalah menjalankan Node.js lewat **PM2 / systemd** lalu menghubungkannya via OpenLiteSpeed Reverse Proxy.

### Langkah Setup di CyberPanel
1. **Websites -> Create Website** untuk domain `absensi.sekolah.sch.id` + centang **SSL**.
2. Masuk ke SSH server, pasang **Node.js 24 LTS** dan **PM2** (lihat [`INSTALL_NODEJS.md`](INSTALL_NODEJS.md)).
3. Clone project ke `/home/absensi.sekolah.sch.id/app`, jalankan `npm install && npm run build`, siapkan `.env` (`PORT=3000`), lalu jalankan dengan PM2/systemd.
4. Buka **OpenLiteSpeed WebAdmin** (port `:7080`) atau edit **vHost Conf** situs di CyberPanel (**Websites -> List Websites -> Manage -> vHost Conf**):
   - Tambahkan **External App** (Web Server):
     - Name: `absensi_node`
     - Address: `127.0.0.1:3000`
     - Max Connections: `100`
   - Tambahkan **Context** (`Proxy`):
     - URI: `/`
     - Web Server: `absensi_node`
   - Tambahkan **WebSocket Proxy** di vHost:
     - URI: `/ws` -> Address: `127.0.0.1:3000`
5. Klik **Graceful Restart** OpenLiteSpeed.

---

## 3. cPanel / WHM (Application Manager / Node.js Selector)

> **Syarat cPanel:** Hanya cocok untuk **VPS/Dedicated cPanel** yang memberi akses root/SSH untuk memasang Node.js `>= 22.18` (shared hosting cPanel lama dengan Node.js 16/18/20 tidak didukung oleh `node:sqlite`).

### Langkah Setup di cPanel
1. Pastikan EasyApache 4 / CloudLinux Node.js menyediakan **Node.js 22.18+ / 24**.
2. Clone & build project di `/home/<username>/absensi-smk`:
   ```bash
   npm install --no-audit --no-fund
   npm run build
   ```
3. Buka **cPanel -> Setup Node.js App** (atau **Application Manager**):
   - **Node.js version**: `22` / `24`
   - **Application mode**: `Production`
   - **Application root**: `absensi-smk`
   - **Application URL**: `absensi.sekolah.sch.id`
   - **Application startup file**: `server.ts`
   - **Environment Variables**: `NODE_ENV=production`, `DATA_DIR=./data`, `WA_GATEWAY_AUTO_SPAWN=0`, `WA_NODE_FALLBACK=1`, `FACE_SERVICE_URL=http://127.0.0.1:8001`
4. Klik **Start / Restart**.
   - *Catatan:* Jika Passenger cPanel tidak meneruskan flag WebSocket atau `node:sqlite` dengan baik pada versi OS tertentu, jalankan server via `systemd` di port `3001` dan buat `.htaccess` / Apache `ProxyPass` (`mod_proxy_wstunnel`) ke `http://127.0.0.1:3001`.

---

## 4. Plesk (Node.js Extension)

1. Buka **Plesk -> Extensions**, pastikan **Node.js** terpasang dan pilih **Node.js 22.18+ / 24**.
2. Upload/Git pull repo ke domain `absensi.sekolah.sch.id`.
3. Di menu **Node.js** domain tersebut:
   - **Document Root**: `/httpdocs/dist`
   - **Application Root**: `/httpdocs`
   - **Application Startup File**: `server.ts`
   - **Custom Environment Variables**: `NODE_ENV=production`, `DATA_DIR=./data`, `WA_GATEWAY_AUTO_SPAWN=0`, `WA_NODE_FALLBACK=1`, `FACE_SERVICE_URL=http://127.0.0.1:8001`
4. Klik **NPM install** -> **Run Script** `build` -> **Enable Node.js**.
5. Di **Apache & nginx Settings**, pastikan **Proxy mode** & dukungan WebSocket aktif (`proxy_http_version 1.1` + `Upgrade`).

---

## Mengaktifkan Face AI RTSP di Semua Panel di Atas

Panel website di atas hanya menjalankan proses Node.js. Untuk mengaktifkan **Face AI 512-D** dari kamera RTSP, jalankan salah satu di SSH root VPS:
- **Via systemd native** (tanpa Docker): ikuti Langkah 4 & 5 di [`INSTALL_NODEJS.md`](INSTALL_NODEJS.md).
- **Via Docker companion** (praktis): jalankan `docker compose -f docker-compose.face.yml up -d --build` di folder project agar service Rust Face AI aktif di `http://127.0.0.1:8001`.
