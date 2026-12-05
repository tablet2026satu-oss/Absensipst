use std::{
    collections::HashSet,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::UNIX_EPOCH,
};

use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Asia::Jakarta;
use flate2::{read::GzDecoder, write::GzEncoder, Compression};

pub const DEFAULT_DATA_MAX_BYTES_GB: u64 = 20;
pub const TRASH_RETENTION_DAYS: i64 = 7;

pub const SNAPSHOTS_MAX_BYTES: u64 = 12 * 1024 * 1024 * 1024; // 12 GiB snapshots quota
pub const BACKUPS_MAX_BYTES: u64 = 400 * 1024 * 1024; // 400 MB max backups
pub const STORAGE_SOFT_TARGET_BYTES: u64 = 16 * 1024 * 1024 * 1024; // 16.0 GiB (80% of 20 GB)
pub const STORAGE_EMERGENCY_TRIM_BYTES: u64 = 18 * 1024 * 1024 * 1024; // 18.0 GiB (90% of 20 GB)

pub const ATTENDANCE_SNAPSHOT_RETENTION_DAYS: i64 = 3;
pub const ATTENDANCE_SNAPSHOT_MAX_KEEP: usize = 1500;
pub const CLUSTER_ACTIVE_MAX_COUNT: usize = 1500;
pub const CLUSTER_NOISE_MAX_AGE_DAYS: i64 = 14;
pub const REVIEW_DONE_RETENTION_DAYS: i64 = 60;
pub const REVIEW_MAX_COUNT: usize = 500;
pub const VISITOR_RETENTION_DAYS: i64 = 365;
pub const VISITOR_MAX_COUNT: usize = 2000;
pub const LOG_FILE_MAX_BYTES: usize = 64 * 1024 * 1024; // 64 MB per active log segment
pub const DEFAULT_LOG_MAX_MB: u64 = 1024; // 1024 MB = 1 GB total data log quota
pub const LOG_SEGMENT_ROTATE_BYTES: u64 = 64 * 1024 * 1024; // 64 MB per rotated log file
pub const LOG_OVERWRITE_TARGET_PCT: u64 = 85; // Pangkas ke 85% (~870 MB) saat >= 1 GB agar tidak thrashing
pub const MAX_DECOMPRESSED_BACKUP_BYTES: usize = 256 * 1024 * 1024;

pub fn resolve_log_quota_bytes(settings_log_max_mb: Option<i64>) -> u64 {
    let mb = std::env::var("LOG_MAX_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or_else(|| {
            std::env::var("LOG_MAX_BYTES_GB")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|gb| gb.saturating_mul(1024))
        })
        .or_else(|| settings_log_max_mb.filter(|&v| v > 0).map(|v| v as u64))
        .map(|v| v.clamp(128, 10240))
        .unwrap_or(DEFAULT_LOG_MAX_MB);
    mb * 1024 * 1024
}

