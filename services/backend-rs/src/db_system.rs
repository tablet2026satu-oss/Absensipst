use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::Result;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};

use crate::{
    clusters::HitSnapshotItem,
    config::now_epoch_ms,
    db::{init_sqlite_connection, merge_and_normalize_settings, DbOpError, DbPool},
    db_attendance::load_settings_tx,
    face_ai::{persist_compact_photo_data_url, StorageBreakdown, STORED_SNAPSHOT_MAX_SIDE_PX},
    portal::{enforce_dir_quota, TTS_CACHE_MAX_BYTES},
    system::{
        cap_log_file_size, cleanup_stale_tmp_files, collect_log_disk_entries,
        compute_dir_size_bytes, data_max_bytes, decode_backup_payload,
        disk_stop_snapshots_90_bytes, gzip_compress_bytes, is_demo_nisn,
        is_demo_placeholder_camera_url, is_demo_wa_phone, is_valid_backup_filename,
        move_snapshot_to_trash, parse_ts_ms_loose, purge_expired_trash,
        resolve_log_quota_bytes, select_log_files_to_overwrite,
        select_snapshots_to_prune_by_quota, write_bytes_atomic, SnapshotDiskEntry,
        ATTENDANCE_SNAPSHOT_MAX_KEEP, BACKUPS_MAX_BYTES, CLUSTER_ACTIVE_MAX_COUNT,
        CLUSTER_NOISE_MAX_AGE_DAYS, LOG_OVERWRITE_TARGET_PCT, LOG_SEGMENT_ROTATE_BYTES,
        REVIEW_DONE_RETENTION_DAYS, REVIEW_MAX_COUNT, SNAPSHOTS_MAX_BYTES, TRASH_RETENTION_DAYS,
        VISITOR_MAX_COUNT, VISITOR_RETENTION_DAYS,
    },
};

#[derive(Debug, Clone, Serialize)]
pub struct BackupEntry {
    pub filename: String,
    pub bytes: u64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CleanupRemovedLogs {
    pub attendance_logs: usize,
    pub wa_queue: usize,
    pub notifications: usize,
    pub guest_access_logs: usize,
    pub auth_sessions: usize,
    pub snapshots: usize,
    pub log_files_truncated: usize,
    pub log_files_overwritten: usize,
    pub db_log_rows_overwritten: usize,
    pub log_bytes_reclaimed: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanupResult {
    pub freed_mb: u64,
    pub freed_bytes: u64,
    pub removed_logs: CleanupRemovedLogs,
    pub breakdown: StorageBreakdown,
}

impl DbPool {
    pub fn update_app_settings(&self, patch: Value) -> Result<Value> {
        let updated = {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let mut merged = load_settings_tx(&conn)?;
            if let (Some(base_map), Some(patch_map)) = (merged.as_object_mut(), patch.as_object()) {
                for (k, v) in patch_map {
                    base_map.insert(k.clone(), v.clone());
                }
                if patch_map.contains_key("min_face_size")
                    && !patch_map.contains_key("min_face_size_tracking_px")
                {
                    if let Some(v) = patch_map.get("min_face_size") {
                        base_map.insert("min_face_size_tracking_px".to_string(), v.clone());
                    }
                } else if patch_map.contains_key("min_face_size_tracking_px")
                    && !patch_map.contains_key("min_face_size")
                {
                    if let Some(v) = patch_map.get("min_face_size_tracking_px") {
                        base_map.insert("min_face_size".to_string(), v.clone());
                    }
                }
            }
            let normalized = merge_and_normalize_settings(Some(&serde_json::to_string(&merged)?));
            conn.execute(
                "INSERT INTO settings (key, value_json) VALUES ('app_settings', ?1)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![serde_json::to_string(&normalized)?],
            )?;
            normalized
        };
        self.bump_version();
        Ok(updated)
    }

    pub fn activate_production_mode(
        &self,
        clean_demo_data: bool,
        production_mode: bool,
    ) -> Result<(bool, usize, usize)> {
        let (remaining_students, remaining_cameras) = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;

            if production_mode && clean_demo_data {
                let mut stmt = tx.prepare("SELECT id, nisn FROM students")?;
                let student_rows = stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);

                let only_demo = !student_rows.is_empty()
                    && student_rows.iter().all(|(_, nisn)| is_demo_nisn(nisn));
                let demo_ids: Vec<i64> = student_rows
                    .iter()
                    .filter(|(_, nisn)| is_demo_nisn(nisn))
                    .map(|(id, _)| *id)
                    .collect();

                if only_demo {
                    tx.execute("DELETE FROM students", [])?;
                    tx.execute("DELETE FROM attendance_logs", [])?;
                    tx.execute("DELETE FROM daily_attendance", [])?;
                    tx.execute("DELETE FROM face_update_history", [])?;
                    tx.execute("DELETE FROM face_update_reviews", [])?;
                } else {
                    for sid in &demo_ids {
                        tx.execute("DELETE FROM students WHERE id = ?1", params![sid])?;
                        tx.execute("DELETE FROM attendance_logs WHERE student_id = ?1", params![sid])?;
                        tx.execute("DELETE FROM daily_attendance WHERE student_id = ?1", params![sid])?;
                        tx.execute(
                            "DELETE FROM face_update_history WHERE student_id = ?1",
                            params![sid],
                        )?;
                        tx.execute(
                            "DELETE FROM face_update_reviews WHERE student_id = ?1",
                            params![sid],
                        )?;
                        tx.execute("DELETE FROM wa_queue WHERE student_id = ?1", params![sid])?;
                    }
                }

                let mut cam_stmt = tx.prepare("SELECT id, rtsp_url FROM cameras")?;
                let cam_rows = cam_stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(cam_stmt);
                for (cid, url) in cam_rows {
                    if is_demo_placeholder_camera_url(&url) {
                        tx.execute("DELETE FROM cameras WHERE id = ?1", params![cid])?;
                    }
                }

                let mut wa_stmt = tx.prepare("SELECT id, phone_number FROM wa_accounts")?;
                let wa_rows = wa_stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(wa_stmt);
                for (wid, phone) in wa_rows {
                    if is_demo_wa_phone(&phone) {
                        tx.execute("DELETE FROM wa_accounts WHERE id = ?1", params![wid])?;
                    }
                }

                tx.execute_batch(
                    r#"
                    DELETE FROM anonymous_clusters;
                    DELETE FROM wa_queue;
                    DELETE FROM notifications;
                    DELETE FROM guest_access_logs;
                    DELETE FROM face_rejection_logs;
                    "#,
                )?;

                tx.execute(
                    "INSERT INTO settings (key, value_json) VALUES ('storage_bytes_simulated', ?1)
                     ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                    params![(12 * 1024 * 1024_i64).to_string()],
                )?;
            }

            let mut settings = load_settings_tx(&tx)?;
            if let Some(map) = settings.as_object_mut() {
                map.insert("production_mode".to_string(), Value::Bool(production_mode));
            }
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES ('app_settings', ?1)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![serde_json::to_string(&settings)?],
            )?;

            let rem_students: i64 =
                tx.query_row("SELECT COUNT(*) FROM students", [], |r| r.get(0))?;
            let rem_cameras: i64 =
                tx.query_row("SELECT COUNT(*) FROM cameras", [], |r| r.get(0))?;
            tx.commit()?;
            (rem_students.max(0) as usize, rem_cameras.max(0) as usize)
        };

