use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::{
    attendance::calculate_attendance_percentage,
    db::{DbOpError, DbPool},
    db_attendance::load_settings_tx,
    db_face::{read_cameras_conn, read_gates_conn},
    portal::{count_recent_attempts_in_window, GUEST_RATE_LIMIT_WINDOW_MS},
};

impl DbPool {
    pub fn get_kiosk_config(&self, requested_camera_id: i64) -> anyhow::Result<Value> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let settings = load_settings_tx(&conn)?;
        let cameras = read_cameras_conn(&conn)?;
        let gates = read_gates_conn(&conn)?;

        let cid = if requested_camera_id > 0 {
            requested_camera_id
        } else {
            1
        };
        let camera = cameras
            .iter()
            .find(|c| c.id == cid)
            .or_else(|| cameras.first())
            .cloned();
        let gate = camera
            .as_ref()
            .and_then(|cam| gates.iter().find(|g| g.id == cam.gate_id).cloned());
        let demo_student_id: Option<i64> = conn
            .query_row("SELECT id FROM students ORDER BY id ASC LIMIT 1", [], |r| {
                r.get(0)
            })
            .optional()?;

        Ok(json!({
            "school_name": settings["school_name"],
            "camera": camera,
            "gate": gate,
            "tts_mode": settings["tts_mode"],
            "tts_max_age_sec": settings["tts_max_age_sec"],
            "tts_burst_threshold": settings["tts_burst_threshold"],
            "demo_student_id": demo_student_id,
            "production_mode": settings["production_mode"].as_bool().unwrap_or(true),
        }))
    }

    pub fn get_display_cameras(&self) -> anyhow::Result<Value> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let settings = load_settings_tx(&conn)?;
        let cameras = read_cameras_conn(&conn)?;
        let gates = read_gates_conn(&conn)?;

        let items: Vec<Value> = cameras
            .into_iter()
            .map(|cam| {
                let gate = gates.iter().find(|g| g.id == cam.gate_id);
                json!({
                    "id": cam.id,
                    "nama_kamera": cam.nama_kamera,
                    "gate_id": cam.gate_id,
                    "gate_nama": gate.map(|g| g.nama_gerbang.clone()).unwrap_or_else(|| "Gerbang".to_string()),
                    "gate_lokasi": gate.map(|g| g.lokasi.clone()).unwrap_or_default(),
                    "gate_tipe": gate.map(|g| g.tipe.clone()).unwrap_or_else(|| "BOTH".to_string()),
                    "resolusi": cam.resolusi,
                    "fps": cam.fps,
                    "aktif": cam.aktif,
                    "status": cam.status,
                    "last_online_at": cam.last_online_at,
                    "capture_max_width": cam.capture_max_width,
                })
            })
            .collect();

        Ok(json!({
            "ok": true,
            "school_name": settings["school_name"],
            "production_mode": settings["production_mode"].as_bool().unwrap_or(true),
            "cameras": items,
        }))
    }

    pub fn get_display_state(&self, requested_camera_id: i64, date_str: &str) -> Result<Value, DbOpError> {
        if requested_camera_id <= 0 {
            return Err(DbOpError::BadRequest("camera_id wajib dipilih terlebih dahulu.".to_string()));
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let settings = load_settings_tx(&conn)?;
        let cameras = read_cameras_conn(&conn)?;
        let gates = read_gates_conn(&conn)?;

        let Some(cam) = cameras.into_iter().find(|c| c.id == requested_camera_id) else {
            return Err(DbOpError::NotFound("Kamera yang dipilih tidak ditemukan.".to_string()));
        };
        let gate = gates.into_iter().find(|g| g.id == cam.gate_id);

        let demo_student_id: Option<i64> = conn
            .query_row("SELECT id FROM students ORDER BY id ASC LIMIT 1", [], |r| r.get(0))
            .optional()?;

        let (hadir_total, terlambat_total): (i64, i64) = conn.query_row(
            "SELECT
                COALESCE(SUM(CASE WHEN status IN ('HADIR', 'TERLAMBAT', 'TIDAK_KELUAR') THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'TERLAMBAT' THEN 1 ELSE 0 END), 0)
             FROM daily_attendance
             WHERE tanggal = ?1",
            params![date_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        let date_prefix = format!("{date_str}%");
        let (camera_entered_count, camera_hadir_count, camera_terlambat_count, avg_similarity): (
            i64,
            i64,
            i64,
            Option<f64>,
        ) = conn.query_row(
            "SELECT
                COUNT(DISTINCT student_id),
                COUNT(DISTINCT CASE WHEN status = 'HADIR' THEN student_id END),
                COUNT(DISTINCT CASE WHEN status = 'TERLAMBAT' THEN student_id END),
                AVG(CASE WHEN similarity_score IS NOT NULL AND similarity_score > 0 THEN similarity_score END)
             FROM attendance_logs
             WHERE camera_id = ?1 AND timestamp LIKE ?2",
            params![cam.id, date_prefix],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;

        let mut match_stmt = conn.prepare(
            "SELECT al.id, al.camera_id, al.gate_id, al.student_id,
                    s.nama, s.nickname, s.nisn, COALESCE(k.nama, '-'),
                    al.tipe, al.status, al.similarity_score, al.snapshot_path, s.foto_ref, al.timestamp
             FROM attendance_logs al
             JOIN students s ON s.id = al.student_id
             LEFT JOIN kelas k ON k.id = s.kelas_id
             WHERE al.camera_id = ?1
             ORDER BY al.id DESC
             LIMIT 12",
        )?;
        let recent_matches: Vec<Value> = match_stmt
            .query_map(params![cam.id], |r| {
                let nama: String = r.get(4)?;
                let nickname_raw: String = r.get(5)?;
                let nickname = if nickname_raw.trim().is_empty() {
                    nama.clone()
                } else {
                    nickname_raw
                };
                let sim: Option<f64> = r.get(10)?;
                let snap: Option<String> = r.get(11)?;
                let foto: Option<String> = r.get(12)?;
                Ok(json!({
                    "id": r.get::<_, i64>(0)?,
                    "camera_id": r.get::<_, i64>(1)?,
                    "gate_id": r.get::<_, i64>(2)?,
                    "student_id": r.get::<_, i64>(3)?,
                    "nama": nama,
                    "nickname": nickname,
                    "nisn": r.get::<_, String>(6)?,
                    "kelas": r.get::<_, String>(7)?,
                    "tipe": r.get::<_, String>(8)?,
                    "status": r.get::<_, String>(9)?,
                    "similarity": sim,
                    "confidence": sim,
                    "snapshot_path": snap,
                    "foto_ref": foto,
                    "timestamp": r.get::<_, String>(13)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut captures: Vec<Value> = recent_matches
            .iter()
            .filter_map(|m| {
                let snap = m["snapshot_path"].as_str().filter(|s| !s.is_empty())
                    .or_else(|| m["foto_ref"].as_str().filter(|s| !s.is_empty()))?;
                Some(json!({
                    "id": format!("match-{}", m["id"]),
                    "camera_id": cam.id,
                    "student_id": m["student_id"],
                    "nama": m["nama"],
                    "kelas": m["kelas"],
                    "status": m["status"],
                    "similarity": m["similarity"],
                    "snapshot_path": snap,
                    "timestamp": m["timestamp"],
                    "anonymous": false,
                }))
            })
            .collect();

        let mut anon_stmt = conn.prepare(
            "SELECT id, last_camera_id, best_snapshot_path, best_quality_score, last_seen
             FROM anonymous_clusters
             WHERE last_camera_id = ?1 AND best_snapshot_path != ''
             ORDER BY last_seen DESC, id DESC
             LIMIT 10",
        )?;
        let anon_captures: Vec<Value> = anon_stmt
            .query_map(params![cam.id], |r| {
                let cid: i64 = r.get(0)?;
                Ok(json!({
                    "id": format!("anon-{cid}"),
                    "camera_id": r.get::<_, i64>(1)?,
                    "student_id": Value::Null,
                    "nama": format!("Wajah Anonim #{cid}"),
                    "kelas": "Belum Terdaftar",
                    "status": "ANONIM",
                    "similarity": r.get::<_, f64>(3)?,
                    "snapshot_path": r.get::<_, String>(2)?,
                    "timestamp": r.get::<_, String>(4)?,
                    "anonymous": true,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        captures.extend(anon_captures);
        captures.sort_by(|a, b| {
            let ta = a["timestamp"].as_str().unwrap_or("");
            let tb = b["timestamp"].as_str().unwrap_or("");
            tb.cmp(ta)
        });
        captures.truncate(20);

        Ok(json!({
            "ok": true,
            "school_name": settings["school_name"],
            "production_mode": settings["production_mode"].as_bool().unwrap_or(true),
            "demo_student_id": demo_student_id,
            "tts_mode": settings["tts_mode"],
            "camera": {
                "id": cam.id,
                "nama_kamera": cam.nama_kamera,
                "gate_id": cam.gate_id,
                "resolusi": cam.resolusi,
                "fps": cam.fps,
                "aktif": cam.aktif,
                "status": cam.status,
                "last_online_at": cam.last_online_at,
                "capture_max_width": cam.capture_max_width,
            },
            "gate": gate,
            "stats": {
                "date": date_str,
                "hadir_total": hadir_total,
                "terlambat_total": terlambat_total,
                "camera_entered_count": camera_entered_count,
                "camera_hadir_count": camera_hadir_count,
                "camera_terlambat_count": camera_terlambat_count,
                "avg_similarity": avg_similarity.map(|v| (v * 10000.0).round() / 10000.0),
            },
            "recent_matches": recent_matches,
            "recent_captures": captures,
        }))
    }

    pub fn mark_all_notifications_read(&self) -> anyhow::Result<usize> {
        let changed = {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute(
                "UPDATE notifications SET is_read = 1 WHERE is_read = 0",
                [],
            )?
        };
        if changed > 0 {
            self.bump_version();
        }
        Ok(changed)
    }

    pub fn mark_notification_read(&self, notification_id: i64) -> anyhow::Result<bool> {
        let changed = {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute(
                "UPDATE notifications SET is_read = 1 WHERE id = ?1 AND is_read = 0",
                params![notification_id],
            )?
        };
        if changed > 0 {
            self.bump_version();
        }
        Ok(changed > 0)
    }

    pub fn count_recent_guest_attempts(&self, ip: &str, now_ms: i64) -> anyhow::Result<usize> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT timestamp FROM guest_access_logs WHERE ip = ?1 ORDER BY id DESC LIMIT 200",
        )?;
        let timestamps: Vec<String> = stmt
            .query_map(params![ip], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let refs: Vec<&str> = timestamps.iter().map(String::as_str).collect();
        Ok(count_recent_attempts_in_window(
            &refs,
            now_ms,
            GUEST_RATE_LIMIT_WINDOW_MS,
        ))
    }

    pub fn record_guest_attempt(
        &self,
        ip: &str,
        success: bool,
        nisn_attempted: &str,
        now_rfc3339: &str,
    ) -> anyhow::Result<()> {
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let next_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) + 1 FROM guest_access_logs",
                [],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO guest_access_logs (id, ip, timestamp, success, nisn_attempted)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    next_id,
                    ip,
                    now_rfc3339,
                    if success { 1 } else { 0 },
                    nisn_attempted
                ],
            )?;
            tx.commit()?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn lookup_guest_attendance(
        &self,
        ip: &str,
        nisn: &str,
        tanggal_lahir: &str,
        target_month: &str,
        now_rfc3339: &str,
    ) -> Result<Value, DbOpError> {
        let result = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;

            let student: Option<(i64, String, String, i64, String)> = tx
                .query_row(
                    "SELECT id, nama, nisn, kelas_id, status
                     FROM students
                     WHERE nisn = ?1 AND tanggal_lahir = ?2
                     LIMIT 1",
                    params![nisn.trim(), tanggal_lahir.trim()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;

            let next_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) + 1 FROM guest_access_logs",
                [],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO guest_access_logs (id, ip, timestamp, success, nisn_attempted)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    next_id,
                    ip,
                    now_rfc3339,
                    if student.is_some() { 1 } else { 0 },
                    nisn
                ],
            )?;

            let payload = if let Some((stu_id, nama, stu_nisn, kelas_id, status)) = student {
                let kelas_nama: String = tx
                    .query_row(
                        "SELECT nama FROM kelas WHERE id = ?1",
                        params![kelas_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or_else(|| "-".to_string());

                let prefix = format!("{target_month}%");
                let mut stmt = tx.prepare(
                    "SELECT id, student_id, tanggal, jam_masuk, jam_keluar, status,
                            manual_override_by, manual_override_at, catatan
                     FROM daily_attendance
                     WHERE student_id = ?1 AND tanggal LIKE ?2
                     ORDER BY tanggal DESC",
                )?;
                let rows = stmt
                    .query_map(params![stu_id, prefix], |r| {
                        Ok((
                            r.get::<_, String>(5)?,
                            json!({
                                "id": r.get::<_, i64>(0)?,
                                "student_id": r.get::<_, i64>(1)?,
                                "tanggal": r.get::<_, String>(2)?,
                                "jam_masuk": r.get::<_, Option<String>>(3)?,
                                "jam_keluar": r.get::<_, Option<String>>(4)?,
                                "status": r.get::<_, String>(5)?,
                                "manual_override_by": r.get::<_, Option<i64>>(6)?,
                                "manual_override_at": r.get::<_, Option<String>>(7)?,
                                "catatan": r.get::<_, Option<String>>(8)?,
                            }),
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;

                let statuses: Vec<String> = rows.iter().map(|(s, _)| s.clone()).collect();
                let status_refs: Vec<&str> = statuses.iter().map(String::as_str).collect();
                let percentage = calculate_attendance_percentage(&status_refs);
                let records: Vec<Value> = rows.into_iter().map(|(_, v)| v).collect();

                Some(json!({
                    "ok": true,
                    "student": {
                        "nama": nama,
                        "nisn": stu_nisn,
                        "kelas": kelas_nama,
                        "status": status,
                    },
                    "month": target_month,
                    "percentage": percentage,
                    "records": records,
                }))
            } else {
                None
            };

            tx.commit()?;
            payload
        };

        self.bump_version();
        result.ok_or_else(|| {
            DbOpError::NotFound("Kombinasi NISN dan Tanggal Lahir tidak ditemukan.".to_string())
        })
    }
}
