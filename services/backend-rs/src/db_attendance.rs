use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};

use crate::{
    attendance::{
        blend_face_embeddings, calculate_attendance_percentage, compute_quality_score,
        compute_scheduled_wa_dispatch_time, deterministic_vec_from_seed,
        evaluate_attendance_recognition, passes_snapshot_quality_threshold,
        resolve_schedule_for_student, DailyAttendanceSnapshot, JakartaNowParts,
        KelasOverrideRecord, RecentAttendanceLog, ScheduleExceptionRecord, ScheduleRecord,
    },
    config::now_epoch_ms,
    db::{
        apply_env_settings_overrides, encode_embedding_blob, merge_and_normalize_settings,
        read_jurusans_conn, read_kelas_conn, read_student_by_id_tx, DbOpError, DbPool,
    },
    db_face::{insert_face_rejection_logs_tx, FaceRejectionLogInput},
};

#[derive(Debug, Clone, Serialize)]
pub struct HadirRosterItem {
    pub nama: String,
    pub kelas: String,
    pub jurusan: String,
    pub jam_masuk: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct HadirClassGroup {
    pub kelas: String,
    pub jurusan: String,
    pub total: usize,
    pub tepat_waktu: usize,
    pub terlambat: usize,
    pub items: Vec<HadirRosterItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HadirRosterPayload {
    pub tanggal: String,
    pub school_name: String,
    pub updated_at: String,
    pub total_hadir: usize,
    pub tepat_waktu: usize,
    pub terlambat: usize,
    pub kelas_options: Vec<String>,
    pub items: Vec<HadirRosterItem>,
    pub groups: Vec<HadirClassGroup>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailySchedulerResult {
    pub queued: usize,
    pub marked_alpa: usize,
    pub marked_no_checkout: usize,
}

#[derive(Debug)]
pub enum SimulateOutcome {
    Ignored {
        reason: String,
        quality_score: Option<f64>,
    },
    Anonymous {
        gate_id: i64,
        confidence: f64,
        quality_score: f64,
        cluster_id: Option<i64>,
        promoted_ready: bool,
        time_now: String,
    },
    Recognized {
        deduplicated: bool,
        log_type: String,
        log_status: String,
        confidence: f64,
        similarity: f64,
        quality_score: f64,
        embedding_updated: bool,
        maintenance_optimal: bool,
        student_id: i64,
        gate_id: i64,
        nama: String,
        nickname: String,
        nisn: String,
        kelas_nama: String,
        foto_ref: Option<String>,
        snapshot_path: Option<String>,
        time_now: String,
    },
}

impl DbPool {
    // =========================================================================
    // SCHEDULES, KELAS OVERRIDES & SCHEDULE EXCEPTIONS
    // =========================================================================

    pub fn create_schedule(
        &self,
        jurusan_id: Option<i64>,
        hari: i64,
        m1: &str,
        m2: &str,
        k1: &str,
        k2: &str,
        toleransi: i64,
    ) -> Result<ScheduleRecord, DbOpError> {
        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let next_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM schedules", [], |r| {
                    r.get(0)
                })?;
            tx.execute(
                "INSERT INTO schedules (id, jurusan_id, hari, jam_masuk_mulai, jam_masuk_selesai,
                                        jam_keluar_mulai, jam_keluar_selesai, toleransi_terlambat_menit)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![next_id, jurusan_id, hari, m1, m2, k1, k2, toleransi],
            )?;
            tx.commit()?;
            ScheduleRecord {
                id: next_id,
                jurusan_id,
                hari,
                jam_masuk_mulai: m1.to_string(),
                jam_masuk_selesai: m2.to_string(),
                jam_keluar_mulai: k1.to_string(),
                jam_keluar_selesai: k2.to_string(),
                toleransi_terlambat_menit: toleransi,
            }
        };
        self.bump_version();
        Ok(rec)
    }

    pub fn update_schedule(
        &self,
        id: i64,
        jurusan_id: Option<i64>,
        hari: Option<i64>,
        m1: &str,
        m2: &str,
        k1: &str,
        k2: &str,
        toleransi: Option<i64>,
    ) -> Result<ScheduleRecord, DbOpError> {
        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let existing: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT hari, toleransi_terlambat_menit FROM schedules WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((old_hari, old_tol)) = existing else {
                return Err(DbOpError::NotFound("Jadwal tidak ditemukan.".to_string()));
            };
            let new_hari = hari.unwrap_or(old_hari);
            let new_tol = toleransi.unwrap_or(old_tol).max(0);
            tx.execute(
                "UPDATE schedules
                 SET jurusan_id = ?1, hari = ?2, jam_masuk_mulai = ?3, jam_masuk_selesai = ?4,
                     jam_keluar_mulai = ?5, jam_keluar_selesai = ?6, toleransi_terlambat_menit = ?7
                 WHERE id = ?8",
                params![jurusan_id, new_hari, m1, m2, k1, k2, new_tol, id],
            )?;
            tx.commit()?;
            ScheduleRecord {
                id,
                jurusan_id,
                hari: new_hari,
                jam_masuk_mulai: m1.to_string(),
                jam_masuk_selesai: m2.to_string(),
                jam_keluar_mulai: k1.to_string(),
                jam_keluar_selesai: k2.to_string(),
                toleransi_terlambat_menit: new_tol,
            }
        };
        self.bump_version();
        Ok(rec)
    }

    pub fn delete_schedule(&self, id: i64) -> Result<(), DbOpError> {
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let affected = conn.execute("DELETE FROM schedules WHERE id = ?1", params![id])?;
            if affected == 0 {
                return Err(DbOpError::NotFound("Jadwal tidak ditemukan.".to_string()));
            }
        }
        self.bump_version();
        Ok(())
    }

    pub fn create_kelas_override(
        &self,
        kelas_id: i64,
        hari: i64,
        m1: &str,
        m2: &str,
        k1: &str,
        k2: &str,
        alasan: &str,
    ) -> Result<KelasOverrideRecord, DbOpError> {
        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let next_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) + 1 FROM kelas_overrides",
                [],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO kelas_overrides (id, kelas_id, hari, jam_masuk_mulai, jam_masuk_selesai,
                                              jam_keluar_mulai, jam_keluar_selesai, alasan)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![next_id, kelas_id, hari, m1, m2, k1, k2, alasan],
            )?;
            tx.commit()?;
            KelasOverrideRecord {
                id: next_id,
                kelas_id,
                hari,
                jam_masuk_mulai: m1.to_string(),
                jam_masuk_selesai: m2.to_string(),
                jam_keluar_mulai: k1.to_string(),
                jam_keluar_selesai: k2.to_string(),
                alasan: alasan.to_string(),
            }
        };
        self.bump_version();
        Ok(rec)
    }

    pub fn update_kelas_override(
        &self,
        id: i64,
        kelas_id: Option<i64>,
        hari: Option<i64>,
        m1: &str,
        m2: &str,
        k1: &str,
        k2: &str,
        alasan: Option<String>,
    ) -> Result<KelasOverrideRecord, DbOpError> {
        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let existing: Option<(i64, i64, String)> = tx
                .query_row(
                    "SELECT kelas_id, hari, alasan FROM kelas_overrides WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((old_kid, old_hari, old_alasan)) = existing else {
                return Err(DbOpError::NotFound(
                    "Override jadwal kelas tidak ditemukan.".to_string(),
                ));
            };
            let new_kid = kelas_id.unwrap_or(old_kid);
            let new_hari = hari.unwrap_or(old_hari);
            let new_alasan = alasan.unwrap_or(old_alasan);
            tx.execute(
                "UPDATE kelas_overrides
                 SET kelas_id = ?1, hari = ?2, jam_masuk_mulai = ?3, jam_masuk_selesai = ?4,
                     jam_keluar_mulai = ?5, jam_keluar_selesai = ?6, alasan = ?7
                 WHERE id = ?8",
                params![new_kid, new_hari, m1, m2, k1, k2, new_alasan, id],
            )?;
            tx.commit()?;
            KelasOverrideRecord {
                id,
                kelas_id: new_kid,
                hari: new_hari,
                jam_masuk_mulai: m1.to_string(),
                jam_masuk_selesai: m2.to_string(),
                jam_keluar_mulai: k1.to_string(),
                jam_keluar_selesai: k2.to_string(),
                alasan: new_alasan,
            }
        };
        self.bump_version();
        Ok(rec)
    }

    pub fn delete_kelas_override(&self, id: i64) -> Result<(), DbOpError> {
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute("DELETE FROM kelas_overrides WHERE id = ?1", params![id])?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn create_schedule_exception(
        &self,
        tanggal: &str,
        scope: &str,
        ref_id: Option<i64>,
        tipe: &str,
        catatan: &str,
        jam_masuk_override: Option<String>,
        jam_keluar_override: Option<String>,
    ) -> Result<ScheduleExceptionRecord, DbOpError> {
        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let next_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) + 1 FROM schedule_exceptions",
                [],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO schedule_exceptions
                    (id, tanggal, scope, ref_id, tipe, catatan, jam_masuk_override, jam_keluar_override)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    next_id,
                    tanggal,
                    scope,
                    ref_id,
                    tipe,
                    catatan,
                    jam_masuk_override,
                    jam_keluar_override
                ],
            )?;
            tx.commit()?;
            ScheduleExceptionRecord {
                id: next_id,
                tanggal: tanggal.to_string(),
                scope: scope.to_string(),
                ref_id,
                tipe: tipe.to_string(),
                catatan: catatan.to_string(),
                jam_masuk_override,
                jam_keluar_override,
            }
        };
        self.bump_version();
        Ok(rec)
    }

    pub fn update_schedule_exception(
        &self,
        id: i64,
        tanggal: Option<String>,
        scope: &str,
        ref_id: Option<i64>,
        tipe: Option<String>,
        catatan: Option<String>,
        jam_masuk_override: Option<String>,
        jam_keluar_override: Option<String>,
    ) -> Result<ScheduleExceptionRecord, DbOpError> {
        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let existing: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT tanggal, tipe, catatan FROM schedule_exceptions WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((old_tgl, old_tipe, old_cat)) = existing else {
                return Err(DbOpError::NotFound(
                    "Exception tanggal tidak ditemukan.".to_string(),
                ));
            };
            let new_tgl = tanggal.unwrap_or(old_tgl);
            let new_tipe = tipe.unwrap_or(old_tipe);
            let new_cat = catatan.unwrap_or(old_cat);
            let clean_ref = if scope == "JURUSAN" { ref_id } else { None };
            tx.execute(
                "UPDATE schedule_exceptions
                 SET tanggal = ?1, scope = ?2, ref_id = ?3, tipe = ?4, catatan = ?5,
                     jam_masuk_override = ?6, jam_keluar_override = ?7
                 WHERE id = ?8",
                params![
                    new_tgl,
                    scope,
                    clean_ref,
                    new_tipe,
                    new_cat,
                    jam_masuk_override,
                    jam_keluar_override,
                    id
                ],
            )?;
            tx.commit()?;
            ScheduleExceptionRecord {
                id,
                tanggal: new_tgl,
                scope: scope.to_string(),
                ref_id: clean_ref,
                tipe: new_tipe,
                catatan: new_cat,
                jam_masuk_override,
                jam_keluar_override,
            }
        };
        self.bump_version();
        Ok(rec)
    }

    pub fn delete_schedule_exception(&self, id: i64) -> Result<(), DbOpError> {
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute(
                "DELETE FROM schedule_exceptions WHERE id = ?1",
                params![id],
            )?;
        }
        self.bump_version();
        Ok(())
    }

    // =========================================================================
    // ATTENDANCE OVERRIDE, SIMULATE RECOGNITION, HADIR ROSTER & CSV REPORT
    // =========================================================================

    pub fn override_daily_attendance(
        &self,
        student_id: i64,
        tanggal: &str,
        status: &str,
        catatan_provided: bool,
        catatan: Option<String>,
        override_by: i64,
        now_str: &str,
    ) -> Result<(), DbOpError> {
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let existing_id: Option<i64> = tx
                .query_row(
                    "SELECT id FROM daily_attendance WHERE student_id = ?1 AND tanggal = ?2",
                    params![student_id, tanggal],
                    |r| r.get(0),
                )
                .optional()?;

            if let Some(id) = existing_id {
                if catatan_provided {
                    tx.execute(
                        "UPDATE daily_attendance
                         SET status = ?1, manual_override_by = ?2, manual_override_at = ?3, catatan = ?4
                         WHERE id = ?5",
                        params![status, override_by, now_str, catatan, id],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE daily_attendance
                         SET status = ?1, manual_override_by = ?2, manual_override_at = ?3
                         WHERE id = ?4",
                        params![status, override_by, now_str, id],
                    )?;
                }
            } else {
                let next_id: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(id), 0) + 1 FROM daily_attendance",
                    [],
                    |r| r.get(0),
                )?;
                let jam_masuk = if status == "HADIR" || status == "TERLAMBAT" {
                    Some("07:00:00")
                } else {
                    None
                };
                tx.execute(
                    "INSERT INTO daily_attendance
                        (id, student_id, tanggal, jam_masuk, jam_keluar, status,
                         manual_override_by, manual_override_at, catatan)
                     VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8)",
                    params![
                        next_id,
                        student_id,
                        tanggal,
                        jam_masuk,
                        status,
                        override_by,
                        now_str,
                        catatan
                    ],
                )?;
            }
            tx.commit()?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn simulate_recognition(
        &self,
        camera_id: i64,
        student_id: Option<i64>,
        anonymous: bool,
        confidence: f64,
        face_size_px: f64,
        simulated_time: Option<&str>,
        now: &JakartaNowParts,
    ) -> Result<SimulateOutcome, DbOpError> {
        let outcome = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;

            let gate_id_opt: Option<i64> = tx
                .query_row(
                    "SELECT gate_id FROM cameras WHERE id = ?1",
                    params![camera_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(cam_gate_id) = gate_id_opt else {
                return Err(DbOpError::NotFound("Kamera tidak ditemukan.".to_string()));
            };

            let gate_tipe: String = tx
                .query_row(
                    "SELECT tipe FROM gates WHERE id = ?1",
                    params![cam_gate_id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_else(|| "BOTH".to_string());

            let settings = load_settings_tx(&tx)?;
            let threshold_conf = settings["threshold_confidence"].as_f64().unwrap_or(0.58);
            if confidence < threshold_conf {
                let _ = insert_face_rejection_logs_tx(
                    &tx,
                    &[FaceRejectionLogInput {
                        created_at: Some(now.date_time_str.clone()),
                        camera_id,
                        camera_name: None,
                        stage: "DETECTION".to_string(),
                        pass_mode: "BACKEND".to_string(),
                        reason_code: "low_confidence".to_string(),
                        reason_label: "Confidence Deteksi Terlalu Rendah".to_string(),
                        measured_value: confidence,
                        threshold_value: threshold_conf,
                        operator: "<".to_string(),
                        unit: "score".to_string(),
                        metrics: json!({
                            "confidence": (confidence * 1000.0).round() / 1000.0,
                            "face_h_px": face_size_px,
                        }),
                        detail_text: format!(
                            "Confidence {confidence:.3} < threshold {threshold_conf:.3} pada simulasi/event."
                        ),
                    }],
                    &now.date_time_str,
                );
                tx.commit()?;
                return Ok(SimulateOutcome::Ignored {
                    reason: format!(
                        "Detection confidence {confidence} < {threshold_conf} (diabaikan total)."
                    ),
                    quality_score: None,
                });
            }

            let q_score = compute_quality_score(
                confidence,
                face_size_px,
                0.89,
                0.92,
                settings["weight_confidence"].as_f64().unwrap_or(0.30),
                settings["weight_size"].as_f64().unwrap_or(0.20),
                settings["weight_sharpness"].as_f64().unwrap_or(0.30),
                settings["weight_frontal"].as_f64().unwrap_or(0.20),
            );
            let min_q = settings["min_snapshot_quality"].as_f64().unwrap_or(0.75);
            let (passed, threshold_q) = passes_snapshot_quality_threshold(q_score, min_q);
            if !passed {
                let _ = insert_face_rejection_logs_tx(
                    &tx,
                    &[FaceRejectionLogInput {
                        created_at: Some(now.date_time_str.clone()),
                        camera_id,
                        camera_name: None,
                        stage: "SNAPSHOT_GATE".to_string(),
                        pass_mode: "BACKEND".to_string(),
                        reason_code: "snapshot_quality_too_low".to_string(),
                        reason_label: "Skor Kualitas Snapshot di Bawah Ambang".to_string(),
                        measured_value: q_score,
                        threshold_value: threshold_q,
                        operator: "<".to_string(),
                        unit: "score".to_string(),
                        metrics: json!({
                            "quality": (q_score * 1000.0).round() / 1000.0,
                            "confidence": (confidence * 1000.0).round() / 1000.0,
                            "face_h_px": face_size_px,
                        }),
                        detail_text: format!(
                            "Quality score {q_score:.3} < ambang {threshold_q:.3} (face_size={face_size_px:.0}px)."
                        ),
                    }],
                    &now.date_time_str,
                );
                tx.commit()?;
                return Ok(SimulateOutcome::Ignored {
                    reason: format!(
                        "Kualitas wajah {:.1}% < minimal {}% (hanya mengambil gambar >= {}%).",
                        q_score * 100.0,
                        (threshold_q * 100.0).round() as i64,
                        (threshold_q * 100.0).round() as i64
                    ),
                    quality_score: Some(q_score),
                });
            }

            let time_now = simulated_time
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(now.time_str.as_str());
            let now_str = format!("{} {}", now.date_str, time_now);

            if anonymous || student_id.is_none() {
                let cluster_row: Option<(i64, i64, i64, String, f64, String)> = tx
                    .query_row(
                        "SELECT id, hit_count, distinct_days, best_snapshot_path, best_quality_score, status
                         FROM anonymous_clusters
                         WHERE status IN ('PENDING', 'READY')
                         ORDER BY id ASC LIMIT 1",
                        [],
                        |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                            ))
                        },
                    )
                    .optional()?;

                let mut sim_cluster_id: Option<i64> = None;
                let mut sim_promoted = false;
                if let Some((cid, hit_count, distinct_days, best_snap, best_q, status)) =
                    cluster_row
                {
                    let new_hits = hit_count + 1;
                    let new_best_q = if q_score > best_q { q_score } else { best_q };
                    let ready_hits = settings["cluster_ready_hits"].as_i64().unwrap_or(5);
                    let ready_days = settings["cluster_ready_days"].as_i64().unwrap_or(2);
                    let promoted = status == "PENDING"
                        && !best_snap.is_empty()
                        && new_hits >= ready_hits
                        && distinct_days >= ready_days;
                    let new_status = if promoted {
                        "READY"
                    } else {
                        status.as_str()
                    };
                    tx.execute(
                        "UPDATE anonymous_clusters
                         SET hit_count = ?1, last_seen = ?2, last_camera_id = ?3,
                             best_quality_score = ?4, status = ?5
                         WHERE id = ?6",
                        params![new_hits, now_str, camera_id, new_best_q, new_status, cid],
                    )?;
                    sim_cluster_id = Some(cid);
                    sim_promoted = promoted;
                }
                tx.commit()?;
                return Ok(SimulateOutcome::Anonymous {
                    gate_id: cam_gate_id,
                    confidence,
                    quality_score: q_score,
                    cluster_id: sim_cluster_id,
                    promoted_ready: sim_promoted,
                    time_now: time_now.to_string(),
                });
            }

            let sid = student_id.unwrap();
            let student = read_student_by_id_tx(&tx, sid)?
                .ok_or_else(|| DbOpError::NotFound("Siswa tidak ditemukan.".to_string()))?;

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
                time_now,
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
                let sim_score = (((q_score * 0.92).clamp(0.55, 0.99)) * 10_000.0).round() / 10_000.0;
                let log_ts = format!("{}T{}", now.date_str, time_now);
                tx.execute(
                    "INSERT INTO attendance_logs
                        (id, student_id, gate_id, camera_id, timestamp, tipe, status,
                         is_manual_override, similarity_score, snapshot_path)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, NULL)",
                    params![
                        next_log_id,
                        student.id,
                        cam_gate_id,
                        camera_id,
                        log_ts,
                        eval.log_type,
                        eval.log_status,
                        sim_score
                    ],
                )?;

                if let Some(patch) = &eval.update_daily {
                    if let Some(ex) = &existing_daily {
                        let new_masuk = patch.jam_masuk.as_ref().or(ex.jam_masuk.as_ref());
                        let new_keluar = patch.jam_keluar.as_ref().or(ex.jam_keluar.as_ref());
                        let new_status = patch.status.as_deref().unwrap_or(ex.status.as_str());
                        tx.execute(
                            "UPDATE daily_attendance
                             SET jam_masuk = ?1, jam_keluar = ?2, status = ?3
                             WHERE id = ?4",
                            params![new_masuk, new_keluar, new_status, ex.id],
                        )?;
                    } else {
                        let next_daily_id: i64 = tx.query_row(
                            "SELECT COALESCE(MAX(id), 0) + 1 FROM daily_attendance",
                            [],
                            |r| r.get(0),
                        )?;
                        tx.execute(
                            "INSERT INTO daily_attendance
                                (id, student_id, tanggal, jam_masuk, jam_keluar, status,
                                 manual_override_by, manual_override_at, catatan)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL)",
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
            }

            // Continuous face maintenance
            let target = settings["face_maintenance_target"].as_f64().unwrap_or(0.70);
            let prev_quality = student.embedding_quality_score;
            let quality_improved = q_score > prev_quality;
            let still_training = prev_quality < target && q_score >= 0.65;
            let mut embedding_updated = false;
            let mut final_quality = prev_quality;

            if quality_improved || still_training {
                let incoming_vec =
                    deterministic_vec_from_seed(&format!("{}:{}", student.nisn, now_str));
                let blended = blend_face_embeddings(
                    student.embedding.as_deref(),
                    &incoming_vec,
                    prev_quality,
                    q_score,
                );
                let emb_blob = encode_embedding_blob(&blended);
                if quality_improved {
                    final_quality = q_score;
                }
                tx.execute(
                    "UPDATE students
                     SET embedding = ?1, embedding_quality_score = ?2, embedding_updated_at = ?3
                     WHERE id = ?4",
                    params![emb_blob, final_quality, now_str, student.id],
                )?;
                embedding_updated = true;

                if quality_improved {
                    let snap_path = student.foto_ref.clone().unwrap_or_else(|| {
                        "/src/assets/images/student_portrait_one_1794810213963.jpg".to_string()
                    });
                    let ver: i64 = tx.query_row(
                        "SELECT COUNT(*) + 1 FROM face_update_history WHERE student_id = ?1",
                        params![student.id],
                        |r| r.get(0),
                    )?;
                    let hist_id: i64 = tx.query_row(
                        "SELECT COALESCE(MAX(id), 0) + 1 FROM face_update_history",
                        [],
                        |r| r.get(0),
                    )?;
                    tx.execute(
                        "INSERT INTO face_update_history
                            (id, student_id, version, embedding, quality_score, snapshot_path,
                             created_at, approved_by, approved_at, is_canonical)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, 0)",
                        params![hist_id, student.id, ver, emb_blob, q_score, snap_path, now_str],
                    )?;

                    let pending_rev: Option<(i64, String, f64)> = tx
                        .query_row(
                            "SELECT id, candidate_snapshots_json, best_new_quality
                             FROM face_update_reviews
                             WHERE student_id = ?1 AND status = 'PENDING'
                             ORDER BY id DESC LIMIT 1",
                            params![student.id],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .optional()?;

                    let new_cand = json!({
                        "history_id": hist_id,
                        "snapshot_path": snap_path,
                        "quality_score": q_score,
                        "created_at": now_str,
                    });

                    if let Some((rev_id, cands_raw, best_new_q)) = pending_rev {
                        let mut cands =
                            serde_json::from_str::<Vec<Value>>(&cands_raw).unwrap_or_default();
                        cands.insert(0, new_cand);
                        cands.truncate(3);
                        let new_best = best_new_q.max(q_score);
                        tx.execute(
                            "UPDATE face_update_reviews
                             SET candidate_snapshots_json = ?1, best_new_quality = ?2
                             WHERE id = ?3",
                            params![serde_json::to_string(&cands).unwrap_or_else(|_| "[]".into()), new_best, rev_id],
                        )?;
                    } else if q_score >= target.min(0.75) {
                        let next_rev_id: i64 = tx.query_row(
                            "SELECT COALESCE(MAX(id), 0) + 1 FROM face_update_reviews",
                            [],
                            |r| r.get(0),
                        )?;
                        let cands_json = serde_json::to_string(&vec![new_cand])
                            .unwrap_or_else(|_| "[]".into());
                        tx.execute(
                            "INSERT INTO face_update_reviews
                                (id, student_id, month, year, candidate_snapshots_json,
                                 current_quality, best_new_quality, status, reviewed_by, reviewed_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'PENDING', NULL, NULL)",
                            params![
                                next_rev_id,
                                student.id,
                                now.month,
                                now.year,
                                cands_json,
                                prev_quality,
                                q_score
                            ],
                        )?;
                    }
                }
            }

            tx.commit()?;
            let nickname_out = if student.nickname.trim().is_empty() {
                student.nama.clone()
            } else {
                student.nickname.clone()
            };
            SimulateOutcome::Recognized {
                deduplicated: eval.deduplicated,
                log_type: eval.log_type,
                log_status: eval.log_status,
                confidence,
                similarity: confidence,
                quality_score: q_score,
                embedding_updated,
                maintenance_optimal: final_quality >= target.clamp(0.5, 0.99),
                student_id: student.id,
                gate_id: cam_gate_id,
                nama: student.nama,
                nickname: nickname_out,
                nisn: student.nisn,
                kelas_nama,
                foto_ref: student.foto_ref.clone(),
                snapshot_path: student.foto_ref.clone(),
                time_now: time_now.to_string(),
            }
        };

        self.bump_version();
        Ok(outcome)
    }

    pub fn build_hadir_roster(
        &self,
        date_str: &str,
        updated_at: &str,
    ) -> anyhow::Result<HadirRosterPayload> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let settings = load_settings_tx(&conn)?;
        let school_name = settings["school_name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("SMK Negeri Unggulan")
            .to_string();

        let jurusans = read_jurusans_conn(&conn)?;
        let kelas_list = read_kelas_conn(&conn)?;
        let jur_map: HashMap<i64, String> = jurusans
            .into_iter()
            .map(|j| {
                let label = if j.kode.is_empty() { j.nama } else { j.kode };
                (j.id, label)
            })
            .collect();
        let kelas_map: HashMap<i64, (String, String)> = kelas_list
            .into_iter()
            .map(|k| {
                let jur = jur_map
                    .get(&k.jurusan_id)
                    .cloned()
                    .unwrap_or_else(|| "-".to_string());
                (k.id, (k.nama, jur))
            })
            .collect();

        let mut stmt = conn.prepare(
            "SELECT s.nama, s.kelas_id, COALESCE(d.jam_masuk, '-'), d.status
             FROM daily_attendance d
             INNER JOIN students s ON s.id = d.student_id
             WHERE d.tanggal = ?1
               AND d.status IN ('HADIR', 'TERLAMBAT', 'TIDAK_KELUAR')
               AND s.status != 'LULUS'",
        )?;

        let mut items = Vec::new();
        let mut kelas_set = HashSet::new();
        let mut tepat_waktu = 0usize;
        let mut terlambat = 0usize;

        let rows = stmt.query_map(params![date_str], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;

        for row in rows {
            let (nama, kelas_id, jam_masuk, status) = row?;
            let (kelas_nama, jur_nama) = kelas_map
                .get(&kelas_id)
                .cloned()
                .unwrap_or_else(|| ("-".to_string(), "-".to_string()));
            let norm_status = if status == "TERLAMBAT" {
                terlambat += 1;
                "TERLAMBAT".to_string()
            } else {
                tepat_waktu += 1;
                "HADIR".to_string()
            };
            if kelas_nama != "-" {
                kelas_set.insert(kelas_nama.clone());
            }
            items.push(HadirRosterItem {
                nama,
                kelas: kelas_nama,
                jurusan: jur_nama,
                jam_masuk,
                status: norm_status,
            });
        }

        items.sort_by(|a, b| {
            b.jam_masuk
                .cmp(&a.jam_masuk)
                .then_with(|| a.nama.to_lowercase().cmp(&b.nama.to_lowercase()))
        });

        let mut by_kelas: HashMap<String, HadirClassGroup> = HashMap::new();
        for item in &items {
            let key = if item.kelas.is_empty() {
                "-".to_string()
            } else {
                item.kelas.clone()
            };
            let entry = by_kelas.entry(key.clone()).or_insert_with(|| HadirClassGroup {
                kelas: key,
                jurusan: if item.jurusan.is_empty() {
                    "-".to_string()
                } else {
                    item.jurusan.clone()
                },
                total: 0,
                tepat_waktu: 0,
                terlambat: 0,
                items: Vec::new(),
            });
            entry.total += 1;
            if item.status == "TERLAMBAT" {
                entry.terlambat += 1;
            } else {
                entry.tepat_waktu += 1;
            }
            entry.items.push(item.clone());
        }

        let mut groups: Vec<HadirClassGroup> = by_kelas.into_values().collect();
        groups.sort_by(|a, b| natural_cmp_ci(&a.kelas, &b.kelas));
        for g in &mut groups {
            g.items
                .sort_by(|a, b| a.nama.to_lowercase().cmp(&b.nama.to_lowercase()));
        }

        let mut kelas_options: Vec<String> = kelas_set.into_iter().collect();
        kelas_options.sort_by(|a, b| natural_cmp_ci(a, b));

        Ok(HadirRosterPayload {
            tanggal: date_str.to_string(),
            school_name,
            updated_at: updated_at.to_string(),
            total_hadir: items.len(),
            tepat_waktu,
            terlambat,
            kelas_options,
            items,
            groups,
        })
    }

    pub fn build_attendance_csv(
        &self,
        start: &str,
        end: &str,
        jurusan_id: Option<i64>,
        kelas_id: Option<i64>,
    ) -> anyhow::Result<String> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let kelas_list = read_kelas_conn(&conn)?;
        let kelas_map: HashMap<i64, (i64, String)> = kelas_list
            .into_iter()
            .map(|k| (k.id, (k.jurusan_id, k.nama)))
            .collect();

        let students: Vec<(i64, String, String, i64)> = {
            let mut stmt =
                conn.prepare("SELECT id, nisn, nama, kelas_id FROM students ORDER BY id ASC")?;
            let collected = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
        };

        let mut daily_by_student: HashMap<i64, Vec<String>> = HashMap::new();
        {
            let mut stmt =
                conn.prepare("SELECT student_id, tanggal, status FROM daily_attendance")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (sid, tgl, status) = row?;
                if !start.is_empty() && tgl.as_str() < start {
                    continue;
                }
                if !end.is_empty() && tgl.as_str() > end {
                    continue;
                }
                daily_by_student.entry(sid).or_default().push(status);
            }
        }

        let mut lines = vec![
            "NISN,Nama,Kelas,Hadir,Terlambat,Alpa,Izin/Sakit,Persentase".to_string(),
        ];

        for (sid, nisn, nama, st_kelas_id) in students {
            let k_info = kelas_map.get(&st_kelas_id);
            if let Some(req_jur) = jurusan_id {
                if k_info.map(|k| k.0) != Some(req_jur) {
                    continue;
                }
            }
            if let Some(req_kelas) = kelas_id {
                if st_kelas_id != req_kelas {
                    continue;
                }
            }
            let kelas_nama = k_info.map(|k| k.1.as_str()).unwrap_or("-");
            let statuses = daily_by_student.get(&sid).map(Vec::as_slice).unwrap_or(&[]);
            let hadir = statuses
                .iter()
                .filter(|s| {
                    s.as_str() == "HADIR"
                        || s.as_str() == "TERLAMBAT"
                        || s.as_str() == "TIDAK_KELUAR"
                })
                .count();
            let terlambat = statuses
                .iter()
                .filter(|s| s.as_str() == "TERLAMBAT")
                .count();
            let alpa = statuses.iter().filter(|s| s.as_str() == "ALPA").count();
            let iz = statuses
                .iter()
                .filter(|s| s.as_str() == "IZIN" || s.as_str() == "SAKIT")
                .count();
            let status_refs: Vec<&str> = statuses.iter().map(String::as_str).collect();
            let pct = calculate_attendance_percentage(&status_refs);
            let escaped_nama = nama.replace('"', "\"\"");
            lines.push(format!(
                "{nisn},\"{escaped_nama}\",\"{kelas_nama}\",{hadir},{terlambat},{alpa},{iz},{pct}%"
            ));
        }

        Ok(lines.join("\n"))
    }

    pub fn run_daily_schedule_and_wa_tick(
        &self,
        force_dispatch_now: bool,
        now: &JakartaNowParts,
    ) -> anyhow::Result<DailySchedulerResult> {
        let result = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;

            let settings = load_settings_tx(&tx)?;
            let cutoff_keluar = settings["cutoff_keluar"]
                .as_str()
                .unwrap_or("18:00:00")
                .to_string();
            let wa_delay_min = settings["wa_delay_after_pulang_menit"]
                .as_i64()
                .unwrap_or(60);
            let wa_auto_enabled = settings["wa_auto_dispatch_enabled"]
                .as_bool()
                .unwrap_or(true);

            let kelas_list = read_kelas_conn(&tx)?;
            let kelas_map: HashMap<i64, (i64, String)> = kelas_list
                .into_iter()
                .map(|k| (k.id, (k.jurusan_id, k.nama)))
                .collect();

            let schedules = read_schedules_tx(&tx)?;
            let kelas_overrides = read_kelas_overrides_tx(&tx)?;
            let exceptions = read_schedule_exceptions_tx(&tx)?;

            struct ActiveStudent {
                id: i64,
                nama: String,
                kelas_id: i64,
                status: String,
                wa_ortu: String,
            }
            let students: Vec<ActiveStudent> = {
                let mut stmt = tx.prepare(
                    "SELECT id, nama, kelas_id, status, wa_ortu
                     FROM students WHERE status = 'AKTIF' ORDER BY id ASC",
                )?;
                let collected = stmt
                    .query_map([], |r| {
                        Ok(ActiveStudent {
                            id: r.get(0)?,
                            nama: r.get(1)?,
                            kelas_id: r.get(2)?,
                            status: r.get(3)?,
                            wa_ortu: r.get(4)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                collected
            };

            let mut daily_map: HashMap<i64, (i64, Option<String>, Option<String>, String)> =
                HashMap::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT id, student_id, jam_masuk, jam_keluar, status
                     FROM daily_attendance WHERE tanggal = ?1",
                )?;
                let rows = stmt.query_map(params![now.date_str], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?;
                for row in rows {
                    let (id, sid, jm, jk, st) = row?;
                    daily_map.insert(sid, (id, jm, jk, st));
                }
            }

            let mut queued_students_today: HashSet<i64> = HashSet::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT student_id, payload_json FROM wa_queue WHERE student_id IS NOT NULL",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (sid, p_json) = row?;
                    if let Ok(v) = serde_json::from_str::<Value>(&p_json) {
                        if v.get("tanggal").and_then(|x| x.as_str()) == Some(now.date_str.as_str())
                        {
                            queued_students_today.insert(sid);
                        }
                    }
                }
            }

            let mut next_daily_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) + 1 FROM daily_attendance",
                [],
                |r| r.get(0),
            )?;
            let mut next_wa_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) + 1 FROM wa_queue",
                [],
                |r| r.get(0),
            )?;

            let mut queued = 0usize;
            let mut marked_alpa = 0usize;
            let mut marked_no_checkout = 0usize;

            for s in students {
                let k_info = kelas_map.get(&s.kelas_id);
                let kelas_jur = k_info.map(|k| (s.kelas_id, k.0));
                let kelas_nama = k_info.map(|k| k.1.as_str()).unwrap_or("-");
                let Some(sched) = resolve_schedule_for_student(
                    &s.status,
                    kelas_jur,
                    &now.date_str,
                    now.day_iso,
                    &schedules,
                    &kelas_overrides,
                    &exceptions,
                ) else {
                    continue;
                };

                let alpa_cutoff = compute_scheduled_wa_dispatch_time(&sched.jam_masuk_selesai, 60);
                let mut cur_daily = daily_map.get(&s.id).cloned();

                if cur_daily.is_none() && now.time_str >= alpa_cutoff {
                    let id = next_daily_id;
                    next_daily_id += 1;
                    tx.execute(
                        "INSERT INTO daily_attendance
                            (id, student_id, tanggal, jam_masuk, jam_keluar, status,
                             manual_override_by, manual_override_at, catatan)
                         VALUES (?1, ?2, ?3, NULL, NULL, 'ALPA', NULL, NULL, NULL)",
                        params![id, s.id, now.date_str],
                    )?;
                    cur_daily = Some((id, None, None, "ALPA".to_string()));
                    marked_alpa += 1;
                } else if let Some((did, jm, jk, st)) = &cur_daily {
                    if (st == "HADIR" || st == "TERLAMBAT")
                        && jk.is_none()
                        && now.time_str >= cutoff_keluar
                    {
                        tx.execute(
                            "UPDATE daily_attendance SET status = 'TIDAK_KELUAR' WHERE id = ?1",
                            params![did],
                        )?;
                        cur_daily =
                            Some((*did, jm.clone(), None, "TIDAK_KELUAR".to_string()));
                        marked_no_checkout += 1;
                    }
                }

                let wa_dispatch_time =
                    compute_scheduled_wa_dispatch_time(&sched.jam_keluar_selesai, wa_delay_min);
                let should_queue_wa = !s.wa_ortu.is_empty()
                    && ((wa_auto_enabled && now.time_str >= wa_dispatch_time)
                        || force_dispatch_now);

                if should_queue_wa && !queued_students_today.contains(&s.id) {
                    let wid = next_wa_id;
                    next_wa_id += 1;
                    let (jm_str, jk_str, st_str) = match &cur_daily {
                        Some((_, jm, jk, st)) => (
                            jm.as_deref().unwrap_or("-"),
                            jk.as_deref().unwrap_or("-"),
                            st.as_str(),
                        ),
                        None => ("-", "-", "ALPA"),
                    };
                    let payload = json!({
                        "nama": s.nama,
                        "kelas": kelas_nama,
                        "tanggal": now.date_str,
                        "jam_masuk": jm_str,
                        "jam_keluar": jk_str,
                        "status": st_str,
                    });
                    let scheduled_at = format!("{} {}", now.date_str, wa_dispatch_time);
                    tx.execute(
                        "INSERT INTO wa_queue
                            (id, student_id, phone, payload_json, status, retry_count,
                             scheduled_at, sent_at, error_msg)
                         VALUES (?1, ?2, ?3, ?4, 'PENDING', 0, ?5, NULL, NULL)",
                        params![
                            wid,
                            s.id,
                            s.wa_ortu,
                            serde_json::to_string(&payload)?,
                            scheduled_at
                        ],
                    )?;
                    queued_students_today.insert(s.id);
                    queued += 1;
                }
            }

            if queued > 0 || marked_alpa > 0 || marked_no_checkout > 0 {
                tx.commit()?;
            }

            DailySchedulerResult {
                queued,
                marked_alpa,
                marked_no_checkout,
            }
        };

        if result.queued > 0 || result.marked_alpa > 0 || result.marked_no_checkout > 0 {
            self.bump_version();
        }
        Ok(result)
    }
}

