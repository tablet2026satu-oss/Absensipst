use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use chrono::DateTime;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const TTS_CACHE_MAX_BYTES: u64 = 120 * 1024 * 1024; // 120 MB
pub const TTS_MAX_TEXT_LEN: usize = 160;
pub const GUEST_RATE_LIMIT_MAX: usize = 10;
pub const GUEST_RATE_LIMIT_WINDOW_MS: i64 = 3_600_000;
pub const PANGGIL_COOLDOWN_MS: i64 = 60_000;

pub fn normalize_tts_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = trimmed.chars().take(TTS_MAX_TEXT_LEN).collect();
    let final_str = clean.trim().to_string();
    if final_str.is_empty() {
        None
    } else {
        Some(final_str)
    }
}

pub fn tts_cache_hash(clean_text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(clean_text.to_lowercase().as_bytes());
    let full = hex::encode(hasher.finalize());
    full.chars().take(24).collect()
}

pub fn tts_cache_wav_path(data_dir: &Path, clean_text: &str) -> PathBuf {
    let hash = tts_cache_hash(clean_text);
    data_dir.join("tts_cache").join(format!("{hash}.wav"))
}

pub fn enforce_dir_quota(dir: &Path, max_bytes: u64) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    struct EntryMeta {
        path: PathBuf,
        size: u64,
        mtime: SystemTime,
    }
    let mut files: Vec<EntryMeta> = Vec::new();
    let mut total_size: u64 = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name.contains(".tmp") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total_size += size;
        files.push(EntryMeta { path, size, mtime });
    }

    if total_size <= max_bytes {
        return 0;
    }

    files.sort_by_key(|f| f.mtime);
    let mut deleted = 0usize;
    for f in files {
        if total_size <= max_bytes {
            break;
        }
        if fs::remove_file(&f.path).is_ok() {
            total_size = total_size.saturating_sub(f.size);
            deleted += 1;
        }
    }
    deleted
}

pub fn should_deliver_ws_event(client_camera_id: Option<&str>, payload: &Value) -> bool {
    let client_cam = client_camera_id.map(str::trim).filter(|s| !s.is_empty());
    let target_cam = payload.get("camera_id").and_then(|v| match v {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });

    match (client_cam, target_cam.as_deref()) {
        (None, _) | (_, None) => true,
        (Some(c), Some(t)) => c == t,
    }
}

#[derive(Clone, Default)]
pub struct WsCooldownTracker {
    inner: Arc<Mutex<HashMap<(i64, i64), i64>>>,
}

impl WsCooldownTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn should_emit_student_recognized(
        &self,
        student_id: i64,
        camera_id: i64,
        force_call: bool,
        now_ms: i64,
    ) -> bool {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let key = (student_id, camera_id);
        let last = map.get(&key).copied().unwrap_or(i64::MIN / 2);
        if force_call || now_ms.saturating_sub(last) >= PANGGIL_COOLDOWN_MS {
            map.insert(key, now_ms);
            if map.len() > 4096 {
                map.retain(|_, ts| now_ms.saturating_sub(*ts) < PANGGIL_COOLDOWN_MS * 2);
            }
            true
        } else {
            false
        }
    }
}

pub fn count_recent_attempts_in_window(timestamps: &[&str], now_ms: i64, window_ms: i64) -> usize {
    let cutoff = now_ms - window_ms;
    timestamps
        .iter()
        .filter(|ts| {
            DateTime::parse_from_rfc3339(ts.trim())
                .map(|dt| dt.timestamp_millis() >= cutoff)
                .unwrap_or(false)
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn test_tts_normalization_and_sha256_hash_parity() {
        assert_eq!(normalize_tts_text("   "), None);
        let long = "a".repeat(200);
        assert_eq!(normalize_tts_text(&long).unwrap().len(), 160);

        // Sama persis dengan lowercase + sha256[:24] di ttsService.ts
        let h1 = tts_cache_hash("Selamat Datang Budi");
        let h2 = tts_cache_hash("selamat datang budi");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 24);
    }

    #[test]
    fn test_enforce_dir_quota_evicts_oldest_files() {
        let tmp = TempDir::new().unwrap();
        let p1 = tmp.path().join("a.wav");
        let p2 = tmp.path().join("b.wav");
        let p3 = tmp.path().join("keep.tmp");
        fs::write(&p1, vec![1u8; 60]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&p2, vec![2u8; 60]).unwrap();
        fs::write(&p3, vec![3u8; 100]).unwrap(); // file .tmp tidak ikut dihitung/dihapus

        let deleted = enforce_dir_quota(tmp.path(), 80);
        assert_eq!(deleted, 1);
        assert!(!p1.exists());
        assert!(p2.exists());
        assert!(p3.exists());
    }

    #[test]
    fn test_ws_camera_filtering_and_cooldown() {
        let ev_cam1 = json!({ "event": "student_recognized", "camera_id": 1 });
        let ev_global = json!({ "event": "attendance_updated", "source": "scheduler" });

        assert!(should_deliver_ws_event(None, &ev_cam1));
        assert!(should_deliver_ws_event(Some("1"), &ev_cam1));
        assert!(!should_deliver_ws_event(Some("2"), &ev_cam1));
        assert!(should_deliver_ws_event(Some("2"), &ev_global));

        let tracker = WsCooldownTracker::new();
        assert!(tracker.should_emit_student_recognized(10, 1, false, 100_000));
        assert!(!tracker.should_emit_student_recognized(10, 1, false, 130_000));
        assert!(tracker.should_emit_student_recognized(10, 1, true, 130_000));
        assert!(tracker.should_emit_student_recognized(10, 1, false, 195_000));
    }

    #[test]
    fn test_guest_rate_limit_window_counting() {
        let now = 1_795_900_000_000i64;
        let recent = chrono::DateTime::from_timestamp_millis(now - 60_000)
            .unwrap()
            .to_rfc3339();
        let stale = chrono::DateTime::from_timestamp_millis(now - 4_000_000)
            .unwrap()
            .to_rfc3339();
        assert_eq!(
            count_recent_attempts_in_window(&[&recent, &stale, "invalid"], now, GUEST_RATE_LIMIT_WINDOW_MS),
            1
        );
    }
}
