# Buku Panduan Pengguna & Teknisi — Absensi SMK Face AI

Panduan operasional dan teknis sistem **Absensi SMK Face AI** untuk Administrator IT, Teknisi CCTV/DVR/NVR, Guru Piket, Guru BK, serta akses portal `/hadir`, `/ortu`, dan Kiosk Suara `/call`.

---

## 1. Arsitektur Ringkas, Spesifikasi 8 Core / 16 Thread & Auto-Deteksi GPU

- **Web Server & Backend (`absensi-backend-rs`)**: Native Rust + Axum + SQLite WAL + React/Vite static bundle — cepat, hemat RAM, menyajikan UI tanpa server Node.js monolitik, serta mengelola live preview RTSP dengan pembersihan proses otomatis.
- **Engine AI Wajah (`face-service-rs`)**: Native Rust (**SCRFD `det_10g` + MediaPipe FaceLandmark 468 titik + ArcFace W600K R50 512-D** lewat OpenVINO/ONNX Runtime + `retina` H.264 decoder).
- **Dioptimalkan Bawaan untuk Server 8 Core / 16 Thread (5–8 Kamera Aktif)**:
  - Aplikasi **langsung siap dijalankan setelah `docker compose build`** tanpa wajib membuat atau mengedit file `.env`.
  - Pool pipeline AI (`pool=3`, `intra_threads=2`), thread Tokio (`4`), dan slot blocking dekode frame (`16`) disetel otomatis menyesuaikan core CPU fisik serta dibatasi agar proses Linux tetap bersih dan tidak menumpuk di `top`/`htop`.
- **Siap Kamera 4MP–8MP & Auto-Deteksi Graphic Card (NVIDIA / AMD / Intel)**:
  - Saat startup, `face-service-rs` otomatis memindai perangkat GPU di container:
    - **NVIDIA GPU** (`/dev/nvidia*` + `--gpus all`): otomatis mengaktifkan akselerasi dekode video FFmpeg **`cuda` / NVDEC** bila stream H.264 Main/High masuk jalur FFmpeg.
    - **AMD GPU & Intel iGPU** (`/dev/dri/renderD128` + `--device=/dev/dri:/dev/dri`): otomatis mengaktifkan akselerasi dekode video **`vaapi`** (driver Mesa VA-API sudah terpasang di dalam image).
    - **Tanpa GPU / CPU Only**: otomatis berjalan aman memakai CPU (`retina` + `openh264` / CPU fallback) tanpa error.
- **WhatsApp Gateway Built-in**: Service sidecar ringan `wa-sidecar` (`@whiskeysockets/baileys`) untuk WhatsApp Web QR multi-nomor Round-Robin, plus opsi API HTTP resmi (Meta Cloud API, Fonnte, WABLAS).
- **Audio Kiosk Gerbang**: Piper TTS Bahasa Indonesia offline tertanam di image dengan fallback Web Speech API browser.

---

## 2. Setup Awal (Pertama Kali Dibuka)

1. Buka alamat aplikasi di browser (mis. `http://<IP-SERVER>:3080/` atau domain sekolah).
2. Jika database masih kosong, sistem otomatis menampilkan halaman **Setup Awal Sistem Absensi Sekolah** (sekali pakai).
3. Isi **Nama Sekolah**, **Nama & Email Administrator**, **Password Admin** (min. 8 karakter), serta opsional akun awal **Guru BK**.
4. Klik **Selesaikan Setup & Masuk Dashboard**.

> Untuk masuk kembali di lain waktu: buka `/` atau `/ortu` lalu klik **Login Admin / Guru / BK** di pojok kanan atas.

---

## 3. Peran Pengguna (Role)

| Role | Hak Akses Utama |
| --- | --- |
| **ADMIN** | Penuh: gerbang, kamera RTSP, kalibrasi AI, log penolakan wajah, pengaturan sistem, manajemen user, backup/restore, WhatsApp Gateway, dan semua menu harian. |
| **GURU_BK** | Penamaan wajah anonim (cluster), Face Update Review bulanan, data siswa/kelas, laporan absensi, jadwal & exception. |
| **GURU** | Monitoring dashboard, daftar absensi harian, dan rekap kehadiran. |

---

## 4. Panduan Wajib Setup Kamera CCTV, DVR / NVR & Kalibrasi (4MP–8MP)

Masuk ke menu **Gerbang & Kamera**. Agar **5–8 kamera beresolusi 4MP–8MP** berjalan stabil, ikuti ketentuan wajib berikut pada konfigurasi **Kamera IP / DVR / NVR**:

