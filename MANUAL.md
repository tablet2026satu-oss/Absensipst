# Buku Panduan Pengguna — Absensi SMK Face AI

Panduan operasional lengkap sistem **Absensi SMK Face AI** untuk Administrator IT, Guru Piket, Guru BK, serta akses portal `/hadir`, `/ortu`, dan Kiosk Suara `/call`.

---

## 1. Arsitektur Ringkas & Teknologi

- **Web Server & Backend (Native Rust)**: `absensi-backend-rs` (Rust + Axum + SQLite WAL + React/Vite bundle) — cepat, hemat RAM, mendukung WebSocket real-time dan FFmpeg RTSP probe/live preview.
- **Engine AI Wajah (Native Rust)**: `face-service-rs` (MediaPipe BlazeFace + FaceLandmark 468 + ArcFace W600K R50 512-D lewat ONNX Runtime + Retina H.264 decoder) aktif otomatis di dalam container Docker.
- **WhatsApp Gateway Built-in**: Service sidecar ringan `wa-sidecar` (`@whiskeysockets/baileys`) tanpa browser Chromium/Python, plus dukungan API resmi (Meta Cloud API, Fonnte, WABLAS).
- **Audio Kiosk Gerbang**: Piper TTS Bahasa Indonesia offline tertanam di image dengan fallback Web Speech API browser.

---

## 2. Setup Awal (Pertama Kali Dibuka)

1. Buka alamat aplikasi di browser (mis. `https://absensi.sekolah.sch.id/`).
2. Jika database masih kosong, sistem otomatis menampilkan halaman **Setup Awal Sistem Absensi Sekolah** (sekali pakai).
3. Isi:
   - **Nama Sekolah** (mis. `SMK Negeri 1 Nusantara`)
   - **Nama & Email Administrator**
   - **Password Admin** (minimal 8 karakter, bukan password lemah bawaan)
   - Opsional: centang untuk langsung membuat 1 akun **Guru BK**.
4. Klik **Selesaikan Setup & Masuk Dashboard**. Halaman setup akan otomatis terkunci permanen.

> Untuk masuk kembali di lain waktu: buka `/ortu` atau `/` lalu klik **Login Admin / Guru / BK** di pojok kanan atas.

---

## 3. Peran Pengguna (Role)

| Role | Hak Akses Utama |
| --- | --- |
| **ADMIN** | Penuh: gerbang, kamera RTSP, kalibrasi AI, pengaturan sistem, manajemen user, backup/restore, WhatsApp Gateway, dan semua menu harian. |
| **GURU_BK** | Penamaan wajah anonim (cluster), Face Update Review bulanan, data siswa/kelas, laporan absensi, jadwal & exception. |
| **GURU** | Monitoring dashboard, daftar absensi harian, dan rekap kehadiran. |

---

## 4. Setup Gerbang, Kamera RTSP & Kalibrasi Wajah (Start 320 px)

Masuk ke menu **Gerbang & Kamera**:

1. **Tambah Gerbang Sekolah**:
   - Masukkan nama gerbang (mis. `Gerbang Utama`), lokasi, dan tipe (`MASUK`, `KELUAR`, atau `BOTH`).
2. **Tambah Kamera RTSP**:
   - Masukkan nama kamera unik, pilih gerbang, masukkan URL RTSP (`rtsp://user:pass@ip:554/...`), resolusi stream (disarankan **1920x1080 (1080p)**), dan FPS capture (default `5`).
   - Klik **Uji RTSP** untuk memastikan stream video terbaca, lalu klik **Tambah**.
3. **Kalibrasi Wajah per Kamera** (klik tombol **Kalibrasi** di daftar kamera):
   - **Skala Capture ke Detektor AI**: Disarankan **`1920 px (Full HD 1080p)`** (atau `Resolusi Asli / Native` bila bandwidth & CPU memadai) agar wajah di kejauhan tidak pecah atau blur.
   - **Ukuran Wajah Minimal**: Default **`320 px`** (preset tersedia: `320 px`, `400 px`, `480 px`, `640 px`, `800 px`). Target mulai `320 px` menjaga hasil crop wajah tetap lebar, tajam, dan akurat.
   - Bila dalam 1 frame ada beberapa wajah sekaligus, engine AI otomatis **meranking dan memprioritaskan wajah terbesar dan kualitas terbaik**, lalu menyaring wajah latar belakang yang terlalu kecil.

---

## 5. Pengaturan Sistem & AI

Masuk ke menu **Pengaturan & User**:

- **Parameter Utama** (tampilan ringkas):
  - `Nama Sekolah`, `Cutoff TIDAK_KELUAR`, `Mode Suara Kiosk Gerbang`
  - `Ukuran Wajah Minimal`: mulai **`320 px`** (chip cepat `320 px`, `400 px`, `480 px`, `640 px`)
  - `Resolusi Capture RTSP`: default **`1920 px (Full HD 1080p)`**
  - `Kualitas Foto Snapshot JPEG`: default **`92%`**
  - `Kesamaan Wajah 1:N`: default **`0.70` (70%)**
  - `Kualitas Foto Minimal`: default **`0.70` (70%)**
  - Toggle **Auto-Backup Harian (`.sqlite.gz`)** & **Auto Re-Embedding (00:00 WIB)**
- **Pengaturan Lanjutan AI, Cluster & Audio**: terlipat rapi dalam panel opsional agar tampilan utama tetap sederhana.
- **Mode Produksi**: Membersihkan data contoh/simulasi sambil menjaga kamera RTSP nyata, gerbang, jadwal, template WhatsApp, dan akun user tetap utuh.

---

## 6. Alur Data Siswa & Penamaan Wajah Anonim

Ada 2 cara mengisi profil wajah siswa:

### A. Cara Otomatis dari Kamera (Penamaan Anonim / Guru BK)
1. Siswa berjalan melewati kamera gerbang -> wajah belum dikenal masuk ke **Penamaan Anonim** (`PENDING` -> otomatis naik ke `READY` setelah beberapa deteksi berkualitas).
2. Guru BK membuka menu **Penamaan Anonim**, melihat koleksi foto crop lebar beresolusi tinggi (klik foto untuk perbesar di lightbox), lalu memilih siswa yang sesuai dari daftar (atau membuat siswa baru) dan klik **Hubungkan**.
3. Semua histori absensi cluster tersebut otomatis tersambung ke siswa terkait.

### B. Cara Manual / Massal (Import Excel & Foto)
1. Masuk ke menu **Siswa, Jurusan & Excel**.
2. Unduh template Excel atau upload daftar siswa (`NISN`, `Nama`, `Kelas`, `Tanggal Lahir`, `No. WA Orang Tua`).
3. Upload foto profil siswa atau biarkan terisi otomatis melalui **Face Update Review Bulanan** (top-3 kualitas terbaik yang disetujui Guru BK).

---

## 7. Jadwal, Pengecualian & Absensi Harian

- **Jadwal & Exception**: Atur jam masuk, batas terlambat, dan jam pulang standar maupun jadwal khusus per hari/jurusan, serta daftar hari libur nasional/sekolah.
- **Absensi Harian**: Memantau siapa saja yang `TEPAT_WAKTU`, `TERLAMBAT`, `SUDAH_PULANG`, `TIDAK_KELUAR`, beserta foto deteksi dan gerbangnya.
- **Laporan & Export**: Rekap persentase kehadiran bulanan per kelas/siswa dan unduh laporan Excel (`.xlsx`).

---

## 8. WhatsApp Gateway (Notifikasi Orang Tua)

Masuk ke menu **WhatsApp Gateway**:

1. Pilih provider:
   - **WhatsApp Web Built-in (Baileys + Round-Robin Multi-Nomor)** — gratis, langsung jalan di service `wa-sidecar` tanpa browser tambahan.
   - **Meta WhatsApp Cloud API**, **Fonnte**, atau **WABLAS** — cukup isi API Key.
2. Untuk **WA Web Built-in**:
   - Tambahkan satu atau beberapa nomor pengirim sekolah.
   - Klik **Scan QR**, lalu pindai dari menu *Perangkat Tertaut* di aplikasi WhatsApp HP.
   - Antrean pengiriman otomatis menggunakan rotasi **Round-Robin** dengan jeda acak `60–120 detik` dan batas kuota per jam/hari untuk mencegah pemblokiran nomor.

---

## 9. Halaman Kiosk, Daftar Hadir & Portal Orang Tua

- **Kiosk Panggil (`/call` atau tombol `Buka Kiosk Panggil`)**: Menampilkan kartu sambutan siswa yang baru terdeteksi kamera lengkap dengan panggilan suara otomatis per gerbang (`?gate=1`).
- **Daftar Hadir Hari Ini (`/hadir`)**: Menampilkan **hanya siswa yang hadir hari itu**, dikelompokkan berdasarkan kelas, tanpa mempublikasikan data sensitif (NISN, foto, dan nomor telepon disembunyikan).
- **Portal Orang Tua (`/ortu` atau `/`)**: Orang tua memasukkan `NISN` + `Tanggal Lahir` + verifikasi angka sederhana untuk melihat rekap kehadiran bulanan putra/putrinya secara read-only.

---

## 10. Backup, Restore & Batas Storage

- Sistem membatasi total penyimpanan snapshot/cache di bawah **10 GB** secara otomatis (foto kanonik/profil siswa selalu dilindungi, sedangkan snapshot sekunder dan file orphan dibersihkan otomatis bila mendekati kuota).
- Backup `.sqlite.gz` harian disimpan di `data/backups/` dan dapat diunduh atau di-restore kapan saja dari menu **Pengaturan & User**.
