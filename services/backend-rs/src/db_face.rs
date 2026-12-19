use std::{collections::HashMap, path::Path};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const FACE_REJECTION_LOG_CAP: i64 = 1000;

use crate::{
    attendance::{
        blend_face_embeddings, evaluate_attendance_recognition, passes_snapshot_quality_threshold,
        resolve_schedule_for_student, DailyAttendanceSnapshot, JakartaNowParts,
        RecentAttendanceLog,
    },
    config::{now_epoch_ms, APP_VERSION},
    db::{
        decode_embedding_blob, encode_embedding_blob, read_student_by_id_tx, DbOpError, DbPool,
        StudentRecord,
    },
    db_attendance::{
        load_settings_tx, read_kelas_overrides_tx, read_schedule_exceptions_tx, read_schedules_tx,
    },
    face_ai::{
        compute_drop_ratio, compute_storage_files_breakdown, is_camera_drop_alert,
        normalize_capture_jpeg_quality, normalize_capture_max_width, normalize_max_face_size,
        normalize_min_face_size, round_embedding_for_json, trash_snapshot_if_local,
        FaceRuntimeInner, StorageBreakdown, StorageRowCounts, WorkerCameraStat, CLUSTER_MAX_HITS,
    },
};

#[derive(Debug, Clone, Serialize)]
pub struct GateRecord {
    pub id: i64,
    pub nama_gerbang: String,
    pub lokasi: String,
    pub tipe: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CameraRecord {
    pub id: i64,
    pub nama_kamera: String,
    pub gate_id: i64,
    pub rtsp_url: String,
    pub resolusi: String,
    pub fps: i64,
    pub aktif: bool,
    pub status: String,
    pub last_error: Option<String>,
    pub last_online_at: Option<String>,
    pub min_face_size: Option<i64>,
    pub max_face_size: Option<i64>,
    pub capture_max_width: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DetectionStatsWindowSummary {
    pub id: i64,
    pub camera_id: i64,
    pub camera_name: String,
    pub window_start: String,
    pub window_end: String,
    pub total_raw: i64,
    pub dropped_confidence: i64,
    pub dropped_landmark: i64,
    pub dropped_size: i64,
    pub dropped_blur: i64,
    pub dropped_pose: i64,
    pub passed_embedding: i64,
    pub drop_ratio: f64,
    pub bad_quality_alert: bool,
}

#[derive(Debug, Clone)]
pub struct FaceEventInput {
    pub camera_id: i64,
    pub student_id: Option<i64>,
    pub similarity: f64,
    pub confidence: f64,
    pub quality_score: f64,
    pub embedding: Option<Vec<f32>>,
    pub snapshot_rel_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FaceRejectionLogInput {
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub camera_id: i64,
    #[serde(default)]
    pub camera_name: Option<String>,
    pub stage: String,
    #[serde(default)]
    pub pass_mode: String,
    pub reason_code: String,
    pub reason_label: String,
    #[serde(default)]
    pub measured_value: f64,
    #[serde(default)]
    pub threshold_value: f64,
    #[serde(default)]
    pub operator: String,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub metrics: Value,
    #[serde(default)]
    pub detail_text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FaceRejectionLogRow {
    pub id: i64,
    pub created_at: String,
    pub camera_id: i64,
    pub camera_name: String,
    pub stage: String,
    pub pass_mode: String,
    pub reason_code: String,
    pub reason_label: String,
    pub measured_value: f64,
    pub threshold_value: f64,
    pub operator: String,
    pub unit: String,
    pub metrics: Value,
    pub detail_text: String,
}

impl DbPool {
    // =========================================================================
    // GATES & CAMERAS CRUD
    // =========================================================================

    pub fn create_gate(
        &self,
        nama_gerbang: &str,
        lokasi: &str,
        tipe: &str,
    ) -> Result<GateRecord, DbOpError> {
        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let next_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM gates", [], |r| r.get(0))?;
            tx.execute(
                "INSERT INTO gates (id, nama_gerbang, lokasi, tipe) VALUES (?1, ?2, ?3, ?4)",
                params![next_id, nama_gerbang, lokasi, tipe],
            )?;
            tx.commit()?;
            GateRecord {
                id: next_id,
                nama_gerbang: nama_gerbang.to_string(),
                lokasi: lokasi.to_string(),
                tipe: tipe.to_string(),
            }
        };
        self.bump_version();
        Ok(rec)
    }

    pub fn delete_gate(&self, id: i64) -> Result<(), DbOpError> {
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM cameras WHERE gate_id = ?1", params![id])?;
            tx.execute("DELETE FROM gates WHERE id = ?1", params![id])?;
            tx.commit()?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn list_cameras(&self) -> anyhow::Result<Vec<CameraRecord>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        read_cameras_conn(&conn)
    }

    pub fn get_camera_by_id(&self, id: i64) -> anyhow::Result<Option<CameraRecord>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        read_camera_by_id_conn(&conn, id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_camera(
        &self,
        nama_kamera: &str,
        gate_id: i64,
        rtsp_url: &str,
        resolusi: &str,
        fps: i64,
        aktif: bool,
        min_face_size: Option<i64>,
        max_face_size: Option<i64>,
        capture_max_width: Option<i64>,
        now_str: &str,
    ) -> Result<CameraRecord, DbOpError> {
        let is_dummy = rtsp_url.is_empty() || rtsp_url.starts_with("dummy://");
        let status = if is_dummy || !aktif {
            "OFFLINE"
        } else {
            "ONLINE"
        };
        let last_error = if is_dummy {
            Some("Dummy / URL RTSP belum dikonfigurasi".to_string())
        } else {
            None
        };
        let last_online_at = if is_dummy {
            None
        } else {
            Some(now_str.to_string())
        };

        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let settings = load_settings_tx(&tx)?;
            let global_min = settings["min_face_size"].as_f64().unwrap_or(95.0);
            let norm_min = min_face_size.map(|v| normalize_min_face_size(v as f64));
            let norm_max = max_face_size
                .map(|v| normalize_max_face_size(v as f64, norm_min.unwrap_or(global_min as i64)));
            let norm_cap = capture_max_width.map(|v| normalize_capture_max_width(v as f64));

            let next_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM cameras", [], |r| r.get(0))?;
            tx.execute(
                "INSERT INTO cameras (
                    id, nama_kamera, gate_id, rtsp_url, resolusi, fps, aktif, status,
                    last_error, last_online_at, min_face_size, max_face_size, capture_max_width
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    next_id,
                    nama_kamera,
                    gate_id,
                    rtsp_url,
                    resolusi,
                    fps,
                    if aktif { 1 } else { 0 },
                    status,
                    last_error,
                    last_online_at,
                    norm_min,
                    norm_max,
                    norm_cap
                ],
            )?;
            tx.commit()?;
            CameraRecord {
                id: next_id,
                nama_kamera: nama_kamera.to_string(),
                gate_id,
                rtsp_url: rtsp_url.to_string(),
                resolusi: resolusi.to_string(),
                fps,
                aktif,
                status: status.to_string(),
                last_error,
                last_online_at,
                min_face_size: norm_min,
                max_face_size: norm_max,
                capture_max_width: norm_cap,
            }
        };
        self.bump_version();
        Ok(rec)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_camera(
        &self,
        id: i64,
        nama_kamera: Option<String>,
        gate_id: Option<i64>,
        rtsp_url: Option<String>,
        resolusi: Option<String>,
        fps: Option<i64>,
        aktif: Option<bool>,
        min_face_size_patch: Option<Option<i64>>,
        max_face_size_patch: Option<Option<i64>>,
        capture_max_width_patch: Option<Option<i64>>,
    ) -> Result<CameraRecord, DbOpError> {
        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let existing = read_camera_by_id_conn(&tx, id)?
                .ok_or_else(|| DbOpError::NotFound("Kamera tidak ditemukan.".to_string()))?;
            let settings = load_settings_tx(&tx)?;
            let global_min = settings["min_face_size"].as_f64().unwrap_or(320.0) as i64;

            let next_nama = nama_kamera
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(existing.nama_kamera);
            let next_gate = gate_id.filter(|&g| g > 0).unwrap_or(existing.gate_id);
            let next_rtsp = rtsp_url.unwrap_or(existing.rtsp_url);
            let next_res = resolusi
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(existing.resolusi);
            let next_fps = fps
                .map(|f| f.clamp(1, 30))
                .unwrap_or(existing.fps);
            let next_aktif = aktif.unwrap_or(existing.aktif);

            let next_min_face = match min_face_size_patch {
                Some(None) => None,
                Some(Some(v)) => Some(normalize_min_face_size(v as f64)),
                None => existing.min_face_size,
            };
            let next_max_face = match max_face_size_patch {
                Some(None) => None,
                Some(Some(v)) => Some(normalize_max_face_size(
                    v as f64,
                    next_min_face.unwrap_or(global_min),
                )),
                None => existing
                    .max_face_size
                    .filter(|&m| m > 0)
                    .map(|m| normalize_max_face_size(m as f64, next_min_face.unwrap_or(global_min)))
                    .or(existing.max_face_size),
            };
            let next_cap_width = match capture_max_width_patch {
                Some(None) => None,
                Some(Some(v)) => Some(normalize_capture_max_width(v as f64)),
                None => existing.capture_max_width,
            };

            let is_dummy = next_rtsp.is_empty() || next_rtsp.starts_with("dummy://");
            let next_status = if !next_aktif || is_dummy {
                "OFFLINE".to_string()
            } else {
                "ONLINE".to_string()
            };
            let next_error = if is_dummy {
                Some("Dummy / URL RTSP belum dikonfigurasi".to_string())
            } else {
                None
            };

            tx.execute(
                "UPDATE cameras
                 SET nama_kamera = ?1, gate_id = ?2, rtsp_url = ?3, resolusi = ?4, fps = ?5,
                     aktif = ?6, status = ?7, last_error = ?8,
                     min_face_size = ?9, max_face_size = ?10, capture_max_width = ?11
                 WHERE id = ?12",
                params![
                    next_nama,
                    next_gate,
                    next_rtsp,
                    next_res,
                    next_fps,
                    if next_aktif { 1 } else { 0 },
                    next_status,
                    next_error,
                    next_min_face,
                    next_max_face,
                    next_cap_width,
                    id
                ],
            )?;
            tx.commit()?;
            CameraRecord {
                id,
                nama_kamera: next_nama,
                gate_id: next_gate,
                rtsp_url: next_rtsp,
                resolusi: next_res,
                fps: next_fps,
                aktif: next_aktif,
                status: next_status,
                last_error: next_error,
                last_online_at: existing.last_online_at,
                min_face_size: next_min_face,
                max_face_size: next_max_face,
                capture_max_width: next_cap_width,
            }
        };
        self.bump_version();
        Ok(rec)
    }

    pub fn delete_camera(&self, id: i64) -> Result<(), DbOpError> {
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute("DELETE FROM cameras WHERE id = ?1", params![id])?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn mark_camera_probe_success(
        &self,
        id: i64,
        meta_resolusi: &str,
        meta_fps: f64,
        now_str: &str,
    ) -> anyhow::Result<()> {
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            if let Some(cam) = read_camera_by_id_conn(&tx, id)? {
                let next_res = if (cam.resolusi.is_empty() || cam.resolusi == "-")
                    && meta_resolusi != "-"
                {
                    meta_resolusi.to_string()
                } else {
                    cam.resolusi
                };
                let next_fps = if meta_fps > 0.0 && cam.fps <= 0 {
                    meta_fps.round() as i64
                } else {
                    cam.fps
                };
                tx.execute(
                    "UPDATE cameras
                     SET status = 'ONLINE', last_error = NULL, last_online_at = ?1,
                         resolusi = ?2, fps = ?3
                     WHERE id = ?4",
                    params![now_str, next_res, next_fps, id],
                )?;
                tx.commit()?;
            }
        }
        self.bump_version();
        Ok(())
    }

    pub fn mark_camera_probe_error(&self, id: i64, err_msg: &str) -> anyhow::Result<()> {
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute(
                "UPDATE cameras SET status = 'ERROR', last_error = ?1 WHERE id = ?2",
                params![err_msg, id],
            )?;
        }
        self.bump_version();
        Ok(())
    }

    /// Update camera heartbeat, persisting to SQLite only when status/error changed
    /// or `force_persist` is true (120s throttle handled by caller).
    /// Returns `Some(status_changed)` if camera exists.
    pub fn apply_camera_heartbeat(
        &self,
        id: i64,
        online: bool,
        err: Option<&str>,
        now_str: &str,
        should_persist_fn: impl FnOnce(bool) -> bool,
    ) -> anyhow::Result<Option<bool>> {
        let status_changed;
        let mut persisted = false;
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let existing: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT status, last_error FROM cameras WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((prev_status, prev_err)) = existing else {
                return Ok(None);
            };
            let prev_online = prev_status == "ONLINE";
            status_changed = prev_online != online || prev_err.as_deref() != err;

            if should_persist_fn(status_changed) {
                let next_status = if online { "ONLINE" } else { "OFFLINE" };
                if online {
                    conn.execute(
                        "UPDATE cameras SET status = ?1, last_error = ?2, last_online_at = ?3 WHERE id = ?4",
                        params![next_status, err, now_str, id],
                    )?;
                } else {
                    conn.execute(
                        "UPDATE cameras SET status = ?1, last_error = ?2 WHERE id = ?3",
                        params![next_status, err, id],
                    )?;
                }
                persisted = true;
            }
        }
        if persisted {
            self.bump_version();
        }
        Ok(Some(status_changed))
    }