### A. Standar Wajib Setting Kamera / DVR / NVR
1. **WAJIB Codec Video: `H.264`**
   - Semua kamera RTSP maupun channel DVR/NVR **WAJIB diset ke codec `H.264`** (disarankan profil **H.264 Baseline / Constrained** bila tersedia; profil Main/High H.264 tetap didukung otomatis via fallback FFmpeg/GPU).
   - **Jangan gunakan `H.265` / `HEVC` / `H.265+` / `Smart265`**: H.265 tidak bisa didekode native oleh decoder ringan Rust dan memaksa decode CPU berat, yang akan membuat beban CPU melonjak drastis saat 5–8 kamera aktif bersamaan.
2. **Standar Minimal & Maksimal FPS di Kamera / DVR / NVR**
   - **Minimal FPS di Kamera / DVR / NVR**: **`8 FPS`** (batas bawah absolut **`5 FPS`**). Jangan pasang di bawah `5 FPS`, karena sistem membutuhkan minimal **2 frame wajah berkualitas dalam jendela voting 2.5 detik** saat siswa berjalan melewati gerbang.
   - **Maksimal FPS disarankan di Kamera / DVR / NVR**: **`15 FPS`** (rentang ideal di DVR/NVR adalah **`10–15 FPS`**). Hindari menyetel `25–30 FPS` pada kamera 4MP–8MP karena hanya membebani jaringan LAN dan CPU decode tanpa meningkatkan akurasi absensi.
   - **Target FPS Capture di Aplikasi Absensi**: atur **`5 FPS`** (untuk 5–6 kamera) atau **`4–5 FPS`** (untuk 7–8 kamera). Batas valid pengaturan aplikasi adalah `1–15 FPS`.
3. **Resolusi Native Kamera (Siap 4MP–8MP)**
   - Sistem kini menggunakan **Resolusi Asli / Native Kamera (`capture_max_width = 0`)** secara default sehingga tidak memotong kualitas piksel wajah:
     - **4MP**: `2560×1440` atau `2688×1520`
     - **5MP–6MP**: `2560×1920` / `3072×2048`
     - **8MP (4K)**: `3840×2160`
   - Bitrate di kamera/DVR/NVR disarankan **CBR/VBR stabil `1536–3072 kbps`** untuk 4MP–8MP @ 10–15 FPS dengan koneksi kabel **LAN Gigabit**.

### B. Langkah Tambah Kamera & Kalibrasi di Aplikasi
1. **Tambah Gerbang Sekolah** (`MASUK`, `KELUAR`, atau `BOTH`).
2. **Tambah Kamera RTSP**: masukkan URL RTSP (`rtsp://user:pass@ip:554/...`), klik **Uji RTSP** untuk membaca codec/resolusi/FPS aktual dari kamera, lalu klik **Tambah**.
3. **Kalibrasi Wajah per Kamera** (klik **Kalibrasi** pada kamera):
   - **Skala Capture ke Detektor AI**: Default **`Ikuti Global (Native / Asli Kamera)`**. Anda tetap bisa menurunkan skala per kamera tertentu (mis. `1920` atau `1280`) bila ada kamera 8MP yang memakai CPU terlalu tinggi.
   - **Ukuran Wajah Minimal**: Default global **`95 px`** tracking / **`110 px`** snapshot (untuk kamera gerbang jarak 2–4 meter pada resolusi 4MP–8MP, gunakan **`120–160 px`** agar hanya wajah jelas dekat gerbang yang diproses).
   - **Pembersihan Proses Otomatis**:
     - Begitu klik **Simpan Kalibrasi Kamera**, panel kalibrasi dan proses live preview FFmpeg langsung dihentikan & dibersihkan otomatis.
     - Tersedia tombol **Tutup & Bersihkan** / **Tutup Preview** untuk menghentikan stream kapan saja.
     - Jika admin lupa menutup panel kalibrasi atau live preview, sistem memiliki **auto-tutup idle 5 menit** di browser sekaligus batas keras **5 menit** di backend agar tidak ada proses FFmpeg yang tertinggal (*menyampah*) di server.

---

## 5. Pengaturan Sistem, Log Penolakan Wajah & AI

- **Pengaturan & User**:
  - `Ukuran Wajah Minimal`: default **`95 px`** (`110 px` snapshot, max `320 px`).
  - `Resolusi Capture RTSP`: default **`0 — Native (Asli Kamera)`**.
  - `Kualitas Foto Snapshot JPEG`: default **`92%`**.
  - `Kesamaan Wajah 1:N`: default **`0.60`** (adaptif: `0.55` foto sangat tajam, `0.62` kualitas menengah, margin Top-1 vs Top-2 `0.09`).
  - `Kualitas Foto Minimal`: default **`0.75`**.
