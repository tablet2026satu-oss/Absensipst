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