pub(crate) fn load_settings_tx(conn: &Connection) -> anyhow::Result<Value> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value_json FROM settings WHERE key = 'app_settings'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let mut normalized = merge_and_normalize_settings(raw.as_deref());
    apply_env_settings_overrides(&mut normalized);
    Ok(normalized)
}

pub(crate) fn read_schedules_tx(conn: &Connection) -> rusqlite::Result<Vec<ScheduleRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, jurusan_id, hari, jam_masuk_mulai, jam_masuk_selesai,
                jam_keluar_mulai, jam_keluar_selesai, toleransi_terlambat_menit
         FROM schedules ORDER BY id ASC",
    )?;
    let res = stmt
        .query_map([], |r| {
            Ok(ScheduleRecord {
                id: r.get(0)?,
                jurusan_id: r.get(1)?,
                hari: r.get(2)?,
                jam_masuk_mulai: r.get(3)?,
                jam_masuk_selesai: r.get(4)?,
                jam_keluar_mulai: r.get(5)?,
                jam_keluar_selesai: r.get(6)?,
                toleransi_terlambat_menit: r.get(7)?,
            })
        })?
        .collect();
    res
}

pub(crate) fn read_kelas_overrides_tx(conn: &Connection) -> rusqlite::Result<Vec<KelasOverrideRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, kelas_id, hari, jam_masuk_mulai, jam_masuk_selesai,
                jam_keluar_mulai, jam_keluar_selesai, alasan
         FROM kelas_overrides ORDER BY id ASC",
    )?;
    let res = stmt
        .query_map([], |r| {
            Ok(KelasOverrideRecord {
                id: r.get(0)?,
                kelas_id: r.get(1)?,
                hari: r.get(2)?,
                jam_masuk_mulai: r.get(3)?,
                jam_masuk_selesai: r.get(4)?,
                jam_keluar_mulai: r.get(5)?,
                jam_keluar_selesai: r.get(6)?,
                alasan: r.get(7)?,
            })
        })?
        .collect();
    res
}