- **Log Penolakan Wajah (`Log Deteksi Wajah`) & Kuota Log 1 GB (Timpah Log Baru)**:
  - Menyimpan maks. **1.000 log terakhir** khusus alasan teknis mengapa wajah ditolak berdasarkan nilai terukur vs ambang batas (mis. `aspect_ratio`, `blur_laplacian`, `yaw_deg`, `below_threshold`, `ambiguous_margin`, `vote_insufficient`), sehingga admin/teknisi mudah menyetel kalibrasi.
  - Seluruh file log layanan (`DATA_DIR/logs/backend.log` & `face-service.log`, dirotasi otomatis per `64 MB`) bersama tabel log SQLite dikendalikan oleh **Kuota Data Log 1 GB (`1024 MB`)** dengan fitur **Timpah Log Baru (Auto-Overwrite FIFO)** yang aktif secara default: ketika penuh ≥ 100%, log terlama otomatis ditimpah menuju 85% tanpa menyentuh foto/embedding siswa. Fitur ini bisa dipantau & dipicu manual di **Dashboard**, serta diatur nyala/matinya di **Pengaturan & User**.

---

## 6. Alur Data Siswa & Penamaan Wajah Anonim

1. **Otomatis dari Kamera (`Penamaan Anonim` / Guru BK)**: Wajah belum dikenal dikelompokkan (`PENDING` -> `READY`), lalu Guru BK memilih siswa yang sesuai dan klik **Hubungkan**.
2. **Import Excel & Foto (`Siswa, Jurusan & Excel`)**: Unduh template Excel, upload data siswa (`NISN`, `Nama`, `Kelas`, `Tanggal Lahir`, `No. WA Orang Tua`), serta review pembaruan foto otomatis di **Face Update Review Bulanan**.

---

## 7. Jadwal, Pengecualian & Absensi Harian

- Atur jam masuk, batas terlambat, jam pulang standar maupun khusus per hari/jurusan, serta hari libur di menu **Jadwal & Exception**.
- Pantau status `TEPAT_WAKTU`, `TERLAMBAT`, `SUDAH_PULANG`, dan `TIDAK_KELUAR` lengkap dengan foto dan export Excel/PDF.

---

## 8. WhatsApp Gateway (Notifikasi Orang Tua)

- Pilih **WhatsApp Web Built-in (Baileys Round-Robin)** (scan QR via *Perangkat Tertaut*) atau **Meta Cloud API / Fonnte / WABLAS**.
- Pengiriman antrean berjalan Round-Robin dengan jeda acak `60–120 detik` dan batas kuota harian/jam untuk menjaga keamanan nomor.

---

## 9. Halaman Kiosk, Daftar Hadir & Portal Orang Tua

- **Kiosk Panggil (`/panggil/:cameraId` atau `/call`)**: Menampilkan kartu sambutan siswa + panggilan suara offline Bahasa Indonesia per gerbang.
- **Daftar Hadir (`/hadir`)**: Menampilkan siswa hadir hari ini per kelas tanpa mempublikasikan NISN/foto/no. HP.
- **Portal Orang Tua (`/ortu` atau `/`)**: Cek rekap kehadiran bulanan berbasis `NISN` + `Tanggal Lahir`.

---

## 9B. Integrasi Aplikasi SAS LMS (API Key, Kehadiran, Sync & Pencocokan Siswa)

Admin dapat menghubungkan sistem absensi ini ke aplikasi eksternal **SAS LMS** melalui menu **Integrasi SAS LMS**:

1. **Pembuatan & Rotasi API Key (`sas_live_...`)**:
   - Buat API Key baru sesuai kebutuhan izin akses (*scopes*): `attendance:read`, `attendance:write`, `students:read`, `students:sync`, `face:match`.
   - Token lengkap hanya ditampilkan **satu kali** saat dibuat atau dirotasi; database hanya menyimpan hash SHA-256 dan mendukung revoke/hapus sewaktu-waktu.