pub fn data_max_bytes() -> u64 {
    let gb = std::env::var("DATA_MAX_BYTES_GB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|v| v.clamp(1, 1000))
        .unwrap_or(DEFAULT_DATA_MAX_BYTES_GB);
    gb * 1024 * 1024 * 1024
}

pub fn disk_alert_80_bytes() -> u64 {
    (data_max_bytes().saturating_mul(80)) / 100
}

pub fn disk_stop_snapshots_90_bytes() -> u64 {
    (data_max_bytes().saturating_mul(90)) / 100
}

pub fn is_snapshot_storage_paused(data_dir: &Path) -> bool {
    compute_dir_size_bytes(data_dir) >= disk_stop_snapshots_90_bytes()
}

pub fn write_bytes_atomic(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let fname = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file.bin");
    let ts_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_name = format!(".tmp-{}-{ts_ns}-{fname}", std::process::id());
    let tmp_path = dest
        .parent()
        .map(|p| p.join(&tmp_name))
        .unwrap_or_else(|| PathBuf::from(&tmp_name));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

pub fn move_snapshot_to_trash(data_dir: &Path, rel_path: Option<&str>) -> bool {
    let Some(rel) = rel_path else {
        return false;
    };
    let Some(sub) = rel.strip_prefix("/data/snapshots/") else {
        return false;
    };
    if !is_valid_snapshot_filename(sub) {
        return false;
    }
    let src = data_dir.join("snapshots").join(sub);
    if !src.is_file() {
        return false;
    }
    let trash_dir = data_dir.join(".trash");
    if fs::create_dir_all(&trash_dir).is_err() {
        return false;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dest = trash_dir.join(format!("{now_ms}__{sub}"));
    if fs::rename(&src, &dest).is_ok() {
        return true;
    }
    if fs::copy(&src, &dest).is_ok() {
        let _ = fs::remove_file(&src);
        return true;
    }
    false
}

pub fn purge_expired_trash(data_dir: &Path, now_ms: i64, retention_days: i64) -> usize {
    let trash_dir = data_dir.join(".trash");
    let Ok(rd) = fs::read_dir(&trash_dir) else {
        return 0;
    };
    let max_age_ms = retention_days.max(1) * 86_400_000;
    let mut deleted = 0usize;
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        let trashed_at_ms = fname
            .split_once("__")
            .and_then(|(ts_str, _)| ts_str.parse::<i64>().ok())
            .unwrap_or_else(|| {
                meta.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(now_ms)
            });
        if now_ms.saturating_sub(trashed_at_ms) >= max_age_ms && fs::remove_file(&path).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

pub fn cleanup_stale_tmp_files(dir: &Path, now_ms: i64, max_age_ms: i64) -> usize {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let fname = entry.file_name().to_string_lossy().to_string();
        if !(fname.starts_with(".tmp-") || fname.ends_with(".tmp")) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(now_ms);
        if now_ms.saturating_sub(mtime_ms) >= max_age_ms && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

const DEMO_NISNS: &[&str] = &[
    "0081122001",
    "0081122002",
    "0081122003",
    "0081122004",
    "0081122005",
    "0081122006",
    "0081122007",
    "0081122008",
];

const DEMO_WA_PHONES: &[&str] = &["6281122334455", "6281998877665"];

pub fn is_demo_nisn(nisn: &str) -> bool {
    let clean = nisn.trim();
    DEMO_NISNS.contains(&clean)
}

pub fn is_demo_placeholder_camera_url(rtsp_url: &str) -> bool {
    let clean = rtsp_url.trim();
    if clean.is_empty() || clean.starts_with("dummy://") {
        return true;
    }
    let low = clean.to_ascii_lowercase();
    low == "rtsp://admin:smk2026@192.168.10.21:554/streaming/channels/101"
        || low == "rtsp://admin:smk2026@192.168.10.22:554/streaming/channels/101"
}

pub fn is_demo_wa_phone(phone: &str) -> bool {
    let digits: String = phone.chars().filter(|c| c.is_ascii_digit()).collect();
    DEMO_WA_PHONES.contains(&digits.as_str())
}

pub fn is_valid_backup_filename(filename: &str) -> bool {
    if !filename.ends_with(".sqlite.gz") || filename.len() <= ".sqlite.gz".len() {
        return false;
    }
    if filename.contains("..") || filename.contains('/') || filename.contains('\\') {
        return false;
    }
    filename
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

pub fn is_valid_snapshot_filename(filename: &str) -> bool {
    if filename.is_empty()
        || filename.starts_with('.')
        || filename.contains("..")
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
    {
        return false;
    }
    true
}

pub fn snapshot_content_type(filename: &str) -> &'static str {
    let low = filename.to_ascii_lowercase();
    if low.ends_with(".png") {
        "image/png"
    } else if low.ends_with(".webp") {
        "image/webp"
    } else if low.ends_with(".jpg") || low.ends_with(".jpeg") {
        "image/jpeg"
    } else {
        "application/octet-stream"
    }
}

pub fn gzip_compress_bytes(raw: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(raw)?;
    encoder.finish()
}

pub fn decode_backup_payload(raw_b64_or_data_url: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw_b64_or_data_url.trim();
    if trimmed.is_empty() {
        return Err("File backup (.sqlite.gz atau .sqlite) wajib diunggah.".to_string());
    }
    let clean_b64 = match trimmed.find(',') {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    };
    let raw_bytes = BASE64_STD
        .decode(clean_b64.trim())
        .map_err(|_| "Data base64 file backup tidak valid.".to_string())?;

    let sqlite_bytes = if raw_bytes.len() >= 2 && raw_bytes[0] == 0x1F && raw_bytes[1] == 0x8B {
        let mut decoder = GzDecoder::new(&raw_bytes[..]).take((MAX_DECOMPRESSED_BACKUP_BYTES + 1) as u64);
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .map_err(|_| "Gagal mengekstrak arsip .sqlite.gz (file korup atau tidak valid).".to_string())?;
        if out.len() > MAX_DECOMPRESSED_BACKUP_BYTES {
            return Err("Ukuran database backup setelah dekompresi melebihi batas maksimum.".to_string());
        }
        out
    } else {
        raw_bytes
    };

    if sqlite_bytes.len() < 16 || !sqlite_bytes.starts_with(b"SQLite format 3") {
        return Err("File backup tidak valid (bukan format database SQLite / .sqlite.gz).".to_string());
    }

    Ok(sqlite_bytes)
}

pub fn parse_ts_ms_loose(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp_millis());
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d"] {
        if fmt == "%Y-%m-%d" {
            if let Ok(d) = chrono::NaiveDate::parse_from_str(trimmed, fmt) {
                if let Some(ndt) = d.and_hms_opt(0, 0, 0) {
                    if let Some(dt) = Jakarta.from_local_datetime(&ndt).single() {
                        return Some(dt.timestamp_millis());
                    }
                    return Some(Utc.from_utc_datetime(&ndt).timestamp_millis());
                }
            }
        } else if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            if let Some(dt) = Jakarta.from_local_datetime(&ndt).single() {
                return Some(dt.timestamp_millis());
            }
            return Some(Utc.from_utc_datetime(&ndt).timestamp_millis());
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct SnapshotDiskEntry {
    pub rel_path: String,
    pub full_path: PathBuf,
    pub size: u64,
    pub mtime_ms: i64,
}

pub fn select_snapshots_to_prune_by_quota(
    files: &[SnapshotDiskEntry],
    canonical_protected: &HashSet<String>,
    secondary_protected: &HashSet<String>,
    max_bytes: u64,
    orphan_max_age_ms: i64,
    now_ms: i64,
) -> Vec<PathBuf> {
    let mut delete_paths: Vec<PathBuf> = Vec::new();
    let mut total_bytes: u64 = files.iter().map(|f| f.size).sum();
    let mut remaining: Vec<&SnapshotDiskEntry> = Vec::with_capacity(files.len());

    // Pass 1: Delete unreferenced orphan files older than orphan_max_age_ms
    for f in files {
        let is_protected =
            canonical_protected.contains(&f.rel_path) || secondary_protected.contains(&f.rel_path);
        if !is_protected && now_ms.saturating_sub(f.mtime_ms) > orphan_max_age_ms {
            delete_paths.push(f.full_path.clone());
            total_bytes = total_bytes.saturating_sub(f.size);
        } else {
            remaining.push(f);
        }
    }

    if total_bytes <= max_bytes {
        return delete_paths;
    }

    // Pass 2: Delete fresh unreferenced orphan files oldest-first
    let mut orphans_fresh: Vec<&SnapshotDiskEntry> = remaining
        .iter()
        .copied()
        .filter(|f| {
            !canonical_protected.contains(&f.rel_path)
                && !secondary_protected.contains(&f.rel_path)
        })
        .collect();
    orphans_fresh.sort_by_key(|f| f.mtime_ms);
    for f in orphans_fresh {
        if total_bytes <= max_bytes {
            break;
        }
        delete_paths.push(f.full_path.clone());
        total_bytes = total_bytes.saturating_sub(f.size);
    }

    if total_bytes <= max_bytes {
        return delete_paths;
    }

    // Pass 3: Delete secondary-protected files oldest-first (never delete canonical_protected)
    let mut secondary_files: Vec<&SnapshotDiskEntry> = remaining
        .into_iter()
        .filter(|f| {
            !canonical_protected.contains(&f.rel_path)
                && secondary_protected.contains(&f.rel_path)
        })
        .collect();
    secondary_files.sort_by_key(|f| f.mtime_ms);
    for f in secondary_files {
        if total_bytes <= max_bytes {
            break;
        }
        delete_paths.push(f.full_path.clone());
        total_bytes = total_bytes.saturating_sub(f.size);
    }

    delete_paths
}

pub fn is_log_filename(name: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    let low = name.to_ascii_lowercase();
    low.ends_with(".log")
        || low.contains(".log.")
        || low.ends_with(".jsonl")
}

#[derive(Debug, Clone)]
pub struct LogDiskEntry {
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ms: i64,
    pub is_active: bool,
}

pub fn collect_log_disk_entries(data_dir: &Path) -> Vec<LogDiskEntry> {
    let mut out = Vec::new();
    let scan_dir = |dir: &Path, accept_all_regular: bool, acc: &mut Vec<LogDiskEntry>| {
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for item in rd.flatten() {
            let p = item.path();
            let name = item.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            if !accept_all_regular && !is_log_filename(&name) {
                continue;
            }
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let is_active = matches!(
                name.as_str(),
                "backend.log" | "face-service.log" | "absensi-system.log"
            );
            acc.push(LogDiskEntry {
                path: p,
                size: meta.len(),
                mtime_ms,
                is_active,
            });
        }
    };

    scan_dir(data_dir, false, &mut out);
    scan_dir(&data_dir.join("logs"), true, &mut out);
    out
}

#[derive(Debug, Clone, Default)]
pub struct LogOverwritePlan {
    pub delete_paths: Vec<PathBuf>,
    pub truncate_targets: Vec<(PathBuf, usize)>,
    pub reclaimed_bytes: u64,
}

/// Memilih file log terlama untuk ditimpa/dihapus saat total data log melampaui batas (mis. 1 GB).
/// Menjaga file log aktif (`backend.log`, `face-service.log`) selama segmen arsip lama masih cukup dipangkas.
pub fn select_log_files_to_overwrite(
    files: &[LogDiskEntry],
    total_log_bytes_including_db: u64,
    max_bytes: u64,
    target_bytes: u64,
    overwrite_enabled: bool,
) -> LogOverwritePlan {
    let mut plan = LogOverwritePlan::default();
    if !overwrite_enabled || max_bytes == 0 || total_log_bytes_including_db <= max_bytes {
        return plan;
    }

    let safe_target = target_bytes.min(max_bytes);
    let mut remaining_total = total_log_bytes_including_db;

    let mut archived: Vec<&LogDiskEntry> = files.iter().filter(|f| !f.is_active).collect();
    archived.sort_by_key(|f| (f.mtime_ms, f.path.clone()));

    for entry in archived {
        if remaining_total <= safe_target {
            break;
        }
        plan.delete_paths.push(entry.path.clone());
        remaining_total = remaining_total.saturating_sub(entry.size);
        plan.reclaimed_bytes = plan.reclaimed_bytes.saturating_add(entry.size);
    }

    if remaining_total <= safe_target {
        return plan;
    }

    let mut active: Vec<&LogDiskEntry> = files.iter().filter(|f| f.is_active && f.size > 4096).collect();
    active.sort_by_key(|f| std::cmp::Reverse(f.size));
    for entry in active {
        if remaining_total <= safe_target {
            break;
        }
        let excess = remaining_total.saturating_sub(safe_target);
        let new_max = entry.size.saturating_sub(excess).max(2048);
        if new_max < entry.size {
            let max_usize = new_max.min(usize::MAX as u64) as usize;
            let expected_after = ((max_usize as f64) * 0.6).floor() as u64;
            let freed = entry.size.saturating_sub(expected_after.max(1024));
            plan.truncate_targets.push((entry.path.clone(), max_usize));
            remaining_total = remaining_total.saturating_sub(freed);
            plan.reclaimed_bytes = plan.reclaimed_bytes.saturating_add(freed);
        }
    }

    plan
}

/// Memotong file log berukuran besar secara streaming (Seek + chunk copy) tanpa membaca seluruh file ke RAM,
/// aman untuk file ratusan MB hingga multi-GB.
pub fn cap_log_file_size(file_path: &Path, max_bytes: usize) -> bool {
    let Ok(meta) = fs::metadata(file_path) else {
        return false;
    };
    if !meta.is_file() || meta.len() <= (max_bytes as u64) {
        return false;
    }
    let file_len = meta.len();
    let keep_bytes = (((max_bytes as f64) * 0.6).floor() as u64)
        .max(1024)
        .min(file_len);
    let start_offset = file_len.saturating_sub(keep_bytes);

    let Ok(mut src) = fs::File::open(file_path) else {
        return false;
    };
    if src.seek(SeekFrom::Start(start_offset)).is_err() {
        return false;
    }

    // Cari newline pertama pada tail agar potongan log dimulai di awal baris yang bersih
    let mut probe = vec![0u8; (keep_bytes.min(8192)) as usize];
    let Ok(n_probe) = src.read(&mut probe) else {
        return false;
    };
    let clean_rel = probe[..n_probe]
        .iter()
        .position(|&b| b == b'\n')
        .filter(|&pos| (start_offset + pos as u64 + 1) < file_len)
        .map(|pos| pos + 1)
        .unwrap_or(0);
    let clean_offset = start_offset.saturating_add(clean_rel as u64);
    if src.seek(SeekFrom::Start(clean_offset)).is_err() {
        return false;
    }

    let parent = file_path.parent().unwrap_or_else(|| Path::new("."));
    let fname = file_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("app.log");
    let tmp_path = parent.join(format!(".tmp-trim-{}-{fname}", std::process::id()));

    let copy_ok = (|| -> std::io::Result<()> {
        let mut dst = fs::File::create(&tmp_path)?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
        }
        dst.flush()?;
        Ok(())
    })();

    if copy_ok.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return false;
    }
    drop(src);

    if fs::rename(&tmp_path, file_path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return false;
    }
    true
}

struct RollingLogState {
    logs_dir: PathBuf,
    prefix: String,
    active_path: PathBuf,
    file: Option<fs::File>,
    current_bytes: u64,
    segment_max_bytes: u64,
}

impl RollingLogState {
    fn open_or_init(&mut self) {
        if self.file.is_some() {
            return;
        }
        let _ = fs::create_dir_all(&self.logs_dir);
        if let Ok(meta) = fs::metadata(&self.active_path) {
            self.current_bytes = meta.len();
        } else {
            self.current_bytes = 0;
        }
        if let Ok(f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.active_path)
        {
            self.file = Some(f);
        }
    }

    fn rotate_if_needed(&mut self) {
        if self.current_bytes < self.segment_max_bytes {
            return;
        }
        self.file.take();
        let stamp = Utc::now().format("%Y%m%d-%H%M%S-%3f").to_string();
        let rotated = self.logs_dir.join(format!("{}.{stamp}.log", self.prefix));
        let _ = fs::rename(&self.active_path, rotated);
        self.current_bytes = 0;
        self.open_or_init();
    }
}

#[derive(Clone)]
pub struct TeeRollingLogMakeWriter {
    state: Arc<Mutex<RollingLogState>>,
}

pub struct TeeRollingLogWriter {
    state: Arc<Mutex<RollingLogState>>,
}

impl TeeRollingLogMakeWriter {
    pub fn new(data_dir: &Path, prefix: &str, segment_max_bytes: u64) -> Self {
        let logs_dir = data_dir.join("logs");
        let active_path = logs_dir.join(format!("{prefix}.log"));
        let mut st = RollingLogState {
            logs_dir,
            prefix: prefix.to_string(),
            active_path,
            file: None,
            current_bytes: 0,
            segment_max_bytes: segment_max_bytes.max(1024),
        };
        st.open_or_init();
        Self {
            state: Arc::new(Mutex::new(st)),
        }
    }
}

impl Write for TeeRollingLogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stdout().write_all(buf);
        if let Ok(mut guard) = self.state.lock() {
            guard.open_or_init();
            if let Some(f) = guard.file.as_mut() {
                if f.write_all(buf).is_ok() {
                    guard.current_bytes = guard.current_bytes.saturating_add(buf.len() as u64);
                }
            }
            guard.rotate_if_needed();
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stdout().flush();
        if let Ok(mut guard) = self.state.lock() {
            if let Some(f) = guard.file.as_mut() {
                let _ = f.flush();
            }
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for TeeRollingLogMakeWriter {
    type Writer = TeeRollingLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        TeeRollingLogWriter {
            state: Arc::clone(&self.state),
        }
    }
}

pub fn compute_dir_size_bytes(dir: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            total = total.saturating_add(compute_dir_size_bytes(&p));
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_demo_predicates_and_filename_validators() {
        assert!(is_demo_nisn("0081122001"));
        assert!(!is_demo_nisn("0099887766"));

        assert!(is_demo_placeholder_camera_url(""));
        assert!(is_demo_placeholder_camera_url("dummy://cam_1"));
        assert!(is_demo_placeholder_camera_url(
            "rtsp://admin:smk2026@192.168.10.21:554/Streaming/Channels/101"
        ));
        assert!(!is_demo_placeholder_camera_url(
            "rtsp://admin:pass@192.168.1.50:554/stream1"
        ));

        assert!(is_demo_wa_phone("+62 811-2233-4455"));
        assert!(!is_demo_wa_phone("6285200001111"));

        assert!(is_valid_backup_filename("absensi-backup-20261129080000.sqlite.gz"));
        assert!(!is_valid_backup_filename("../evil.sqlite.gz"));
        assert!(!is_valid_backup_filename("other.zip"));

        assert!(is_valid_snapshot_filename("stu_1_profile.jpg"));
        assert!(!is_valid_snapshot_filename(".hidden.jpg"));
        assert!(!is_valid_snapshot_filename("../secret.jpg"));
    }

    #[test]
    fn test_gzip_and_sqlite_backup_payload_validation() {
        let mut fake_sqlite = b"SQLite format 3\0".to_vec();
        fake_sqlite.extend_from_slice(&[0u8; 64]);

        let gz = gzip_compress_bytes(&fake_sqlite).unwrap();
        let data_url = format!(
            "data:application/gzip;base64,{}",
            BASE64_STD.encode(&gz)
        );
        let decoded = decode_backup_payload(&data_url).unwrap();
        assert_eq!(decoded, fake_sqlite);

        let raw_b64 = BASE64_STD.encode(&fake_sqlite);
        assert_eq!(decode_backup_payload(&raw_b64).unwrap(), fake_sqlite);

        let invalid_b64 = BASE64_STD.encode(b"NOT_A_SQLITE_FILE");
        assert!(decode_backup_payload(&invalid_b64).is_err());
    }

    #[test]
    fn test_snapshot_tiered_quota_eviction_order() {
        let now = 10_000_000_000i64;
        let day = 86_400_000i64;
        let files = vec![
            SnapshotDiskEntry {
                rel_path: "/data/snapshots/canon.jpg".into(),
                full_path: PathBuf::from("/tmp/canon.jpg"),
                size: 500,
                mtime_ms: now - 10 * day,
            },
            SnapshotDiskEntry {
                rel_path: "/data/snapshots/sec_old.jpg".into(),
                full_path: PathBuf::from("/tmp/sec_old.jpg"),
                size: 400,
                mtime_ms: now - 5 * day,
            },
            SnapshotDiskEntry {
                rel_path: "/data/snapshots/orphan_old.jpg".into(),
                full_path: PathBuf::from("/tmp/orphan_old.jpg"),
                size: 300,
                mtime_ms: now - 2 * day,
            },
            SnapshotDiskEntry {
                rel_path: "/data/snapshots/orphan_fresh.jpg".into(),
                full_path: PathBuf::from("/tmp/orphan_fresh.jpg"),
                size: 300,
                mtime_ms: now - 1_000,
            },
        ];

        let mut canon = HashSet::new();
        canon.insert("/data/snapshots/canon.jpg".to_string());
        let mut secondary = HashSet::new();
        secondary.insert("/data/snapshots/sec_old.jpg".to_string());

        // Total = 1500; budget = 600 => evicts old orphan (300), fresh orphan (300), secondary (400) -> leaves canon (500)
        let to_del = select_snapshots_to_prune_by_quota(&files, &canon, &secondary, 600, day, now);
        assert_eq!(
            to_del,
            vec![
                PathBuf::from("/tmp/orphan_old.jpg"),
                PathBuf::from("/tmp/orphan_fresh.jpg"),
                PathBuf::from("/tmp/sec_old.jpg"),
            ]
        );
    }

    #[test]
    fn test_cap_log_file_size_preserves_clean_newline_tail() {
        let tmp = TempDir::new().unwrap();
        let log_path = tmp.path().join("auto-update.log");
        let line = "2026-11-29T08:00:00Z INFO check update ok\n";
        let big = line.repeat(200);
        fs::write(&log_path, &big).unwrap();

        assert!(cap_log_file_size(&log_path, 2048));
        let after = fs::read_to_string(&log_path).unwrap();
        assert!(after.len() <= 2048);
        assert!(after.starts_with("2026-11-29"));
    }

    #[test]
    fn test_atomic_write_trash_retention_and_watermarks() {
        let tmp = TempDir::new().unwrap();
        let snap = tmp.path().join("snapshots/stu_1.jpg");
        write_bytes_atomic(&snap, b"JPEGDATA").unwrap();
        assert_eq!(fs::read(&snap).unwrap(), b"JPEGDATA");

        // Moving to trash removes snapshot and places file inside .trash
        assert!(move_snapshot_to_trash(tmp.path(), Some("/data/snapshots/stu_1.jpg")));
        assert!(!snap.exists());

        let trash_dir = tmp.path().join(".trash");
        assert!(trash_dir.is_dir());

        // Recent trash entry is NOT purged under 7-day retention
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        assert_eq!(purge_expired_trash(tmp.path(), now_ms, TRASH_RETENTION_DAYS), 0);

        // Simulated 8-day-old trash entry IS purged
        let eight_days_ago = now_ms - 8 * 86_400_000;
        let old_trash = trash_dir.join(format!("{eight_days_ago}__old_stu.jpg"));
        fs::write(&old_trash, b"OLD").unwrap();
        assert_eq!(purge_expired_trash(tmp.path(), now_ms, TRASH_RETENTION_DAYS), 1);
        assert!(!old_trash.exists());

        assert_eq!(disk_alert_80_bytes(), (data_max_bytes() * 80) / 100);
        assert_eq!(disk_stop_snapshots_90_bytes(), (data_max_bytes() * 90) / 100);
    }

    #[test]
    fn test_select_log_files_to_overwrite_respects_1gb_cap_and_overwrite_toggle() {
        let gib = 1024 * 1024 * 1024_u64;
        assert_eq!(resolve_log_quota_bytes(None), gib);
        assert_eq!(resolve_log_quota_bytes(Some(1024)), gib);

        let files = vec![
            LogDiskEntry {
                path: PathBuf::from("/data/logs/backend.20261201.log"),
                size: 200 * 1024 * 1024,
                mtime_ms: 1000,
                is_active: false,
            },
            LogDiskEntry {
                path: PathBuf::from("/data/logs/backend.20261202.log"),
                size: 200 * 1024 * 1024,
                mtime_ms: 2000,
                is_active: false,
            },
            LogDiskEntry {
                path: PathBuf::from("/data/logs/backend.20261203.log"),
                size: 670 * 1024 * 1024,
                mtime_ms: 3000,
                is_active: false,
            },
            LogDiskEntry {
                path: PathBuf::from("/data/logs/backend.log"),
                size: 50 * 1024 * 1024,
                mtime_ms: 4000,
                is_active: true,
            },
        ];
        let total = 1120 * 1024 * 1024_u64; // 1.09 GB > 1 GB
        let target = (gib * LOG_OVERWRITE_TARGET_PCT) / 100; // ~870 MB

        // When overwrite=false, nothing is overwritten/deleted
        let disabled_plan = select_log_files_to_overwrite(&files, total, gib, target, false);
        assert!(disabled_plan.delete_paths.is_empty());
        assert!(disabled_plan.truncate_targets.is_empty());

        // When overwrite=true, 1120 - 200 = 920 MB (> 870 MB), then -200 = 720 MB (<= 870 MB)
        let plan = select_log_files_to_overwrite(&files, total, gib, target, true);
        assert_eq!(
            plan.delete_paths,
            vec![
                PathBuf::from("/data/logs/backend.20261201.log"),
                PathBuf::from("/data/logs/backend.20261202.log"),
            ]
        );
        assert!(plan.truncate_targets.is_empty());
        assert_eq!(plan.reclaimed_bytes, 400 * 1024 * 1024);
    }

    #[test]
    fn test_tee_rolling_log_writer_rotates_and_collects_segments() {
        let tmp = TempDir::new().unwrap();
        let make_w = TeeRollingLogMakeWriter::new(tmp.path(), "backend", 1200);
        {
            use tracing_subscriber::fmt::MakeWriter;
            let mut w = make_w.make_writer();
            let line = b"2026-12-04T12:00:00Z INFO rotated segment test payload\n";
            for _ in 0..30 {
                let _ = w.write_all(line);
            }
            let _ = w.flush();
        }
        let entries = collect_log_disk_entries(tmp.path());
        assert!(entries.len() >= 2, "expected rotation into >=2 files, got {}", entries.len());
        assert!(entries.iter().any(|e| e.is_active));
        assert!(entries.iter().any(|e| !e.is_active));
    }
}
