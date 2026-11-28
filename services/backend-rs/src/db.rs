use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use chrono::Utc;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::now_epoch_ms;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserPublic {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub role: String,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UserRecord {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub role: String,
    pub is_active: bool,
    pub password_hash: String,
}

impl From<&UserRecord> for UserPublic {
    fn from(u: &UserRecord) -> Self {
        Self {
            id: u.id,
            name: u.name.clone(),
            email: u.email.clone(),
            role: u.role.clone(),
            is_active: u.is_active,
        }
    }
}

#[derive(Clone)]
pub struct DbPool {
    conn: Arc<Mutex<Connection>>,
}

impl DbPool {
    pub fn open(sqlite_path: &Path) -> Result<Self> {
        if let Some(parent) = sqlite_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Gagal membuat folder data {:?}", parent))?;
        }

        let conn = Connection::open(sqlite_path)
            .with_context(|| format!("Gagal membuka SQLite {:?}", sqlite_path))?;

        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA wal_autocheckpoint = 200;
            PRAGMA journal_size_limit = 8388608;
            PRAGMA foreign_keys = OFF;

            CREATE TABLE IF NOT EXISTS app_state (
              key TEXT PRIMARY KEY,
              value_json TEXT NOT NULL,
              updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS storage_events (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              category TEXT NOT NULL,
              bytes INTEGER NOT NULL,
              created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS auth_sessions (
              token TEXT PRIMARY KEY,
              user_id INTEGER NOT NULL,
              expires_at INTEGER NOT NULL,
              created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS users (
              id INTEGER PRIMARY KEY,
              name TEXT NOT NULL,
              email TEXT NOT NULL UNIQUE,
              role TEXT NOT NULL,
              is_active INTEGER NOT NULL,
              password_hash TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS jurusans (
              id INTEGER PRIMARY KEY,
              kode TEXT NOT NULL UNIQUE,
              nama TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS kelas (
              id INTEGER PRIMARY KEY,
              jurusan_id INTEGER NOT NULL,
              tingkat TEXT NOT NULL,
              nama TEXT NOT NULL,
              shift TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_kelas_jurusan ON kelas(jurusan_id);

            CREATE TABLE IF NOT EXISTS students (
              id INTEGER PRIMARY KEY,
              nis TEXT NOT NULL,
              nisn TEXT NOT NULL,
              nama TEXT NOT NULL,
              nickname TEXT NOT NULL,
              kelas_id INTEGER NOT NULL,
              tanggal_lahir TEXT NOT NULL,
              status TEXT NOT NULL,
              embedding BLOB,
              embedding_quality_score REAL NOT NULL DEFAULT 0,
              embedding_updated_at TEXT,
              foto_ref TEXT,
              wa_ortu TEXT NOT NULL DEFAULT '',
              created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_students_nisn ON students(nisn);
            CREATE INDEX IF NOT EXISTS idx_students_nis ON students(nis);
            CREATE INDEX IF NOT EXISTS idx_students_kelas ON students(kelas_id);
            CREATE INDEX IF NOT EXISTS idx_students_status ON students(status);

            CREATE TABLE IF NOT EXISTS gates (
              id INTEGER PRIMARY KEY,
              nama_gerbang TEXT NOT NULL,
              lokasi TEXT NOT NULL,
              tipe TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS cameras (
              id INTEGER PRIMARY KEY,
              nama_kamera TEXT NOT NULL,
              gate_id INTEGER NOT NULL,
              rtsp_url TEXT NOT NULL,
              resolusi TEXT NOT NULL,
              fps INTEGER NOT NULL,
              aktif INTEGER NOT NULL,
              status TEXT NOT NULL,
              last_error TEXT,
              last_online_at TEXT,
              min_face_size INTEGER,
              max_face_size INTEGER,
              capture_max_width INTEGER
            );
            CREATE TABLE IF NOT EXISTS schedules (
              id INTEGER PRIMARY KEY,
              jurusan_id INTEGER,
              hari INTEGER NOT NULL,
              jam_masuk_mulai TEXT NOT NULL,
              jam_masuk_selesai TEXT NOT NULL,
              jam_keluar_mulai TEXT NOT NULL,
              jam_keluar_selesai TEXT NOT NULL,
              toleransi_terlambat_menit INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS kelas_overrides (
              id INTEGER PRIMARY KEY,
              kelas_id INTEGER NOT NULL,
              hari INTEGER NOT NULL,
              jam_masuk_mulai TEXT NOT NULL,
              jam_masuk_selesai TEXT NOT NULL,
              jam_keluar_mulai TEXT NOT NULL,
              jam_keluar_selesai TEXT NOT NULL,
              alasan TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS schedule_exceptions (
              id INTEGER PRIMARY KEY,
              tanggal TEXT NOT NULL,
              scope TEXT NOT NULL,
              ref_id INTEGER,
              tipe TEXT NOT NULL,
              catatan TEXT NOT NULL,
              jam_masuk_override TEXT,
              jam_keluar_override TEXT
            );
            CREATE TABLE IF NOT EXISTS attendance_logs (
              id INTEGER PRIMARY KEY,
              student_id INTEGER NOT NULL,
              gate_id INTEGER NOT NULL,
              camera_id INTEGER NOT NULL,
              timestamp TEXT NOT NULL,
              tipe TEXT NOT NULL,
              status TEXT NOT NULL,
              is_manual_override INTEGER NOT NULL DEFAULT 0,
              similarity_score REAL,
              snapshot_path TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_att_logs_student_tipe ON attendance_logs(student_id, tipe, timestamp DESC);
            CREATE INDEX IF NOT EXISTS idx_att_logs_ts ON attendance_logs(timestamp DESC);

            CREATE TABLE IF NOT EXISTS daily_attendance (
              id INTEGER PRIMARY KEY,
              student_id INTEGER NOT NULL,
              tanggal TEXT NOT NULL,
              jam_masuk TEXT,
              jam_keluar TEXT,
              status TEXT NOT NULL,
              manual_override_by INTEGER,
              manual_override_at TEXT,
              catatan TEXT,
              UNIQUE(student_id, tanggal)
            );
            CREATE INDEX IF NOT EXISTS idx_daily_att_tanggal ON daily_attendance(tanggal, status);

            CREATE TABLE IF NOT EXISTS anonymous_clusters (
              id INTEGER PRIMARY KEY,
              centroid BLOB,
              hit_count INTEGER NOT NULL,
              distinct_days INTEGER NOT NULL,
              first_seen TEXT NOT NULL,
              last_seen TEXT NOT NULL,
              best_snapshot_path TEXT NOT NULL,
              best_quality_score REAL NOT NULL,
              best_embedding BLOB,
              hit_snapshots_json TEXT NOT NULL DEFAULT '[]',
              status TEXT NOT NULL,
              named_student_id INTEGER,
              last_camera_id INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_clusters_status ON anonymous_clusters(status, last_seen);

            CREATE TABLE IF NOT EXISTS visitors (
              id INTEGER PRIMARY KEY,
              nama TEXT NOT NULL,
              kategori TEXT NOT NULL,
              snapshot_path TEXT NOT NULL,
              catatan TEXT NOT NULL,
              created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS face_update_history (
              id INTEGER PRIMARY KEY,
              student_id INTEGER NOT NULL,
              version INTEGER NOT NULL,
              embedding BLOB,
              quality_score REAL NOT NULL,
              snapshot_path TEXT NOT NULL,
              created_at TEXT NOT NULL,
              approved_by INTEGER,
              approved_at TEXT,
              is_canonical INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_face_hist_student ON face_update_history(student_id, version DESC);

            CREATE TABLE IF NOT EXISTS face_update_reviews (
              id INTEGER PRIMARY KEY,
              student_id INTEGER NOT NULL,
              month INTEGER NOT NULL,
              year INTEGER NOT NULL,
              candidate_snapshots_json TEXT NOT NULL,
              current_quality REAL NOT NULL,
              best_new_quality REAL NOT NULL,
              status TEXT NOT NULL,
              reviewed_by INTEGER,
              reviewed_at TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_face_rev_status ON face_update_reviews(status, student_id);

            CREATE TABLE IF NOT EXISTS wa_queue (
              id INTEGER PRIMARY KEY,
              student_id INTEGER,
              phone TEXT NOT NULL,
              payload_json TEXT NOT NULL,
              status TEXT NOT NULL,
              retry_count INTEGER NOT NULL DEFAULT 0,
              scheduled_at TEXT NOT NULL,
              sent_at TEXT,
              error_msg TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_wa_queue_status ON wa_queue(status, scheduled_at);

            CREATE TABLE IF NOT EXISTS wa_accounts (
              id INTEGER PRIMARY KEY,
              provider TEXT NOT NULL,
              phone_number TEXT NOT NULL,
              api_key TEXT NOT NULL,
              status TEXT NOT NULL,
              daily_count INTEGER NOT NULL,
              hourly_count INTEGER NOT NULL,
              last_reset_at TEXT NOT NULL,
              created_at TEXT NOT NULL,
              qr_connected INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS wa_templates (
              id INTEGER PRIMARY KEY,
              code TEXT NOT NULL,
              name TEXT NOT NULL,
              template_text TEXT NOT NULL,
              is_active INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE IF NOT EXISTS notifications (
              id INTEGER PRIMARY KEY,
              user_id INTEGER,
              role_target TEXT NOT NULL,
              type TEXT NOT NULL,
              title TEXT NOT NULL,
              message TEXT NOT NULL,
              is_read INTEGER NOT NULL DEFAULT 0,
              created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS guest_access_logs (
              id INTEGER PRIMARY KEY,
              ip TEXT NOT NULL,
              timestamp TEXT NOT NULL,
              success INTEGER NOT NULL,
              nisn_attempted TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_guest_logs_ip ON guest_access_logs(ip, timestamp DESC);

            CREATE TABLE IF NOT EXISTS settings (
              key TEXT PRIMARY KEY,
              value_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS detection_stats (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              camera_id INTEGER NOT NULL,
              window_start TEXT NOT NULL,
              window_end TEXT NOT NULL,
              total_raw INTEGER NOT NULL DEFAULT 0,
              dropped_confidence INTEGER NOT NULL DEFAULT 0,
              dropped_landmark INTEGER NOT NULL DEFAULT 0,
              dropped_size INTEGER NOT NULL DEFAULT 0,
              dropped_blur INTEGER NOT NULL DEFAULT 0,
              dropped_pose INTEGER NOT NULL DEFAULT 0,
              passed_embedding INTEGER NOT NULL DEFAULT 0,
              created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_det_stats_cam ON detection_stats(camera_id, id DESC);
            "#,
        )?;

        ensure_column(&conn, "attendance_logs", "snapshot_path", "TEXT")?;
        ensure_column(
            &conn,
            "anonymous_clusters",
            "hit_snapshots_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(&conn, "cameras", "min_face_size", "INTEGER")?;
        ensure_column(&conn, "cameras", "max_face_size", "INTEGER")?;
        ensure_column(&conn, "cameras", "capture_max_width", "INTEGER")?;
        ensure_column(&conn, "wa_accounts", "label", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "wa_accounts", "gateway_account_id", "INTEGER")?;
        ensure_column(&conn, "wa_accounts", "last_error", "TEXT")?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn has_active_admin_user(&self) -> Result<bool> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT password_hash FROM users WHERE role = 'ADMIN' AND is_active = 1",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            if row?.contains(':') {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn get_user_by_id(&self, user_id: i64) -> Result<Option<UserRecord>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT id, name, email, role, is_active, password_hash FROM users WHERE id = ?1",
            params![user_id],
            |r| {
                Ok(UserRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    email: r.get(2)?,
                    role: r.get(3)?,
                    is_active: r.get::<_, i64>(4)? != 0,
                    password_hash: r.get(5)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_user_by_email(&self, email: &str) -> Result<Option<UserRecord>> {
        let normalized = email.trim().to_ascii_lowercase();
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.query_row(
            "SELECT id, name, email, role, is_active, password_hash FROM users WHERE LOWER(email) = ?1",
            params![normalized],
            |r| {
                Ok(UserRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    email: r.get(2)?,
                    role: r.get(3)?,
                    is_active: r.get::<_, i64>(4)? != 0,
                    password_hash: r.get(5)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn initialize_setup(
        &self,
        school_name: &str,
        admin_name: &str,
        admin_email: &str,
        admin_hash: &str,
        bk: Option<(&str, &str, &str)>,
    ) -> Result<UserRecord> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;

        let next_user_id: i64 = tx.query_row(
            "SELECT COALESCE(MAX(id), 0) + 1 FROM users",
            [],
            |r| r.get(0),
        )?;

        tx.execute(
            "INSERT INTO users (id, name, email, role, is_active, password_hash) VALUES (?1, ?2, ?3, 'ADMIN', 1, ?4)",
            params![next_user_id, admin_name, admin_email, admin_hash],
        )?;

        if let Some((bk_name, bk_email, bk_hash)) = bk {
            let bk_id = next_user_id + 1;
            tx.execute(
                "INSERT INTO users (id, name, email, role, is_active, password_hash) VALUES (?1, ?2, ?3, 'BK', 1, ?4)",
                params![bk_id, bk_name, bk_email, bk_hash],
            )?;
        }

        let existing_settings: Option<String> = tx
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'app_settings'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut settings_obj = existing_settings
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(|v| v.is_object())
            .unwrap_or_else(|| serde_json::json!({}));

        if let Some(map) = settings_obj.as_object_mut() {
            map.insert(
                "school_name".to_string(),
                Value::String(school_name.to_string()),
            );
            map.insert("production_mode".to_string(), Value::Bool(true));
        }

        tx.execute(
            "INSERT INTO settings (key, value_json) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![serde_json::to_string(&settings_obj)?],
        )?;

        tx.commit()?;

        Ok(UserRecord {
            id: next_user_id,
            name: admin_name.to_string(),
            email: admin_email.to_string(),
            role: "ADMIN".to_string(),
            is_active: true,
            password_hash: admin_hash.to_string(),
        })
    }

    pub fn update_user_password(&self, user_id: i64, new_hash: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![new_hash, user_id],
        )?;
        Ok(())
    }

    pub fn create_auth_session(&self, user_id: i64) -> Result<(String, i64)> {
        let mut raw = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut raw);
        let token = hex::encode(raw);
        let expires_at = now_epoch_ms() + 24 * 3_600_000;
        let created_at = Utc::now().to_rfc3339();

        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO auth_sessions (token, user_id, expires_at, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![token, user_id, expires_at, created_at],
        )?;
        Ok((token, expires_at))
    }

    pub fn get_session_user_id(&self, token: &str) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let row: Option<(i64, i64)> = conn
            .query_row(
                "SELECT user_id, expires_at FROM auth_sessions WHERE token = ?1",
                params![token],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((user_id, expires_at)) = row else {
            return Ok(None);
        };
        if expires_at < now_epoch_ms() {
            conn.execute("DELETE FROM auth_sessions WHERE token = ?1", params![token])?;
            return Ok(None);
        }
        Ok(Some(user_id))
    }

    pub fn delete_auth_session(&self, token: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute("DELETE FROM auth_sessions WHERE token = ?1", params![token])?;
        Ok(())
    }

    pub fn get_settings_summary(&self) -> Result<(String, bool)> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'app_settings'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(txt) = raw {
            if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                let school_name = v
                    .get("school_name")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("SMK Negeri Unggulan")
                    .to_string();
                let prod = v
                    .get("production_mode")
                    .and_then(|x| x.as_bool())
                    .unwrap_or(true);
                return Ok((school_name, prod));
            }
        }
        Ok(("SMK Negeri Unggulan".to_string(), true))
    }

    pub fn get_today_stats(&self, date_wib: &str) -> Result<(i64, i64, i64, i64)> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let like_prefix = format!("{date_wib}%");
        let logs_today: i64 = conn.query_row(
            "SELECT COUNT(*) FROM attendance_logs WHERE timestamp LIKE ?1",
            params![like_prefix],
            |r| r.get(0),
        )?;
        let daily_today: i64 = conn.query_row(
            "SELECT COUNT(*) FROM daily_attendance WHERE tanggal = ?1",
            params![date_wib],
            |r| r.get(0),
        )?;
        let pending_clusters: i64 = conn.query_row(
            "SELECT COUNT(*) FROM anonymous_clusters WHERE status = 'PENDING'",
            [],
            |r| r.get(0),
        )?;
        let ready_clusters: i64 = conn.query_row(
            "SELECT COUNT(*) FROM anonymous_clusters WHERE status = 'READY'",
            [],
            |r| r.get(0),
        )?;
        Ok((logs_today, daily_today, pending_clusters, ready_clusters))
    }
}

fn ensure_column(conn: &Connection, table: &str, column: &str, ddl: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    if !cols.iter().any(|c| c == column) {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {ddl};"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_schema_creation_and_session_lifecycle() {
        let tmp = TempDir::new().unwrap();
        let db = DbPool::open(&tmp.path().join("absensi.sqlite")).unwrap();
        assert!(!db.has_active_admin_user().unwrap());

        let admin = db
            .initialize_setup(
                "SMKN 1 Contoh",
                "Admin Utama",
                "admin@smkn1.sch.id",
                "salt:hash",
                None,
            )
            .unwrap();
        assert!(db.has_active_admin_user().unwrap());

        let (school_name, prod) = db.get_settings_summary().unwrap();
        assert_eq!(school_name, "SMKN 1 Contoh");
        assert!(prod);

        let (token, _) = db.create_auth_session(admin.id).unwrap();
        assert_eq!(db.get_session_user_id(&token).unwrap(), Some(admin.id));

        db.delete_auth_session(&token).unwrap();
        assert_eq!(db.get_session_user_id(&token).unwrap(), None);
    }
}