2. **Endpoint Eksternal SAS LMS** (kirim header `X-API-Key: <token>` atau `Authorization: Bearer <token>`):
   - `GET /api/integrations/sas-lms/status` — Verifikasi koneksi, ringkasan hadir hari ini & info sekolah.
   - `GET /api/integrations/sas-lms/attendance` — Tarik rekap kehadiran harian (`daily_attendance`) & opsional log tap (`include_raw_logs=true`) berdasarkan `tanggal`, `start_date`/`end_date`, `kelas_id`, `jurusan`, atau `status`.
   - `POST /api/integrations/sas-lms/attendance` — Catat/perbarui kehadiran (`HADIR`, `TERLAMBAT`, `IZIN`, `SAKIT`, `ALPA`) dari SAS LMS.
   - `GET /api/integrations/sas-lms/students` — Ekspor master siswa lengkap dengan status mapping `external_id` dan kesiapan embedding wajah (`has_face_embedding`).
   - `POST /api/integrations/sas-lms/students/sync` — Sinkronisasi master siswa dua arah dari SAS LMS (otomatis membuat jurusan/kelas bila belum ada & menautkan `external_id`).
   - `POST /api/integrations/sas-lms/students/match` — Pencocokan deterministik data siswa SAS LMS ke siswa lokal (`external_id` → `NISN` → `NIS` → `Nama + Kelas + Tgl Lahir`) dan simpan mapping.
   - `POST /api/integrations/sas-lms/face-match` — Pencocokan foto wajah 1:N (`photoDataUrl`/`image_base64`) ke galeri AI atau pencarian identitas siswa beserta kehadiran hari ini.
3. **Webhook Real-Time Kehadiran ke SAS LMS**:
   - Aktifkan Auto-Push Webhook agar setiap tap kehadiran baru mengirim event `attendance.recorded` secara langsung ke URL SAS LMS dengan tanda tangan HMAC-SHA256 pada header `X-SAS-Signature`.
4. **Sinkronisasi Otomatis Data Siswa (`SAS LMS → Absensi`)**:
   - Aktifkan **Auto-Sync Siswa Berkala** (interval `15 menit` hingga `24 jam`) dengan URL endpoint JSON daftar siswa SAS LMS (`lms_students_pull_url`), lalu klik **Sync Sekarang** bila ingin menarik seketika (`POST /api/integrations/sas-lms/sync-now`).
   - Pencocokan berjalan otomatis dengan urutan `external_id` → `NISN` → `NIS` → `Nama + Kelas + Tgl Lahir`, memperbarui nama/kelas/status/WA tanpa menghapus **embedding wajah 512-D** yang sudah terekam, serta membuat jurusan/kelas/siswa baru bila belum ada.

---

## 10. Manual Lengkap Variabel Environment (`.env.example`) untuk Teknisi

Secara bawaan aplikasi **tidak memerlukan file `.env`** untuk langsung dijalankan (`docker compose up -d --build`). Namun bila teknisi ingin mengubah perilaku hardware, thread, atau ambang AI melalui file `.env`, berikut fungsi setiap variabelnya (detail komentar juga tersedia di `.env.example`):

### A. Jaringan & Server
| Variabel | Default Bawaan | Fungsi |
| --- | --- | --- |
| `BIND_HOST` | `0.0.0.0` | IP host binding Docker (`0.0.0.0` untuk LAN, `127.0.0.1` jika di belakang Reverse Proxy). |
| `HOST_PORT` | `3080` | Port HTTP publik di server host yang mengarah ke port container `80`. |
| `TZ` | `Asia/Jakarta` | Zona waktu untuk jadwal sekolah, absensi, dan stempel waktu log. |
| `RUST_BACKEND_PORT` | `80` | Port internal backend Rust di dalam container. |
| `RUST_LOG` | `absensi_backend_rs=info` | Level log backend (`info`, `warn`, `error`, `debug`). |

### B. Penyimpanan & Keamanan Internal
| Variabel | Default Bawaan | Fungsi |
| --- | --- | --- |
| `DATA_DIR` | `/app/data` | Folder database SQLite, snapshot wajah, log layanan (`logs/`), cache OpenVINO, TTS cache, dan backup. |
| `DATA_MAX_BYTES_GB` | `20` | Batas maksimal kapasitas `DATA_DIR` (GB) sebelum pembersihan snapshot/cache otomatis. |
| `LOG_MAX_MB` | `1024` | Kuota maksimal data log (file log layanan + tabel log SQLite) dalam MB (default `1024` MB = `1 GB`) dengan mode **Timpah Log Baru** otomatis. |
| `WA_STORAGE_DIR` | `/app/storage` | Folder kredensial login WhatsApp Web & file secret token. |
| `INTERNAL_TOKEN_FILE` | `/app/storage/secrets/internal_token` | Lokasi token rahasia komunikasi internal antar service Rust (dibuat otomatis). |

