use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
};

use anyhow::{Context, Result};
use chrono::Utc;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{
    config::now_epoch_ms,
    excel::{
        classify_academic_transition, clean_excel_code, normalize_excel_birth_date,
        normalize_student_status, normalize_wa_phone, parse_kelas_hierarchy, ImportCell,
    },
    face_ai::ClusterCentroidIndex,
};

const DAILY_WINDOW_DAYS: i64 = 180;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JurusanRecord {
    pub id: i64,
    pub kode: String,
    pub nama: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KelasRecord {
    pub id: i64,
    pub jurusan_id: i64,
    pub tingkat: String,
    pub nama: String,
    pub shift: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudentRecord {
    pub id: i64,
    pub nis: String,
    pub nisn: String,
    pub nama: String,
    pub nickname: String,
    pub kelas_id: i64,
    pub tanggal_lahir: String,
    pub status: String,
    pub embedding: Option<Vec<f32>>,
    pub embedding_quality_score: f64,
    pub embedding_updated_at: Option<String>,
    pub foto_ref: Option<String>,
    pub wa_ortu: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AutocompleteStudentItem {
    pub id: i64,
    pub nama: String,
    pub nisn: String,
    pub nis: String,
    pub kelas: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcademicTransitionItem {
    pub nisn: String,
    pub nama: String,
    pub old_kelas: String,
    pub new_kelas: String,
    pub transition: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportExcelSummary {
    pub ok: bool,
    pub total: usize,
    pub imported: usize,
    pub updated: usize,
    pub skipped: usize,
    pub promoted: usize,
    pub retained: usize,
    pub transferred: usize,
    pub graduated: usize,
    pub created_classes: Vec<String>,
    pub transitions: Vec<AcademicTransitionItem>,
    pub errors: Vec<String>,
    pub has_changes: bool,
    pub recent_names: Vec<String>,
}

#[derive(Debug)]
pub enum DbOpError {
    BadRequest(String),
    NotFound(String),
    Conflict(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for DbOpError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

impl From<rusqlite::Error> for DbOpError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(err.into())
    }
}

#[derive(Clone)]
pub struct DbPool {
    pub(crate) conn: Arc<Mutex<Connection>>,
    version: Arc<AtomicU64>,
    pub(crate) cluster_index: Arc<RwLock<ClusterCentroidIndex>>,
}

impl DbPool {
    pub fn open(sqlite_path: &Path) -> Result<Self> {
        let conn = init_sqlite_connection(sqlite_path)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            version: Arc::new(AtomicU64::new(1)),
            cluster_index: Arc::new(RwLock::new(ClusterCentroidIndex::default())),
        })
    }
}

pub(crate) fn init_sqlite_connection(sqlite_path: &Path) -> Result<Connection> {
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

            CREATE TABLE IF NOT EXISTS face_rejection_logs (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              created_at TEXT NOT NULL,
              camera_id INTEGER NOT NULL DEFAULT 0,
              camera_name TEXT NOT NULL DEFAULT '',
              stage TEXT NOT NULL,
              pass_mode TEXT NOT NULL DEFAULT 'ROI_320',
              reason_code TEXT NOT NULL,
              reason_label TEXT NOT NULL,
              measured_value REAL NOT NULL DEFAULT 0,
              threshold_value REAL NOT NULL DEFAULT 0,
              operator TEXT NOT NULL DEFAULT '<',
              unit TEXT NOT NULL DEFAULT '',
              metrics_json TEXT NOT NULL DEFAULT '{}',
              detail_text TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS idx_face_rej_stage ON face_rejection_logs(stage, id DESC);
            CREATE INDEX IF NOT EXISTS idx_face_rej_reason ON face_rejection_logs(reason_code, id DESC);
            CREATE INDEX IF NOT EXISTS idx_face_rej_cam ON face_rejection_logs(camera_id, id DESC);

            CREATE TABLE IF NOT EXISTS api_keys (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              app_name TEXT NOT NULL DEFAULT 'SAS_LMS',
              label TEXT NOT NULL,
              key_prefix TEXT NOT NULL,
              key_hash TEXT NOT NULL UNIQUE,
              scopes_json TEXT NOT NULL DEFAULT '[]',
              is_active INTEGER NOT NULL DEFAULT 1,
              expires_at TEXT,
              last_used_at TEXT,
              last_used_ip TEXT,
              request_count INTEGER NOT NULL DEFAULT 0,
              created_by INTEGER,
              created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_api_keys_app ON api_keys(app_name, is_active);

            CREATE TABLE IF NOT EXISTS student_external_mappings (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              provider TEXT NOT NULL DEFAULT 'SAS_LMS',
              student_id INTEGER NOT NULL,
              external_id TEXT NOT NULL,
              external_nisn TEXT NOT NULL DEFAULT '',
              external_nis TEXT NOT NULL DEFAULT '',
              external_nama TEXT NOT NULL DEFAULT '',
              external_kelas TEXT NOT NULL DEFAULT '',
              match_method TEXT NOT NULL DEFAULT 'MANUAL',
              match_confidence REAL NOT NULL DEFAULT 1.0,
              synced_at TEXT NOT NULL,
              metadata_json TEXT NOT NULL DEFAULT '{}',
              UNIQUE(provider, student_id),
              UNIQUE(provider, external_id)
            );
            CREATE INDEX IF NOT EXISTS idx_ext_map_provider ON student_external_mappings(provider, student_id);

            CREATE TABLE IF NOT EXISTS integration_sync_logs (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              provider TEXT NOT NULL DEFAULT 'SAS_LMS',
              direction TEXT NOT NULL,
              action TEXT NOT NULL,
              status TEXT NOT NULL,
              summary_json TEXT NOT NULL DEFAULT '{}',
              http_status INTEGER,
              error_msg TEXT,
              created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_int_logs_provider ON integration_sync_logs(provider, id DESC);
            "#,
        )?;

        ensure_column(&conn, "attendance_logs", "snapshot_path", "TEXT")?;
        ensure_column(
            &conn,
            "anonymous_clusters",
            "hit_snapshots_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column(
            &conn,
            "anonymous_clusters",
            "last_hit_at",
            "INTEGER DEFAULT NULL",
        )?;
        ensure_column(
            &conn,
            "anonymous_clusters",
            "last_hit_camera_id",
            "INTEGER DEFAULT NULL",
        )?;
        ensure_column(&conn, "cameras", "min_face_size", "INTEGER")?;
        ensure_column(&conn, "cameras", "max_face_size", "INTEGER")?;
        ensure_column(&conn, "cameras", "capture_max_width", "INTEGER")?;
        ensure_column(&conn, "wa_accounts", "label", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "wa_accounts", "gateway_account_id", "INTEGER")?;
        ensure_column(&conn, "wa_accounts", "last_error", "TEXT")?;

    ensure_initial_seed(&conn)?;
    migrate_settings_v2(&conn)?;
    migrate_settings_v3(&conn)?;
    migrate_settings_v4(&conn)?;
    migrate_native_resolution_v1(&conn)?;

    Ok(conn)
}

impl DbPool {
    pub fn get_db_version(&self) -> u64 {
        self.version.load(Ordering::Relaxed)
    }

    pub(crate) fn bump_version(&self) {
        self.version.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn upsert_cluster_in_index(&self, cluster_id: i64, centroid: &[f32]) {
        let mut idx = self
            .cluster_index
            .write()
            .unwrap_or_else(|e| e.into_inner());
        idx.upsert(cluster_id, centroid);
    }

    pub(crate) fn remove_cluster_from_index(&self, cluster_id: i64) {
        let mut idx = self
            .cluster_index
            .write()
            .unwrap_or_else(|e| e.into_inner());
        idx.remove(cluster_id);
    }

    pub(crate) fn invalidate_cluster_index(&self) {
        let mut idx = self
            .cluster_index
            .write()
            .unwrap_or_else(|e| e.into_inner());
        idx.clear();
    }

    #[cfg(test)]
    pub(crate) fn cluster_index_stats(&self) -> (bool, usize) {
        let idx = self
            .cluster_index
            .read()
            .unwrap_or_else(|e| e.into_inner());
        (idx.is_initialized(), idx.len())
    }

    pub(crate) fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        f(&conn)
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
            .unwrap_or_else(default_settings_json);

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
        drop(conn);
        self.bump_version();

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
        {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            conn.execute(
                "UPDATE users SET password_hash = ?1 WHERE id = ?2",
                params![new_hash, user_id],
            )?;
        }
        self.bump_version();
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

    pub fn touch_auth_session_if_expiring_soon(
        &self,
        token: &str,
        min_remaining_ms: i64,
        extend_ms: i64,
    ) -> Result<bool> {
        let now_ms = now_epoch_ms();
        let threshold = now_ms + min_remaining_ms.max(0);
        let new_expires = now_ms + extend_ms.max(60_000);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let changed = conn.execute(
            "UPDATE auth_sessions SET expires_at = ?1 WHERE token = ?2 AND expires_at >= ?3 AND expires_at < ?4",
            params![new_expires, token, now_ms, threshold],
        )?;
        Ok(changed > 0)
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

    // =========================================================================
    // MODUL 2: USERS, JURUSAN, KELAS, STUDENTS, IMPORT & BOOTSTRAP
    // =========================================================================

    pub fn create_user(
        &self,
        name: &str,
        email: &str,
        role: &str,
        password_hash: &str,
    ) -> Result<(), DbOpError> {
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let exists: i64 = tx.query_row(
                "SELECT COUNT(*) FROM users WHERE LOWER(email) = ?1",
                params![email],
                |r| r.get(0),
            )?;
            if exists > 0 {
                return Err(DbOpError::Conflict("Email sudah terdaftar.".to_string()));
            }
            let next_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM users", [], |r| r.get(0))?;
            tx.execute(
                "INSERT INTO users (id, name, email, role, is_active, password_hash) VALUES (?1, ?2, ?3, ?4, 1, ?5)",
                params![next_id, name, email, role, password_hash],
            )?;
            tx.commit()?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn toggle_user(&self, user_id: i64) -> Result<bool, DbOpError> {
        let changed = {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let affected = conn.execute(
                "UPDATE users SET is_active = CASE WHEN is_active = 1 THEN 0 ELSE 1 END WHERE id = ?1",
                params![user_id],
            )?;
            affected > 0
        };
        if changed {
            self.bump_version();
        }
        Ok(changed)
    }

    pub fn list_jurusans_and_kelas(&self) -> Result<(Vec<JurusanRecord>, Vec<KelasRecord>)> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let jurusans = read_jurusans_conn(&conn)?;
        let kelas = read_kelas_conn(&conn)?;
        Ok((jurusans, kelas))
    }

    pub fn create_jurusan(&self, kode: &str, nama: &str) -> Result<JurusanRecord, DbOpError> {
        let jur = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let exists: i64 = tx.query_row(
                "SELECT COUNT(*) FROM jurusans WHERE UPPER(kode) = ?1",
                params![kode],
                |r| r.get(0),
            )?;
            if exists > 0 {
                return Err(DbOpError::Conflict(format!(
                    "Kode jurusan {kode} sudah ada."
                )));
            }
            let next_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM jurusans", [], |r| {
                    r.get(0)
                })?;
            tx.execute(
                "INSERT INTO jurusans (id, kode, nama) VALUES (?1, ?2, ?3)",
                params![next_id, kode, nama],
            )?;
            tx.commit()?;
            JurusanRecord {
                id: next_id,
                kode: kode.to_string(),
                nama: nama.to_string(),
            }
        };
        self.bump_version();
        Ok(jur)
    }

    pub fn delete_jurusan(&self, jurusan_id: i64) -> Result<(), DbOpError> {
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let student_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM students s INNER JOIN kelas k ON s.kelas_id = k.id WHERE k.jurusan_id = ?1",
                params![jurusan_id],
                |r| r.get(0),
            )?;
            if student_count > 0 {
                return Err(DbOpError::Conflict(format!(
                    "Tidak dapat menghapus jurusan karena masih memiliki {student_count} siswa aktif/terdaftar. Pindahkan atau hapus siswa terlebih dahulu."
                )));
            }
            tx.execute(
                "DELETE FROM kelas WHERE jurusan_id = ?1",
                params![jurusan_id],
            )?;
            tx.execute(
                "DELETE FROM schedules WHERE jurusan_id = ?1",
                params![jurusan_id],
            )?;
            tx.execute("DELETE FROM jurusans WHERE id = ?1", params![jurusan_id])?;
            tx.commit()?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn create_kelas(
        &self,
        jurusan_id: i64,
        tingkat: &str,
        nama: &str,
        shift: &str,
    ) -> Result<KelasRecord, DbOpError> {
        let kelas = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let exists: i64 = tx.query_row(
                "SELECT COUNT(*) FROM kelas WHERE LOWER(nama) = LOWER(?1)",
                params![nama],
                |r| r.get(0),
            )?;
            if exists > 0 {
                return Err(DbOpError::Conflict(format!(
                    "Kelas \"{nama}\" sudah terdaftar."
                )));
            }
            let next_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM kelas", [], |r| r.get(0))?;
            tx.execute(
                "INSERT INTO kelas (id, jurusan_id, tingkat, nama, shift) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![next_id, jurusan_id, tingkat, nama, shift],
            )?;
            tx.commit()?;
            KelasRecord {
                id: next_id,
                jurusan_id,
                tingkat: tingkat.to_string(),
                nama: nama.to_string(),
                shift: shift.to_string(),
            }
        };
        self.bump_version();
        Ok(kelas)
    }

    pub fn delete_kelas(&self, kelas_id: i64) -> Result<(), DbOpError> {
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let student_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM students WHERE kelas_id = ?1",
                params![kelas_id],
                |r| r.get(0),
            )?;
            if student_count > 0 {
                return Err(DbOpError::Conflict(format!(
                    "Kelas masih memiliki {student_count} siswa. Pindahkan siswa terlebih dahulu."
                )));
            }
            tx.execute(
                "DELETE FROM kelas_overrides WHERE kelas_id = ?1",
                params![kelas_id],
            )?;
            tx.execute("DELETE FROM kelas WHERE id = ?1", params![kelas_id])?;
            tx.commit()?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn autocomplete_students(&self, q_lower: &str) -> Result<Vec<AutocompleteStudentItem>> {
        if q_lower.chars().count() < 3 {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let pattern = format!("%{q_lower}%");
        let mut stmt = conn.prepare(
            "SELECT s.id, s.nama, s.nisn, s.nis, COALESCE(k.nama, '-') AS kelas_nama
             FROM students s
             LEFT JOIN kelas k ON s.kelas_id = k.id
             WHERE LOWER(s.nama) LIKE ?1 OR LOWER(s.nisn) LIKE ?1 OR LOWER(s.nis) LIKE ?1
             ORDER BY s.id ASC
             LIMIT 15",
        )?;
        let rows = stmt
            .query_map(params![pattern], |r| {
                Ok(AutocompleteStudentItem {
                    id: r.get(0)?,
                    nama: r.get(1)?,
                    nisn: r.get(2)?,
                    nis: r.get(3)?,
                    kelas: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn create_student(
        &self,
        nis: &str,
        nisn: &str,
        nama: &str,
        nickname: &str,
        kelas_id: i64,
        tanggal_lahir: &str,
        status: &str,
        wa_ortu: &str,
    ) -> Result<StudentRecord, DbOpError> {
        let student = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let dup: i64 = tx.query_row(
                "SELECT COUNT(*) FROM students WHERE nis = ?1 OR nisn = ?2",
                params![nis, nisn],
                |r| r.get(0),
            )?;
            if dup > 0 {
                return Err(DbOpError::Conflict(
                    "NIS atau NISN sudah terdaftar.".to_string(),
                ));
            }
            let next_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM students", [], |r| {
                    r.get(0)
                })?;
            let created_at = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO students (
                    id, nis, nisn, nama, nickname, kelas_id, tanggal_lahir, status,
                    embedding, embedding_quality_score, embedding_updated_at, foto_ref, wa_ortu, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 0, NULL, NULL, ?9, ?10)",
                params![
                    next_id,
                    nis,
                    nisn,
                    nama,
                    nickname,
                    kelas_id,
                    tanggal_lahir,
                    status,
                    wa_ortu,
                    created_at
                ],
            )?;
            tx.commit()?;
            StudentRecord {
                id: next_id,
                nis: nis.to_string(),
                nisn: nisn.to_string(),
                nama: nama.to_string(),
                nickname: nickname.to_string(),
                kelas_id,
                tanggal_lahir: tanggal_lahir.to_string(),
                status: status.to_string(),
                embedding: None,
                embedding_quality_score: 0.0,
                embedding_updated_at: None,
                foto_ref: None,
                wa_ortu: wa_ortu.to_string(),
                created_at,
            }
        };
        self.bump_version();
        Ok(student)
    }

    pub fn update_student(
        &self,
        student_id: i64,
        nama: Option<String>,
        nickname: Option<String>,
        kelas_id: Option<i64>,
        tanggal_lahir: Option<String>,
        status: Option<String>,
        wa_ortu: Option<String>,
    ) -> Result<StudentRecord, DbOpError> {
        let updated = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let mut st = read_student_by_id_tx(&tx, student_id)?
                .ok_or_else(|| DbOpError::NotFound("Siswa tidak ditemukan.".to_string()))?;

            if let Some(v) = nama {
                st.nama = v;
            }
            if let Some(v) = nickname {
                st.nickname = v;
            }
            if let Some(v) = kelas_id {
                st.kelas_id = v;
            }
            if let Some(v) = tanggal_lahir {
                st.tanggal_lahir = v;
            }
            if let Some(v) = status {
                st.status = v;
            }
            if let Some(v) = wa_ortu {
                st.wa_ortu = v;
            }

            tx.execute(
                "UPDATE students
                 SET nama = ?1, nickname = ?2, kelas_id = ?3, tanggal_lahir = ?4, status = ?5, wa_ortu = ?6
                 WHERE id = ?7",
                params![
                    st.nama,
                    st.nickname,
                    st.kelas_id,
                    st.tanggal_lahir,
                    st.status,
                    st.wa_ortu,
                    st.id
                ],
            )?;
            tx.commit()?;
            st
        };
        self.bump_version();
        Ok(updated)
    }

    pub fn delete_student(&self, student_id: i64) -> Result<(), DbOpError> {
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM daily_attendance WHERE student_id = ?1",
                params![student_id],
            )?;
            tx.execute(
                "DELETE FROM attendance_logs WHERE student_id = ?1",
                params![student_id],
            )?;
            tx.execute(
                "DELETE FROM face_update_history WHERE student_id = ?1",
                params![student_id],
            )?;
            tx.execute(
                "DELETE FROM face_update_reviews WHERE student_id = ?1",
                params![student_id],
            )?;
            tx.execute(
                "DELETE FROM wa_queue WHERE student_id = ?1",
                params![student_id],
            )?;
            tx.execute(
                "DELETE FROM student_external_mappings WHERE student_id = ?1",
                params![student_id],
            )?;
            tx.execute("DELETE FROM students WHERE id = ?1", params![student_id])?;
            tx.commit()?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn import_students_batch(
        &self,
        rows: &[HashMap<String, ImportCell>],
        update_existing: bool,
        mark_missing_graduated: bool,
    ) -> Result<ImportExcelSummary, DbOpError> {
        let summary = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;

            let mut jurusans = read_jurusans_conn(&tx)?;
            let mut kelas_list = read_kelas_conn(&tx)?;
            let mut next_jur_id = jurusans.iter().map(|j| j.id).max().unwrap_or(0) + 1;
            let mut next_kelas_id = kelas_list.iter().map(|k| k.id).max().unwrap_or(0) + 1;
            let mut next_student_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM students", [], |r| {
                    r.get(0)
                })?;

            // Index existing students by nisn & nis
            struct ExistingStu {
                id: i64,
                nis: String,
                nisn: String,
                nama: String,
                kelas_id: i64,
                tanggal_lahir: String,
                status: String,
                wa_ortu: String,
            }
            let existing_list: Vec<ExistingStu> = {
                let mut stmt = tx.prepare(
                    "SELECT id, nis, nisn, nama, kelas_id, tanggal_lahir, status, wa_ortu FROM students ORDER BY id ASC",
                )?;
                let collected = stmt
                    .query_map([], |r| {
                        Ok(ExistingStu {
                            id: r.get(0)?,
                            nis: r.get(1)?,
                            nisn: r.get(2)?,
                            nama: r.get(3)?,
                            kelas_id: r.get(4)?,
                            tanggal_lahir: r.get(5)?,
                            status: r.get(6)?,
                            wa_ortu: r.get(7)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                collected
            };
            let mut existing_by_nisn: HashMap<String, usize> = HashMap::new();
            let mut existing_by_nis: HashMap<String, usize> = HashMap::new();
            let mut existing_vec = existing_list;
            for (idx, s) in existing_vec.iter().enumerate() {
                if !s.nisn.trim().is_empty() {
                    existing_by_nisn.insert(s.nisn.trim().to_string(), idx);
                }
                if !s.nis.trim().is_empty() {
                    existing_by_nis.insert(s.nis.trim().to_string(), idx);
                }
            }

            let mut imported = 0usize;
            let mut updated = 0usize;
            let mut skipped = 0usize;
            let mut promoted = 0usize;
            let mut retained = 0usize;
            let mut transferred = 0usize;
            let mut graduated = 0usize;
            let mut created_classes = Vec::new();
            let mut errors = Vec::new();
            let mut transitions = Vec::new();
            let mut seen_student_ids = HashSet::new();
            let mut recent_names = Vec::new();

            let pick_cell = |row: &HashMap<String, ImportCell>, keys: &[&str]| -> ImportCell {
                for k in keys {
                    if let Some(cell) = row.get(*k) {
                        if !cell.is_empty() {
                            return cell.clone();
                        }
                    }
                }
                ImportCell::Empty
            };

            for (i, row) in rows.iter().enumerate() {
                let row_num = row
                    .get("__ROW_NUM")
                    .and_then(|c| match c {
                        ImportCell::Number(n) if n.is_finite() && *n >= 1.0 => Some(*n as usize),
                        _ => None,
                    })
                    .unwrap_or(i + 2);
                let nis = clean_excel_code(
                    &pick_cell(
                        row,
                        &["NIS", "NO_INDUK", "NIPD", "NOMOR_INDUK", "NO_INDUK_SISWA", "NIS_SISWA"],
                    )
                    .to_trimmed_string(),
                );
                let nisn = clean_excel_code(
                    &pick_cell(row, &["NISN", "NO_NISN", "NOMOR_NISN"]).to_trimmed_string(),
                );
                let nama = pick_cell(
                    row,
                    &[
                        "NAMA",
                        "NAMA_LENGKAP",
                        "NAMA_SISWA",
                        "NAMA_PESERTA_DIDIK",
                        "PESERTA_DIDIK",
                        "FULL_NAME",
                    ],
                )
                .to_trimmed_string();
                let nickname_raw =
                    pick_cell(row, &["NICKNAME", "PANGGILAN", "NAMA_PANGGILAN"])
                        .to_trimmed_string();
                let kelas_raw = pick_cell(
                    row,
                    &[
                        "KELAS",
                        "NAMA_KELAS",
                        "ROMBEL",
                        "ROMBONGAN_BELAJAR",
                        "ROMBEL_SAAT_INI",
                        "KELAS_ROMBEL",
                        "KELAS_SAAT_INI",
                    ],
                )
                .to_trimmed_string();
                let tgl_cell = pick_cell(
                    row,
                    &["TANGGAL_LAHIR", "TGL_LAHIR", "LAHIR", "DOB", "BIRTH_DATE", "TGL_LHR"],
                );
                let status_raw =
                    pick_cell(row, &["STATUS", "STATUS_SISWA", "KEAKTIFAN"]).to_trimmed_string();
                let wa_raw = clean_excel_code(
                    &pick_cell(
                        row,
                        &[
                            "WA_ORTU",
                            "NO_WA",
                            "NO_WA_ORTU",
                            "WHATSAPP",
                            "HP_ORTU",
                            "NO_HP",
                            "NO_HP_ORTU",
                            "HP",
                            "NO_TELP",
                            "TELEPON",
                            "TELP_ORTU",
                            "WA",
                        ],
                    )
                    .to_trimmed_string(),
                );

                if nis.is_empty() && nisn.is_empty() && nama.is_empty() && kelas_raw.is_empty() {
                    continue;
                }
                if (nis.is_empty() && nisn.is_empty()) || nama.is_empty() || kelas_raw.is_empty() {
                    skipped += 1;
                    let mut missing = Vec::new();
                    if nis.is_empty() && nisn.is_empty() {
                        missing.push("NIS/NISN");
                    }
                    if nama.is_empty() {
                        missing.push("Nama");
                    }
                    if kelas_raw.is_empty() {
                        missing.push("Kelas");
                    }
                    let label = if nama.is_empty() {
                        String::new()
                    } else {
                        format!(" ({nama})")
                    };
                    errors.push(format!(
                        "Baris {row_num}{label}: Kolom wajib belum diisi ({}).",
                        missing.join(", ")
                    ));
                    continue;
                }

                let tanggal_lahir_opt = if tgl_cell.is_empty() {
                    None
                } else {
                    match normalize_excel_birth_date(&tgl_cell) {
                        Some(d) => Some(d),
                        None => {
                            skipped += 1;
                            errors.push(format!(
                                "Baris {row_num} ({nama}): Tanggal lahir \"{}\" tidak valid (gunakan YYYY-MM-DD, DD/MM/YYYY, atau 14 Mei 2009).",
                                tgl_cell.to_trimmed_string()
                            ));
                            continue;
                        }
                    }
                };

                let (tingkat, jurusan_kode, kelas_clean) = parse_kelas_hierarchy(&kelas_raw);
                let kelas_id = if let Some(k) = kelas_list
                    .iter()
                    .find(|k| k.nama.eq_ignore_ascii_case(&kelas_clean))
                {
                    k.id
                } else {
                    let jur_id = if let Some(j) = jurusans
                        .iter()
                        .find(|j| j.kode.eq_ignore_ascii_case(&jurusan_kode))
                    {
                        j.id
                    } else {
                        let new_j = JurusanRecord {
                            id: next_jur_id,
                            kode: jurusan_kode.clone(),
                            nama: format!("Jurusan {jurusan_kode}"),
                        };
                        next_jur_id += 1;
                        tx.execute(
                            "INSERT INTO jurusans (id, kode, nama) VALUES (?1, ?2, ?3)",
                            params![new_j.id, new_j.kode, new_j.nama],
                        )?;
                        let jid = new_j.id;
                        jurusans.push(new_j);
                        jid
                    };

                    let new_k = KelasRecord {
                        id: next_kelas_id,
                        jurusan_id: jur_id,
                        tingkat: tingkat.clone(),
                        nama: kelas_clean.clone(),
                        shift: "PAGI".to_string(),
                    };
                    next_kelas_id += 1;
                    tx.execute(
                        "INSERT INTO kelas (id, jurusan_id, tingkat, nama, shift) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![new_k.id, new_k.jurusan_id, new_k.tingkat, new_k.nama, new_k.shift],
                    )?;
                    let kid = new_k.id;
                    created_classes.push(new_k.nama.clone());
                    kelas_list.push(new_k);
                    kid
                };

                let wa_ortu = normalize_wa_phone(&wa_raw);
                let nickname = if nickname_raw.is_empty() {
                    nama.split(' ').next().unwrap_or(&nama).to_string()
                } else {
                    nickname_raw
                };

                let found_idx = if !nisn.is_empty() {
                    existing_by_nisn.get(&nisn).copied()
                } else {
                    None
                }
                .or_else(|| {
                    if !nis.is_empty() {
                        existing_by_nis.get(&nis).copied()
                    } else {
                        None
                    }
                });

                if let Some(idx) = found_idx {
                    let ex_id = existing_vec[idx].id;
                    let ex_old_kelas_id = existing_vec[idx].kelas_id;
                    let ex_old_wa = existing_vec[idx].wa_ortu.clone();
                    let ex_old_nis = existing_vec[idx].nis.clone();
                    let ex_old_nisn = existing_vec[idx].nisn.clone();
                    let ex_old_dob = existing_vec[idx].tanggal_lahir.clone();
                    let ex_old_status = existing_vec[idx].status.clone();
                    seen_student_ids.insert(ex_id);

                    if update_existing {
                        let final_nis = if nis.is_empty() { ex_old_nis } else { nis };
                        let final_nisn = if nisn.is_empty() { ex_old_nisn } else { nisn };
                        let final_dob = tanggal_lahir_opt.unwrap_or(ex_old_dob);
                        let final_status = if status_raw.is_empty() {
                            ex_old_status
                        } else {
                            normalize_student_status(&status_raw).to_string()
                        };
                        let old_kelas_nama = kelas_list
                            .iter()
                            .find(|k| k.id == ex_old_kelas_id)
                            .map(|k| k.nama.clone())
                            .unwrap_or_else(|| "-".to_string());
                        let transition = classify_academic_transition(
                            Some(&old_kelas_nama),
                            &kelas_clean,
                            &final_status,
                        );
                        match transition {
                            "NAIK_KELAS" => promoted += 1,
                            "TINGGAL_KELAS" => retained += 1,
                            "PINDAH_KELAS" => transferred += 1,
                            "LULUS" => graduated += 1,
                            _ => {}
                        }
                        if transitions.len() < 100 {
                            transitions.push(AcademicTransitionItem {
                                nisn: if final_nisn.is_empty() {
                                    final_nis.clone()
                                } else {
                                    final_nisn.clone()
                                },
                                nama: nama.clone(),
                                old_kelas: old_kelas_nama,
                                new_kelas: if final_status == "LULUS" {
                                    "LULUS".to_string()
                                } else {
                                    kelas_clean.clone()
                                },
                                transition: transition.to_string(),
                            });
                        }

                        let final_wa = if wa_ortu.is_empty() {
                            ex_old_wa
                        } else {
                            wa_ortu
                        };
                        tx.execute(
                            "UPDATE students
                             SET nis = ?1, nisn = ?2, nama = ?3, nickname = ?4,
                                 kelas_id = ?5, tanggal_lahir = ?6, status = ?7, wa_ortu = ?8
                             WHERE id = ?9",
                            params![
                                final_nis,
                                final_nisn,
                                nama,
                                nickname,
                                kelas_id,
                                final_dob,
                                final_status,
                                final_wa,
                                ex_id
                            ],
                        )?;
                        existing_vec[idx].nis = final_nis.clone();
                        existing_vec[idx].nisn = final_nisn.clone();
                        existing_vec[idx].nama = nama.clone();
                        existing_vec[idx].kelas_id = kelas_id;
                        existing_vec[idx].tanggal_lahir = final_dob;
                        existing_vec[idx].status = final_status;
                        existing_vec[idx].wa_ortu = final_wa;
                        if !final_nisn.is_empty() {
                            existing_by_nisn.insert(final_nisn, idx);
                        }
                        if !final_nis.is_empty() {
                            existing_by_nis.insert(final_nis, idx);
                        }
                        recent_names.push(nickname);
                        updated += 1;
                    } else {
                        skipped += 1;
                        let id_desc = match (nisn.is_empty(), nis.is_empty()) {
                            (false, false) => format!("NISN {nisn} / NIS {nis}"),
                            (false, true) => format!("NISN {nisn}"),
                            (true, false) => format!("NIS {nis}"),
                            (true, true) => "ID".to_string(),
                        };
                        errors.push(format!(
                            "Baris {row_num} ({nama}): {id_desc} sudah terdaftar."
                        ));
                    }
                    continue;
                }

                let tanggal_lahir = tanggal_lahir_opt.unwrap_or_else(|| "2008-01-01".to_string());
                let status = if status_raw.is_empty() {
                    "AKTIF".to_string()
                } else {
                    normalize_student_status(&status_raw).to_string()
                };

                let new_id = next_student_id;
                next_student_id += 1;
                seen_student_ids.insert(new_id);
                let created_at = Utc::now().to_rfc3339();
                tx.execute(
                    "INSERT INTO students (
                        id, nis, nisn, nama, nickname, kelas_id, tanggal_lahir, status,
                        embedding, embedding_quality_score, embedding_updated_at, foto_ref, wa_ortu, created_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 0, NULL, NULL, ?9, ?10)",
                    params![
                        new_id,
                        nis,
                        nisn,
                        nama,
                        nickname,
                        kelas_id,
                        tanggal_lahir,
                        status,
                        wa_ortu,
                        created_at
                    ],
                )?;

                let new_idx = existing_vec.len();
                existing_vec.push(ExistingStu {
                    id: new_id,
                    nis: nis.clone(),
                    nisn: nisn.clone(),
                    nama: nama.clone(),
                    kelas_id,
                    tanggal_lahir,
                    status,
                    wa_ortu,
                });
                if !nisn.is_empty() {
                    existing_by_nisn.insert(nisn, new_idx);
                }
                if !nis.is_empty() {
                    existing_by_nis.insert(nis, new_idx);
                }
                recent_names.push(nickname);
                imported += 1;
            }

            if !rows.is_empty() && imported == 0 && updated == 0 && skipped == 0 {
                return Err(DbOpError::BadRequest(
                    "Kolom wajib (NIS/NISN, Nama, dan Kelas) tidak ditemukan pada file. Gunakan template Excel atau pastikan baris header sesuai.".to_string(),
                ));
            }

            if update_existing && mark_missing_graduated {
                for s in &existing_vec {
                    if seen_student_ids.contains(&s.id) || s.status == "LULUS" {
                        continue;
                    }
                    if let Some(old_k) = kelas_list.iter().find(|k| k.id == s.kelas_id) {
                        if old_k.tingkat == "XII" || old_k.tingkat == "XIII" {
                            tx.execute(
                                "UPDATE students SET status = 'LULUS' WHERE id = ?1",
                                params![s.id],
                            )?;
                            graduated += 1;
                            if transitions.len() < 100 {
                                transitions.push(AcademicTransitionItem {
                                    nisn: s.nisn.clone(),
                                    nama: s.nama.clone(),
                                    old_kelas: old_k.nama.clone(),
                                    new_kelas: "LULUS (Alumni)".to_string(),
                                    transition: "LULUS".to_string(),
                                });
                            }
                        }
                    }
                }
            }

            let has_changes =
                imported > 0 || updated > 0 || graduated > 0 || !created_classes.is_empty();
            if has_changes {
                tx.commit()?;
            }

            let start_slice = recent_names.len().saturating_sub(50);
            ImportExcelSummary {
                ok: true,
                total: imported + updated + skipped,
                imported,
                updated,
                skipped,
                promoted,
                retained,
                transferred,
                graduated,
                created_classes,
                transitions,
                errors,
                has_changes,
                recent_names: recent_names[start_slice..].to_vec(),
            }
        };

        if summary.has_changes {
            self.bump_version();
        }
        Ok(summary)
    }

    pub fn read_bootstrap_json(&self, data_dir: &Path) -> Result<Value> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());

        let users: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, name, email, role, is_active FROM users ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "name": r.get::<_, String>(1)?,
                        "email": r.get::<_, String>(2)?,
                        "role": r.get::<_, String>(3)?,
                        "is_active": r.get::<_, i64>(4)? != 0,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let jurusans = read_jurusans_conn(&conn)?;
        let kelas = read_kelas_conn(&conn)?;

        let students: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, nis, nisn, nama, nickname, kelas_id, tanggal_lahir, status,
                        (embedding IS NOT NULL AND length(embedding) >= 4) AS has_emb,
                        embedding_quality_score, embedding_updated_at, foto_ref, wa_ortu, created_at
                 FROM students ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let has_emb: bool = r.get::<_, i64>(8)? != 0;
                    let emb_val = if has_emb { json!([1]) } else { Value::Null };
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "nis": r.get::<_, String>(1)?,
                        "nisn": r.get::<_, String>(2)?,
                        "nama": r.get::<_, String>(3)?,
                        "nickname": r.get::<_, String>(4)?,
                        "kelas_id": r.get::<_, i64>(5)?,
                        "tanggal_lahir": r.get::<_, String>(6)?,
                        "status": r.get::<_, String>(7)?,
                        "embedding": emb_val,
                        "embedding_quality_score": r.get::<_, f64>(9)?,
                        "embedding_updated_at": r.get::<_, Option<String>>(10)?,
                        "foto_ref": r.get::<_, Option<String>>(11)?,
                        "wa_ortu": r.get::<_, String>(12)?,
                        "created_at": r.get::<_, String>(13)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let gates: Vec<Value> = {
            let mut stmt =
                conn.prepare("SELECT id, nama_gerbang, lokasi, tipe FROM gates ORDER BY id ASC")?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "nama_gerbang": r.get::<_, String>(1)?,
                        "lokasi": r.get::<_, String>(2)?,
                        "tipe": r.get::<_, String>(3)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let cameras: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, nama_kamera, gate_id, rtsp_url, resolusi, fps, aktif, status,
                        last_error, last_online_at, min_face_size, max_face_size, capture_max_width
                 FROM cameras ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "nama_kamera": r.get::<_, String>(1)?,
                        "gate_id": r.get::<_, i64>(2)?,
                        "rtsp_url": r.get::<_, String>(3)?,
                        "resolusi": r.get::<_, String>(4)?,
                        "fps": r.get::<_, i64>(5)?,
                        "aktif": r.get::<_, i64>(6)? != 0,
                        "status": r.get::<_, String>(7)?,
                        "last_error": r.get::<_, Option<String>>(8)?,
                        "last_online_at": r.get::<_, Option<String>>(9)?,
                        "min_face_size": r.get::<_, Option<i64>>(10)?,
                        "max_face_size": r.get::<_, Option<i64>>(11)?,
                        "capture_max_width": r.get::<_, Option<i64>>(12)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let schedules: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, jurusan_id, hari, jam_masuk_mulai, jam_masuk_selesai,
                        jam_keluar_mulai, jam_keluar_selesai, toleransi_terlambat_menit
                 FROM schedules ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "jurusan_id": r.get::<_, Option<i64>>(1)?,
                        "hari": r.get::<_, i64>(2)?,
                        "jam_masuk_mulai": r.get::<_, String>(3)?,
                        "jam_masuk_selesai": r.get::<_, String>(4)?,
                        "jam_keluar_mulai": r.get::<_, String>(5)?,
                        "jam_keluar_selesai": r.get::<_, String>(6)?,
                        "toleransi_terlambat_menit": r.get::<_, i64>(7)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let kelas_overrides: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, kelas_id, hari, jam_masuk_mulai, jam_masuk_selesai,
                        jam_keluar_mulai, jam_keluar_selesai, alasan
                 FROM kelas_overrides ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "kelas_id": r.get::<_, i64>(1)?,
                        "hari": r.get::<_, i64>(2)?,
                        "jam_masuk_mulai": r.get::<_, String>(3)?,
                        "jam_masuk_selesai": r.get::<_, String>(4)?,
                        "jam_keluar_mulai": r.get::<_, String>(5)?,
                        "jam_keluar_selesai": r.get::<_, String>(6)?,
                        "alasan": r.get::<_, String>(7)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let schedule_exceptions: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, tanggal, scope, ref_id, tipe, catatan, jam_masuk_override, jam_keluar_override
                 FROM schedule_exceptions ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "tanggal": r.get::<_, String>(1)?,
                        "scope": r.get::<_, String>(2)?,
                        "ref_id": r.get::<_, Option<i64>>(3)?,
                        "tipe": r.get::<_, String>(4)?,
                        "catatan": r.get::<_, String>(5)?,
                        "jam_masuk_override": r.get::<_, Option<String>>(6)?,
                        "jam_keluar_override": r.get::<_, Option<String>>(7)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let attendance_logs: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, student_id, gate_id, camera_id, timestamp, tipe, status,
                        is_manual_override, similarity_score, snapshot_path
                 FROM attendance_logs ORDER BY timestamp DESC, id DESC LIMIT 3000",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let sim: Option<f64> = r.get(8)?;
                    let mut obj = Map::new();
                    obj.insert("id".into(), json!(r.get::<_, i64>(0)?));
                    obj.insert("student_id".into(), json!(r.get::<_, i64>(1)?));
                    obj.insert("gate_id".into(), json!(r.get::<_, i64>(2)?));
                    obj.insert("camera_id".into(), json!(r.get::<_, i64>(3)?));
                    obj.insert("timestamp".into(), json!(r.get::<_, String>(4)?));
                    obj.insert("tipe".into(), json!(r.get::<_, String>(5)?));
                    obj.insert("status".into(), json!(r.get::<_, String>(6)?));
                    obj.insert("is_manual_override".into(), json!(r.get::<_, i64>(7)? != 0));
                    if let Some(s) = sim {
                        obj.insert("similarity_score".into(), json!(s));
                    }
                    obj.insert("snapshot_path".into(), json!(r.get::<_, Option<String>>(9)?));
                    Ok(Value::Object(obj))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let cutoff_daily = (Utc::now() - chrono::Duration::days(DAILY_WINDOW_DAYS))
            .format("%Y-%m-%d")
            .to_string();
        let daily_attendance: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, student_id, tanggal, jam_masuk, jam_keluar, status,
                        manual_override_by, manual_override_at, catatan
                 FROM daily_attendance WHERE tanggal >= ?1 ORDER BY tanggal DESC, id DESC",
            )?;
            let rows = stmt
                .query_map(params![cutoff_daily], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "student_id": r.get::<_, i64>(1)?,
                        "tanggal": r.get::<_, String>(2)?,
                        "jam_masuk": r.get::<_, Option<String>>(3)?,
                        "jam_keluar": r.get::<_, Option<String>>(4)?,
                        "status": r.get::<_, String>(5)?,
                        "manual_override_by": r.get::<_, Option<i64>>(6)?,
                        "manual_override_at": r.get::<_, Option<String>>(7)?,
                        "catatan": r.get::<_, Option<String>>(8)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let anonymous_clusters: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, hit_count, distinct_days, first_seen, last_seen,
                        best_snapshot_path, best_quality_score, hit_snapshots_json,
                        status, named_student_id, last_camera_id
                 FROM anonymous_clusters ORDER BY last_seen DESC, id DESC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let best_snap: String = r.get(5)?;
                    let best_q: f64 = r.get(6)?;
                    let last_seen: String = r.get(4)?;
                    let last_cam: Option<i64> = r.get(10)?;
                    let hit_raw: String = r.get(7)?;
                    let mut hit_snaps: Vec<Value> = serde_json::from_str::<Vec<Value>>(&hit_raw)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|mut item| {
                            if let Some(map) = item.as_object_mut() {
                                let has_emb = map
                                    .get("has_embedding")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false)
                                    || map
                                        .get("embedding")
                                        .and_then(|v| v.as_array())
                                        .is_some_and(|a| !a.is_empty());
                                map.remove("embedding");
                                map.insert("has_embedding".into(), json!(has_emb));
                            }
                            item
                        })
                        .collect();
                    if hit_snaps.is_empty() && !best_snap.is_empty() {
                        hit_snaps.push(json!({
                            "snapshot_path": best_snap,
                            "quality_score": best_q,
                            "similarity": 1,
                            "camera_id": last_cam,
                            "detected_at": last_seen,
                            "has_embedding": false,
                        }));
                    }
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "centroid": [],
                        "hit_count": r.get::<_, i64>(1)?,
                        "distinct_days": r.get::<_, i64>(2)?,
                        "first_seen": r.get::<_, String>(3)?,
                        "last_seen": last_seen,
                        "best_snapshot_path": best_snap,
                        "best_quality_score": best_q,
                        "best_embedding": [],
                        "hit_snapshots": hit_snaps,
                        "status": r.get::<_, String>(8)?,
                        "named_student_id": r.get::<_, Option<i64>>(9)?,
                        "last_camera_id": last_cam,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let visitors: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, nama, kategori, snapshot_path, catatan, created_at FROM visitors ORDER BY id DESC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "nama": r.get::<_, String>(1)?,
                        "kategori": r.get::<_, String>(2)?,
                        "snapshot_path": r.get::<_, String>(3)?,
                        "catatan": r.get::<_, String>(4)?,
                        "created_at": r.get::<_, String>(5)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let face_update_history: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, student_id, version, quality_score, snapshot_path, created_at,
                        approved_by, approved_at, is_canonical
                 FROM face_update_history ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "student_id": r.get::<_, i64>(1)?,
                        "version": r.get::<_, i64>(2)?,
                        "embedding": [],
                        "quality_score": r.get::<_, f64>(3)?,
                        "snapshot_path": r.get::<_, String>(4)?,
                        "created_at": r.get::<_, String>(5)?,
                        "approved_by": r.get::<_, Option<i64>>(6)?,
                        "approved_at": r.get::<_, Option<String>>(7)?,
                        "is_canonical": r.get::<_, i64>(8)? != 0,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let face_update_reviews: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, student_id, month, year, candidate_snapshots_json,
                        current_quality, best_new_quality, status, reviewed_by, reviewed_at
                 FROM face_update_reviews ORDER BY id DESC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let cand_raw: String = r.get(4)?;
                    let cands: Value = serde_json::from_str(&cand_raw).unwrap_or_else(|_| json!([]));
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "student_id": r.get::<_, i64>(1)?,
                        "month": r.get::<_, i64>(2)?,
                        "year": r.get::<_, i64>(3)?,
                        "candidate_snapshots": cands,
                        "current_quality": r.get::<_, f64>(5)?,
                        "best_new_quality": r.get::<_, f64>(6)?,
                        "status": r.get::<_, String>(7)?,
                        "reviewed_by": r.get::<_, Option<i64>>(8)?,
                        "reviewed_at": r.get::<_, Option<String>>(9)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let wa_queue: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, student_id, phone, payload_json, status, retry_count, scheduled_at, sent_at, error_msg
                 FROM wa_queue ORDER BY id DESC LIMIT 2000",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let payload_raw: String = r.get(3)?;
                    let payload: Value =
                        serde_json::from_str(&payload_raw).unwrap_or_else(|_| json!({}));
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "student_id": r.get::<_, Option<i64>>(1)?,
                        "phone": r.get::<_, String>(2)?,
                        "payload": payload,
                        "status": r.get::<_, String>(4)?,
                        "retry_count": r.get::<_, i64>(5)?,
                        "scheduled_at": r.get::<_, String>(6)?,
                        "sent_at": r.get::<_, Option<String>>(7)?,
                        "error_msg": r.get::<_, Option<String>>(8)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let wa_accounts: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, provider, label, phone_number, api_key, status, daily_count,
                        hourly_count, last_reset_at, created_at, qr_connected, gateway_account_id, last_error
                 FROM wa_accounts ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let raw_prov: String = r.get(1)?;
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "provider": normalize_wa_provider(&raw_prov),
                        "label": r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        "phone_number": r.get::<_, String>(3)?,
                        "api_key": r.get::<_, String>(4)?,
                        "status": r.get::<_, String>(5)?,
                        "daily_count": r.get::<_, i64>(6)?,
                        "hourly_count": r.get::<_, i64>(7)?,
                        "last_reset_at": r.get::<_, String>(8)?,
                        "created_at": r.get::<_, String>(9)?,
                        "qr_connected": r.get::<_, i64>(10)? != 0,
                        "gateway_account_id": r.get::<_, Option<i64>>(11)?,
                        "last_error": r.get::<_, Option<String>>(12)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let wa_templates: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, code, name, template_text, is_active FROM wa_templates ORDER BY id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "code": r.get::<_, String>(1)?,
                        "name": r.get::<_, String>(2)?,
                        "template_text": r.get::<_, String>(3)?,
                        "is_active": r.get::<_, i64>(4)? != 0,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let notifications: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, user_id, role_target, type, title, message, is_read, created_at
                 FROM notifications ORDER BY id DESC LIMIT 500",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "user_id": r.get::<_, Option<i64>>(1)?,
                        "role_target": r.get::<_, String>(2)?,
                        "type": r.get::<_, String>(3)?,
                        "title": r.get::<_, String>(4)?,
                        "message": r.get::<_, String>(5)?,
                        "is_read": r.get::<_, i64>(6)? != 0,
                        "created_at": r.get::<_, String>(7)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let guest_access_logs: Vec<Value> = {
            let mut stmt = conn.prepare(
                "SELECT id, ip, timestamp, success, nisn_attempted
                 FROM guest_access_logs ORDER BY id DESC LIMIT 1000",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "ip": r.get::<_, String>(1)?,
                        "timestamp": r.get::<_, String>(2)?,
                        "success": r.get::<_, i64>(3)? != 0,
                        "nisn_attempted": r.get::<_, String>(4)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let settings_row: Option<String> = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'app_settings'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let settings = merge_and_normalize_settings(settings_row.as_deref());
        let disk_bytes = compute_dir_bytes(data_dir);

        let mut root = Map::new();
        root.insert("users".into(), Value::Array(users));
        root.insert("jurusans".into(), serde_json::to_value(jurusans)?);
        root.insert("kelas".into(), serde_json::to_value(kelas)?);
        root.insert("students".into(), Value::Array(students));
        root.insert("gates".into(), Value::Array(gates));
        root.insert("cameras".into(), Value::Array(cameras));
        root.insert("schedules".into(), Value::Array(schedules));
        root.insert("kelas_overrides".into(), Value::Array(kelas_overrides));
        root.insert("schedule_exceptions".into(), Value::Array(schedule_exceptions));
        root.insert("attendance_logs".into(), Value::Array(attendance_logs));
        root.insert("daily_attendance".into(), Value::Array(daily_attendance));
        root.insert("anonymous_clusters".into(), Value::Array(anonymous_clusters));
        root.insert("visitors".into(), Value::Array(visitors));
        root.insert("face_update_history".into(), Value::Array(face_update_history));
        root.insert("face_update_reviews".into(), Value::Array(face_update_reviews));
        root.insert("wa_queue".into(), Value::Array(wa_queue));
        root.insert("wa_accounts".into(), Value::Array(wa_accounts));
        root.insert("wa_templates".into(), Value::Array(wa_templates));
        root.insert("notifications".into(), Value::Array(notifications));
        root.insert("guest_access_logs".into(), Value::Array(guest_access_logs));
        root.insert("settings".into(), settings);
        root.insert("storage_bytes_simulated".into(), json!(disk_bytes));
        Ok(Value::Object(root))
    }
}

pub(crate) fn read_jurusans_conn(conn: &Connection) -> Result<Vec<JurusanRecord>> {
    let mut stmt = conn.prepare("SELECT id, kode, nama FROM jurusans ORDER BY id ASC")?;
    let rows = stmt
        .query_map([], |r| {
            Ok(JurusanRecord {
                id: r.get(0)?,
                kode: r.get(1)?,
                nama: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(crate) fn read_kelas_conn(conn: &Connection) -> Result<Vec<KelasRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, jurusan_id, tingkat, nama, shift FROM kelas ORDER BY id ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(KelasRecord {
                id: r.get(0)?,
                jurusan_id: r.get(1)?,
                tingkat: r.get(2)?,
                nama: r.get(3)?,
                shift: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(crate) fn read_student_by_id_tx(conn: &Connection, id: i64) -> Result<Option<StudentRecord>> {
    conn.query_row(
        "SELECT id, nis, nisn, nama, nickname, kelas_id, tanggal_lahir, status,
                embedding, embedding_quality_score, embedding_updated_at, foto_ref, wa_ortu, created_at
         FROM students WHERE id = ?1",
        params![id],
        |r| {
            let blob: Option<Vec<u8>> = r.get(8)?;
            let embedding = blob.and_then(|b| decode_embedding_blob(&b));
            Ok(StudentRecord {
                id: r.get(0)?,
                nis: r.get(1)?,
                nisn: r.get(2)?,
                nama: r.get(3)?,
                nickname: r.get(4)?,
                kelas_id: r.get(5)?,
                tanggal_lahir: r.get(6)?,
                status: r.get(7)?,
                embedding,
                embedding_quality_score: r.get(9)?,
                embedding_updated_at: r.get(10)?,
                foto_ref: r.get(11)?,
                wa_ortu: r.get(12)?,
                created_at: r.get(13)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

pub(crate) fn encode_embedding_blob(vec: &[f32]) -> Option<Vec<u8>> {
    if vec.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &v in vec {
        let safe = if v.is_finite() { v } else { 0.0 };
        out.extend_from_slice(&safe.to_le_bytes());
    }
    Some(out)
}

pub(crate) fn decode_embedding_blob(raw: &[u8]) -> Option<Vec<f32>> {
    if raw.len() < 4 || raw.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() / 4);
    for chunk in raw.chunks_exact(4) {
        let f = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let rounded = (f * 100000.0).round() / 100000.0;
        out.push(rounded);
    }
    Some(out)
}

fn ensure_initial_seed(conn: &Connection) -> Result<()> {
    let seeded: Option<String> = conn
        .query_row(
            "SELECT value_json FROM app_state WHERE key = 'initial_seed_v1'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if seeded.is_some() {
        return Ok(());
    }

    let jur_count: i64 = conn.query_row("SELECT COUNT(*) FROM jurusans", [], |r| r.get(0))?;
    let sched_count: i64 = conn.query_row("SELECT COUNT(*) FROM schedules", [], |r| r.get(0))?;
    let tpl_count: i64 = conn.query_row("SELECT COUNT(*) FROM wa_templates", [], |r| r.get(0))?;

    if jur_count == 0 && sched_count == 0 && tpl_count == 0 {
        conn.execute_batch(
            r#"
            INSERT OR IGNORE INTO jurusans (id, kode, nama) VALUES
              (1, 'TKJ', 'Teknik Komputer & Jaringan'),
              (2, 'RPL', 'Rekayasa Perangkat Lunak'),
              (3, 'MM', 'Multimedia & DKV');

            INSERT OR IGNORE INTO kelas (id, jurusan_id, tingkat, nama, shift) VALUES
              (1, 1, 'X', 'X TKJ 1', 'PAGI'),
              (2, 2, 'XI', 'XI RPL 1', 'PAGI'),
              (3, 2, 'XI', 'XI RPL 2', 'SIANG'),
              (4, 3, 'XII', 'XII MM 1', 'PAGI');

            INSERT OR IGNORE INTO gates (id, nama_gerbang, lokasi, tipe) VALUES
              (1, 'Gerbang Utama', 'Pos Satpam Depan', 'BOTH'),
              (2, 'Gerbang Bengkel Utara', 'Gedung Praktik TKJ/RPL', 'MASUK');

            INSERT OR IGNORE INTO schedules (id, jurusan_id, hari, jam_masuk_mulai, jam_masuk_selesai, jam_keluar_mulai, jam_keluar_selesai, toleransi_terlambat_menit) VALUES
              (1, NULL, 1, '06:00:00', '07:15:00', '15:00:00', '17:00:00', 5),
              (2, NULL, 2, '06:00:00', '07:15:00', '15:00:00', '17:00:00', 5),
              (3, NULL, 3, '06:00:00', '07:15:00', '15:00:00', '17:00:00', 5),
              (4, NULL, 4, '06:00:00', '07:15:00', '15:00:00', '17:00:00', 5),
              (5, NULL, 5, '06:00:00', '07:15:00', '15:00:00', '17:00:00', 5),
              (6, NULL, 6, '06:00:00', '07:15:00', '12:00:00', '14:00:00', 5);

            INSERT OR IGNORE INTO wa_templates (id, code, name, template_text, is_active) VALUES
              (1, 'TPL_1', 'Variasi 1 - Formal', 'Yth. Bapak/Ibu Wali Murid dari {nama} ({kelas}), absensi tanggal {tanggal}: Masuk {jam_masuk}, Keluar {jam_keluar}, Status: *{status}*.', 1),
              (2, 'TPL_2', 'Variasi 2 - Sore', 'Selamat sore Bapak/Ibu, laporan kehadiran {nama} ({kelas}) tgl {tanggal}. Masuk: {jam_masuk} | Pulang: {jam_keluar} | Status: *{status}*.', 1),
              (3, 'TPL_3', 'Variasi 3 - Ringkas', 'Info Absensi SMK: Ananda {nama} ({kelas}) tercatat pada {tanggal} dengan status *{status}* (Masuk: {jam_masuk}, Keluar: {jam_keluar}).', 1),
              (4, 'TPL_4', 'Variasi 4 - Ramah', 'Halo Bapak/Ibu Orang Tua {nama}, rekap kehadiran hari ini ({tanggal}) kelas {kelas}: Masuk {jam_masuk}, Pulang {jam_keluar}, Status: *{status}*.', 1),
              (5, 'TPL_5', 'Variasi 5 - Harian', 'Laporan Harian Sekolah ({tanggal}): Nama {nama}, Kelas {kelas}, Datang {jam_masuk}, Pulang {jam_keluar}. Status: *{status}*.', 1),
              (6, 'TPL_6', 'Variasi 6 - Notifikasi', 'Pemberitahuan Kehadiran Siswa: {nama} ({kelas}) tanggal {tanggal}. Datang: {jam_masuk}, Pulang: {jam_keluar}. Status akhir: *{status}*.', 1),
              (7, 'TPL_7', 'Variasi 7 - Salam', 'Salam sejahtera Wali Murid {nama} ({kelas}). Catatan absensi {tanggal}: Masuk {jam_masuk}, Keluar {jam_keluar}, Status *{status}*.', 1),
              (8, 'TPL_8', 'Variasi 8 - Gerbang', 'Catatan Gerbang Sekolah ({tanggal}): {nama} - {kelas}. Masuk: {jam_masuk}, Keluar: {jam_keluar}. Keterangan: *{status}*.', 1),
              (9, 'TPL_9', 'Variasi 9 - Rekap', 'Rekapitulasi Kehadiran Ananda {nama} kelas {kelas} tgl {tanggal}: Masuk {jam_masuk}, Keluar {jam_keluar}, Status: *{status}*.', 1),
              (10, 'TPL_10', 'Variasi 10 - Resmi', 'Informasi Orang Tua: Pada {tanggal}, siswa a.n. {nama} ({kelas}) berstatus *{status}* (Masuk: {jam_masuk}, Pulang: {jam_keluar}).', 1);
            "#,
        )?;
        let existing_settings: Option<String> = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'app_settings'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if existing_settings.is_none() {
            conn.execute(
                "INSERT INTO settings (key, value_json) VALUES ('app_settings', ?1)",
                params![serde_json::to_string(&default_settings_json())?],
            )?;
        }
    }

    conn.execute(
        "INSERT INTO app_state (key, value_json, updated_at) VALUES ('initial_seed_v1', '\"done\"', ?1)
         ON CONFLICT(key) DO NOTHING",
        params![Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

pub fn default_settings_json() -> Value {
    let mut m = Map::new();
    m.insert("settings_version".into(), json!(4));
    m.insert("school_name".into(), json!("SMK Negeri Unggulan"));
    m.insert("threshold_confidence".into(), json!(0.58));
    m.insert("threshold_recognition".into(), json!(0.60));
    m.insert("threshold_clustering".into(), json!(0.60));
    m.insert("match_margin_min".into(), json!(0.09));
    m.insert("vote_threshold".into(), json!(0.55));
    m.insert("vote_window_sec".into(), json!(2.5));
    m.insert("adaptive_threshold_enabled".into(), json!(true));
    m.insert("threshold_high_quality".into(), json!(0.55));
    m.insert("threshold_mid_quality".into(), json!(0.62));
    m.insert("min_face_size".into(), json!(95.0));
    m.insert("min_face_size_tracking_px".into(), json!(95));
    m.insert("min_face_size_snapshot_px".into(), json!(110));
    m.insert("max_face_size".into(), json!(320));
    m.insert("blur_threshold".into(), json!(85.0));
    m.insert("max_yaw_deg".into(), json!(25.0));
    m.insert("max_pitch_deg".into(), json!(20.0));
    m.insert("max_roll_deg".into(), json!(15.0));
    m.insert("ioi_min_px".into(), json!(30.0));
    m.insert("min_face_brightness".into(), json!(24.0));
    m.insert("debug_detection".into(), json!(false));
    m.insert("min_snapshot_quality".into(), json!(0.75));
    m.insert("capture_max_width".into(), json!(0));
    m.insert("capture_jpeg_quality".into(), json!(92));
    m.insert("cluster_ready_hits".into(), json!(5));
    m.insert("cluster_ready_days".into(), json!(2));
    m.insert("cluster_sighting_interval_min".into(), json!(30));
    m.insert("cluster_archive_days".into(), json!(14));
    m.insert("cluster_delete_days".into(), json!(90));
    m.insert("weight_confidence".into(), json!(0.30));
    m.insert("weight_size".into(), json!(0.20));
    m.insert("weight_sharpness".into(), json!(0.30));
    m.insert("weight_frontal".into(), json!(0.20));
    m.insert("cutoff_keluar".into(), json!("18:00:00"));
    m.insert("wa_provider".into(), json!("WA_WEB"));
    m.insert("wa_api_key".into(), json!(""));
    m.insert("wa_phone_number_id".into(), json!(""));
    m.insert("wa_delay_after_pulang_menit".into(), json!(60));
    m.insert("wa_auto_dispatch_enabled".into(), json!(true));
    m.insert("tts_mode".into(), json!("AUTO_ADAPTIVE"));
    m.insert("tts_max_age_sec".into(), json!(3));
    m.insert("tts_burst_threshold".into(), json!(3));
    m.insert("face_maintenance_target".into(), json!(0.70));
    m.insert("auto_backup_enabled".into(), json!(true));
    m.insert("backup_retention_count".into(), json!(2));
    m.insert("log_max_mb".into(), json!(1024));
    m.insert("log_overwrite_on_full".into(), json!(true));
    m.insert("auto_reembed_enabled".into(), json!(true));
    m.insert("last_nightly_reembed_date".into(), Value::Null);
    m.insert("last_nightly_reembed_summary".into(), Value::Null);
    m.insert("production_mode".into(), json!(true));
    Value::Object(m)
}

fn migrate_settings_v2(conn: &Connection) -> Result<()> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT value_json FROM settings WHERE key = 'app_settings'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = existing else {
        return Ok(());
    };
    let Ok(mut parsed) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let Some(m) = parsed.as_object_mut() else {
        return Ok(());
    };
    let ver = m.get("settings_version").and_then(|v| v.as_i64()).unwrap_or(1);
    if ver >= 2 {
        return Ok(());
    }

    m.insert("threshold_recognition".into(), json!(0.62));
    m.insert("threshold_clustering".into(), json!(0.62));
    m.insert("match_margin_min".into(), json!(0.10));
    m.insert("vote_threshold".into(), json!(0.62));
    m.insert("threshold_high_quality".into(), json!(0.55));
    m.insert("threshold_mid_quality".into(), json!(0.66));
    m.insert("min_face_size".into(), json!(120.0));
    m.insert("blur_threshold".into(), json!(40.0));
    m.insert("max_yaw_deg".into(), json!(42.0));
    m.insert("max_pitch_deg".into(), json!(32.0));
    m.insert("min_face_brightness".into(), json!(32.0));
    m.insert("min_snapshot_quality".into(), json!(0.55));
    m.insert("capture_max_width".into(), json!(0));
    m.insert("capture_jpeg_quality".into(), json!(96));
    m.insert("weight_size".into(), json!(0.20));
    m.insert("weight_sharpness".into(), json!(0.30));
    m.insert("settings_version".into(), json!(2));

    conn.execute(
        "UPDATE settings SET value_json = ?1 WHERE key = 'app_settings'",
        params![serde_json::to_string(&parsed)?],
    )?;
    Ok(())
}

fn migrate_settings_v3(conn: &Connection) -> Result<()> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT value_json FROM settings WHERE key = 'app_settings'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = existing else {
        return Ok(());
    };
    let Ok(mut parsed) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let Some(m) = parsed.as_object_mut() else {
        return Ok(());
    };
    let ver = m.get("settings_version").and_then(|v| v.as_i64()).unwrap_or(1);
    if ver >= 3 {
        return Ok(());
    }

    m.insert("threshold_confidence".into(), json!(0.50));
    m.insert("min_face_size".into(), json!(72.0));
    m.insert("blur_threshold".into(), json!(22.0));
    m.insert("max_yaw_deg".into(), json!(48.0));
    m.insert("max_pitch_deg".into(), json!(40.0));
    m.insert("min_face_brightness".into(), json!(24.0));
    m.insert("min_snapshot_quality".into(), json!(0.50));
    m.insert("settings_version".into(), json!(3));

    conn.execute(
        "UPDATE settings SET value_json = ?1 WHERE key = 'app_settings'",
        params![serde_json::to_string(&parsed)?],
    )?;
    Ok(())
}

fn should_migrate_num(map: &Map<String, Value>, key: &str, legacy_defaults: &[f64]) -> bool {
    let Some(val) = map.get(key) else {
        return true;
    };
    let Some(num) = val.as_f64().filter(|n| n.is_finite()) else {
        return true;
    };
    legacy_defaults.iter().any(|d| (num - d).abs() < 1e-6)
}

fn migrate_settings_v4(conn: &Connection) -> Result<()> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT value_json FROM settings WHERE key = 'app_settings'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = existing else {
        return Ok(());
    };
    let Ok(mut parsed) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let Some(m) = parsed.as_object_mut() else {
        return Ok(());
    };
    let ver = m.get("settings_version").and_then(|v| v.as_i64()).unwrap_or(1);
    if ver >= 4 {
        return Ok(());
    }

    // Hanya migrasikan parameter yang diminta pada prompt v4 jika belum ada atau masih
    // bernilai default sistem sebelumnya; nilai kustom admin & pengaturan non-AI tetap utuh.
    if should_migrate_num(m, "vote_window_sec", &[10.0, 15.0]) {
        m.insert("vote_window_sec".into(), json!(2.5));
    }
    if should_migrate_num(m, "threshold_confidence", &[0.50, 0.75, 0.80]) {
        m.insert("threshold_confidence".into(), json!(0.58));
    }
    if should_migrate_num(m, "min_face_size", &[60.0, 72.0, 120.0, 320.0]) {
        m.insert("min_face_size".into(), json!(95.0));
    }
    if !m.contains_key("min_face_size_tracking_px") {
        let track_val = m
            .get("min_face_size")
            .and_then(|v| v.as_f64())
            .filter(|n| n.is_finite())
            .map(|n| n.round() as i64)
            .unwrap_or(95);
        m.insert("min_face_size_tracking_px".into(), json!(track_val));
    } else if should_migrate_num(m, "min_face_size_tracking_px", &[60.0, 72.0, 120.0, 320.0]) {
        m.insert("min_face_size_tracking_px".into(), json!(95));
    }
    if !m.contains_key("min_face_size_snapshot_px") {
        m.insert("min_face_size_snapshot_px".into(), json!(110));
    }
    if m.get("max_face_size").and_then(|v| v.as_i64()).unwrap_or(0) <= 0 {
        m.insert("max_face_size".into(), json!(320));
    }
    if should_migrate_num(m, "threshold_recognition", &[0.62, 0.70, 0.75]) {
        m.insert("threshold_recognition".into(), json!(0.60));
    }
    if should_migrate_num(m, "match_margin_min", &[0.08, 0.10, 0.12]) {
        m.insert("match_margin_min".into(), json!(0.09));
    }
    if should_migrate_num(m, "vote_threshold", &[0.62, 0.67]) {
        m.insert("vote_threshold".into(), json!(0.55));
    }
    if should_migrate_num(m, "threshold_clustering", &[0.62, 0.70, 0.73]) {
        m.insert("threshold_clustering".into(), json!(0.60));
    }
    if should_migrate_num(m, "threshold_high_quality", &[0.55, 0.61]) {
        m.insert("threshold_high_quality".into(), json!(0.55));
    }
    if should_migrate_num(m, "threshold_mid_quality", &[0.66, 0.75]) {
        m.insert("threshold_mid_quality".into(), json!(0.62));
    }
    if should_migrate_num(m, "face_maintenance_target", &[0.80]) {
        m.insert("face_maintenance_target".into(), json!(0.70));
    }
    if should_migrate_num(m, "blur_threshold", &[22.0, 40.0, 150.0]) {
        m.insert("blur_threshold".into(), json!(85.0));
    }
    if should_migrate_num(m, "max_yaw_deg", &[20.0, 42.0, 48.0]) {
        m.insert("max_yaw_deg".into(), json!(25.0));
    }
    if should_migrate_num(m, "max_pitch_deg", &[32.0, 40.0]) {
        m.insert("max_pitch_deg".into(), json!(20.0));
    }
    if !m.contains_key("max_roll_deg") {
        m.insert("max_roll_deg".into(), json!(15.0));
    }
    if !m.contains_key("ioi_min_px") {
        m.insert("ioi_min_px".into(), json!(30.0));
    }
    if should_migrate_num(m, "min_snapshot_quality", &[0.50, 0.55, 0.70]) {
        m.insert("min_snapshot_quality".into(), json!(0.75));
    }
    if should_migrate_num(m, "cluster_ready_days", &[1.0]) {
        m.insert("cluster_ready_days".into(), json!(2));
    }
    if should_migrate_num(m, "cluster_delete_days", &[30.0, 180.0]) {
        m.insert("cluster_delete_days".into(), json!(90));
    }
    if should_migrate_num(m, "capture_jpeg_quality", &[86.0, 96.0]) {
        m.insert("capture_jpeg_quality".into(), json!(92));
    }
    if should_migrate_num(m, "capture_max_width", &[1920.0]) {
        m.insert("capture_max_width".into(), json!(0));
    }
    m.insert("settings_version".into(), json!(4));

    conn.execute(
        "UPDATE settings SET value_json = ?1 WHERE key = 'app_settings'",
        params![serde_json::to_string(&parsed)?],
    )?;
    Ok(())
}

fn migrate_native_resolution_v1(conn: &Connection) -> Result<()> {
    let already: Option<String> = conn
        .query_row(
            "SELECT value_json FROM app_state WHERE key = 'migrated_native_resolution_v1'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if already.is_some() {
        return Ok(());
    }

    if let Some(raw) = conn
        .query_row(
            "SELECT value_json FROM settings WHERE key = 'app_settings'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&raw) {
            if let Some(m) = parsed.as_object_mut() {
                m.insert("capture_max_width".into(), json!(0));
                conn.execute(
                    "UPDATE settings SET value_json = ?1 WHERE key = 'app_settings'",
                    params![serde_json::to_string(&parsed)?],
                )?;
            }
        }
    }

    conn.execute("UPDATE cameras SET capture_max_width = NULL", [])?;
    conn.execute(
        "INSERT INTO app_state (key, value_json, updated_at) VALUES ('migrated_native_resolution_v1', '\"done\"', ?1)
         ON CONFLICT(key) DO NOTHING",
        params![Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

fn clamp_f64_2(v: Option<&Value>, min: f64, max: f64, default: f64) -> f64 {
    let Some(num) = v.and_then(|x| x.as_f64()).filter(|n| n.is_finite()) else {
        return default;
    };
    let clamped = num.clamp(min, max);
    (clamped * 100.0).round() / 100.0
}

fn clamp_i64(v: Option<&Value>, min: i64, max: i64, default: i64) -> i64 {
    let Some(num) = v.and_then(|x| x.as_f64()).filter(|n| n.is_finite()) else {
        return default;
    };
    (num.round() as i64).clamp(min, max)
}

fn normalize_wa_provider(raw: &str) -> &'static str {
    match raw.trim().to_ascii_uppercase().as_str() {
        "META_CLOUD" => "META_CLOUD",
        "FONNTE" => "FONNTE",
        "WABLAS" => "WABLAS",
        _ => "WA_WEB",
    }
}

pub(crate) fn merge_and_normalize_settings(raw_json: Option<&str>) -> Value {
    let mut base = default_settings_json();
    let mut has_tracking_override = false;
    let mut has_min_face_override = false;
    if let Some(txt) = raw_json {
        if let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(txt) {
            has_tracking_override = parsed.contains_key("min_face_size_tracking_px");
            has_min_face_override = parsed.contains_key("min_face_size");
            if let Some(base_map) = base.as_object_mut() {
                for (k, v) in parsed {
                    base_map.insert(k, v);
                }
            }
        }
    }
    if let Some(m) = base.as_object_mut() {
        let tc = clamp_f64_2(m.get("threshold_confidence"), 0.35, 0.99, 0.58);
        let tr = clamp_f64_2(m.get("threshold_recognition"), 0.40, 0.95, 0.60);
        let tclust = clamp_f64_2(m.get("threshold_clustering"), 0.40, 0.95, 0.60);
        let mm = clamp_f64_2(m.get("match_margin_min"), 0.0, 0.5, 0.09);
        let vt = clamp_f64_2(m.get("vote_threshold"), 0.3, 0.95, 0.55);
        let vw = clamp_f64_2(m.get("vote_window_sec"), 1.0, 60.0, 2.5);
        let thq = clamp_f64_2(m.get("threshold_high_quality"), 0.4, 0.95, 0.55);
        let tmq = clamp_f64_2(m.get("threshold_mid_quality"), 0.4, 0.99, 0.62);
        let fmt = clamp_f64_2(m.get("face_maintenance_target"), 0.50, 0.98, 0.70);
        let blur = clamp_i64(m.get("blur_threshold"), 10, 2000, 85);
        let yaw = clamp_i64(m.get("max_yaw_deg"), 5, 65, 25);
        let pitch = clamp_i64(m.get("max_pitch_deg"), 5, 65, 20);
        let roll = clamp_i64(m.get("max_roll_deg"), 5, 45, 15);
        let ioi_min = clamp_i64(m.get("ioi_min_px"), 15, 120, 30);
        let bright = clamp_i64(m.get("min_face_brightness"), 16, 120, 24);
        let msq = clamp_f64_2(m.get("min_snapshot_quality"), 0.50, 0.99, 0.75);
        let min_fs = if has_tracking_override || !has_min_face_override {
            clamp_i64(m.get("min_face_size_tracking_px"), 64, 2000, 95)
        } else {
            clamp_i64(m.get("min_face_size"), 64, 2000, 95)
        };
        let min_snap_fs = clamp_i64(m.get("min_face_size_snapshot_px"), 64, 2000, 110);
        let raw_max_fs = m
            .get("max_face_size")
            .and_then(|x| x.as_f64())
            .filter(|n| n.is_finite())
            .unwrap_or(320.0);
        let max_fs = if raw_max_fs <= 0.0 {
            0
        } else {
            (raw_max_fs.round() as i64).clamp(64, 4096).max(min_fs)
        };
        let raw_cw = m
            .get("capture_max_width")
            .and_then(|x| x.as_f64())
            .filter(|n| n.is_finite())
            .map(|n| n.round() as i64)
            .unwrap_or(0);
        let cw = if raw_cw <= 0 {
            0
        } else {
            let c = raw_cw.clamp(320, 7680);
            if c % 2 == 0 { c } else { c - 1 }
        };
        let jq = clamp_i64(m.get("capture_jpeg_quality"), 50, 98, 92);
        let crd = clamp_i64(m.get("cluster_ready_days"), 1, 30, 2);
        let cdd = clamp_i64(m.get("cluster_delete_days"), 7, 730, 90);
        let brc = clamp_i64(m.get("backup_retention_count"), 1, 5, 2);
        let log_max_mb = clamp_i64(m.get("log_max_mb"), 128, 10240, 1024);
        let log_overwrite = m
            .get("log_overwrite_on_full")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let adaptive = m
            .get("adaptive_threshold_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let debug_det = m
            .get("debug_detection")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let prov = normalize_wa_provider(
            m.get("wa_provider").and_then(|v| v.as_str()).unwrap_or("WA_WEB"),
        );

        m.insert("threshold_confidence".into(), json!(tc));
        m.insert("threshold_recognition".into(), json!(tr));
        m.insert("threshold_clustering".into(), json!(tclust));
        m.insert("match_margin_min".into(), json!(mm));
        m.insert("vote_threshold".into(), json!(vt));
        m.insert("vote_window_sec".into(), json!(vw));
        m.insert("adaptive_threshold_enabled".into(), json!(adaptive));
        m.insert("threshold_high_quality".into(), json!(thq));
        m.insert("threshold_mid_quality".into(), json!(tmq));
        m.insert("face_maintenance_target".into(), json!(fmt));
        m.insert("blur_threshold".into(), json!(blur));
        m.insert("max_yaw_deg".into(), json!(yaw));
        m.insert("max_pitch_deg".into(), json!(pitch));
        m.insert("max_roll_deg".into(), json!(roll));
        m.insert("ioi_min_px".into(), json!(ioi_min));
        m.insert("min_face_brightness".into(), json!(bright));
        m.insert("debug_detection".into(), json!(debug_det));
        m.insert("min_snapshot_quality".into(), json!(msq));
        m.insert("min_face_size".into(), json!(min_fs as f64));
        m.insert("min_face_size_tracking_px".into(), json!(min_fs));
        m.insert("min_face_size_snapshot_px".into(), json!(min_snap_fs));
        m.insert("max_face_size".into(), json!(max_fs));
        m.insert("capture_max_width".into(), json!(cw));
        m.insert("capture_jpeg_quality".into(), json!(jq));
        m.insert("cluster_ready_days".into(), json!(crd));
        m.insert("cluster_delete_days".into(), json!(cdd));
        m.insert("backup_retention_count".into(), json!(brc));
        m.insert("log_max_mb".into(), json!(log_max_mb));
        m.insert("log_overwrite_on_full".into(), json!(log_overwrite));
        m.insert("wa_provider".into(), json!(prov));
    }
    base
}

fn read_env_f64(keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Ok(raw) = std::env::var(k) {
            if let Ok(val) = raw.trim().parse::<f64>() {
                if val.is_finite() {
                    return Some(val);
                }
            }
        }
    }
    None
}

pub(crate) fn apply_env_settings_overrides(val: &mut Value) {
    let Some(m) = val.as_object_mut() else {
        return;
    };
    let mut patched = false;
    let map_pairs: &[(&[&str], &str)] = &[
        (&["FACE_VOTE_WINDOW_SEC"], "vote_window_sec"),
        (&["FACE_DET_CONFIDENCE_MIN", "FACE_THRESHOLD_CONFIDENCE"], "threshold_confidence"),
        (&["FACE_MIN_SIZE_TRACKING_PX", "FACE_MIN_FACE_SIZE_TRACKING_PX"], "min_face_size_tracking_px"),
        (&["FACE_MIN_SIZE_SNAPSHOT_PX", "FACE_MIN_FACE_SIZE_SNAPSHOT_PX"], "min_face_size_snapshot_px"),
        (&["FACE_MAX_SIZE_PX", "FACE_MAX_FACE_SIZE"], "max_face_size"),
        (&["FACE_SIMILARITY_1N", "FACE_THRESHOLD_RECOGNITION"], "threshold_recognition"),
        (&["FACE_MARGIN_TOP1_TOP2", "FACE_MATCH_MARGIN_MIN"], "match_margin_min"),
        (&["FACE_VOTE_SIMILARITY_MIN", "FACE_VOTE_THRESHOLD"], "vote_threshold"),
        (&["FACE_CLUSTERING_ANON_THRESHOLD", "FACE_THRESHOLD_CLUSTERING"], "threshold_clustering"),
        (&["FACE_ADAPTIVE_HIGH_Q", "FACE_THRESHOLD_HIGH_QUALITY"], "threshold_high_quality"),
        (&["FACE_ADAPTIVE_MID_Q", "FACE_THRESHOLD_MID_QUALITY"], "threshold_mid_quality"),
        (&["FACE_TARGET_MAINTENANCE", "FACE_MAINTENANCE_TARGET"], "face_maintenance_target"),
        (&["FACE_BLUR_LAPLACIAN_MIN", "FACE_BLUR_THRESHOLD"], "blur_threshold"),
        (&["FACE_POSE_YAW_MAX", "FACE_MAX_YAW_DEG"], "max_yaw_deg"),
        (&["FACE_POSE_PITCH_MAX", "FACE_MAX_PITCH_DEG"], "max_pitch_deg"),
        (&["FACE_POSE_ROLL_MAX", "FACE_MAX_ROLL_DEG"], "max_roll_deg"),
        (&["FACE_IOI_MIN_PX"], "ioi_min_px"),
        (&["FACE_MIN_SNAPSHOT_QUALITY"], "min_snapshot_quality"),
        (&["FACE_READY_MIN_DAYS", "FACE_CLUSTER_READY_DAYS"], "cluster_ready_days"),
        (&["FACE_ANON_CLUSTER_TTL_DAYS", "FACE_CLUSTER_DELETE_DAYS"], "cluster_delete_days"),
        (&["FACE_JPEG_QUALITY", "FACE_CAPTURE_JPEG_QUALITY"], "capture_jpeg_quality"),
        (&["LOG_MAX_MB"], "log_max_mb"),
    ];
    for (env_keys, json_key) in map_pairs {
        if let Some(num) = read_env_f64(env_keys) {
            m.insert((*json_key).into(), json!(num));
            if *json_key == "min_face_size_tracking_px" {
                m.insert("min_face_size".into(), json!(num));
            }
            patched = true;
        }
    }
    if patched {
        if let Ok(raw) = serde_json::to_string(&Value::Object(m.clone())) {
            *val = merge_and_normalize_settings(Some(&raw));
        }
    }
}

fn compute_dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_dir() {
                total = total.saturating_add(compute_dir_bytes(&path));
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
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
    fn test_schema_creation_seed_and_session_lifecycle() {
        let tmp = TempDir::new().unwrap();
        let db = DbPool::open(&tmp.path().join("absensi.sqlite")).unwrap();
        assert!(!db.has_active_admin_user().unwrap());

        let (jurusans, kelas) = db.list_jurusans_and_kelas().unwrap();
        assert_eq!(jurusans.len(), 3);
        assert_eq!(kelas.len(), 4);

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

        let boot = db.read_bootstrap_json(tmp.path()).unwrap();
        assert_eq!(boot["users"].as_array().unwrap().len(), 1);
        assert!(boot["users"][0].get("password_hash").is_none());
        assert_eq!(boot["schedules"].as_array().unwrap().len(), 6);
        assert_eq!(boot["wa_templates"].as_array().unwrap().len(), 10);
    }

    #[test]
    fn test_default_settings_calibrated_and_clamped_for_cctv() {
        let parsed: Value =
            serde_json::from_str(&serde_json::to_string(&default_settings_json()).unwrap())
                .unwrap();
        assert_eq!(parsed["settings_version"].as_i64(), Some(4));
        assert_eq!(parsed["vote_window_sec"].as_f64(), Some(2.5));
        assert_eq!(parsed["threshold_confidence"].as_f64(), Some(0.58));
        assert_eq!(parsed["min_face_size"].as_f64(), Some(95.0));
        assert_eq!(parsed["min_face_size_tracking_px"].as_i64(), Some(95));
        assert_eq!(parsed["min_face_size_snapshot_px"].as_i64(), Some(110));
        assert_eq!(parsed["max_face_size"].as_i64(), Some(320));
        assert_eq!(parsed["min_snapshot_quality"].as_f64(), Some(0.75));
        assert_eq!(parsed["capture_max_width"].as_i64(), Some(0));
        assert_eq!(parsed["threshold_recognition"].as_f64(), Some(0.60));
        assert_eq!(parsed["threshold_clustering"].as_f64(), Some(0.60));
        assert_eq!(parsed["match_margin_min"].as_f64(), Some(0.09));
        assert_eq!(parsed["vote_threshold"].as_f64(), Some(0.55));
        assert_eq!(parsed["threshold_high_quality"].as_f64(), Some(0.55));
        assert_eq!(parsed["threshold_mid_quality"].as_f64(), Some(0.62));
        assert_eq!(parsed["face_maintenance_target"].as_f64(), Some(0.70));
        assert_eq!(parsed["blur_threshold"].as_f64(), Some(85.0));
        assert_eq!(parsed["max_yaw_deg"].as_f64(), Some(25.0));
        assert_eq!(parsed["max_pitch_deg"].as_f64(), Some(20.0));
        assert_eq!(parsed["max_roll_deg"].as_f64(), Some(15.0));
        assert_eq!(parsed["ioi_min_px"].as_f64(), Some(30.0));
        assert_eq!(parsed["cluster_ready_days"].as_i64(), Some(2));
        assert_eq!(parsed["cluster_archive_days"].as_i64(), Some(14));
        assert_eq!(parsed["cluster_delete_days"].as_i64(), Some(90));
        assert_eq!(parsed["capture_jpeg_quality"].as_i64(), Some(92));

        let normalized = merge_and_normalize_settings(Some(
            r#"{"min_snapshot_quality":0.30,"min_face_size":32,"capture_max_width":0,"vote_window_sec":2.5}"#,
        ));
        assert_eq!(normalized["min_snapshot_quality"].as_f64(), Some(0.50));
        assert_eq!(normalized["min_face_size"].as_f64(), Some(64.0));
        assert_eq!(normalized["vote_window_sec"].as_f64(), Some(2.5));
        assert_eq!(normalized["capture_max_width"].as_i64(), Some(0));

        let normalized_upper =
            merge_and_normalize_settings(Some(r#"{"min_face_size":5000,"capture_max_width":200}"#));
        assert_eq!(normalized_upper["min_face_size"].as_f64(), Some(2000.0));
        assert_eq!(normalized_upper["capture_max_width"].as_i64(), Some(320));
    }

    #[test]
    fn test_migrate_settings_v4_updates_legacy_and_preserves_custom_admin_fields() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("legacy.sqlite");
        let db = DbPool::open(&db_path).unwrap();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE settings SET value_json = ?1 WHERE key = 'app_settings'",
                params![
                    json!({
                        "settings_version": 3,
                        "school_name": "SMK Custom",
                        "cutoff_keluar": "17:30:00",
                        "cluster_archive_days": 21,
                        "min_face_size": 320,
                        "min_snapshot_quality": 0.70,
                        "capture_max_width": 1920,
                        "vote_window_sec": 10,
                        "threshold_recognition": 0.68,
                        "max_face_size": 800,
                        "debug_detection": true,
                        "adaptive_threshold_enabled": true
                    })
                    .to_string()
                ],
            )?;
            Ok(())
        })
        .unwrap();
        drop(db);

        let reopened = DbPool::open(&db_path).unwrap();
        let raw_after: String = reopened
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT value_json FROM settings WHERE key = 'app_settings'",
                    [],
                    |r| r.get(0),
                )
                .map_err(Into::into)
            })
            .unwrap();
        let val: Value = serde_json::from_str(&raw_after).unwrap();
        assert_eq!(val["settings_version"].as_i64(), Some(4));
        assert_eq!(val["min_face_size"].as_f64(), Some(95.0));
        assert_eq!(val["min_face_size_snapshot_px"].as_i64(), Some(110));
        assert_eq!(val["min_snapshot_quality"].as_f64(), Some(0.75));
        assert_eq!(val["vote_window_sec"].as_f64(), Some(2.5));
        assert_eq!(val["blur_threshold"].as_f64(), Some(85.0));
        // Custom admin tuning & non-prompt settings must stay intact
        assert_eq!(val["threshold_recognition"].as_f64(), Some(0.68));
        assert_eq!(val["cluster_archive_days"].as_i64(), Some(21));
        assert_eq!(val["cutoff_keluar"].as_str(), Some("17:30:00"));
        assert_eq!(val["max_face_size"].as_i64(), Some(800));
        assert_eq!(val["debug_detection"].as_bool(), Some(true));
        assert_eq!(val["school_name"].as_str(), Some("SMK Custom"));
    }
}