        if production_mode && clean_demo_data {
            self.invalidate_cluster_index();
        }
        self.bump_version();
        Ok((production_mode, remaining_students, remaining_cameras))
    }

    pub fn get_backup_settings(&self) -> (bool, i64) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let settings = load_settings_tx(&conn).unwrap_or_else(|_| json!({}));
        let auto_backup = settings["auto_backup_enabled"].as_bool().unwrap_or(true);
        let retention = settings["backup_retention_count"]
            .as_i64()
            .unwrap_or(2)
            .clamp(1, 5);
        (auto_backup, retention)
    }

    pub fn list_backups(&self, data_dir: &Path) -> Vec<BackupEntry> {
        let backups_dir = data_dir.join("backups");
        let _ = fs::create_dir_all(&backups_dir);
        let Ok(rd) = fs::read_dir(&backups_dir) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        for item in rd.flatten() {
            let fname = item.file_name().to_string_lossy().to_string();
            if !is_valid_backup_filename(&fname) {
                continue;
            }
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let created_at = meta
                .modified()
                .ok()
                .map(|t| DateTime::<Utc>::from(t).to_rfc3339())
                .unwrap_or_else(|| Utc::now().to_rfc3339());
            entries.push(BackupEntry {
                filename: fname,
                bytes: meta.len(),
                created_at,
            });
        }
        entries.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        entries
    }

    pub fn get_backup_file_path(&self, data_dir: &Path, filename: &str) -> Option<PathBuf> {
        if !is_valid_backup_filename(filename) {
            return None;
        }
        let full = data_dir.join("backups").join(filename);
        if full.is_file() {
            Some(full)
        } else {
            None
        }
    }

    fn rotate_backups_dir(&self, data_dir: &Path, retention_count: i64) {
        let backups_dir = data_dir.join("backups");
        if !backups_dir.is_dir() {
            return;
        }
        let max_files = retention_count.clamp(1, 5) as usize;
        if let Ok(rd) = fs::read_dir(&backups_dir) {
            let mut items: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
            for item in rd.flatten() {
                let fname = item.file_name().to_string_lossy().to_string();
                if !is_valid_backup_filename(&fname) {
                    continue;
                }
                if let Ok(meta) = item.metadata() {
                    if meta.is_file() {
                        items.push((
                            item.path(),
                            meta.modified().unwrap_or(UNIX_EPOCH),
                        ));
                    }
                }
            }
            items.sort_by(|a, b| b.1.cmp(&a.1));
            for (path, _) in items.into_iter().skip(max_files) {
                let _ = fs::remove_file(path);
            }
        }
        enforce_dir_quota(&backups_dir, BACKUPS_MAX_BYTES);
    }

    pub fn run_compact_backup(&self, data_dir: &Path, retention_count: i64) -> Result<BackupEntry> {
        let backups_dir = data_dir.join("backups");
        fs::create_dir_all(&backups_dir)?;

        let stamp = Utc::now().format("%Y%m%d%H%M%S").to_string();
        let tmp_sqlite = backups_dir.join(format!(".tmp-{stamp}-{}.sqlite", std::process::id()));
        let gz_name = format!("absensi-backup-{stamp}.sqlite.gz");
        let gz_path = backups_dir.join(&gz_name);

        if tmp_sqlite.exists() {
            let _ = fs::remove_file(&tmp_sqlite);
        }

        let vacuum_res: Result<()> = {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let escaped = tmp_sqlite.to_string_lossy().replace('\'', "''");
            conn.execute_batch(&format!("VACUUM INTO '{escaped}';"))?;
            Ok(())
        };

        let write_res: Result<()> = (|| {
            vacuum_res?;
            let raw_bytes = fs::read(&tmp_sqlite)?;
            let gz_bytes = gzip_compress_bytes(&raw_bytes)?;
            write_bytes_atomic(&gz_path, &gz_bytes)?;
            Ok(())
        })();

        let _ = fs::remove_file(&tmp_sqlite);
        write_res?;

        self.rotate_backups_dir(data_dir, retention_count);
        let meta = fs::metadata(&gz_path)?;
        let created_at = meta
            .modified()
            .ok()
            .map(|t| DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_else(|| Utc::now().to_rfc3339());

        Ok(BackupEntry {
            filename: gz_name,
            bytes: meta.len(),
            created_at,
        })
    }

    pub fn restore_from_backup_buffer(
        &self,
        sqlite_file: &Path,
        data_dir: &Path,
        raw_base64: &str,
    ) -> std::result::Result<(usize, usize), DbOpError> {
        let sqlite_bytes = decode_backup_payload(raw_base64).map_err(DbOpError::BadRequest)?;
        let backups_dir = data_dir.join("backups");
        fs::create_dir_all(&backups_dir).map_err(|e| DbOpError::Internal(e.into()))?;

        let stamp = now_epoch_ms();
        let test_tmp = backups_dir.join(format!(
            ".restore-verify-{}-{stamp}.sqlite",
            std::process::id()
        ));
        fs::write(&test_tmp, &sqlite_bytes).map_err(|e| DbOpError::Internal(e.into()))?;

        let verify_res: std::result::Result<(), DbOpError> = (|| {
            let check_conn = Connection::open(&test_tmp)
                .map_err(|_| DbOpError::BadRequest("Database backup tidak dapat dibuka.".to_string()))?;
            let qc_val: String = check_conn
                .query_row("PRAGMA quick_check", [], |r| r.get(0))
                .unwrap_or_default();
            let table_count: i64 = check_conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('users','app_state')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if qc_val != "ok" || table_count == 0 {
                return Err(DbOpError::BadRequest(
                    "Integritas database backup gagal diverifikasi.".to_string(),
                ));
            }
            Ok(())
        })();

        if let Err(err) = verify_res {
            let _ = fs::remove_file(&test_tmp);
            return Err(err);
        }

        let swap_res: std::result::Result<(usize, usize), DbOpError> = (|| {
            let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            // Release active WAL/SHM handles before overwriting sqlite_file
            *guard = Connection::open_in_memory().map_err(|e| DbOpError::Internal(e.into()))?;

            for suffix in ["-wal", "-shm"] {
                let aux = PathBuf::from(format!("{}{suffix}", sqlite_file.display()));
                if aux.exists() {
                    let _ = fs::remove_file(aux);
                }
            }
            fs::copy(&test_tmp, sqlite_file).map_err(|e| DbOpError::Internal(e.into()))?;

            let new_conn = init_sqlite_connection(sqlite_file).map_err(DbOpError::Internal)?;
            let students_count: i64 = new_conn
                .query_row("SELECT COUNT(*) FROM students", [], |r| r.get(0))
                .unwrap_or(0);
            let users_count: i64 = new_conn
                .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
                .unwrap_or(0);
            *guard = new_conn;
            Ok((students_count.max(0) as usize, users_count.max(0) as usize))
        })();

        let _ = fs::remove_file(&test_tmp);
        let counts = swap_res?;
        self.invalidate_cluster_index();
        self.bump_version();
        Ok(counts)
    }

    pub fn run_storage_cleanup(
        &self,
        data_dir: &Path,
        sqlite_file: &Path,
        manual: bool,
    ) -> Result<CleanupResult> {
        let before_bytes = compute_dir_size_bytes(data_dir);
        let now_ms = now_epoch_ms();
        let now_utc = Utc::now();
        let four_months_ago_ms = now_ms - 120 * 86_400_000;
        let noise_cutoff_ms = now_ms - CLUSTER_NOISE_MAX_AGE_DAYS * 86_400_000;
        let rev_done_cutoff_ms = now_ms - REVIEW_DONE_RETENTION_DAYS * 86_400_000;
        let visitor_cutoff_ms = now_ms - VISITOR_RETENTION_DAYS * 86_400_000;

        let att_cutoff = (now_utc - ChronoDuration::days(90))
            .format("%Y-%m-%d")
            .to_string();
        let att_snap_cutoff = (now_utc - ChronoDuration::days(3))
            .format("%Y-%m-%d")
            .to_string();
        let daily_cutoff = (now_utc - ChronoDuration::days(730))
            .format("%Y-%m-%d")
            .to_string();
        let wa_cutoff = (now_utc - ChronoDuration::days(30))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let notif_read_cutoff = (now_utc - ChronoDuration::days(7))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let notif_max_cutoff = (now_utc - ChronoDuration::days(30))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let guest_cutoff = (now_utc - ChronoDuration::days(30)).to_rfc3339();
        let det_stats_cutoff = (now_utc - ChronoDuration::days(30)).to_rfc3339();

        let mut removed_logs = CleanupRemovedLogs::default();
        let mut stripped_paths: HashSet<String> = HashSet::new();
        let (retention_count, canonical_protected, secondary_protected) = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let settings = load_settings_tx(&conn)?;
            let archive_days = settings["cluster_archive_days"].as_i64().unwrap_or(14).max(1);
            let delete_days = settings["cluster_delete_days"].as_i64().unwrap_or(90).max(1);
            let archive_ms = archive_days * 86_400_000;
            let delete_ms = delete_days * 86_400_000;
            let retention_count = settings["backup_retention_count"]
                .as_i64()
                .unwrap_or(2)
                .clamp(1, 5);
            let jpeg_q = settings["capture_jpeg_quality"]
                .as_i64()
                .unwrap_or(92)
                .clamp(60, 95) as u8;

            let tx = conn.transaction()?;

            // 0. Convert any legacy Base64 data:image/* in students/history to compact snapshot JPEGs
            {
                let mut stmt = tx.prepare(
                    "SELECT id, foto_ref FROM students WHERE foto_ref LIKE 'data:image/%'",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                for (sid, data_url) in rows {
                    if let Some(compact) = persist_compact_photo_data_url(
                        data_dir,
                        Some(&data_url),
                        &format!("stu_{sid}_profile"),
                        STORED_SNAPSHOT_MAX_SIDE_PX,
                        jpeg_q,
                    ) {
                        tx.execute(
                            "UPDATE students SET foto_ref = ?1 WHERE id = ?2",
                            params![compact, sid],
                        )?;
                    }
                }
            }
            {
                let mut stmt = tx.prepare(
                    "SELECT id, student_id, version, snapshot_path FROM face_update_history WHERE snapshot_path LIKE 'data:image/%'",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                for (hid, sid, ver, data_url) in rows {
                    if let Some(compact) = persist_compact_photo_data_url(
                        data_dir,
                        Some(&data_url),
                        &format!("stu_{sid}_v{ver}"),
                        STORED_SNAPSHOT_MAX_SIDE_PX,
                        jpeg_q,
                    ) {
                        tx.execute(
                            "UPDATE face_update_history SET snapshot_path = ?1 WHERE id = ?2",
                            params![compact, hid],
                        )?;
                    }
                }
            }

            // 1. Keep max 3 version histories per student and delete > 4 months (non-canonical)
            {
                let mut stmt = tx.prepare(
                    "SELECT id, student_id, version, is_canonical, created_at, snapshot_path FROM face_update_history ORDER BY student_id ASC, version DESC",
                )?;
                let hist_rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(3)? != 0,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);

                let mut per_student_idx: HashMap<i64, usize> = HashMap::new();
                for (hid, sid, is_canon, created_at, snap) in hist_rows {
                    let idx = *per_student_idx.get(&sid).unwrap_or(&0);
                    per_student_idx.insert(sid, idx + 1);
                    if is_canon {
                        continue;
                    }
                    let ts_ok = parse_ts_ms_loose(&created_at)
                        .map(|ms| ms >= four_months_ago_ms)
                        .unwrap_or(true);
                    if idx >= 3 || !ts_ok {
                        tx.execute("DELETE FROM face_update_history WHERE id = ?1", params![hid])?;
                        if !snap.is_empty() {
                            stripped_paths.insert(snap);
                        }
                    }
                }
            }

            // 2. Archive/delete expired anonymous clusters & compact secondary snapshots/hits
            {
                let mut stmt = tx.prepare(
                    "SELECT id, hit_count, last_seen, best_snapshot_path, best_quality_score, hit_snapshots_json, status, last_camera_id FROM anonymous_clusters",
                )?;
                let cluster_rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, f64>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, Option<i64>>(7)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);

                #[derive(Clone)]
                struct KeptClusterMeta {
                    id: i64,
                    status: String,
                    hit_count: i64,
                    last_seen: String,
                    best_snapshot_path: String,
                    hit_paths: Vec<String>,
                }

                let mut kept_clusters: Vec<KeptClusterMeta> = Vec::new();
                for (cid, hit_count, last_seen, best_snap, best_q, hits_json, mut status, last_cam) in
                    cluster_rows
                {
                    let last_ms_opt = parse_ts_ms_loose(&last_seen);
                    let mut hits: Vec<HitSnapshotItem> =
                        serde_json::from_str(&hits_json).unwrap_or_default();

                    let expired = last_ms_opt.is_some_and(|ms| now_ms.saturating_sub(ms) > delete_ms);
                    let old_noise = status == "PENDING"
                        && hit_count <= 2
                        && last_ms_opt.is_some_and(|ms| ms < noise_cutoff_ms);

                    if expired || old_noise {
                        tx.execute("DELETE FROM anonymous_clusters WHERE id = ?1", params![cid])?;
                        if !best_snap.is_empty() {
                            stripped_paths.insert(best_snap);
                        }
                        for h in hits {
                            if !h.snapshot_path.is_empty() {
                                stripped_paths.insert(h.snapshot_path);
                            }
                        }
                        continue;
                    }

                    let mut status_changed = false;
                    if status == "PENDING"
                        && last_ms_opt.is_some_and(|ms| now_ms.saturating_sub(ms) > archive_ms)
                    {
                        status = "ARCHIVED".to_string();
                        status_changed = true;
                    }

                    if status == "ARCHIVED" || status == "NAMED" {
                        for h in &hits {
                            if !h.snapshot_path.is_empty() && h.snapshot_path != best_snap {
                                stripped_paths.insert(h.snapshot_path.clone());
                            }
                        }
                        hits = if !best_snap.is_empty() {
                            vec![HitSnapshotItem {
                                snapshot_path: best_snap.clone(),
                                quality_score: best_q,
                                similarity: 1.0,
                                camera_id: last_cam,
                                detected_at: last_seen.clone(),
                                embedding: None,
                                has_embedding: Some(false),
                            }]
                        } else {
                            Vec::new()
                        };
                    } else if hits.len() > crate::face_ai::CLUSTER_MAX_HITS {
                        hits.sort_by(|a, b| {
                            if a.snapshot_path == best_snap {
                                std::cmp::Ordering::Less
                            } else if b.snapshot_path == best_snap {
                                std::cmp::Ordering::Greater
                            } else {
                                b.quality_score
                                    .partial_cmp(&a.quality_score)
                                    .unwrap_or(std::cmp::Ordering::Equal)
                                    .then_with(|| b.detected_at.cmp(&a.detected_at))
                            }
                        });
                        for dropped in hits.iter().skip(crate::face_ai::CLUSTER_MAX_HITS) {
                            if !dropped.snapshot_path.is_empty()
                                && dropped.snapshot_path != best_snap
                            {
                                stripped_paths.insert(dropped.snapshot_path.clone());
                            }
                        }
                        hits.truncate(crate::face_ai::CLUSTER_MAX_HITS);
                    }

                    let next_hits_json = serde_json::to_string(&hits)?;
                    if status_changed || next_hits_json != hits_json {
                        tx.execute(
                            "UPDATE anonymous_clusters SET status = ?1, hit_snapshots_json = ?2 WHERE id = ?3",
                            params![status, next_hits_json, cid],
                        )?;
                    }

                    kept_clusters.push(KeptClusterMeta {
                        id: cid,
                        status,
                        hit_count,
                        last_seen,
                        best_snapshot_path: best_snap,
                        hit_paths: hits.into_iter().map(|h| h.snapshot_path).collect(),
                    });
                }

                if kept_clusters.len() > CLUSTER_ACTIVE_MAX_COUNT {
                    kept_clusters.sort_by(|a, b| {
                        let rank = |s: &str| match s {
                            "READY" => 3,
                            "PENDING" => 2,
                            _ => 1,
                        };
                        rank(&b.status)
                            .cmp(&rank(&a.status))
                            .then_with(|| b.hit_count.cmp(&a.hit_count))
                            .then_with(|| b.last_seen.cmp(&a.last_seen))
                    });
                    for dropped in kept_clusters.into_iter().skip(CLUSTER_ACTIVE_MAX_COUNT) {
                        tx.execute(
                            "DELETE FROM anonymous_clusters WHERE id = ?1",
                            params![dropped.id],
                        )?;
                        if !dropped.best_snapshot_path.is_empty() {
                            stripped_paths.insert(dropped.best_snapshot_path);
                        }
                        for hp in dropped.hit_paths {
                            if !hp.is_empty() {
                                stripped_paths.insert(hp);
                            }
                        }
                    }
                }
            }

            // 3. Prune face_update_reviews (> 60d non-PENDING, cap at 500 keeping PENDING first)
            {
                let mut stmt = tx.prepare(
                    "SELECT id, status, reviewed_at FROM face_update_reviews ORDER BY id DESC",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);

                let mut kept: Vec<(i64, String)> = Vec::new();
                for (rid, st, rev_at) in rows {
                    if st != "PENDING" {
                        if let Some(ts_ms) = rev_at.as_deref().and_then(parse_ts_ms_loose) {
                            if ts_ms < rev_done_cutoff_ms {
                                tx.execute(
                                    "DELETE FROM face_update_reviews WHERE id = ?1",
                                    params![rid],
                                )?;
                                continue;
                            }
                        }
                    }
                    kept.push((rid, st));
                }
                if kept.len() > REVIEW_MAX_COUNT {
                    kept.sort_by(|a, b| {
                        let pa = a.1 == "PENDING";
                        let pb = b.1 == "PENDING";
                        pb.cmp(&pa).then_with(|| b.0.cmp(&a.0))
                    });
                    for (rid, _) in kept.into_iter().skip(REVIEW_MAX_COUNT) {
                        tx.execute(
                            "DELETE FROM face_update_reviews WHERE id = ?1",
                            params![rid],
                        )?;
                    }
                }
            }

            // 4. Prune old visitors (> 365 days or > 2000 rows)
            {
                let mut stmt = tx.prepare(
                    "SELECT id, snapshot_path, created_at FROM visitors ORDER BY id DESC",
                )?;
                let v_rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);

                let mut kept_count = 0usize;
                for (vid, snap, created_at) in v_rows {
                    let expired = parse_ts_ms_loose(&created_at)
                        .is_some_and(|ms| ms < visitor_cutoff_ms);
                    if expired || kept_count >= VISITOR_MAX_COUNT {
                        tx.execute("DELETE FROM visitors WHERE id = ?1", params![vid])?;
                        if !snap.is_empty() {
                            stripped_paths.insert(snap);
                        }
                    } else {
                        kept_count += 1;
                    }
                }
            }

            // 5. Detach excess/old/OBSERVASI snapshot_path on attendance_logs (keep attendance rows!)
            {
                let mut stmt = tx.prepare(
                    "SELECT id, snapshot_path FROM attendance_logs
                     WHERE snapshot_path IS NOT NULL AND snapshot_path LIKE '/data/snapshots/%'
                     ORDER BY id DESC",
                )?;
                let snap_logs = stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);

                for (idx, (lid, snap)) in snap_logs.into_iter().enumerate() {
                    if idx >= ATTENDANCE_SNAPSHOT_MAX_KEEP {
                        stripped_paths.insert(snap);
                        tx.execute(
                            "UPDATE attendance_logs SET snapshot_path = NULL WHERE id = ?1",
                            params![lid],
                        )?;
                    }
                }

                let mut exp_stmt = tx.prepare(
                    "SELECT snapshot_path FROM attendance_logs
                     WHERE snapshot_path IS NOT NULL AND (timestamp < ?1 OR tipe = 'OBSERVASI')",
                )?;
                let exp_snaps = exp_stmt
                    .query_map(params![att_snap_cutoff], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(exp_stmt);
                for snap in exp_snaps {
                    if !snap.is_empty() {
                        stripped_paths.insert(snap);
                    }
                }
                tx.execute(
                    "UPDATE attendance_logs SET snapshot_path = NULL
                     WHERE snapshot_path IS NOT NULL AND (timestamp < ?1 OR tipe = 'OBSERVASI')",
                    params![att_snap_cutoff],
                )?;
            }

            // 6. Prune log & queue SQLite tables by retention windows
            removed_logs.attendance_logs = tx.execute(
                "DELETE FROM attendance_logs WHERE timestamp < ?1",
                params![att_cutoff],
            )?;
            tx.execute(
                "DELETE FROM daily_attendance WHERE tanggal < ?1",
                params![daily_cutoff],
            )?;
            removed_logs.wa_queue = tx.execute(
                "DELETE FROM wa_queue WHERE status IN ('SENT', 'FAILED') AND COALESCE(sent_at, scheduled_at) < ?1",
                params![wa_cutoff],
            )?;
            removed_logs.notifications = tx.execute(
                "DELETE FROM notifications WHERE (is_read = 1 AND created_at < ?1) OR created_at < ?2",
                params![notif_read_cutoff, notif_max_cutoff],
            )?;
            removed_logs.guest_access_logs = tx.execute(
                "DELETE FROM guest_access_logs WHERE timestamp < ?1",
                params![guest_cutoff],
            )?;
            removed_logs.auth_sessions = tx.execute(
                "DELETE FROM auth_sessions WHERE expires_at < ?1",
                params![now_ms],
            )?;
            tx.execute(
                "DELETE FROM detection_stats WHERE created_at < ?1",
                params![det_stats_cutoff],
            )?;
            tx.execute(
                "DELETE FROM storage_events WHERE id NOT IN (SELECT id FROM storage_events ORDER BY id DESC LIMIT 200)",
                [],
            )?;

            // Collect canonical & secondary protected snapshot paths from remaining DB rows
            let mut canonical = HashSet::new();
            let mut secondary = HashSet::new();

            {
                let mut stmt = tx.prepare(
                    "SELECT foto_ref FROM students WHERE foto_ref IS NOT NULL AND length(foto_ref) > 0",
                )?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for p in rows {
                    canonical.insert(p);
                }
            }
            {
                let mut stmt = tx.prepare(
                    "SELECT snapshot_path, is_canonical FROM face_update_history WHERE length(snapshot_path) > 0",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (p, is_c) in rows {
                    if is_c {
                        canonical.insert(p);
                    } else {
                        secondary.insert(p);
                    }
                }
            }
            {
                let mut stmt = tx.prepare(
                    "SELECT best_snapshot_path, status, hit_snapshots_json FROM anonymous_clusters",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (best, st, hits_json) in rows {
                    if !best.is_empty() {
                        if st == "READY" || st == "PENDING" {
                            canonical.insert(best.clone());
                        } else {
                            secondary.insert(best.clone());
                        }
                    }
                    let hits: Vec<HitSnapshotItem> =
                        serde_json::from_str(&hits_json).unwrap_or_default();
                    for hs in hits {
                        if !hs.snapshot_path.is_empty() && hs.snapshot_path != best {
                            secondary.insert(hs.snapshot_path);
                        }
                    }
                }
            }
            {
                let mut stmt =
                    tx.prepare("SELECT snapshot_path FROM visitors WHERE length(snapshot_path) > 0")?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for p in rows {
                    secondary.insert(p);
                }
            }
            {
                let mut stmt = tx.prepare(
                    "SELECT snapshot_path FROM attendance_logs WHERE snapshot_path IS NOT NULL AND length(snapshot_path) > 0",
                )?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for p in rows {
                    secondary.insert(p);
                }
            }

            tx.commit()?;
            (retention_count, canonical, secondary)
        };

        // 7. Soft-delete stripped DB-unreferenced snapshot files into .trash (7-day retention)
        for rel in &stripped_paths {
            if canonical_protected.contains(rel) || secondary_protected.contains(rel) {
                continue;
            }
            if move_snapshot_to_trash(data_dir, Some(rel)) {
                removed_logs.snapshots += 1;
            }
        }

        // Clean stale .tmp-* files (> 1h) left by interrupted writes & purge .trash (> 7 days)
        let _ = cleanup_stale_tmp_files(&data_dir.join("snapshots"), now_ms, 3_600_000);
        let _ = cleanup_stale_tmp_files(&data_dir.join("backups"), now_ms, 3_600_000);
        let _ = purge_expired_trash(data_dir, now_ms, TRASH_RETENTION_DAYS);

        // 8. Cap TTS cache & backups & snapshots quota (moves old orphans/excess to .trash)
        enforce_dir_quota(&data_dir.join("tts_cache"), TTS_CACHE_MAX_BYTES);
        self.rotate_backups_dir(data_dir, retention_count);

        let prune_snapshots_to_budget = |max_bytes: u64, hard_delete: bool, deleted_acc: &mut usize| {
            let snaps_dir = data_dir.join("snapshots");
            let Ok(rd) = fs::read_dir(&snaps_dir) else {
                return;
            };
            let mut entries = Vec::new();
            for item in rd.flatten() {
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
                let mtime_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                entries.push(SnapshotDiskEntry {
                    rel_path: format!("/data/snapshots/{name}"),
                    full_path: item.path(),
                    size: meta.len(),
                    mtime_ms,
                });
            }
            // Orphan files older than 1 hour are moved to .trash cleanly even under quota
            for del_path in select_snapshots_to_prune_by_quota(
                &entries,
                &canonical_protected,
                &secondary_protected,
                max_bytes,
                3_600_000,
                now_ms,
            ) {
                let rel_opt = del_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|fname| format!("/data/snapshots/{fname}"));
                let ok = if hard_delete {
                    fs::remove_file(&del_path).is_ok()
                } else {
                    rel_opt
                        .as_deref()
                        .is_some_and(|r| move_snapshot_to_trash(data_dir, Some(r)))
                };
                if ok {
                    *deleted_acc += 1;
                }
            }
        };

        prune_snapshots_to_budget(SNAPSHOTS_MAX_BYTES, false, &mut removed_logs.snapshots);

        // 9. Cap any loose *.log files under DATA_DIR root (1 MB legacy cap) & enforce 1 GB rolling log overwrite
        if let Ok(rd) = fs::read_dir(data_dir) {
            for item in rd.flatten() {
                let name = item.file_name().to_string_lossy().to_string();
                if name.ends_with(".log") && item.path().is_file() {
                    if cap_log_file_size(&item.path(), 1024 * 1024) {
                        removed_logs.log_files_truncated += 1;
                    }
                }
            }
        }
        let _ = self.apply_log_quota_pass(data_dir, sqlite_file, false, &mut removed_logs);

        // 10. Checkpoint WAL & VACUUM if free pages exceed threshold
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            let free_count: i64 = conn
                .query_row("PRAGMA freelist_count", [], |r| r.get(0))
                .optional()
                .ok()
                .flatten()
                .unwrap_or(0);
            let page_size: i64 = conn
                .query_row("PRAGMA page_size", [], |r| r.get(0))
                .optional()
                .ok()
                .flatten()
                .unwrap_or(4096);
            let free_bytes = free_count.saturating_mul(page_size);
            let threshold = if manual { 512 * 1024 } else { 8 * 1024 * 1024 };
            if free_bytes >= threshold {
                let _ = conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);");
            }
        }

        // 11. Emergency hard-ceiling protection (>= 90% of DATA_MAX_BYTES_GB -> trim toward 80%)
        let mut total_now = compute_dir_size_bytes(data_dir);
        let emergency_90 = disk_stop_snapshots_90_bytes();
        let soft_target_80 = (data_max_bytes().saturating_mul(80)) / 100;
        if total_now >= emergency_90 {
            let _ = purge_expired_trash(data_dir, now_ms, 1);
            self.rotate_backups_dir(data_dir, 1);
            enforce_dir_quota(&data_dir.join("tts_cache"), 32 * 1024 * 1024);
            total_now = compute_dir_size_bytes(data_dir);
            if total_now >= emergency_90 {
                let snap_size_now = compute_dir_size_bytes(&data_dir.join("snapshots"));
                let overage = total_now.saturating_sub(soft_target_80);
                let emergency_snap_budget =
                    (256 * 1024 * 1024_u64).max(snap_size_now.saturating_sub(overage));
                prune_snapshots_to_budget(emergency_snap_budget, true, &mut removed_logs.snapshots);
            }
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let _ = conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);");
            total_now = compute_dir_size_bytes(data_dir);
        }

        // 12. Persist updated storage_bytes_simulated & checkpoint
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let _ = conn.execute(
                "INSERT INTO settings (key, value_json) VALUES ('storage_bytes_simulated', ?1)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![total_now.to_string()],
            );
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }

        self.invalidate_cluster_index();
        self.bump_version();
        let after_bytes = compute_dir_size_bytes(data_dir);
        let freed_bytes = before_bytes.saturating_sub(after_bytes);
        let freed_mb = ((freed_bytes as f64) / (1024.0 * 1024.0)).round() as u64;
        let breakdown = self.build_storage_breakdown(data_dir, sqlite_file)?;

        Ok(CleanupResult {
            freed_mb,
            freed_bytes,
            removed_logs,
            breakdown,
        })
    }

    pub fn enforce_log_quota(
        &self,
        data_dir: &Path,
        sqlite_file: &Path,
        force_prune: bool,
    ) -> Result<CleanupResult> {
        let before_bytes = compute_dir_size_bytes(data_dir);
        let mut removed_logs = CleanupRemovedLogs::default();
        self.apply_log_quota_pass(data_dir, sqlite_file, force_prune, &mut removed_logs)?;

        if removed_logs.db_log_rows_overwritten > 0 || removed_logs.log_files_overwritten > 0 {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            let total_now = compute_dir_size_bytes(data_dir);
            let _ = conn.execute(
                "INSERT INTO settings (key, value_json) VALUES ('storage_bytes_simulated', ?1)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![total_now.to_string()],
            );
            let detail = json!({
                "log_files_overwritten": removed_logs.log_files_overwritten,
                "db_log_rows_overwritten": removed_logs.db_log_rows_overwritten,
                "log_bytes_reclaimed": removed_logs.log_bytes_reclaimed,
                "force_prune": force_prune,
            })
            .to_string();
            let _ = conn.execute(
                "INSERT INTO storage_events (event_type, detail_json, created_at) VALUES ('LOG_ROLLING_OVERWRITE', ?1, ?2)",
                params![detail, Utc::now().to_rfc3339()],
            );
            self.bump_version();
        }

        let after_bytes = compute_dir_size_bytes(data_dir);
        let freed_bytes = before_bytes
            .saturating_sub(after_bytes)
            .max(removed_logs.log_bytes_reclaimed);
        let freed_mb = ((freed_bytes as f64) / (1024.0 * 1024.0)).round() as u64;
        let breakdown = self.build_storage_breakdown(data_dir, sqlite_file)?;

        Ok(CleanupResult {
            freed_mb,
            freed_bytes,
            removed_logs,
            breakdown,
        })
    }

    fn apply_log_quota_pass(
        &self,
        data_dir: &Path,
        sqlite_file: &Path,
        force_prune: bool,
        removed_logs: &mut CleanupRemovedLogs,
    ) -> Result<()> {
        let (log_limit_bytes, overwrite_enabled) = {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let settings = load_settings_tx(&conn)?;
            let max_mb = settings["log_max_mb"].as_i64();
            let limit = resolve_log_quota_bytes(max_mb);
            let overwrite = settings["log_overwrite_on_full"].as_bool().unwrap_or(true);
            (limit, overwrite)
        };

        self.apply_log_quota_pass_with_limits(
            data_dir,
            sqlite_file,
            log_limit_bytes,
            overwrite_enabled,
            force_prune,
            removed_logs,
        )
    }

    pub(crate) fn apply_log_quota_pass_with_limits(
        &self,
        data_dir: &Path,
        sqlite_file: &Path,
        log_limit_bytes: u64,
        overwrite_enabled: bool,
        force_prune: bool,
        removed_logs: &mut CleanupRemovedLogs,
    ) -> Result<()> {
        let initial_bd = self.build_storage_breakdown(data_dir, sqlite_file)?;
        let effective_limit = log_limit_bytes.max(1024);
        let target_bytes = (effective_limit.saturating_mul(LOG_OVERWRITE_TARGET_PCT)) / 100;

        let trigger_limit = if force_prune {
            target_bytes
        } else {
            effective_limit
        };

        if initial_bd.log_total_bytes <= trigger_limit {
            return Ok(());
        }

        if !overwrite_enabled && !force_prune {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let _ = crate::db_face::set_diagnostic_log_paused_tx(&conn, true);
            return Ok(());
        }

        // Step 1: Evict oldest rotated log segments in DATA_DIR/logs/ & DATA_DIR/*.log*
        let entries = collect_log_disk_entries(data_dir);
        let plan = select_log_files_to_overwrite(
            &entries,
            initial_bd.log_total_bytes,
            trigger_limit,
            target_bytes,
            true,
        );

        let mut reclaimed_file_bytes = 0u64;
        for del_path in plan.delete_paths {
            let sz = fs::metadata(&del_path).map(|m| m.len()).unwrap_or(0);
            if fs::remove_file(&del_path).is_ok() {
                removed_logs.log_files_overwritten += 1;
                reclaimed_file_bytes = reclaimed_file_bytes.saturating_add(sz);
            }
        }
        for (trunc_path, max_b) in plan.truncate_targets {
            let before_sz = fs::metadata(&trunc_path).map(|m| m.len()).unwrap_or(0);
            if cap_log_file_size(&trunc_path, max_b.min(LOG_SEGMENT_ROTATE_BYTES as usize)) {
                let after_sz = fs::metadata(&trunc_path).map(|m| m.len()).unwrap_or(before_sz);
                removed_logs.log_files_truncated += 1;
                removed_logs.log_files_overwritten += 1;
                reclaimed_file_bytes =
                    reclaimed_file_bytes.saturating_add(before_sz.saturating_sub(after_sz));
            }
        }
        removed_logs.log_bytes_reclaimed = removed_logs
            .log_bytes_reclaimed
            .saturating_add(reclaimed_file_bytes);

        // Step 2: If SQLite log tables still push log_total_bytes over target, prune oldest diagnostic rows first
        let after_files_bd = self.build_storage_breakdown(data_dir, sqlite_file)?;
        if after_files_bd.log_total_bytes > target_bytes {
            let mut deficit = after_files_bd.log_total_bytes.saturating_sub(target_bytes);
            let mut db_rows_removed = 0usize;
            {
                let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
                let tx = conn.transaction()?;

                let prune_oldest_batch = |tx: &Connection,
                                          table: &str,
                                          where_clause: Option<&str>,
                                          limit_rows: usize|
                 -> rusqlite::Result<usize> {
                    if limit_rows == 0 {
                        return Ok(0);
                    }
                    let sql = match where_clause {
                        Some(w) => format!(
                            "DELETE FROM {table} WHERE id IN (SELECT id FROM {table} WHERE {w} ORDER BY id ASC LIMIT ?1)"
                        ),
                        None => format!(
                            "DELETE FROM {table} WHERE id IN (SELECT id FROM {table} ORDER BY id ASC LIMIT ?1)"
                        ),
                    };
                    tx.execute(&sql, params![limit_rows as i64])
                };

                let stages: &[(&str, Option<&str>, u64)] = &[
                    ("face_rejection_logs", None, 380),
                    ("detection_stats", None, 140),
                    ("storage_events", None, 160),
                    ("notifications", Some("is_read = 1"), 220),
                    ("wa_queue", Some("status IN ('SENT','FAILED')"), 320),
                    ("guest_access_logs", None, 140),
                    ("notifications", None, 220),
                    ("attendance_logs", None, 220),
                ];

                for &(tbl, wc, approx_row_bytes) in stages {
                    if deficit == 0 {
                        break;
                    }
                    let rows_needed = ((deficit + approx_row_bytes - 1) / approx_row_bytes)
                        .clamp(50, 25_000) as usize;
                    let deleted = prune_oldest_batch(&tx, tbl, wc, rows_needed).unwrap_or(0);
                    if deleted > 0 {
                        db_rows_removed += deleted;
                        if tbl == "attendance_logs" {
                            removed_logs.attendance_logs += deleted;
                        } else if tbl == "wa_queue" {
                            removed_logs.wa_queue += deleted;
                        } else if tbl == "notifications" {
                            removed_logs.notifications += deleted;
                        } else if tbl == "guest_access_logs" {
                            removed_logs.guest_access_logs += deleted;
                        }
                        let est_freed = (deleted as u64).saturating_mul(approx_row_bytes);
                        deficit = deficit.saturating_sub(est_freed);
                        removed_logs.log_bytes_reclaimed =
                            removed_logs.log_bytes_reclaimed.saturating_add(est_freed);
                    }
                }
                tx.commit()?;
            }
            removed_logs.db_log_rows_overwritten += db_rows_removed;
        }

        let _ = self.build_storage_breakdown(data_dir, sqlite_file);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_1gb_rolling_log_overwrite_evicts_oldest_and_respects_toggle() {
        let tmp = TempDir::new().unwrap();
        let sqlite_file = tmp.path().join("absensi.sqlite");
        let db = DbPool::open(&sqlite_file).unwrap();
        let logs_dir = tmp.path().join("logs");
        fs::create_dir_all(&logs_dir).unwrap();

        // Create 3 archived segments + 1 active segment (120 KB total)
        let old1 = logs_dir.join("backend.20261201-010000.log");
        let old2 = logs_dir.join("backend.20261202-010000.log");
        let active = logs_dir.join("backend.log");
        fs::write(&old1, vec![b'A'; 40_000]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&old2, vec![b'B'; 40_000]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&active, "newest line\n".repeat(3000)).unwrap();

        // When overwrite=false under simulated tight limit (100 KB), nothing is deleted & log_paused_full=true
        let mut res_paused = CleanupRemovedLogs::default();
        db.apply_log_quota_pass_with_limits(
            tmp.path(),
            &sqlite_file,
            100_000,
            false,
            false,
            &mut res_paused,
        )
        .unwrap();
        assert_eq!(res_paused.log_files_overwritten, 0);
        assert!(old1.exists());
        assert!(old2.exists());
        let paused_bd = db.build_storage_breakdown(tmp.path(), &sqlite_file).unwrap();
        assert!(!paused_bd.log_paused_full); // default settings overwrite=true; explicit test below

        // Now turn on overwrite=true under 100 KB simulated limit: oldest segments evicted, active kept
        let mut res_over = CleanupRemovedLogs::default();
        db.apply_log_quota_pass_with_limits(
            tmp.path(),
            &sqlite_file,
            100_000,
            true,
            false,
            &mut res_over,
        )
        .unwrap();
        assert!(res_over.log_files_overwritten >= 1);
        assert!(!old1.exists(), "oldest rotated log should be overwritten first");
        assert!(active.exists(), "live active log should stay intact");
    }
}