    // =========================================================================
    // ENROLLMENT, INTERNAL GALLERY & DETECTION STATS
    // =========================================================================

    pub fn get_internal_gallery(&self) -> anyhow::Result<(Vec<Value>, Value)> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let settings = load_settings_tx(&conn)?;
        let students: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, embedding FROM students
                 WHERE status != 'LULUS' AND embedding IS NOT NULL
                 ORDER BY id ASC",
            )?;
            let collected = stmt
                .query_map([], |r| {
                    let id: i64 = r.get(0)?;
                    let blob: Option<Vec<u8>> = r.get(1)?;
                    Ok((id, blob))
                })?
                .filter_map(|res| {
                    let (id, blob) = res.ok()?;
                    let emb = decode_embedding_blob(blob.as_deref()?)?;
                    if emb.is_empty() {
                        return None;
                    }
                    Some(json!({ "id": id, "embedding": emb }))
                })
                .collect();
            collected
        };
        Ok((students, settings))
    }

    pub fn save_enrolled_student_face(
        &self,
        data_dir: &Path,
        student_id: i64,
        embedding: &[f32],
        quality_score: f64,
        new_foto_ref: Option<&str>,
        approved_by: i64,
        now_str: &str,
        push_history: bool,
    ) -> Result<StudentRecord, DbOpError> {
        let mut old_foto_to_trash: Option<String> = None;
        let updated = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let existing = read_student_by_id_tx(&tx, student_id)?
                .ok_or_else(|| DbOpError::NotFound("Siswa tidak ditemukan.".to_string()))?;

            let emb_blob = encode_embedding_blob(embedding);
            let final_foto = match new_foto_ref {
                Some(new_p) if !new_p.is_empty() => {
                    if existing.foto_ref.as_deref() != Some(new_p) {
                        old_foto_to_trash = existing.foto_ref.clone();
                    }
                    Some(new_p.to_string())
                }
                _ => existing.foto_ref.clone(),
            };

            tx.execute(
                "UPDATE students
                 SET embedding = ?1, embedding_quality_score = ?2, embedding_updated_at = ?3, foto_ref = ?4
                 WHERE id = ?5",
                params![emb_blob, quality_score, now_str, final_foto, student_id],
            )?;

            if push_history {
                let ver: i64 = tx.query_row(
                    "SELECT COUNT(*) + 1 FROM face_update_history WHERE student_id = ?1",
                    params![student_id],
                    |r| r.get(0),
                )?;
                let next_hist_id: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(id), 0) + 1 FROM face_update_history",
                    [],
                    |r| r.get(0),
                )?;
                let snap = final_foto.as_deref().unwrap_or(
                    "/src/assets/images/student_portrait_one_1794810213963.jpg",
                );
                tx.execute(
                    "INSERT INTO face_update_history (
                        id, student_id, version, embedding, quality_score, snapshot_path,
                        created_at, approved_by, approved_at, is_canonical
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1)",
                    params![
                        next_hist_id,
                        student_id,
                        ver,
                        emb_blob,
                        quality_score,
                        snap,
                        now_str,
                        approved_by,
                        now_str
                    ],
                )?;
            }

            let refreshed = read_student_by_id_tx(&tx, student_id)?
                .ok_or_else(|| DbOpError::NotFound("Siswa tidak ditemukan.".to_string()))?;
            tx.commit()?;
            refreshed
        };
        if let Some(old_path) = old_foto_to_trash {
            trash_snapshot_if_local(data_dir, Some(&old_path));
        }
        self.bump_version();
        Ok(updated)
    }

    pub fn find_student_id_by_nis_or_nisn(&self, stem: &str) -> anyhow::Result<Option<i64>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT id FROM students WHERE nisn = ?1 OR nis = ?1 ORDER BY id ASC LIMIT 1",
            params![stem],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_recognition_settings(&self) -> anyhow::Result<Value> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        load_settings_tx(&conn)
    }

    pub fn get_student_nisn(&self, student_id: i64) -> anyhow::Result<Option<String>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT nisn FROM students WHERE id = ?1",
            params![student_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_detection_stats_window(
        &self,
        camera_id: i64,
        window_start: &str,
        window_end: &str,
        total_raw: i64,
        dropped_confidence: i64,
        dropped_landmark: i64,
        dropped_size: i64,
        dropped_blur: i64,
        dropped_pose: i64,
        passed_embedding: i64,
    ) -> anyhow::Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if is_diagnostic_log_paused_tx(&conn) {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO detection_stats (
                camera_id, window_start, window_end, total_raw,
                dropped_confidence, dropped_landmark, dropped_size,
                dropped_blur, dropped_pose, passed_embedding, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                camera_id,
                window_start,
                window_end,
                total_raw.max(0),
                dropped_confidence.max(0),
                dropped_landmark.max(0),
                dropped_size.max(0),
                dropped_blur.max(0),
                dropped_pose.max(0),
                passed_embedding.max(0),
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn get_detection_stats_summary(
        &self,
        cameras: &[CameraRecord],
    ) -> anyhow::Result<Vec<DetectionStatsWindowSummary>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let cam_map: HashMap<i64, &str> = cameras
            .iter()
            .map(|c| (c.id, c.nama_kamera.as_str()))
            .collect();

        let mut stmt = conn.prepare(
            "SELECT d.id, d.camera_id, d.window_start, d.window_end, d.total_raw,
                    d.dropped_confidence, d.dropped_landmark, d.dropped_size,
                    d.dropped_blur, d.dropped_pose, d.passed_embedding
             FROM detection_stats d
             INNER JOIN (
               SELECT camera_id, MAX(id) AS max_id
               FROM detection_stats
               GROUP BY camera_id
             ) latest ON d.id = latest.max_id
             ORDER BY d.camera_id ASC",
        )?;
        let rows: Vec<DetectionStatsWindowSummary> = stmt
            .query_map([], |r| {
                let cid: i64 = r.get(1)?;
                let total_raw: i64 = r.get(4)?;
                let dc: i64 = r.get(5)?;
                let dl: i64 = r.get(6)?;
                let ds: i64 = r.get(7)?;
                let db_drop: i64 = r.get(8)?;
                let dp: i64 = r.get(9)?;
                let pe: i64 = r.get(10)?;
                let ratio = compute_drop_ratio(total_raw, dc, dl, ds, db_drop, dp);
                Ok(DetectionStatsWindowSummary {
                    id: r.get(0)?,
                    camera_id: cid,
                    camera_name: cam_map
                        .get(&cid)
                        .copied()
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("Kamera #{cid}")),
                    window_start: r.get(2)?,
                    window_end: r.get(3)?,
                    total_raw,
                    dropped_confidence: dc,
                    dropped_landmark: dl,
                    dropped_size: ds,
                    dropped_blur: db_drop,
                    dropped_pose: dp,
                    passed_embedding: pe,
                    drop_ratio: (ratio * 10_000.0).round() / 10_000.0,
                    bad_quality_alert: is_camera_drop_alert(total_raw, ratio),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

#[derive(Debug, Clone)]
pub struct RecognizedWsMeta {
    pub camera_id: i64,
    pub gate_id: i64,
    pub student_id: i64,
    pub nama: String,
    pub nickname: String,
    pub nisn: String,
    pub kelas: String,
    pub tipe: String,
    pub status: String,
    pub confidence: f64,
    pub similarity: f64,
    pub foto_ref: Option<String>,
    pub snapshot_path: Option<String>,
    pub timestamp: String,
}

#[derive(Debug, Clone)]
pub struct FaceEventOutcome {
    pub http_body: Value,
    pub ws_events: Vec<Value>,
    pub panggil_meta: Option<RecognizedWsMeta>,
}

impl DbPool {
    fn ensure_cluster_index_loaded_tx(&self, tx: &Connection) -> anyhow::Result<()> {
        if self
            .cluster_index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_initialized()
        {
            return Ok(());
        }
        let mut stmt = tx.prepare(
            "SELECT id, centroid FROM anonymous_clusters WHERE centroid IS NOT NULL ORDER BY id ASC",
        )?;
        let raw_entries: Vec<(i64, Vec<f32>)> = stmt
            .query_map([], |r| {
                let cid: i64 = r.get(0)?;
                let blob: Vec<u8> = r.get(1)?;
                Ok(decode_embedding_blob(&blob).map(|emb| (cid, emb)))
            })?
            .filter_map(|res| match res {
                Ok(Some(pair)) => Some(Ok(pair)),
                Ok(None) => None,
                Err(e) => Some(Err(e)),
            })
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        let mut idx = self
            .cluster_index
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if !idx.is_initialized() {
            idx.rebuild_from_raw(raw_entries);
        }
        Ok(())
    }

    // =========================================================================
    // INTERNAL FACE EVENT (/api/internal/face-event)
    // =========================================================================

    pub fn process_internal_face_event(
        &self,
        data_dir: &Path,
        input: FaceEventInput,
        now: &JakartaNowParts,
    ) -> Result<Value, DbOpError> {
        self.process_internal_face_event_with_ws(data_dir, input, now)
            .map(|res| res.http_body)
    }

    pub fn process_internal_face_event_with_ws(
        &self,
        data_dir: &Path,
        input: FaceEventInput,
        now: &JakartaNowParts,
    ) -> Result<FaceEventOutcome, DbOpError> {
        let mut mutated = false;
        let mut pending_cache_upsert: Option<(i64, Vec<f32>)> = None;
        let mut trash_after_commit: Vec<String> = Vec::new();
        let out = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;

            let cam = read_camera_by_id_conn(&tx, input.camera_id)?;
            let Some(cam) = cam else {
                trash_snapshot_if_local(data_dir, input.snapshot_rel_path.as_deref());
                return Err(DbOpError::NotFound("Kamera tidak ditemukan.".to_string()));
            };

            let settings = load_settings_tx(&tx)?;
            let min_q = settings["min_snapshot_quality"].as_f64().unwrap_or(0.75);
            let (passed_snapshot_gate, threshold_q) =
                passes_snapshot_quality_threshold(input.quality_score, min_q);
            if input.student_id.is_none() && !passed_snapshot_gate {
                let _ = insert_face_rejection_logs_tx(
                    &tx,
                    &[FaceRejectionLogInput {
                        created_at: Some(now.date_time_str.clone()),
                        camera_id: cam.id,
                        camera_name: Some(cam.nama_kamera.clone()),
                        stage: "SNAPSHOT_GATE".to_string(),
                        pass_mode: "BACKEND".to_string(),
                        reason_code: "backend_snapshot_quality_too_low".to_string(),
                        reason_label: "Kualitas Snapshot Ditolak Backend".to_string(),
                        measured_value: input.quality_score,
                        threshold_value: threshold_q,
                        operator: "<".to_string(),
                        unit: "score".to_string(),
                        metrics: json!({
                            "quality": (input.quality_score * 1000.0).round() / 1000.0,
                            "confidence": (input.confidence * 1000.0).round() / 1000.0,
                        }),
                        detail_text: format!(
                            "Kualitas {:.3} < ambang backend {:.3} untuk klaster anonim.",
                            input.quality_score, threshold_q
                        ),
                    }],
                    &now.date_time_str,
                );
                tx.commit()?;
                trash_snapshot_if_local(data_dir, input.snapshot_rel_path.as_deref());
                return Ok(FaceEventOutcome {
                    http_body: json!({
                        "ok": true,
                        "skipped": true,
                        "quality_score": input.quality_score,
                        "min_snapshot_quality": threshold_q,
                        "reason": format!(
                            "Kualitas gambar {:.1}% di bawah batas minimal {}%.",
                            input.quality_score * 100.0,
                            (threshold_q * 100.0).round() as i64
                        )
                    }),
                    ws_events: Vec::new(),
                    panggil_meta: None,
                });
            }
            let effective_snapshot_rel = if passed_snapshot_gate {
                input.snapshot_rel_path.clone()
            } else {
                if let Some(sp) = input.snapshot_rel_path.as_deref() {
                    trash_after_commit.push(sp.to_string());
                }
                None
            };

            let gate_tipe: String = tx
                .query_row(
                    "SELECT tipe FROM gates WHERE id = ?1",
                    params![cam.gate_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_else(|| "BOTH".to_string());

            // 1. Anonymous Face Event -> Cluster Matching / Creation
            if input.student_id.is_none() {
                let cluster_id: Option<i64>;
                let mut hit_count_for_ws: i64 = 1;
                let mut promoted_ready_for_ws = false;
                let ready_hits_setting = settings["cluster_ready_hits"].as_i64().unwrap_or(5);
                if let Some(emb) = input.embedding.as_ref().filter(|v| !v.is_empty()) {
                    struct ClusterRow {
                        id: i64,
                        centroid: Option<Vec<f32>>,
                        hit_count: i64,
                        distinct_days: i64,
                        last_seen: String,
                        best_snapshot_path: String,
                        best_quality_score: f64,
                        hit_snapshots_json: String,
                        status: String,
                        last_hit_at: Option<i64>,
                        last_hit_camera_id: Option<i64>,
                    }
                    self.ensure_cluster_index_loaded_tx(&tx)?;
                    let thresh_cluster = settings["threshold_clustering"].as_f64().unwrap_or(0.60);
                    let margin_min = settings["match_margin_min"].as_f64().unwrap_or(0.09);
                    let match_res = {
                        let idx = self
                            .cluster_index
                            .read()
                            .unwrap_or_else(|e| e.into_inner());
                        idx.find_best_match(emb, thresh_cluster, margin_min)
                    };

                    let matched_row = if let Some(matched_id) = match_res.best_id {
                        let row_opt = tx
                            .query_row(
                                "SELECT id, centroid, hit_count, distinct_days, last_seen,
                                        best_snapshot_path, best_quality_score, hit_snapshots_json, status,
                                        last_hit_at, last_hit_camera_id
                                 FROM anonymous_clusters WHERE id = ?1",
                                params![matched_id],
                                |r| {
                                    let blob: Option<Vec<u8>> = r.get(1)?;
                                    Ok(ClusterRow {
                                        id: r.get(0)?,
                                        centroid: blob.and_then(|b| decode_embedding_blob(&b)),
                                        hit_count: r.get(2)?,
                                        distinct_days: r.get(3)?,
                                        last_seen: r.get(4)?,
                                        best_snapshot_path: r.get(5)?,
                                        best_quality_score: r.get(6)?,
                                        hit_snapshots_json: r.get(7)?,
                                        status: r.get(8)?,
                                        last_hit_at: r.get(9)?,
                                        last_hit_camera_id: r.get(10)?,
                                    })
                                },
                            )
                            .optional()?;
                        if row_opt.is_none() {
                            self.remove_cluster_from_index(matched_id);
                        }
                        row_opt
                    } else {
                        None
                    };

                    if let Some(cl) = matched_row {
                        let dedup_window_sec: i64 = 5;
                        let last_at = cl.last_hit_at.unwrap_or(0);
                        let last_cam = cl.last_hit_camera_id.unwrap_or(-1);
                        let now_ts = Utc::now().timestamp();
                        let skip_hit = last_cam == cam.id && (now_ts - last_at) < dedup_window_sec;

                        if skip_hit {
                            if let Some(sp) = effective_snapshot_rel.as_deref() {
                                trash_after_commit.push(sp.to_string());
                            }
                            tx.execute(
                                "UPDATE anonymous_clusters SET last_seen = ?1 WHERE id = ?2",
                                params![now.date_time_str, cl.id],
                            )?;
                            tracing::debug!(
                                "Cluster #{}: dedup event dari kamera {} dalam {}s, hit_count tetap {}",
                                cl.id,
                                cam.id,
                                dedup_window_sec,
                                cl.hit_count
                            );
                            cluster_id = Some(cl.id);
                            hit_count_for_ws = cl.hit_count;
                            promoted_ready_for_ws = false;
                            mutated = true;
                        } else {
                            let new_hits = cl.hit_count + 1;
                            let new_days = if cl.last_seen.starts_with(&now.date_str) {
                                cl.distinct_days
                            } else {
                                cl.distinct_days + 1
                            };
                            let new_centroid = blend_face_embeddings(
                                cl.centroid.as_deref(),
                                emb,
                                cl.best_quality_score,
                                input.quality_score,
                            );
                            let (new_best_q, new_best_snap, new_best_emb_opt) =
                                if input.quality_score > cl.best_quality_score {
                                    (
                                        input.quality_score,
                                        effective_snapshot_rel
                                            .clone()
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or_else(|| cl.best_snapshot_path.clone()),
                                        Some(emb.as_slice()),
                                    )
                                } else {
                                    (cl.best_quality_score, cl.best_snapshot_path.clone(), None)
                                };

                            let mut hits = serde_json::from_str::<Vec<Value>>(&cl.hit_snapshots_json)
                                .unwrap_or_default();
                            if let Some(snap_path) =
                                effective_snapshot_rel.as_deref().filter(|s| !s.is_empty())
                            {
                                hits.retain(|item| {
                                    item.get("snapshot_path").and_then(Value::as_str) != Some(snap_path)
                                });
                                hits.insert(
                                    0,
                                    json!({
                                        "snapshot_path": snap_path,
                                        "quality_score": input.quality_score,
                                        "similarity": (match_res.best_similarity.max(0.0) * 10_000.0).round() / 10_000.0,
                                        "camera_id": cam.id,
                                        "detected_at": now.date_time_str,
                                        "embedding": round_embedding_for_json(emb),
                                    }),
                                );
                                if hits.len() > CLUSTER_MAX_HITS {
                                    hits.sort_by(|a, b| {
                                        let ap = a.get("snapshot_path").and_then(Value::as_str)
                                            == Some(new_best_snap.as_str());
                                        let bp = b.get("snapshot_path").and_then(Value::as_str)
                                            == Some(new_best_snap.as_str());
                                        if ap && !bp {
                                            return std::cmp::Ordering::Less;
                                        }
                                        if !ap && bp {
                                            return std::cmp::Ordering::Greater;
                                        }
                                        let aq = a.get("quality_score").and_then(Value::as_f64).unwrap_or(0.0);
                                        let bq = b.get("quality_score").and_then(Value::as_f64).unwrap_or(0.0);
                                        bq.partial_cmp(&aq).unwrap_or(std::cmp::Ordering::Equal)
                                    });
                                    for dropped in hits.drain(CLUSTER_MAX_HITS..) {
                                        if let Some(dp) =
                                            dropped.get("snapshot_path").and_then(Value::as_str)
                                        {
                                            if dp != new_best_snap {
                                                trash_after_commit.push(dp.to_string());
                                            }
                                        }
                                    }
                                }
                            }

                            let ready_hits = settings["cluster_ready_hits"].as_i64().unwrap_or(5);
                            let ready_days = settings["cluster_ready_days"].as_i64().unwrap_or(2);
                            let promoted = cl.status == "PENDING"
                                && !new_best_snap.is_empty()
                                && new_hits >= ready_hits
                                && new_days >= ready_days;
                            let new_status = if promoted { "READY" } else { cl.status.as_str() };

                            let centroid_blob = encode_embedding_blob(&new_centroid);
                            if let Some(best_e) = new_best_emb_opt {
                                let best_blob = encode_embedding_blob(best_e);
                                tx.execute(
                                    "UPDATE anonymous_clusters
                                     SET centroid = ?1, hit_count = ?2, distinct_days = ?3,
                                         last_seen = ?4, last_camera_id = ?5,
                                         best_snapshot_path = ?6, best_quality_score = ?7,
                                         best_embedding = ?8, hit_snapshots_json = ?9, status = ?10,
                                         last_hit_at = ?11, last_hit_camera_id = ?12
                                     WHERE id = ?13",
                                    params![
                                        centroid_blob,
                                        new_hits,
                                        new_days,
                                        now.date_time_str,
                                        cam.id,
                                        new_best_snap,
                                        new_best_q,
                                        best_blob,
                                        serde_json::to_string(&hits).unwrap_or_else(|_| "[]".into()),
                                        new_status,
                                        now_ts,
                                        cam.id,
                                        cl.id
                                    ],
                                )?;
                            } else {
                                tx.execute(
                                    "UPDATE anonymous_clusters
                                     SET centroid = ?1, hit_count = ?2, distinct_days = ?3,
                                         last_seen = ?4, last_camera_id = ?5,
                                         best_snapshot_path = ?6, best_quality_score = ?7,
                                         hit_snapshots_json = ?8, status = ?9,
                                         last_hit_at = ?10, last_hit_camera_id = ?11
                                     WHERE id = ?12",
                                    params![
                                        centroid_blob,
                                        new_hits,
                                        new_days,
                                        now.date_time_str,
                                        cam.id,
                                        new_best_snap,
                                        new_best_q,
                                        serde_json::to_string(&hits).unwrap_or_else(|_| "[]".into()),
                                        new_status,
                                        now_ts,
                                        cam.id,
                                        cl.id
                                    ],
                                )?;
                            }

                            if promoted {
                                let nid: i64 = tx.query_row(
                                    "SELECT COALESCE(MAX(id), 0) + 1 FROM notifications",
                                    [],
                                    |r| r.get(0),
                                )?;
                                tx.execute(
                                    "INSERT INTO notifications (
                                        id, user_id, role_target, type, title, message, is_read, created_at
                                     ) VALUES (?1, NULL, 'BK', 'CLUSTER_READY', ?2, ?3, 0, ?4)",
                                    params![
                                        nid,
                                        format!("Wajah Anonim #{} Siap Dinamai", cl.id),
                                        format!(
                                            "Wajah anonim sudah terdeteksi {}x di kamera sekolah (skor {}%). Mohon diberi nama oleh Guru BK.",
                                            new_hits,
                                            (new_best_q * 100.0).round() as i64
                                        ),
                                        now.date_time_str
                                    ],
                                )?;
                            }

                            cluster_id = Some(cl.id);
                            hit_count_for_ws = new_hits;
                            promoted_ready_for_ws = promoted;
                            pending_cache_upsert = Some((cl.id, new_centroid));
                            mutated = true;
                        }
                    } else {
                        let new_cid: i64 = tx.query_row(
                            "SELECT COALESCE(MAX(id), 0) + 1 FROM anonymous_clusters",
                            [],
                            |r| r.get(0),
                        )?;
                        let now_ts = Utc::now().timestamp();
                        let init_snap = effective_snapshot_rel
                            .clone()
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| {
                                "/src/assets/images/student_portrait_four_1794810215936.jpg"
                                    .to_string()
                            });
                        let emb_blob = encode_embedding_blob(emb);
                        let hits_json = serde_json::to_string(&vec![json!({
                            "snapshot_path": init_snap,
                            "quality_score": input.quality_score,
                            "similarity": 1,
                            "camera_id": cam.id,
                            "detected_at": now.date_time_str,
                            "embedding": round_embedding_for_json(emb),
                        })])
                        .unwrap_or_else(|_| "[]".into());
                        tx.execute(
                            "INSERT INTO anonymous_clusters (
                                id, centroid, hit_count, distinct_days, first_seen, last_seen,
                                best_snapshot_path, best_quality_score, best_embedding,
                                hit_snapshots_json, status, named_student_id, last_camera_id,
                                last_hit_at, last_hit_camera_id
                             ) VALUES (?1, ?2, 1, 1, ?3, ?3, ?4, ?5, ?6, ?7, 'PENDING', NULL, ?8, ?9, ?8)",
                            params![
                                new_cid,
                                emb_blob,
                                now.date_time_str,
                                init_snap,
                                input.quality_score,
                                emb_blob,
                                hits_json,
                                cam.id,
                                now_ts
                            ],
                        )?;
                        cluster_id = Some(new_cid);
                        hit_count_for_ws = 1;
                        pending_cache_upsert = Some((new_cid, emb.to_vec()));
                        mutated = true;
                    }
                } else {
                    cluster_id = None;
                }

                tx.commit()?;
                let mut ws_events = Vec::new();
                if promoted_ready_for_ws {
                    if let Some(cid) = cluster_id {
                        ws_events.push(json!({
                            "event": "anonymous_cluster_ready",
                            "cluster_id": cid,
                            "camera_id": cam.id,
                        }));
                    }
                }
                ws_events.push(json!({
                    "event": "face_detected",
                    "camera_id": cam.id,
                    "gate_id": cam.gate_id,
                    "anonymous": true,
                    "cluster_id": cluster_id,
                    "hit_count": hit_count_for_ws,
                    "confidence": input.confidence,
                    "snapshot_path": effective_snapshot_rel,
                    "message": format!(
                        "Wajah anonim #{} terdeteksi ({}/{} hit).",
                        cluster_id.map(|c| c.to_string()).unwrap_or_default(),
                        hit_count_for_ws,
                        ready_hits_setting
                    ),
                    "timestamp": now.time_str,
                }));
                FaceEventOutcome {
                    http_body: json!({
                        "ok": true,
                        "anonymous": true,
                        "cluster_id": cluster_id
                    }),
                    ws_events,
                    panggil_meta: None,
                }
            } else {
                // 2. Recognized Student Event
                let sid = input.student_id.unwrap();
                let Some(student) = read_student_by_id_tx(&tx, sid)? else {
                    trash_snapshot_if_local(data_dir, input.snapshot_rel_path.as_deref());
                    return Err(DbOpError::NotFound("Siswa tidak ditemukan.".to_string()));
                };

            let kelas_info: Option<(i64, i64, String)> = tx
                .query_row(
                    "SELECT id, jurusan_id, nama FROM kelas WHERE id = ?1",
                    params![student.kelas_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let kelas_jur = kelas_info.as_ref().map(|(id, jid, _)| (*id, *jid));
            let kelas_nama = kelas_info
                .map(|(_, _, n)| n)
                .unwrap_or_else(|| "-".to_string());
            let schedules = read_schedules_tx(&tx)?;
            let kelas_overrides = read_kelas_overrides_tx(&tx)?;
            let exceptions = read_schedule_exceptions_tx(&tx)?;

            let sched = resolve_schedule_for_student(
                &student.status,
                kelas_jur,
                &now.date_str,
                now.day_iso,
                &schedules,
                &kelas_overrides,
                &exceptions,
            );

            let existing_daily = tx
                .query_row(
                    "SELECT id, student_id, tanggal, jam_masuk, jam_keluar, status, manual_override_by
                     FROM daily_attendance WHERE student_id = ?1 AND tanggal = ?2",
                    params![student.id, now.date_str],
                    |r| {
                        Ok(DailyAttendanceSnapshot {
                            id: r.get(0)?,
                            student_id: r.get(1)?,
                            tanggal: r.get(2)?,
                            jam_masuk: r.get(3)?,
                            jam_keluar: r.get(4)?,
                            status: r.get(5)?,
                            manual_override_by: r.get(6)?,
                        })
                    },
                )
                .optional()?;

            let recent_logs: Vec<RecentAttendanceLog> = {
                let mut stmt = tx.prepare(
                    "SELECT student_id, timestamp, tipe
                     FROM attendance_logs
                     WHERE student_id = ?1
                     ORDER BY timestamp DESC, id DESC LIMIT 50",
                )?;
                let collected = stmt
                    .query_map(params![student.id], |r| {
                        Ok(RecentAttendanceLog {
                            student_id: r.get(0)?,
                            timestamp: r.get(1)?,
                            tipe: r.get(2)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                collected
            };

            let eval = evaluate_attendance_recognition(
                student.id,
                &gate_tipe,
                &now.time_str,
                &now.date_str,
                sched.as_ref(),
                existing_daily.as_ref(),
                &recent_logs,
                now_epoch_ms(),
            );

            if !eval.deduplicated {
                let next_log_id: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(id), 0) + 1 FROM attendance_logs",
                    [],
                    |r| r.get(0),
                )?;
                let saved_snap = if eval.log_type != "OBSERVASI" {
                    effective_snapshot_rel.as_deref()
                } else {
                    None
                };
                tx.execute(
                    "INSERT INTO attendance_logs (
                        id, student_id, gate_id, camera_id, timestamp, tipe, status,
                        is_manual_override, similarity_score, snapshot_path
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9)",
                    params![
                        next_log_id,
                        student.id,
                        cam.gate_id,
                        cam.id,
                        format!("{}T{}", now.date_str, now.time_str),
                        eval.log_type,
                        eval.log_status,
                        if input.similarity > 0.0 {
                            Some(input.similarity)
                        } else {
                            None
                        },
                        saved_snap
                    ],
                )?;

                if let Some(patch) = &eval.update_daily {
                    if let Some(ex) = &existing_daily {
                        let new_m = patch.jam_masuk.as_ref().or(ex.jam_masuk.as_ref());
                        let new_k = patch.jam_keluar.as_ref().or(ex.jam_keluar.as_ref());
                        let new_s = patch.status.as_deref().unwrap_or(ex.status.as_str());
                        tx.execute(
                            "UPDATE daily_attendance SET jam_masuk = ?1, jam_keluar = ?2, status = ?3 WHERE id = ?4",
                            params![new_m, new_k, new_s, ex.id],
                        )?;
                    } else {
                        let next_daily_id: i64 = tx.query_row(
                            "SELECT COALESCE(MAX(id), 0) + 1 FROM daily_attendance",
                            [],
                            |r| r.get(0),
                        )?;
                        tx.execute(
                            "INSERT INTO daily_attendance (
                                id, student_id, tanggal, jam_masuk, jam_keluar, status,
                                manual_override_by, manual_override_at, catatan
                             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL)",
                            params![
                                next_daily_id,
                                student.id,
                                now.date_str,
                                patch.jam_masuk,
                                patch.jam_keluar,
                                patch.status.as_deref().unwrap_or("HADIR")
                            ],
                        )?;
                    }
                }
                mutated = true;
            }

            // Continuous face maintenance (only when snapshot gate passed!)
            let mut embedding_updated = false;
            let mut kept_for_maintenance = false;
            if passed_snapshot_gate {
                if let Some(emb) = input.embedding.as_ref().filter(|v| !v.is_empty()) {
                    let target = settings["face_maintenance_target"].as_f64().unwrap_or(0.70);
                    let prev_q = student.embedding_quality_score;
                    let quality_improved = input.quality_score > prev_q;
                    let still_training = prev_q < target && input.quality_score >= 0.65;
                    if quality_improved || still_training {
                        let blended = blend_face_embeddings(
                            student.embedding.as_deref(),
                            emb,
                            prev_q,
                            input.quality_score,
                        );
                        let emb_blob = encode_embedding_blob(&blended);
                        let final_q = if quality_improved {
                            input.quality_score
                        } else {
                            prev_q
                        };
                        tx.execute(
                            "UPDATE students SET embedding = ?1, embedding_quality_score = ?2, embedding_updated_at = ?3 WHERE id = ?4",
                            params![emb_blob, final_q, now.date_time_str, student.id],
                        )?;
                        embedding_updated = true;
                        mutated = true;

                        if quality_improved {
                            let snap = effective_snapshot_rel
                                .clone()
                                .or_else(|| student.foto_ref.clone())
                                .unwrap_or_else(|| {
                                    "/src/assets/images/student_portrait_one_1794810213963.jpg"
                                        .to_string()
                                });
                            let ver: i64 = tx.query_row(
                                "SELECT COUNT(*) + 1 FROM face_update_history WHERE student_id = ?1",
                                params![student.id],
                                |r| r.get(0),
                            )?;
                            let hid: i64 = tx.query_row(
                                "SELECT COALESCE(MAX(id), 0) + 1 FROM face_update_history",
                                [],
                                |r| r.get(0),
                            )?;
                            tx.execute(
                                "INSERT INTO face_update_history (
                                    id, student_id, version, embedding, quality_score, snapshot_path,
                                    created_at, approved_by, approved_at, is_canonical
                                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, 0)",
                                params![
                                    hid,
                                    student.id,
                                    ver,
                                    emb_blob,
                                    input.quality_score,
                                    snap,
                                    now.date_time_str
                                ],
                            )?;
                            kept_for_maintenance = true;
                        }
                    }
                }
            }

            if (eval.deduplicated || eval.log_type == "OBSERVASI") && !kept_for_maintenance {
                if let Some(sp) = effective_snapshot_rel.as_deref() {
                    if student.foto_ref.as_deref() != Some(sp) {
                        trash_after_commit.push(sp.to_string());
                    }
                }
            }

                tx.commit()?;
                let mut ws_events = Vec::new();
                if !eval.deduplicated {
                    ws_events.push(json!({
                        "event": "attendance_updated",
                        "camera_id": cam.id,
                        "student_id": student.id,
                        "tipe": eval.log_type,
                        "status": eval.log_status,
                        "timestamp": now.time_str,
                    }));
                }
                let nickname_out = if student.nickname.trim().is_empty() {
                    student.nama.clone()
                } else {
                    student.nickname.clone()
                };
                FaceEventOutcome {
                    http_body: json!({
                        "ok": true,
                        "deduplicated": eval.deduplicated,
                        "embeddingUpdated": embedding_updated
                    }),
                    ws_events,
                    panggil_meta: Some(RecognizedWsMeta {
                        camera_id: cam.id,
                        gate_id: cam.gate_id,
                        student_id: student.id,
                        nama: student.nama,
                        nickname: nickname_out,
                        nisn: student.nisn,
                        kelas: kelas_nama,
                        tipe: eval.log_type,
                        status: eval.log_status,
                        confidence: input.confidence,
                        similarity: input.similarity,
                        foto_ref: student.foto_ref.clone(),
                        snapshot_path: effective_snapshot_rel.clone(),
                        timestamp: now.time_str.clone(),
                    }),
                }
            }
        };

        for stale in trash_after_commit {
            trash_snapshot_if_local(data_dir, Some(&stale));
        }
        if let Some((cid, centroid)) = pending_cache_upsert {
            self.upsert_cluster_in_index(cid, &centroid);
        }
        if mutated {
            self.bump_version();
        }
        Ok(out)
    }

    // =========================================================================
    // WORKER STATUS & STORAGE BREAKDOWN
    // =========================================================================

    pub fn build_storage_breakdown(
        &self,
        data_dir: &Path,
        sqlite_file: &Path,
    ) -> anyhow::Result<StorageBreakdown> {
        let (rows, db_logs_bytes, log_limit_bytes, log_overwrite_on_full) = {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let count = |tbl: &str| -> i64 {
                conn.query_row(&format!("SELECT COUNT(*) FROM {tbl}"), [], |r| r.get(0))
                    .unwrap_or(0)
            };
            let rows = StorageRowCounts {
                attendance_logs: count("attendance_logs"),
                wa_queue: count("wa_queue"),
                notifications: count("notifications"),
                guest_access_logs: count("guest_access_logs"),
                auth_sessions: count("auth_sessions"),
                face_rejection_logs: count("face_rejection_logs"),
                detection_stats: count("detection_stats"),
            };
            let db_logs_bytes = compute_sqlite_logs_bytes_tx(&conn, &rows);
            let settings = load_settings_tx(&conn).unwrap_or_else(|_| json!({}));
            let log_max_mb = settings["log_max_mb"].as_i64();
            let log_limit_bytes = crate::system::resolve_log_quota_bytes(log_max_mb);
            let log_overwrite_on_full = settings["log_overwrite_on_full"].as_bool().unwrap_or(true);
            (rows, db_logs_bytes, log_limit_bytes, log_overwrite_on_full)
        };
        let breakdown = compute_storage_files_breakdown(
            data_dir,
            sqlite_file,
            rows,
            db_logs_bytes,
            log_limit_bytes,
            log_overwrite_on_full,
        );
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let _ = set_diagnostic_log_paused_tx(&conn, breakdown.log_paused_full);
        }
        Ok(breakdown)
    }

    pub fn get_worker_status_json(
        &self,
        data_dir: &Path,
        sqlite_file: &Path,
        runtime: &FaceRuntimeInner,
        now_str: &str,
        include_storage_and_stats: bool,
    ) -> anyhow::Result<Value> {
        let (cameras, settings, indexed_students, det_stats) = {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let cams = read_cameras_conn(&conn)?;
            let settings = load_settings_tx(&conn)?;
            let indexed: i64 = conn.query_row(
                "SELECT COUNT(*) FROM students WHERE status != 'LULUS' AND embedding IS NOT NULL AND length(embedding) > 0",
                [],
                |r| r.get(0),
            )?;
            let stats = if include_storage_and_stats {
                drop(conn);
                self.get_detection_stats_summary(&cams).unwrap_or_default()
            } else {
                Vec::new()
            };
            (cams, settings, indexed, stats)
        };

        let engine = if runtime.python_active {
            "MEDIAPIPE_ARCFACE_RUST"
        } else {
            "IDLE"
        };
        let capture_max_width =
            normalize_capture_max_width(settings["capture_max_width"].as_f64().unwrap_or(0.0));
        let capture_jpeg_quality =
            normalize_capture_jpeg_quality(settings["capture_jpeg_quality"].as_f64().unwrap_or(92.0));

        let worker_cams: Vec<WorkerCameraStat> = cameras
            .iter()
            .map(|cam| {
                let tel = runtime.camera_telemetry.get(&cam.id);
                let is_real_rtsp =
                    !cam.rtsp_url.is_empty() && !cam.rtsp_url.starts_with("dummy://");
                let connected = cam.aktif
                    && runtime.python_active
                    && tel.is_some_and(|t| t.connected);
                let last_error = if let Some(t) = tel {
                    t.last_error.clone()
                } else if runtime.python_active && cam.aktif && is_real_rtsp {
                    runtime
                        .backend_error
                        .clone()
                        .or_else(|| cam.last_error.clone())
                        .or_else(|| Some("Menunggu sinkronisasi worker RTSP...".to_string()))
                } else {
                    cam.last_error.clone()
                };

                WorkerCameraStat {
                    camera_id: cam.id,
                    nama_kamera: cam.nama_kamera.clone(),
                    aktif: cam.aktif,
                    connected,
                    fps: tel.map(|t| t.fps).unwrap_or(0.0),
                    target_fps: tel.and_then(|t| t.target_fps).unwrap_or(cam.fps as f64),
                    frames_decoded: tel.map(|t| t.frames_decoded).unwrap_or(0),
                    raw_faces_seen: tel.map(|t| t.raw_faces_seen).unwrap_or(0),
                    dropped_filter: tel.map(|t| t.dropped_filter).unwrap_or(0),
                    faces_detected_total: tel.map(|t| t.faces_detected_total).unwrap_or(0),
                    matched_dispatched: tel.map(|t| t.matched_dispatched).unwrap_or(0),
                    anonymous_dispatched: tel.map(|t| t.anonymous_dispatched).unwrap_or(0),
                    watchdog_restarts: tel.map(|t| t.watchdog_restarts).unwrap_or(0),
                    last_frame_at: tel.and_then(|t| t.last_frame_at.clone()),
                    last_face_at: tel.and_then(|t| t.last_face_at.clone()),
                    last_detect_at: tel
                        .and_then(|t| t.last_detect_at.clone().or_else(|| t.last_face_at.clone())),
                    last_error,
                }
            })
            .collect();

        let active_workers = worker_cams.iter().filter(|c| c.connected).count();
        let node_env = std::env::var("NODE_ENV").unwrap_or_else(|_| "production".to_string());

        let mut obj = serde_json::Map::new();
        obj.insert("app_version".into(), json!(APP_VERSION));
        obj.insert("engine".into(), json!(engine));
        obj.insert("detector_name".into(), json!(runtime.detector_name));
        obj.insert("detector_runtime".into(), json!(runtime.detector_runtime));
        obj.insert("node_env".into(), json!(node_env));
        obj.insert("timezone".into(), json!("Asia/Jakarta"));
        obj.insert("server_time_wib".into(), json!(now_str));
        obj.insert(
            "production_mode".into(),
            json!(settings["production_mode"].as_bool().unwrap_or(true)),
        );
        obj.insert(
            "model_loaded".into(),
            json!(runtime.python_active && runtime.python_model_loaded),
        );
        obj.insert("expected_embedding_dims".into(), json!(512));
        obj.insert("capture_max_width".into(), json!(capture_max_width));
        obj.insert("capture_jpeg_quality".into(), json!(capture_jpeg_quality));
        obj.insert("active_workers".into(), json!(active_workers));
        obj.insert("indexed_students".into(), json!(indexed_students));
        obj.insert("face_backend_url".into(), json!(runtime.backend_url));
        obj.insert("face_backend_error".into(), json!(runtime.backend_error));
        obj.insert("cameras".into(), json!(worker_cams));

        if include_storage_and_stats {
            let breakdown = self.build_storage_breakdown(data_dir, sqlite_file)?;
            let auto_update = matches!(
                std::env::var("AUTO_UPDATE_ENABLED").ok().as_deref(),
                Some("1") | Some("true")
            );
            obj.insert("storage_breakdown".into(), json!(breakdown));
            obj.insert("detection_stats".into(), json!(det_stats));
            obj.insert(
                "automation".into(),
                json!({
                    "daily_scheduler_active": true,
                    "wa_worker_active": settings["wa_auto_dispatch_enabled"].as_bool().unwrap_or(true),
                    "auto_backup_enabled": settings["auto_backup_enabled"].as_bool().unwrap_or(true),
                    "auto_update_enabled": auto_update,
                    "python_gallery_synced": runtime.python_gallery_synced,
                }),
            );
        }

        Ok(Value::Object(obj))
    }

    pub fn count_enrolled_and_active_cameras(&self) -> anyhow::Result<(usize, usize)> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let enrolled: i64 = conn.query_row(
            "SELECT COUNT(*) FROM students WHERE status != 'LULUS' AND embedding IS NOT NULL AND length(embedding) > 0",
            [],
            |r| r.get(0),
        )?;
        let active_rtsp: i64 = conn.query_row(
            "SELECT COUNT(*) FROM cameras WHERE aktif = 1 AND length(rtsp_url) > 0 AND rtsp_url NOT LIKE 'dummy://%'",
            [],
            |r| r.get(0),
        )?;
        Ok((enrolled.max(0) as usize, active_rtsp.max(0) as usize))
    }

    pub fn summarize_embedding_dimensions(&self) -> anyhow::Result<Value> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut counts: HashMap<usize, usize> = HashMap::new();
        let mut stmt = conn.prepare(
            "SELECT embedding FROM students WHERE embedding IS NOT NULL AND length(embedding) >= 4",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let blob = row?;
            let dim = blob.len() / 4;
            if dim > 0 {
                *counts.entry(dim).or_insert(0) += 1;
            }
        }
        let mut map = serde_json::Map::new();
        for (dim, c) in counts {
            map.insert(dim.to_string(), json!(c));
        }
        Ok(Value::Object(map))
    }

    // =========================================================================
    // FACE REJECTION LOGS (FIFO CAP 1000)
    // =========================================================================

    pub fn insert_face_rejection_logs(
        &self,
        entries: &[FaceRejectionLogInput],
        fallback_now: &str,
    ) -> Result<usize, DbOpError> {
        if entries.is_empty() {
            return Ok(0);
        }
        let inserted = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            if is_diagnostic_log_paused_tx(&conn) {
                return Ok(0);
            }
            let tx = conn.transaction()?;
            let n = insert_face_rejection_logs_tx(&tx, entries, fallback_now)?;
            tx.commit()?;
            n
        };
        Ok(inserted)
    }

    pub fn query_face_rejection_logs(
        &self,
        stage_filter: Option<&str>,
        reason_filter: Option<&str>,
        camera_filter: Option<i64>,
        search_q: Option<&str>,
        limit: i64,
    ) -> Result<Value, DbOpError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let cameras = read_cameras_conn(&conn)?;
        let safe_limit = limit.clamp(1, FACE_REJECTION_LOG_CAP) as usize;

        let mut stmt = conn.prepare(
            "SELECT id, created_at, camera_id, camera_name, stage, pass_mode,
                    reason_code, reason_label, measured_value, threshold_value,
                    operator, unit, metrics_json, detail_text
             FROM face_rejection_logs
             ORDER BY id DESC
             LIMIT ?1",
        )?;
        let all_rows = stmt
            .query_map(params![FACE_REJECTION_LOG_CAP], |r| {
                let metrics_raw: String = r.get(12)?;
                let metrics = serde_json::from_str::<Value>(&metrics_raw).unwrap_or_else(|_| json!({}));
                Ok(FaceRejectionLogRow {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    camera_id: r.get(2)?,
                    camera_name: r.get(3)?,
                    stage: r.get(4)?,
                    pass_mode: r.get(5)?,
                    reason_code: r.get(6)?,
                    reason_label: r.get(7)?,
                    measured_value: r.get(8)?,
                    threshold_value: r.get(9)?,
                    operator: r.get(10)?,
                    unit: r.get(11)?,
                    metrics,
                    detail_text: r.get(13)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let total_stored = all_rows.len();

        #[derive(Default)]
        struct ReasonAcc {
            reason_code: String,
            reason_label: String,
            stage: String,
            count: usize,
            sum_measured: f64,
            sum_threshold: f64,
            unit: String,
        }

        let mut stage_counts: HashMap<&'static str, usize> = HashMap::from([
            ("DETECTION", 0),
            ("SNAPSHOT_GATE", 0),
            ("MATCHING", 0),
            ("VOTING", 0),
        ]);
        let mut reason_map: HashMap<String, ReasonAcc> = HashMap::new();

        for row in &all_rows {
            if let Some(c) = stage_counts.get_mut(row.stage.as_str()) {
                *c += 1;
            }
            let entry = reason_map
                .entry(row.reason_code.clone())
                .or_insert_with(|| ReasonAcc {
                    reason_code: row.reason_code.clone(),
                    reason_label: row.reason_label.clone(),
                    stage: row.stage.clone(),
                    count: 0,
                    sum_measured: 0.0,
                    sum_threshold: 0.0,
                    unit: row.unit.clone(),
                });
            entry.count += 1;
            if row.measured_value.is_finite() {
                entry.sum_measured += row.measured_value;
            }
            if row.threshold_value.is_finite() {
                entry.sum_threshold += row.threshold_value;
            }
        }

        let summary_by_stage: Vec<Value> = ["DETECTION", "SNAPSHOT_GATE", "MATCHING", "VOTING"]
            .into_iter()
            .map(|st| {
                let count = *stage_counts.get(st).unwrap_or(&0);
                let ratio = if total_stored > 0 {
                    count as f64 / total_stored as f64
                } else {
                    0.0
                };
                json!({
                    "stage": st,
                    "count": count,
                    "ratio": ratio,
                })
            })
            .collect();

        let mut reason_list: Vec<ReasonAcc> = reason_map.into_values().collect();
        reason_list.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.reason_code.cmp(&b.reason_code))
        });

        let summary_by_reason: Vec<Value> = reason_list
            .into_iter()
            .map(|r| {
                let ratio = if total_stored > 0 {
                    r.count as f64 / total_stored as f64
                } else {
                    0.0
                };
                let avg_measured = if r.count > 0 {
                    r.sum_measured / r.count as f64
                } else {
                    0.0
                };
                let avg_threshold = if r.count > 0 {
                    r.sum_threshold / r.count as f64
                } else {
                    0.0
                };
                json!({
                    "reason_code": r.reason_code,
                    "reason_label": r.reason_label,
                    "stage": r.stage,
                    "count": r.count,
                    "ratio": ratio,
                    "avg_measured": avg_measured,
                    "avg_threshold": avg_threshold,
                    "unit": r.unit,
                })
            })
            .collect();

        let stage_norm = stage_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "ALL");
        let reason_norm = reason_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "ALL");
        let q_lower = search_q
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());

        let filtered_logs: Vec<FaceRejectionLogRow> = all_rows
            .into_iter()
            .filter(|row| {
                if let Some(st) = stage_norm {
                    if row.stage != st {
                        return false;
                    }
                }
                if let Some(rc) = reason_norm {
                    if row.reason_code != rc {
                        return false;
                    }
                }
                if let Some(cid) = camera_filter {
                    if row.camera_id != cid {
                        return false;
                    }
                }
                if let Some(ref q) = q_lower {
                    let hay = format!(
                        "{} {} {} {} {} {} {} {}",
                        row.created_at,
                        row.camera_name,
                        row.stage,
                        row.pass_mode,
                        row.reason_code,
                        row.reason_label,
                        row.detail_text,
                        row.metrics
                    )
                    .to_lowercase();
                    if !hay.contains(q) {
                        return false;
                    }
                }
                true
            })
            .take(safe_limit)
            .collect();

        let cam_items: Vec<Value> = cameras
            .into_iter()
            .map(|c| json!({ "id": c.id, "nama_kamera": c.nama_kamera }))
            .collect();

        Ok(json!({
            "ok": true,
            "cap": FACE_REJECTION_LOG_CAP,
            "total_stored": total_stored,
            "logs": filtered_logs,
            "summary_by_reason": summary_by_reason,
            "summary_by_stage": summary_by_stage,
            "cameras": cam_items,
        }))
    }

    pub fn clear_face_rejection_logs(&self) -> Result<usize, DbOpError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let deleted = conn.execute("DELETE FROM face_rejection_logs", [])?;
        Ok(deleted)
    }
}