### C. Hardware GPU, 8 Core / 16 Thread & Concurrency AI
| Variabel | Default Bawaan | Fungsi |
| --- | --- | --- |
| `RTSP_HWACCEL` | `auto` | Mode dekode GPU untuk FFmpeg RTSP: `auto` (deteksi NVIDIA/AMD/Intel lalu fallback CPU), `nvidia`, `amd`, `vaapi`, atau `cpu`. |
| `FACE_PIPELINE_POOL_SIZE` | Otomatis (`3` pada 8+ core) | Jumlah sesi pipeline AI (`SCRFD + Landmark + ArcFace`) paralel. Naikkan bila CPU >12 core, turunkan ke `1–2` di mini PC 2–4 core. |
| `FACE_INTRA_THREADS` | Otomatis (`2` pada 8c) | Thread komputasi per sesi ONNXRuntime/OpenVINO (`core_fisik / pool_size`, dijaga 2–3). |
| `FACE_TOKIO_WORKERS` | Otomatis (`4` pada 8c) | Jumlah worker async Tokio untuk jaringan & koordinasi worker RTSP. |
| `FACE_MAX_BLOCKING_THREADS` | Otomatis (`16` pada pool=3) | Batas thread pool blocking untuk dekode video 5–8 kamera & penulisan snapshot JPEG. |
| `OMP_NUM_THREADS` | `2` | Batas thread OpenMP agar tidak membuat puluhan thread berlebih saat dicek di `top`. |
| `OPENBLAS_NUM_THREADS` | `1` | Batas thread OpenBLAS untuk operasi matriks kecil. |
| `MKL_NUM_THREADS` | `2` | Batas thread Intel MKL/OpenVINO CPU. |

### D. Tuning Deteksi RTSP & Model AI
| Variabel | Default Bawaan | Fungsi |
| --- | --- | --- |
| `SCRFD_FRAME_INTERVAL` | `2` | Scan full-frame setiap N frame saat ada gerakan (naikkan ke `3` bila 8 kamera 4K ramai bersamaan). |
| `SCRFD_ACTIVE_DISCOVERY_INTERVAL` | `8` | Interval scan full-frame mencari wajah baru saat sudah ada wajah aktif di-track ROI. |
| `SCRFD_IDLE_HEARTBEAT_SEC` | `1.0` | Jeda minimal scan penuh (detik) saat suasana kamera sepi tanpa gerakan. |
| `SCRFD_INPUT_SIZE` | `640` | Ukuran input letterbox full-frame SCRFD (`640` seimbang untuk 4MP–8MP; `800` bila jarak sangat jauh). |
| `SCRFD_ROI_INPUT_SIZE` | `320` | Ukuran input pass ROI cepat per wajah (`320` jauh lebih ringan untuk multi-kamera). |
| `SCRFD_ROI_HALF_W` / `H` | `300` / `400` | Radius kotak crop ROI di sekitar tracklet wajah pada resolusi asli kamera. |
| `SCRFD_USE_OPENVINO` | `1` | Mengaktifkan runtime OpenVINO CPU (`1`) untuk SCRFD dengan fallback otomatis ONNXRuntime (`0` untuk paksa ORT). |
| `OV_CACHE_DIR` | `/app/data/ov_cache` | Folder cache graph terkompilasi OpenVINO agar restart berikutnya cepat. |

### E. Parameter Kualitas & Pencocokan Awal (Opsional Override)
Variabel `FACE_CAPTURE_MAX_WIDTH=0`, `FACE_MIN_SIZE_TRACKING_PX=95`, `FACE_MIN_SIZE_SNAPSHOT_PX=110`, `FACE_MAX_SIZE_PX=320`, `FACE_DET_CONFIDENCE_MIN=0.58`, `FACE_SIMILARITY_1N=0.60`, `FACE_MATCH_MARGIN_MIN=0.09`, `FACE_VOTE_THRESHOLD=0.55`, `FACE_VOTE_WINDOW_SEC=2.5`, `FACE_BLUR_LAPLACIAN_MIN=85`, `FACE_POSE_YAW_MAX=25`, `FACE_POSE_PITCH_MAX=20`, `FACE_POSE_ROLL_MAX=15`, `FACE_IOI_MIN_PX=30`, `FACE_MIN_SNAPSHOT_QUALITY=0.75`, `FACE_JPEG_QUALITY=92` tersedia di `.env.example` jika ingin memaksa nilai startup; seluruhnya juga dapat diatur langsung dari menu **Pengaturan & User** di web.