pub(crate) fn read_schedule_exceptions_tx(conn: &Connection) -> rusqlite::Result<Vec<ScheduleExceptionRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, tanggal, scope, ref_id, tipe, catatan, jam_masuk_override, jam_keluar_override
         FROM schedule_exceptions ORDER BY id ASC",
    )?;
    let res = stmt
        .query_map([], |r| {
            Ok(ScheduleExceptionRecord {
                id: r.get(0)?,
                tanggal: r.get(1)?,
                scope: r.get(2)?,
                ref_id: r.get(3)?,
                tipe: r.get(4)?,
                catatan: r.get(5)?,
                jam_masuk_override: r.get(6)?,
                jam_keluar_override: r.get(7)?,
            })
        })?
        .collect();
    res
}

fn natural_cmp_ci(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();
    loop {
        match (ia.peek(), ib.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(&ca), Some(&cb)) => {
                if ca.is_ascii_digit() && cb.is_ascii_digit() {
                    let mut na = String::new();
                    while let Some(&d) = ia.peek() {
                        if d.is_ascii_digit() {
                            na.push(d);
                            ia.next();
                        } else {
                            break;
                        }
                    }
                    let mut nb = String::new();
                    while let Some(&d) = ib.peek() {
                        if d.is_ascii_digit() {
                            nb.push(d);
                            ib.next();
                        } else {
                            break;
                        }
                    }
                    let va: u64 = na.parse().unwrap_or(0);
                    let vb: u64 = nb.parse().unwrap_or(0);
                    match va.cmp(&vb) {
                        Ordering::Equal => {}
                        ord => return ord,
                    }
                } else {
                    ia.next();
                    ib.next();
                    let la = ca.to_ascii_lowercase();
                    let lb = cb.to_ascii_lowercase();
                    match la.cmp(&lb) {
                        Ordering::Equal => {}
                        ord => return ord,
                    }
                }
            }
        }
    }
}