fn normalize_rejection_stage(stage: &str) -> &'static str {
    match stage.trim().to_ascii_uppercase().as_str() {
        "DETECTION" => "DETECTION",
        "SNAPSHOT_GATE" => "SNAPSHOT_GATE",
        "MATCHING" => "MATCHING",
        "VOTING" => "VOTING",
        _ => "DETECTION",
    }
}

fn normalize_rejection_pass_mode(mode: &str) -> &'static str {
    match mode.trim().to_ascii_uppercase().as_str() {
        "FULL_FRAME_640" => "FULL_FRAME_640",
        "ROI_320" => "ROI_320",
        "STATIC_IMAGE" => "STATIC_IMAGE",
        "BACKEND" => "BACKEND",
        _ => "ROI_320",
    }
}

fn normalize_rejection_operator(op: &str) -> &'static str {
    match op.trim() {
        "<" => "<",
        ">" => ">",
        "!=" => "!=",
        _ => "<",
    }
}

pub(crate) fn is_diagnostic_log_paused_tx(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT value_json FROM app_state WHERE key = 'log_paused_full'",
        [],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .is_some_and(|v| v == "true")
}

pub(crate) fn set_diagnostic_log_paused_tx(conn: &Connection, paused: bool) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO app_state (key, value_json, updated_at) VALUES ('log_paused_full', ?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![if paused { "true" } else { "false" }, Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

pub(crate) fn compute_sqlite_logs_bytes_tx(conn: &Connection, rows: &StorageRowCounts) -> u64 {
    if let Ok(pg_bytes) = conn.query_row(
        "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat
         WHERE name IN (
            'attendance_logs','face_rejection_logs','detection_stats',
            'wa_queue','notifications','guest_access_logs','storage_events','auth_sessions'
         )",
        [],
        |r| r.get::<_, i64>(0),
    ) {
        if pg_bytes > 0 {
            return pg_bytes as u64;
        }
    }

    let est_att = (rows.attendance_logs.max(0) as u64).saturating_mul(220);
    let est_rej = (rows.face_rejection_logs.max(0) as u64).saturating_mul(380);
    let est_det = (rows.detection_stats.max(0) as u64).saturating_mul(140);
    let est_wa = (rows.wa_queue.max(0) as u64).saturating_mul(320);
    let est_notif = (rows.notifications.max(0) as u64).saturating_mul(220);
    let est_guest = (rows.guest_access_logs.max(0) as u64).saturating_mul(140);
    let est_sess = (rows.auth_sessions.max(0) as u64).saturating_mul(140);
    est_att
        .saturating_add(est_rej)
        .saturating_add(est_det)
        .saturating_add(est_wa)
        .saturating_add(est_notif)
        .saturating_add(est_guest)
        .saturating_add(est_sess)
}

pub(crate) fn insert_face_rejection_logs_tx(
    tx: &Connection,
    entries: &[FaceRejectionLogInput],
    fallback_now: &str,
) -> anyhow::Result<usize> {
    if entries.is_empty() {
        return Ok(0);
    }
    let mut cam_names: HashMap<i64, String> = HashMap::new();
    {
        let mut stmt = tx.prepare("SELECT id, nama_kamera FROM cameras")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (cid, name) = row?;
            cam_names.insert(cid, name);
        }
    }

    let mut inserted = 0usize;
    {
        let mut insert_stmt = tx.prepare(
            "INSERT INTO face_rejection_logs (
                created_at, camera_id, camera_name, stage, pass_mode,
                reason_code, reason_label, measured_value, threshold_value,
                operator, unit, metrics_json, detail_text
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        )?;

        for item in entries {
            let code = item.reason_code.trim();
            if code.is_empty() {
                continue;
            }
            let created_at = item
                .created_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback_now);
            let cam_name = item
                .camera_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if item.camera_id <= 0 {
                        "Upload / Foto Statis".to_string()
                    } else {
                        cam_names
                            .get(&item.camera_id)
                            .cloned()
                            .unwrap_or_else(|| format!("Kamera #{}", item.camera_id))
                    }
                });
            let measured = if item.measured_value.is_finite() {
                item.measured_value
            } else {
                0.0
            };
            let threshold = if item.threshold_value.is_finite() {
                item.threshold_value
            } else {
                0.0
            };
            let metrics_json = if item.metrics.is_object() {
                serde_json::to_string(&item.metrics).unwrap_or_else(|_| "{}".to_string())
            } else {
                "{}".to_string()
            };
            let label = if item.reason_label.trim().is_empty() {
                code
            } else {
                item.reason_label.trim()
            };

            insert_stmt.execute(params![
                created_at,
                item.camera_id.max(0),
                cam_name,
                normalize_rejection_stage(&item.stage),
                normalize_rejection_pass_mode(&item.pass_mode),
                code,
                label,
                measured,
                threshold,
                normalize_rejection_operator(&item.operator),
                item.unit.trim(),
                metrics_json,
                item.detail_text.trim(),
            ])?;
            inserted += 1;
        }
    }

    if inserted > 0 {
        tx.execute(
            "DELETE FROM face_rejection_logs
             WHERE id NOT IN (
               SELECT id FROM face_rejection_logs ORDER BY id DESC LIMIT ?1
             )",
            params![FACE_REJECTION_LOG_CAP],
        )?;
    }

    Ok(inserted)
}

pub(crate) fn read_cameras_conn(conn: &Connection) -> anyhow::Result<Vec<CameraRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, nama_kamera, gate_id, rtsp_url, resolusi, fps, aktif, status,
                last_error, last_online_at, min_face_size, max_face_size, capture_max_width
         FROM cameras ORDER BY id ASC",
    )?;
    let collected = stmt
        .query_map([], |r| {
            Ok(CameraRecord {
                id: r.get(0)?,
                nama_kamera: r.get(1)?,
                gate_id: r.get(2)?,
                rtsp_url: r.get(3)?,
                resolusi: r.get(4)?,
                fps: r.get(5)?,
                aktif: r.get::<_, i64>(6)? != 0,
                status: r.get(7)?,
                last_error: r.get(8)?,
                last_online_at: r.get(9)?,
                min_face_size: r.get(10)?,
                max_face_size: r.get(11)?,
                capture_max_width: r.get(12)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(collected)
}

pub(crate) fn read_gates_conn(conn: &Connection) -> anyhow::Result<Vec<GateRecord>> {
    let mut stmt =
        conn.prepare("SELECT id, nama_gerbang, lokasi, tipe FROM gates ORDER BY id ASC")?;
    let collected = stmt
        .query_map([], |r| {
            Ok(GateRecord {
                id: r.get(0)?,
                nama_gerbang: r.get(1)?,
                lokasi: r.get(2)?,
                tipe: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(collected)
}

fn read_camera_by_id_conn(conn: &Connection, id: i64) -> anyhow::Result<Option<CameraRecord>> {
    conn.query_row(
        "SELECT id, nama_kamera, gate_id, rtsp_url, resolusi, fps, aktif, status,
                last_error, last_online_at, min_face_size, max_face_size, capture_max_width
         FROM cameras WHERE id = ?1",
        params![id],
        |r| {
            Ok(CameraRecord {
                id: r.get(0)?,
                nama_kamera: r.get(1)?,
                gate_id: r.get(2)?,
                rtsp_url: r.get(3)?,
                resolusi: r.get(4)?,
                fps: r.get(5)?,
                aktif: r.get::<_, i64>(6)? != 0,
                status: r.get(7)?,
                last_error: r.get(8)?,
                last_online_at: r.get(9)?,
                min_face_size: r.get(10)?,
                max_face_size: r.get(11)?,
                capture_max_width: r.get(12)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_anonymous_cluster_event_dedup_within_5s() {
        let tmp = TempDir::new().unwrap();
        let db = DbPool::open(&tmp.path().join("absensi.sqlite")).unwrap();
        let now = JakartaNowParts::now();
        let cam = db
            .create_camera(
                "Cam Test",
                1,
                "rtsp://127.0.0.1/stream1",
                "1920x1080",
                5,
                true,
                None,
                None,
                None,
                &now.date_time_str,
            )
            .unwrap();

        let mut emb = vec![0.0_f32; 512];
        emb[0] = 1.0;

        for _ in 0..3 {
            let res = db
                .process_internal_face_event_with_ws(
                    tmp.path(),
                    FaceEventInput {
                        camera_id: cam.id,
                        student_id: None,
                        similarity: 0.0,
                        confidence: 0.90,
                        quality_score: 0.85,
                        embedding: Some(emb.clone()),
                        snapshot_rel_path: None,
                    },
                    &now,
                )
                .unwrap();
            assert_eq!(res.http_body["ok"], true);
            assert!(res.http_body["cluster_id"].as_i64().is_some());
        }

        let (hit_count, last_hit_at, last_hit_cam): (i64, Option<i64>, Option<i64>) = db
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT hit_count, last_hit_at, last_hit_camera_id FROM anonymous_clusters LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(Into::into)
            })
            .unwrap();
        assert_eq!(hit_count, 1);
        assert!(last_hit_at.is_some());
        assert_eq!(last_hit_cam, Some(cam.id));
    }

    #[test]
    fn test_anonymous_cluster_cache_index_lifecycle() {
        let tmp = TempDir::new().unwrap();
        let db = DbPool::open(&tmp.path().join("absensi.sqlite")).unwrap();
        let now = JakartaNowParts::now();
        let cam = db
            .create_camera(
                "Cam Cache",
                1,
                "rtsp://127.0.0.1/stream1",
                "1920x1080",
                5,
                true,
                None,
                None,
                None,
                &now.date_time_str,
            )
            .unwrap();

        assert_eq!(db.cluster_index_stats(), (false, 0));

        let mut emb1 = vec![0.0_f32; 512];
        emb1[0] = 1.0;
        let mut emb2 = vec![0.0_f32; 512];
        emb2[1] = 1.0;

        let r1 = db
            .process_internal_face_event_with_ws(
                tmp.path(),
                FaceEventInput {
                    camera_id: cam.id,
                    student_id: None,
                    similarity: 0.0,
                    confidence: 0.90,
                    quality_score: 0.85,
                    embedding: Some(emb1.clone()),
                    snapshot_rel_path: None,
                },
                &now,
            )
            .unwrap();
        let cid1 = r1.http_body["cluster_id"].as_i64().unwrap();
        assert_eq!(db.cluster_index_stats(), (true, 1));

        let r2 = db
            .process_internal_face_event_with_ws(
                tmp.path(),
                FaceEventInput {
                    camera_id: cam.id,
                    student_id: None,
                    similarity: 0.0,
                    confidence: 0.90,
                    quality_score: 0.85,
                    embedding: Some(emb2.clone()),
                    snapshot_rel_path: None,
                },
                &now,
            )
            .unwrap();
        let cid2 = r2.http_body["cluster_id"].as_i64().unwrap();
        assert_ne!(cid1, cid2);
        assert_eq!(db.cluster_index_stats(), (true, 2));

        // Deleting cluster #1 removes it cleanly from the cached index
        db.delete_cluster_and_snapshots(tmp.path(), cid1).unwrap();
        assert_eq!(db.cluster_index_stats(), (true, 1));

        // Re-sending emb1 must NOT match deleted cid1; creates fresh cid3
        let r3 = db
            .process_internal_face_event_with_ws(
                tmp.path(),
                FaceEventInput {
                    camera_id: cam.id,
                    student_id: None,
                    similarity: 0.0,
                    confidence: 0.90,
                    quality_score: 0.85,
                    embedding: Some(emb1.clone()),
                    snapshot_rel_path: None,
                },
                &now,
            )
            .unwrap();
        let cid3 = r3.http_body["cluster_id"].as_i64().unwrap();
        assert_ne!(cid3, cid1);
        assert_eq!(db.cluster_index_stats(), (true, 2));

        // Invalidating resets cache cleanly and rebuilds lazily on next event
        db.invalidate_cluster_index();
        assert_eq!(db.cluster_index_stats(), (false, 0));

        let r4 = db
            .process_internal_face_event_with_ws(
                tmp.path(),
                FaceEventInput {
                    camera_id: cam.id,
                    student_id: None,
                    similarity: 0.0,
                    confidence: 0.90,
                    quality_score: 0.85,
                    embedding: Some(emb2),
                    snapshot_rel_path: None,
                },
                &now,
            )
            .unwrap();
        assert_eq!(r4.http_body["cluster_id"].as_i64(), Some(cid2));
        assert_eq!(db.cluster_index_stats(), (true, 2));
    }

    #[test]
    fn test_face_rejection_logs_fifo_cap_1000_and_summary() {
        let tmp = TempDir::new().unwrap();
        let db = DbPool::open(&tmp.path().join("absensi.sqlite")).unwrap();
        let now = JakartaNowParts::now();
        let cam = db
            .create_camera(
                "Gerbang Utama",
                1,
                "rtsp://127.0.0.1/stream1",
                "1920x1080",
                5,
                true,
                None,
                None,
                None,
                &now.date_time_str,
            )
            .unwrap();

        let mut batch = Vec::with_capacity(1050);
        for i in 0..1050 {
            let is_match = i % 3 == 0;
            batch.push(FaceRejectionLogInput {
                created_at: Some(now.date_time_str.clone()),
                camera_id: cam.id,
                camera_name: None,
                stage: if is_match { "MATCHING" } else { "DETECTION" }.to_string(),
                pass_mode: "ROI_320".to_string(),
                reason_code: if is_match {
                    "match_below_threshold"
                } else {
                    "too_blurry"
                }
                .to_string(),
                reason_label: if is_match {
                    "Cosine di Bawah Threshold"
                } else {
                    "Blur Laplacian Terlalu Tinggi"
                }
                .to_string(),
                measured_value: if is_match { 0.52 } else { 62.0 },
                threshold_value: if is_match { 0.60 } else { 85.0 },
                operator: "<".to_string(),
                unit: if is_match { "cos" } else { "pts" }.to_string(),
                metrics: json!({ "seq": i }),
                detail_text: format!("seq={i}"),
            });
        }
        let inserted = db
            .insert_face_rejection_logs(&batch, &now.date_time_str)
            .unwrap();
        assert_eq!(inserted, 1050);

        let res = db
            .query_face_rejection_logs(None, None, None, None, FACE_REJECTION_LOG_CAP)
            .unwrap();
        assert_eq!(res["total_stored"].as_i64(), Some(1000));
        let logs = res["logs"].as_array().unwrap();
        assert_eq!(logs.len(), 1000);
        // Oldest 50 (seq 0..49) must be evicted; newest (seq 1049) must be first
        assert_eq!(logs[0]["metrics"]["seq"].as_i64(), Some(1049));
        assert_eq!(logs[999]["metrics"]["seq"].as_i64(), Some(50));
        assert_eq!(logs[0]["camera_name"].as_str(), Some("Gerbang Utama"));

        let reasons = res["summary_by_reason"].as_array().unwrap();
        assert_eq!(reasons.len(), 2);
        assert_eq!(reasons[0]["reason_code"].as_str(), Some("too_blurry"));

        let deleted = db.clear_face_rejection_logs().unwrap();
        assert_eq!(deleted, 1000);
    }
}
