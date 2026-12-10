use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use chrono_tz::Asia::Jakarta;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    attendance::JakartaNowParts,
    db::{
        decode_embedding_blob, read_jurusans_conn, read_kelas_conn, DbOpError, DbPool,
        JurusanRecord, KelasRecord,
    },
    db_attendance::load_settings_tx,
    excel::{
        normalize_excel_birth_date, normalize_student_status, normalize_wa_phone,
        parse_kelas_hierarchy, ImportCell,
    },
    face_ai::cosine_similarity,
    integrations::{
        generate_api_key_material, hash_api_key, has_required_scope, normalize_code_digits,
        normalize_identity_text, normalize_pull_auth_type, normalize_sas_scopes,
        score_student_match, validate_sas_webhook_url, SAS_LMS_PROVIDER,
    },
    security::timing_safe_eq,
};

const MAX_SYNC_LOGS: i64 = 1000;

#[derive(Debug, Clone, Serialize)]
pub struct ApiKeyPublicRecord {
    pub id: i64,
    pub app_name: String,
    pub label: String,
    pub key_prefix: String,
    pub scopes: Vec<String>,
    pub is_active: bool,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub last_used_ip: Option<String>,
    pub request_count: i64,
    pub created_by: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct VerifiedApiKey {
    pub id: i64,
    pub app_name: String,
    pub label: String,
    pub key_prefix: String,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SasLmsConfigPublic {
    pub enabled: bool,
    pub webhook_url: String,
    pub auto_push_attendance: bool,
    pub auto_push_students: bool,
    pub has_webhook_secret: bool,
    pub webhook_secret_masked: String,
    pub auto_sync_students_enabled: bool,
    pub lms_students_pull_url: String,
    pub lms_pull_auth_type: String,
    pub has_lms_pull_token: bool,
    pub lms_pull_token_masked: String,
    pub auto_sync_interval_minutes: i64,
    pub auto_sync_update_existing: bool,
    pub auto_sync_create_missing_classes: bool,
    pub last_auto_sync_at: Option<String>,
    pub last_auto_sync_status: Option<String>,
    pub last_auto_sync_summary: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SasLmsConfigInternal {
    pub enabled: bool,
    pub webhook_url: String,
    pub webhook_secret: String,
    pub auto_push_attendance: bool,
    pub auto_push_students: bool,
    pub auto_sync_students_enabled: bool,
    pub lms_students_pull_url: String,
    pub lms_pull_auth_type: String,
    pub lms_pull_token: String,
    pub auto_sync_interval_minutes: i64,
    pub auto_sync_update_existing: bool,
    pub auto_sync_create_missing_classes: bool,
    pub last_auto_sync_at: Option<String>,
    pub last_auto_sync_status: Option<String>,
    pub last_auto_sync_summary: Option<String>,
    pub updated_at: Option<String>,
}

impl Default for SasLmsConfigInternal {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: String::new(),
            webhook_secret: String::new(),
            auto_push_attendance: false,
            auto_push_students: false,
            auto_sync_students_enabled: false,
            lms_students_pull_url: String::new(),
            lms_pull_auth_type: "NONE".to_string(),
            lms_pull_token: String::new(),
            auto_sync_interval_minutes: 60,
            auto_sync_update_existing: true,
            auto_sync_create_missing_classes: true,
            last_auto_sync_at: None,
            last_auto_sync_status: None,
            last_auto_sync_summary: None,
            updated_at: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SasLmsConfigPatch {
    pub enabled: Option<bool>,
    pub webhook_url: Option<String>,
    pub webhook_secret: Option<String>,
    pub clear_webhook_secret: bool,
    pub auto_push_attendance: Option<bool>,
    pub auto_push_students: Option<bool>,
    pub auto_sync_students_enabled: Option<bool>,
    pub lms_students_pull_url: Option<String>,
    pub lms_pull_auth_type: Option<String>,
    pub lms_pull_token: Option<String>,
    pub clear_lms_pull_token: bool,
    pub auto_sync_interval_minutes: Option<i64>,
    pub auto_sync_update_existing: Option<bool>,
    pub auto_sync_create_missing_classes: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IntegrationSyncLogRecord {
    pub id: i64,
    pub provider: String,
    pub direction: String,
    pub action: String,
    pub status: String,
    pub summary: Value,
    pub http_status: Option<i64>,
    pub error_msg: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StudentExternalMappingRecord {
    pub id: i64,
    pub provider: String,
    pub student_id: i64,
    pub nis: String,
    pub nisn: String,
    pub nama: String,
    pub kelas: String,
    pub external_id: String,
    pub external_nisn: String,
    pub external_nis: String,
    pub external_nama: String,
    pub external_kelas: String,
    pub match_method: String,
    pub match_confidence: f64,
    pub synced_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SasStudentInput {
    #[serde(alias = "external_id", alias = "sas_id", alias = "sasUserId")]
    pub external_id: Option<String>,
    pub nis: Option<String>,
    pub nisn: Option<String>,
    #[serde(alias = "name", alias = "nama_lengkap")]
    pub nama: Option<String>,
    #[serde(alias = "panggilan")]
    pub nickname: Option<String>,
    #[serde(alias = "kelas_nama", alias = "rombel")]
    pub kelas: Option<String>,
    #[serde(alias = "jurusan_kode")]
    pub jurusan: Option<String>,
    #[serde(alias = "tanggal_lahir", alias = "dob", alias = "tgl_lahir")]
    pub tanggal_lahir: Option<String>,
    pub status: Option<String>,
    #[serde(alias = "wa_ortu", alias = "no_wa", alias = "phone")]
    pub wa_ortu: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SasFaceMatchResult {
    pub matched: bool,
    pub similarity: f64,
    pub margin: f64,
    pub threshold: f64,
    pub margin_threshold: f64,
    pub reason: Option<String>,
    pub student: Option<Value>,
}

fn now_wib_rfc_like() -> String {
    Utc::now()
        .with_timezone(&Jakarta)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn mask_secret(secret: &str) -> String {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 6 {
        return "*".repeat(chars.len());
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars.iter().rev().take(2).collect::<Vec<_>>().into_iter().rev().collect();
    format!("{head}••••••{tail}")
}

fn parse_scopes_json(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn read_sas_lms_config_tx(conn: &Connection) -> anyhow::Result<SasLmsConfigInternal> {
    let raw_opt: Option<String> = conn
        .query_row(
            "SELECT value_json FROM settings WHERE key = 'sas_lms_config'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw_opt else {
        return Ok(SasLmsConfigInternal::default());
    };
    let parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    Ok(SasLmsConfigInternal {
        enabled: parsed["enabled"].as_bool().unwrap_or(false),
        webhook_url: parsed["webhook_url"].as_str().unwrap_or("").trim().to_string(),
        webhook_secret: parsed["webhook_secret"].as_str().unwrap_or("").trim().to_string(),
        auto_push_attendance: parsed["auto_push_attendance"].as_bool().unwrap_or(false),
        auto_push_students: parsed["auto_push_students"].as_bool().unwrap_or(false),
        auto_sync_students_enabled: parsed["auto_sync_students_enabled"].as_bool().unwrap_or(false),
        lms_students_pull_url: parsed["lms_students_pull_url"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string(),
        lms_pull_auth_type: normalize_pull_auth_type(
            parsed["lms_pull_auth_type"].as_str().unwrap_or("NONE"),
        )
        .to_string(),
        lms_pull_token: parsed["lms_pull_token"].as_str().unwrap_or("").trim().to_string(),
        auto_sync_interval_minutes: parsed["auto_sync_interval_minutes"]
            .as_i64()
            .unwrap_or(60)
            .clamp(15, 1440),
        auto_sync_update_existing: parsed["auto_sync_update_existing"].as_bool().unwrap_or(true),
        auto_sync_create_missing_classes: parsed["auto_sync_create_missing_classes"]
            .as_bool()
            .unwrap_or(true),
        last_auto_sync_at: parsed["last_auto_sync_at"].as_str().map(str::to_string),
        last_auto_sync_status: parsed["last_auto_sync_status"].as_str().map(str::to_string),
        last_auto_sync_summary: parsed["last_auto_sync_summary"].as_str().map(str::to_string),
        updated_at: parsed["updated_at"].as_str().map(str::to_string),
    })
}

fn to_public_sas_config(cfg: &SasLmsConfigInternal) -> SasLmsConfigPublic {
    SasLmsConfigPublic {
        enabled: cfg.enabled,
        webhook_url: cfg.webhook_url.clone(),
        auto_push_attendance: cfg.auto_push_attendance,
        auto_push_students: cfg.auto_push_students,
        has_webhook_secret: !cfg.webhook_secret.is_empty(),
        webhook_secret_masked: mask_secret(&cfg.webhook_secret),
        auto_sync_students_enabled: cfg.auto_sync_students_enabled,
        lms_students_pull_url: cfg.lms_students_pull_url.clone(),
        lms_pull_auth_type: cfg.lms_pull_auth_type.clone(),
        has_lms_pull_token: !cfg.lms_pull_token.is_empty(),
        lms_pull_token_masked: mask_secret(&cfg.lms_pull_token),
        auto_sync_interval_minutes: cfg.auto_sync_interval_minutes,
        auto_sync_update_existing: cfg.auto_sync_update_existing,
        auto_sync_create_missing_classes: cfg.auto_sync_create_missing_classes,
        last_auto_sync_at: cfg.last_auto_sync_at.clone(),
        last_auto_sync_status: cfg.last_auto_sync_status.clone(),
        last_auto_sync_summary: cfg.last_auto_sync_summary.clone(),
        updated_at: cfg.updated_at.clone(),
    }
}

fn serialize_sas_config_internal(cfg: &SasLmsConfigInternal) -> Value {
    json!({
        "enabled": cfg.enabled,
        "webhook_url": cfg.webhook_url,
        "webhook_secret": cfg.webhook_secret,
        "auto_push_attendance": cfg.auto_push_attendance,
        "auto_push_students": cfg.auto_push_students,
        "auto_sync_students_enabled": cfg.auto_sync_students_enabled,
        "lms_students_pull_url": cfg.lms_students_pull_url,
        "lms_pull_auth_type": cfg.lms_pull_auth_type,
        "lms_pull_token": cfg.lms_pull_token,
        "auto_sync_interval_minutes": cfg.auto_sync_interval_minutes,
        "auto_sync_update_existing": cfg.auto_sync_update_existing,
        "auto_sync_create_missing_classes": cfg.auto_sync_create_missing_classes,
        "last_auto_sync_at": cfg.last_auto_sync_at,
        "last_auto_sync_status": cfg.last_auto_sync_status,
        "last_auto_sync_summary": cfg.last_auto_sync_summary,
        "updated_at": cfg.updated_at,
    })
}

pub(crate) fn insert_integration_sync_log_tx(
    conn: &Connection,
    provider: &str,
    direction: &str,
    action: &str,
    status: &str,
    summary: &Value,
    http_status: Option<i64>,
    error_msg: Option<&str>,
    created_at: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO integration_sync_logs (provider, direction, action, status, summary_json, http_status, error_msg, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            provider,
            direction,
            action,
            status,
            serde_json::to_string(summary).unwrap_or_else(|_| "{}".into()),
            http_status,
            error_msg,
            created_at
        ],
    )?;
    conn.execute(
        "DELETE FROM integration_sync_logs
         WHERE id NOT IN (SELECT id FROM integration_sync_logs ORDER BY id DESC LIMIT ?1)",
        params![MAX_SYNC_LOGS],
    )?;
    Ok(())
}

impl DbPool {
    // =========================================================================
    // API KEYS MANAGEMENT (SAS LMS)
    // =========================================================================

    pub fn list_api_keys(&self, app_name: &str) -> anyhow::Result<Vec<ApiKeyPublicRecord>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT id, app_name, label, key_prefix, scopes_json, is_active, expires_at,
                    last_used_at, last_used_ip, request_count, created_by, created_at
             FROM api_keys
             WHERE app_name = ?1
             ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map(params![app_name], |r| {
                let scopes_raw: String = r.get(4)?;
                Ok(ApiKeyPublicRecord {
                    id: r.get(0)?,
                    app_name: r.get(1)?,
                    label: r.get(2)?,
                    key_prefix: r.get(3)?,
                    scopes: parse_scopes_json(&scopes_raw),
                    is_active: r.get::<_, i64>(5)? != 0,
                    expires_at: r.get(6)?,
                    last_used_at: r.get(7)?,
                    last_used_ip: r.get(8)?,
                    request_count: r.get(9)?,
                    created_by: r.get(10)?,
                    created_at: r.get(11)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn create_api_key(
        &self,
        app_name: &str,
        label: &str,
        scopes: &[String],
        expires_days: Option<i64>,
        created_by: Option<i64>,
    ) -> Result<(ApiKeyPublicRecord, String), DbOpError> {
        let clean_label: String = label.trim().chars().take(80).collect();
        if clean_label.chars().count() < 2 {
            return Err(DbOpError::BadRequest(
                "Label API Key wajib diisi minimal 2 karakter.".to_string(),
            ));
        }
        let clean_scopes = normalize_sas_scopes(scopes);
        if clean_scopes.is_empty() {
            return Err(DbOpError::BadRequest(
                "Pilih minimal 1 izin akses (scope) untuk API Key SAS LMS.".to_string(),
            ));
        }

        let expires_at = expires_days
            .filter(|&d| d > 0)
            .map(|d| d.min(3650))
            .map(|days| {
                (Utc::now().with_timezone(&Jakarta) + Duration::days(days))
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            });
        let created_at = now_wib_rfc_like();
        let material = generate_api_key_material();
        let scopes_json = serde_json::to_string(&clean_scopes).unwrap_or_else(|_| "[]".into());

        let rec = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO api_keys (
                    app_name, label, key_prefix, key_hash, scopes_json, is_active,
                    expires_at, last_used_at, last_used_ip, request_count, created_by, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, NULL, NULL, 0, ?7, ?8)",
                params![
                    app_name,
                    clean_label,
                    material.key_prefix,
                    material.key_hash,
                    scopes_json,
                    expires_at,
                    created_by,
                    created_at
                ],
            )?;
            let id = tx.last_insert_rowid();
            let _ = insert_integration_sync_log_tx(
                &tx,
                app_name,
                "INTERNAL",
                "API_KEY_CREATED",
                "SUCCESS",
                &json!({
                    "key_id": id,
                    "label": clean_label,
                    "prefix": material.key_prefix,
                    "scopes": clean_scopes,
                }),
                Some(200),
                None,
                &created_at,
            );
            tx.commit()?;
            ApiKeyPublicRecord {
                id,
                app_name: app_name.to_string(),
                label: clean_label,
                key_prefix: material.key_prefix,
                scopes: clean_scopes,
                is_active: true,
                expires_at,
                last_used_at: None,
                last_used_ip: None,
                request_count: 0,
                created_by,
                created_at,
            }
        };
        Ok((rec, material.raw_key))
    }

    pub fn toggle_api_key(&self, id: i64) -> Result<ApiKeyPublicRecord, DbOpError> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        let row: Option<(String, String, String, String, i64, Option<String>, Option<String>, Option<String>, i64, Option<i64>, String)> = tx
            .query_row(
                "SELECT app_name, label, key_prefix, scopes_json, is_active, expires_at,
                        last_used_at, last_used_ip, request_count, created_by, created_at
                 FROM api_keys WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            app_name,
            label,
            key_prefix,
            scopes_json,
            is_active,
            expires_at,
            last_used_at,
            last_used_ip,
            request_count,
            created_by,
            created_at,
        )) = row
        else {
            return Err(DbOpError::NotFound("API Key tidak ditemukan.".to_string()));
        };

        let next_active = is_active == 0;
        tx.execute(
            "UPDATE api_keys SET is_active = ?1 WHERE id = ?2",
            params![if next_active { 1 } else { 0 }, id],
        )?;
        let now_str = now_wib_rfc_like();
        let _ = insert_integration_sync_log_tx(
            &tx,
            &app_name,
            "INTERNAL",
            if next_active { "API_KEY_ENABLED" } else { "API_KEY_REVOKED" },
            "SUCCESS",
            &json!({ "key_id": id, "label": label, "prefix": key_prefix }),
            Some(200),
            None,
            &now_str,
        );
        tx.commit()?;
        Ok(ApiKeyPublicRecord {
            id,
            app_name,
            label,
            key_prefix,
            scopes: parse_scopes_json(&scopes_json),
            is_active: next_active,
            expires_at,
            last_used_at,
            last_used_ip,
            request_count,
            created_by,
            created_at,
        })
    }

    pub fn rotate_api_key(&self, id: i64) -> Result<(ApiKeyPublicRecord, String), DbOpError> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        let row: Option<(String, String, String, Option<String>, i64, Option<i64>, String)> = tx
            .query_row(
                "SELECT app_name, label, scopes_json, expires_at, request_count, created_by, created_at
                 FROM api_keys WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((app_name, label, scopes_json, expires_at, request_count, created_by, created_at)) = row
        else {
            return Err(DbOpError::NotFound("API Key tidak ditemukan.".to_string()));
        };

        let material = generate_api_key_material();
        tx.execute(
            "UPDATE api_keys SET key_prefix = ?1, key_hash = ?2, is_active = 1 WHERE id = ?3",
            params![material.key_prefix, material.key_hash, id],
        )?;
        let now_str = now_wib_rfc_like();
        let _ = insert_integration_sync_log_tx(
            &tx,
            &app_name,
            "INTERNAL",
            "API_KEY_ROTATED",
            "SUCCESS",
            &json!({ "key_id": id, "label": label, "new_prefix": material.key_prefix }),
            Some(200),
            None,
            &now_str,
        );
        tx.commit()?;
        Ok((
            ApiKeyPublicRecord {
                id,
                app_name,
                label,
                key_prefix: material.key_prefix,
                scopes: parse_scopes_json(&scopes_json),
                is_active: true,
                expires_at,
                last_used_at: None,
                last_used_ip: None,
                request_count,
                created_by,
                created_at,
            },
            material.raw_key,
        ))
    }

    pub fn delete_api_key(&self, id: i64) -> Result<(), DbOpError> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        let existing: Option<(String, String, String)> = tx
            .query_row(
                "SELECT app_name, label, key_prefix FROM api_keys WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((app_name, label, key_prefix)) = existing else {
            return Err(DbOpError::NotFound("API Key tidak ditemukan.".to_string()));
        };
        tx.execute("DELETE FROM api_keys WHERE id = ?1", params![id])?;
        let now_str = now_wib_rfc_like();
        let _ = insert_integration_sync_log_tx(
            &tx,
            &app_name,
            "INTERNAL",
            "API_KEY_DELETED",
            "SUCCESS",
            &json!({ "key_id": id, "label": label, "prefix": key_prefix }),
            Some(200),
            None,
            &now_str,
        );
        tx.commit()?;
        Ok(())
    }

    pub fn verify_api_key(
        &self,
        raw_key: &str,
        required_scope: &str,
        client_ip: &str,
    ) -> Result<VerifiedApiKey, (u16, String)> {
        let candidate_hash = hash_api_key(raw_key);
        let now_str = now_wib_rfc_like();

        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let rows: Vec<(i64, String, String, String, String, String, i64, Option<String>)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT id, app_name, label, key_prefix, key_hash, scopes_json, is_active, expires_at
                     FROM api_keys",
                )
                .map_err(|_| (500, "Gagal memeriksa API Key.".to_string()))?;
            let collected = stmt
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                })
                .map_err(|_| (500, "Gagal membaca API Key.".to_string()))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| (500, "Gagal membaca data API Key.".to_string()))?;
            collected
        };

        let mut matched: Option<(i64, String, String, String, Vec<String>, bool, Option<String>)> = None;
        for (id, app_name, label, prefix, stored_hash, scopes_json, is_active, expires_at) in rows {
            if timing_safe_eq(&candidate_hash, &stored_hash) {
                matched = Some((
                    id,
                    app_name,
                    label,
                    prefix,
                    parse_scopes_json(&scopes_json),
                    is_active != 0,
                    expires_at,
                ));
            }
        }

        let Some((id, app_name, label, prefix, scopes, is_active, expires_at)) = matched else {
            return Err((401, "API Key SAS LMS tidak valid atau tidak terdaftar.".to_string()));
        };
        if !is_active {
            return Err((401, "API Key SAS LMS sedang dinonaktifkan (REVOKED).".to_string()));
        }
        if let Some(exp) = expires_at.as_deref().filter(|s| !s.is_empty()) {
            if exp < now_str.as_str() {
                return Err((401, format!("API Key SAS LMS sudah kedaluwarsa sejak {exp}.")));
            }
        }
        if !has_required_scope(&scopes, required_scope) {
            return Err((
                403,
                format!("API Key tidak memiliki izin scope '{required_scope}'."),
            ));
        }

        let ip_clean: String = client_ip.trim().chars().take(64).collect();
        let _ = conn.execute(
            "UPDATE api_keys
             SET last_used_at = ?1, last_used_ip = ?2, request_count = request_count + 1
             WHERE id = ?3",
            params![now_str, ip_clean, id],
        );

        Ok(VerifiedApiKey {
            id,
            app_name,
            label,
            key_prefix: prefix,
            scopes,
        })
    }

    // =========================================================================
    // SAS LMS CONFIG, LOGS & MAPPINGS
    // =========================================================================

    pub fn get_sas_lms_config_public(&self) -> anyhow::Result<SasLmsConfigPublic> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let cfg = read_sas_lms_config_tx(&conn)?;
        Ok(to_public_sas_config(&cfg))
    }

    pub fn get_sas_lms_config_internal(&self) -> anyhow::Result<SasLmsConfigInternal> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        read_sas_lms_config_tx(&conn)
    }

    pub fn save_sas_lms_config(&self, patch: SasLmsConfigPatch) -> Result<SasLmsConfigPublic, DbOpError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = read_sas_lms_config_tx(&conn)?;

        if let Some(raw) = patch.webhook_url {
            next.webhook_url = validate_sas_webhook_url(&raw).map_err(DbOpError::BadRequest)?;
        }
        if patch.clear_webhook_secret {
            next.webhook_secret.clear();
        } else if let Some(sec) = patch.webhook_secret {
            let t = sec.trim().to_string();
            if !t.is_empty() {
                next.webhook_secret = t;
            }
        }
        if let Some(raw_pull) = patch.lms_students_pull_url {
            next.lms_students_pull_url =
                validate_sas_webhook_url(&raw_pull).map_err(DbOpError::BadRequest)?;
        }
        if let Some(auth_type) = patch.lms_pull_auth_type {
            next.lms_pull_auth_type = normalize_pull_auth_type(&auth_type).to_string();
        }
        if patch.clear_lms_pull_token {
            next.lms_pull_token.clear();
        } else if let Some(tok) = patch.lms_pull_token {
            let t = tok.trim().to_string();
            if !t.is_empty() {
                next.lms_pull_token = t;
            }
        }

        if let Some(v) = patch.enabled {
            next.enabled = v;
        }
        if let Some(v) = patch.auto_push_attendance {
            next.auto_push_attendance = v;
        }
        if let Some(v) = patch.auto_push_students {
            next.auto_push_students = v;
        }
        if let Some(v) = patch.auto_sync_students_enabled {
            next.auto_sync_students_enabled = v;
        }
        if let Some(mins) = patch.auto_sync_interval_minutes {
            next.auto_sync_interval_minutes = mins.clamp(15, 1440);
        }
        if let Some(v) = patch.auto_sync_update_existing {
            next.auto_sync_update_existing = v;
        }
        if let Some(v) = patch.auto_sync_create_missing_classes {
            next.auto_sync_create_missing_classes = v;
        }
        next.updated_at = Some(now_wib_rfc_like());

        let payload = serialize_sas_config_internal(&next);
        conn.execute(
            "INSERT INTO settings (key, value_json) VALUES ('sas_lms_config', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into())],
        )?;

        Ok(to_public_sas_config(&next))
    }

    pub fn update_sas_lms_auto_sync_status(&self, status: &str, summary: &str) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(mut cfg) = read_sas_lms_config_tx(&conn) else {
            return;
        };
        cfg.last_auto_sync_at = Some(now_wib_rfc_like());
        cfg.last_auto_sync_status = Some(status.to_string());
        cfg.last_auto_sync_summary = Some(summary.chars().take(240).collect());
        let payload = serialize_sas_config_internal(&cfg);
        let _ = conn.execute(
            "INSERT INTO settings (key, value_json) VALUES ('sas_lms_config', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into())],
        );
    }

    pub fn record_integration_sync_log(
        &self,
        provider: &str,
        direction: &str,
        action: &str,
        status: &str,
        summary: Value,
        http_status: Option<i64>,
        error_msg: Option<&str>,
    ) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now_str = now_wib_rfc_like();
        let _ = insert_integration_sync_log_tx(
            &conn,
            provider,
            direction,
            action,
            status,
            &summary,
            http_status,
            error_msg,
            &now_str,
        );
    }

    pub fn list_integration_sync_logs(
        &self,
        provider: &str,
        limit: i64,
    ) -> anyhow::Result<Vec<IntegrationSyncLogRecord>> {
        let cap = limit.clamp(1, 200);
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT id, provider, direction, action, status, summary_json, http_status, error_msg, created_at
             FROM integration_sync_logs
             WHERE provider = ?1
             ORDER BY id DESC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![provider, cap], |r| {
                let sum_raw: String = r.get(5)?;
                let summary: Value = serde_json::from_str(&sum_raw).unwrap_or_else(|_| json!({}));
                Ok(IntegrationSyncLogRecord {
                    id: r.get(0)?,
                    provider: r.get(1)?,
                    direction: r.get(2)?,
                    action: r.get(3)?,
                    status: r.get(4)?,
                    summary,
                    http_status: r.get(6)?,
                    error_msg: r.get(7)?,
                    created_at: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_student_external_mappings(
        &self,
        provider: &str,
    ) -> anyhow::Result<Vec<StudentExternalMappingRecord>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(
            "SELECT m.id, m.provider, m.student_id, s.nis, s.nisn, s.nama, COALESCE(k.nama, '-'),
                    m.external_id, m.external_nisn, m.external_nis, m.external_nama, m.external_kelas,
                    m.match_method, m.match_confidence, m.synced_at
             FROM student_external_mappings m
             JOIN students s ON s.id = m.student_id
             LEFT JOIN kelas k ON k.id = s.kelas_id
             WHERE m.provider = ?1
             ORDER BY m.synced_at DESC, m.id DESC",
        )?;
        let rows = stmt
            .query_map(params![provider], |r| {
                Ok(StudentExternalMappingRecord {
                    id: r.get(0)?,
                    provider: r.get(1)?,
                    student_id: r.get(2)?,
                    nis: r.get(3)?,
                    nisn: r.get(4)?,
                    nama: r.get(5)?,
                    kelas: r.get(6)?,
                    external_id: r.get(7)?,
                    external_nisn: r.get(8)?,
                    external_nis: r.get(9)?,
                    external_nama: r.get(10)?,
                    external_kelas: r.get(11)?,
                    match_method: r.get(12)?,
                    match_confidence: r.get(13)?,
                    synced_at: r.get(14)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn delete_student_external_mapping(&self, id: i64) -> Result<(), DbOpError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let affected = conn.execute(
            "DELETE FROM student_external_mappings WHERE id = ?1",
            params![id],
        )?;
        if affected == 0 {
            return Err(DbOpError::NotFound(
                "Mapping siswa eksternal tidak ditemukan.".to_string(),
            ));
        }
        Ok(())
    }

    // =========================================================================
    // EXTERNAL SAS LMS DATA SYNC & ATTENDANCE APIS
    // =========================================================================

    #[allow(clippy::too_many_arguments)]
    pub fn query_sas_attendance(
        &self,
        tanggal: Option<&str>,
        start_date: Option<&str>,
        end_date: Option<&str>,
        kelas_id: Option<i64>,
        jurusan_kode: Option<&str>,
        status_filter: Option<&str>,
        include_raw_logs: bool,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Value> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let settings = load_settings_tx(&conn)?;
        let school_name = settings["school_name"]
            .as_str()
            .unwrap_or("SMK")
            .to_string();

        let now = JakartaNowParts::now();
        let effective_start = start_date
            .filter(|s| !s.is_empty())
            .or(tanggal.filter(|s| !s.is_empty()))
            .unwrap_or(now.date_str.as_str())
            .to_string();
        let effective_end = end_date
            .filter(|s| !s.is_empty())
            .or(tanggal.filter(|s| !s.is_empty()))
            .unwrap_or(effective_start.as_str())
            .to_string();

        let cap = limit.clamp(1, 2000);
        let skip = offset.max(0);
        let jur_filter = jurusan_kode
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty());
        let st_filter = status_filter
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty());

        let mut stmt = conn.prepare(
            "SELECT d.id, d.student_id, d.tanggal, d.jam_masuk, d.jam_keluar, d.status,
                    d.catatan, d.manual_override_at,
                    s.nis, s.nisn, s.nama, s.nickname, s.status,
                    k.id, k.nama, k.tingkat,
                    j.kode, j.nama,
                    m.external_id, m.match_method
             FROM daily_attendance d
             JOIN students s ON s.id = d.student_id
             LEFT JOIN kelas k ON k.id = s.kelas_id
             LEFT JOIN jurusans j ON j.id = k.jurusan_id
             LEFT JOIN student_external_mappings m
               ON m.student_id = s.id AND m.provider = ?1
             WHERE d.tanggal >= ?2 AND d.tanggal <= ?3
             ORDER BY d.tanggal DESC, k.nama ASC, s.nama ASC",
        )?;

        let mut all_items: Vec<Value> = Vec::new();
        let rows = stmt.query_map(
            params![SAS_LMS_PROVIDER, effective_start, effective_end],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, Option<i64>>(13)?,
                    r.get::<_, Option<String>>(14)?,
                    r.get::<_, Option<String>>(15)?,
                    r.get::<_, Option<String>>(16)?,
                    r.get::<_, Option<String>>(17)?,
                    r.get::<_, Option<String>>(18)?,
                    r.get::<_, Option<String>>(19)?,
                ))
            },
        )?;

        for row_res in rows {
            let (
                att_id,
                student_id,
                tgl,
                jam_masuk,
                jam_keluar,
                status,
                catatan,
                override_at,
                nis,
                nisn,
                nama,
                nickname,
                student_status,
                k_id,
                k_nama,
                k_tingkat,
                j_kode,
                j_nama,
                external_id,
                match_method,
            ) = row_res?;

            if let Some(target_kid) = kelas_id {
                if k_id != Some(target_kid) {
                    continue;
                }
            }
            if let Some(ref target_jur) = jur_filter {
                if j_kode.as_deref().unwrap_or("") != target_jur.as_str() {
                    continue;
                }
            }
            if let Some(ref target_st) = st_filter {
                if status != target_st.as_str() {
                    continue;
                }
            }

            all_items.push(json!({
                "attendance_id": att_id,
                "student_id": student_id,
                "external_id": external_id,
                "match_method": match_method,
                "nis": nis,
                "nisn": nisn,
                "nama": nama,
                "nickname": nickname,
                "student_status": student_status,
                "kelas_id": k_id,
                "kelas": k_nama.unwrap_or_else(|| "-".to_string()),
                "tingkat": k_tingkat.unwrap_or_default(),
                "jurusan_kode": j_kode.unwrap_or_default(),
                "jurusan": j_nama.unwrap_or_default(),
                "tanggal": tgl,
                "jam_masuk": jam_masuk,
                "jam_keluar": jam_keluar,
                "status": status,
                "catatan": catatan,
                "manual_override_at": override_at,
            }));
        }

        let total = all_items.len();
        let paged_items: Vec<Value> = all_items
            .into_iter()
            .skip(skip as usize)
            .take(cap as usize)
            .collect();

        let raw_logs: Vec<Value> = if include_raw_logs {
            let start_ts = format!("{effective_start}T00:00:00");
            let end_ts = format!("{effective_end}T23:59:59");
            let mut lstmt = conn.prepare(
                "SELECT l.id, l.student_id, m.external_id, s.nisn, s.nama, l.gate_id, l.camera_id,
                        l.timestamp, l.tipe, l.status, l.similarity_score, l.is_manual_override
                 FROM attendance_logs l
                 JOIN students s ON s.id = l.student_id
                 LEFT JOIN student_external_mappings m ON m.student_id = s.id AND m.provider = ?1
                 WHERE l.timestamp >= ?2 AND l.timestamp <= ?3
                 ORDER BY l.timestamp DESC, l.id DESC
                 LIMIT 500",
            )?;
            let mapped = lstmt
                .query_map(params![SAS_LMS_PROVIDER, start_ts, end_ts], |r| {
                    Ok(json!({
                        "log_id": r.get::<_, i64>(0)?,
                        "student_id": r.get::<_, i64>(1)?,
                        "external_id": r.get::<_, Option<String>>(2)?,
                        "nisn": r.get::<_, String>(3)?,
                        "nama": r.get::<_, String>(4)?,
                        "gate_id": r.get::<_, i64>(5)?,
                        "camera_id": r.get::<_, i64>(6)?,
                        "timestamp": r.get::<_, String>(7)?,
                        "tipe": r.get::<_, String>(8)?,
                        "status": r.get::<_, String>(9)?,
                        "similarity_score": r.get::<_, Option<f64>>(10)?,
                        "is_manual_override": r.get::<_, i64>(11)? != 0,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            mapped
        } else {
            Vec::new()
        };

        Ok(json!({
            "ok": true,
            "provider": SAS_LMS_PROVIDER,
            "school_name": school_name,
            "timezone": "Asia/Jakarta",
            "server_time_wib": now.date_time_str,
            "range": {
                "start_date": effective_start,
                "end_date": effective_end,
            },
            "pagination": {
                "total": total,
                "limit": cap,
                "offset": skip,
                "returned": paged_items.len(),
            },
            "items": paged_items,
            "raw_logs": raw_logs,
        }))
    }

    pub fn export_sas_students(
        &self,
        kelas_id: Option<i64>,
        status_filter: Option<&str>,
        only_unmapped: bool,
    ) -> anyhow::Result<Value> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let st_filter = status_filter
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty());

        let mut stmt = conn.prepare(
            "SELECT s.id, s.nis, s.nisn, s.nama, s.nickname, s.kelas_id, s.tanggal_lahir,
                    s.status, (s.embedding IS NOT NULL AND length(s.embedding) >= 4) AS has_emb,
                    s.embedding_quality_score, s.embedding_updated_at, s.wa_ortu, s.created_at,
                    k.nama, k.tingkat, k.shift,
                    j.kode, j.nama,
                    m.external_id, m.match_method, m.synced_at
             FROM students s
             LEFT JOIN kelas k ON k.id = s.kelas_id
             LEFT JOIN jurusans j ON j.id = k.jurusan_id
             LEFT JOIN student_external_mappings m ON m.student_id = s.id AND m.provider = ?1
             ORDER BY k.nama ASC, s.nama ASC",
        )?;

        let mut items = Vec::new();
        let rows = stmt.query_map(params![SAS_LMS_PROVIDER], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, i64>(8)? != 0,
                r.get::<_, f64>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, Option<String>>(13)?,
                r.get::<_, Option<String>>(14)?,
                r.get::<_, Option<String>>(15)?,
                r.get::<_, Option<String>>(16)?,
                r.get::<_, Option<String>>(17)?,
                r.get::<_, Option<String>>(18)?,
                r.get::<_, Option<String>>(19)?,
                r.get::<_, Option<String>>(20)?,
            ))
        })?;

        for row_res in rows {
            let (
                id,
                nis,
                nisn,
                nama,
                nickname,
                kid,
                tanggal_lahir,
                status,
                has_emb,
                emb_q,
                emb_upd,
                wa_ortu,
                created_at,
                k_nama,
                k_tingkat,
                k_shift,
                j_kode,
                j_nama,
                ext_id,
                match_method,
                synced_at,
            ) = row_res?;

            if let Some(target_kid) = kelas_id {
                if kid != target_kid {
                    continue;
                }
            }
            if let Some(ref target_st) = st_filter {
                if status != target_st.as_str() {
                    continue;
                }
            }
            if only_unmapped && ext_id.is_some() {
                continue;
            }

            items.push(json!({
                "student_id": id,
                "external_id": ext_id,
                "match_method": match_method,
                "synced_at": synced_at,
                "nis": nis,
                "nisn": nisn,
                "nama": nama,
                "nickname": nickname,
                "kelas_id": kid,
                "kelas": k_nama.unwrap_or_else(|| "-".to_string()),
                "tingkat": k_tingkat.unwrap_or_default(),
                "shift": k_shift.unwrap_or_default(),
                "jurusan_kode": j_kode.unwrap_or_default(),
                "jurusan": j_nama.unwrap_or_default(),
                "tanggal_lahir": tanggal_lahir,
                "status": status,
                "has_face_embedding": has_emb,
                "embedding_quality_score": emb_q,
                "embedding_updated_at": emb_upd,
                "wa_ortu": wa_ortu,
                "created_at": created_at,
            }));
        }

        let mapped_count = items
            .iter()
            .filter(|i| i["external_id"].is_string())
            .count();

        Ok(json!({
            "ok": true,
            "provider": SAS_LMS_PROVIDER,
            "total": items.len(),
            "mapped_count": mapped_count,
            "unmapped_count": items.len().saturating_sub(mapped_count),
            "students": items,
        }))
    }

    pub fn sync_sas_students_batch(
        &self,
        records: &[SasStudentInput],
        update_existing: bool,
        create_missing_classes: bool,
    ) -> Result<Value, DbOpError> {
        if records.is_empty() {
            return Err(DbOpError::BadRequest(
                "Daftar siswa (students) tidak boleh kosong.".to_string(),
            ));
        }
        if records.len() > 3000 {
            return Err(DbOpError::BadRequest(
                "Maksimal 3000 siswa per batch sinkronisasi SAS LMS.".to_string(),
            ));
        }

        let mut mutated = false;
        let out = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let now_str = now_wib_rfc_like();

            let mut jurusans = read_jurusans_conn(&tx)?;
            let mut kelas_list = read_kelas_conn(&tx)?;
            let mut next_jur_id = jurusans.iter().map(|j| j.id).max().unwrap_or(0) + 1;
            let mut next_kelas_id = kelas_list.iter().map(|k| k.id).max().unwrap_or(0) + 1;
            let mut next_student_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM students", [], |r| r.get(0))?;

            struct LocalStu {
                id: i64,
                nis: String,
                nisn: String,
                nama: String,
                kelas_id: i64,
                kelas_nama: String,
                tanggal_lahir: String,
                status: String,
                wa_ortu: String,
            }

            let kelas_name_map: HashMap<i64, String> =
                kelas_list.iter().map(|k| (k.id, k.nama.clone())).collect();

            let mut existing_vec: Vec<LocalStu> = {
                let mut stmt = tx.prepare(
                    "SELECT id, nis, nisn, nama, kelas_id, tanggal_lahir, status, wa_ortu
                     FROM students ORDER BY id ASC",
                )?;
                let rows = stmt
                    .query_map([], |r| {
                        let kid: i64 = r.get(4)?;
                        Ok(LocalStu {
                            id: r.get(0)?,
                            nis: r.get(1)?,
                            nisn: r.get(2)?,
                            nama: r.get(3)?,
                            kelas_id: kid,
                            kelas_nama: kelas_name_map
                                .get(&kid)
                                .cloned()
                                .unwrap_or_else(|| "-".to_string()),
                            tanggal_lahir: r.get(5)?,
                            status: r.get(6)?,
                            wa_ortu: r.get(7)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };

            let mut ext_map: HashMap<String, i64> = {
                let mut stmt = tx.prepare(
                    "SELECT external_id, student_id FROM student_external_mappings WHERE provider = ?1",
                )?;
                let rows = stmt
                    .query_map(params![SAS_LMS_PROVIDER], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                    })?
                    .collect::<rusqlite::Result<HashMap<_, _>>>()?;
                rows
            };

            let mut created = 0usize;
            let mut updated = 0usize;
            let mut matched = 0usize;
            let mut skipped = 0usize;
            let mut created_classes: Vec<String> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            let mut results: Vec<Value> = Vec::new();

            for (idx, item) in records.iter().enumerate() {
                let row_num = idx + 1;
                let ext_id = item.external_id.as_deref().unwrap_or("").trim().to_string();
                let nis = normalize_code_digits(item.nis.as_deref().unwrap_or(""));
                let nisn = normalize_code_digits(item.nisn.as_deref().unwrap_or(""));
                let nama = item.nama.as_deref().unwrap_or("").trim().to_string();
                let kelas_raw = item.kelas.as_deref().unwrap_or("").trim().to_string();

                if nama.is_empty() && nis.is_empty() && nisn.is_empty() && ext_id.is_empty() {
                    continue;
                }

                // Cari kecocokan deterministik terhadap data lokal
                let mapped_sid = if !ext_id.is_empty() {
                    ext_map.get(&ext_id).copied()
                } else {
                    None
                };
                let parsed_dob = item
                    .tanggal_lahir
                    .as_deref()
                    .and_then(|raw| normalize_excel_birth_date(&ImportCell::Text(raw.to_string())));

                let mut best_match: Option<(usize, &'static str, f64)> = None;
                for (local_idx, stu) in existing_vec.iter().enumerate() {
                    if let Some(score) = score_student_match(
                        mapped_sid,
                        stu.id,
                        &nisn,
                        &stu.nisn,
                        &nis,
                        &stu.nis,
                        &nama,
                        &stu.nama,
                        &kelas_raw,
                        &stu.kelas_nama,
                        parsed_dob.as_deref(),
                        &stu.tanggal_lahir,
                    ) {
                        if best_match
                            .as_ref()
                            .is_none_or(|(_, _, prev_conf)| score.confidence > *prev_conf)
                        {
                            best_match = Some((local_idx, score.method, score.confidence));
                        }
                    }
                }

                // Tentukan kelas_id bila kelas dikirim
                let resolved_kelas_id = if !kelas_raw.is_empty() {
                    let (tingkat, jur_kode_parsed, kelas_clean) = parse_kelas_hierarchy(&kelas_raw);
                    let jur_kode = item
                        .jurusan
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_ascii_uppercase())
                        .unwrap_or(jur_kode_parsed);

                    if let Some(k) = kelas_list
                        .iter()
                        .find(|k| k.nama.eq_ignore_ascii_case(&kelas_clean))
                    {
                        Some((k.id, k.nama.clone()))
                    } else if create_missing_classes {
                        let jur_id = if let Some(j) = jurusans
                            .iter()
                            .find(|j| j.kode.eq_ignore_ascii_case(&jur_kode))
                        {
                            j.id
                        } else {
                            let new_j = JurusanRecord {
                                id: next_jur_id,
                                kode: jur_kode.clone(),
                                nama: format!("Jurusan {jur_kode}"),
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
                            tingkat,
                            nama: kelas_clean.clone(),
                            shift: "PAGI".to_string(),
                        };
                        next_kelas_id += 1;
                        tx.execute(
                            "INSERT INTO kelas (id, jurusan_id, tingkat, nama, shift) VALUES (?1, ?2, ?3, ?4, ?5)",
                            params![new_k.id, new_k.jurusan_id, new_k.tingkat, new_k.nama, new_k.shift],
                        )?;
                        let kid = new_k.id;
                        let kname = new_k.nama.clone();
                        created_classes.push(kname.clone());
                        kelas_list.push(new_k);
                        mutated = true;
                        Some((kid, kname))
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some((local_idx, match_method, match_conf)) = best_match {
                    let stu_id = existing_vec[local_idx].id;
                    matched += 1;

                    if update_existing {
                        let next_nis = if nis.is_empty() {
                            existing_vec[local_idx].nis.clone()
                        } else {
                            nis.clone()
                        };
                        let next_nisn = if nisn.is_empty() {
                            existing_vec[local_idx].nisn.clone()
                        } else {
                            nisn.clone()
                        };
                        let next_nama = if nama.is_empty() {
                            existing_vec[local_idx].nama.clone()
                        } else {
                            nama.clone()
                        };
                        let next_nick = item
                            .nickname
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                next_nama.split(' ').next().unwrap_or(&next_nama).to_string()
                            });
                        let (next_kid, next_kname) = resolved_kelas_id
                            .unwrap_or((existing_vec[local_idx].kelas_id, existing_vec[local_idx].kelas_nama.clone()));
                        let next_dob = parsed_dob.unwrap_or_else(|| existing_vec[local_idx].tanggal_lahir.clone());
                        let next_status = item
                            .status
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| normalize_student_status(s).to_string())
                            .unwrap_or_else(|| existing_vec[local_idx].status.clone());
                        let incoming_wa = normalize_wa_phone(item.wa_ortu.as_deref().unwrap_or(""));
                        let next_wa = if incoming_wa.is_empty() {
                            existing_vec[local_idx].wa_ortu.clone()
                        } else {
                            incoming_wa
                        };

                        tx.execute(
                            "UPDATE students
                             SET nis = ?1, nisn = ?2, nama = ?3, nickname = ?4,
                                 kelas_id = ?5, tanggal_lahir = ?6, status = ?7, wa_ortu = ?8
                             WHERE id = ?9",
                            params![
                                next_nis, next_nisn, next_nama, next_nick, next_kid, next_dob,
                                next_status, next_wa, stu_id
                            ],
                        )?;
                        existing_vec[local_idx].nis = next_nis;
                        existing_vec[local_idx].nisn = next_nisn;
                        existing_vec[local_idx].nama = next_nama;
                        existing_vec[local_idx].kelas_id = next_kid;
                        existing_vec[local_idx].kelas_nama = next_kname;
                        existing_vec[local_idx].tanggal_lahir = next_dob;
                        existing_vec[local_idx].status = next_status;
                        existing_vec[local_idx].wa_ortu = next_wa;
                        updated += 1;
                        mutated = true;
                    }

                    if !ext_id.is_empty() {
                        tx.execute(
                            "DELETE FROM student_external_mappings
                             WHERE provider = ?1 AND external_id = ?2 AND student_id != ?3",
                            params![SAS_LMS_PROVIDER, ext_id, stu_id],
                        )?;
                        tx.execute(
                            "INSERT INTO student_external_mappings (
                                provider, student_id, external_id, external_nisn, external_nis,
                                external_nama, external_kelas, match_method, match_confidence, synced_at, metadata_json
                             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, '{}')
                             ON CONFLICT(provider, student_id) DO UPDATE SET
                                external_id = excluded.external_id,
                                external_nisn = excluded.external_nisn,
                                external_nis = excluded.external_nis,
                                external_nama = excluded.external_nama,
                                external_kelas = excluded.external_kelas,
                                match_method = excluded.match_method,
                                match_confidence = excluded.match_confidence,
                                synced_at = excluded.synced_at",
                            params![
                                SAS_LMS_PROVIDER,
                                stu_id,
                                ext_id,
                                nisn,
                                nis,
                                nama,
                                kelas_raw,
                                match_method,
                                match_conf,
                                now_str
                            ],
                        )?;
                        ext_map.insert(ext_id.clone(), stu_id);
                        mutated = true;
                    }

                    if results.len() < 300 {
                        results.push(json!({
                            "row": row_num,
                            "action": if update_existing { "UPDATED" } else { "MATCHED" },
                            "student_id": stu_id,
                            "external_id": if ext_id.is_empty() { Value::Null } else { json!(ext_id) },
                            "nisn": existing_vec[local_idx].nisn,
                            "nama": existing_vec[local_idx].nama,
                            "kelas": existing_vec[local_idx].kelas_nama,
                            "match_method": match_method,
                            "confidence": match_conf,
                        }));
                    }
                    continue;
                }

                // Siswa baru
                if nis.is_empty() || nisn.is_empty() || nama.is_empty() || resolved_kelas_id.is_none() {
                    skipped += 1;
                    errors.push(format!(
                        "Baris {row_num} ({nama}): Siswa baru wajib memiliki nis, nisn, nama, dan kelas yang valid."
                    ));
                    if results.len() < 300 {
                        results.push(json!({
                            "row": row_num,
                            "action": "SKIPPED",
                            "external_id": if ext_id.is_empty() { Value::Null } else { json!(ext_id) },
                            "reason": "Data siswa baru belum lengkap (butuh nis, nisn, nama, kelas).",
                        }));
                    }
                    continue;
                }

                let (kid, kname) = resolved_kelas_id.unwrap();
                let dob_final = parsed_dob.unwrap_or_else(|| "2008-01-01".to_string());
                let nick_final = item
                    .nickname
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| nama.split(' ').next().unwrap_or(&nama).to_string());
                let st_final = item
                    .status
                    .as_deref()
                    .map(|s| normalize_student_status(s).to_string())
                    .unwrap_or_else(|| "AKTIF".to_string());
                let wa_final = normalize_wa_phone(item.wa_ortu.as_deref().unwrap_or(""));

                let new_id = next_student_id;
                next_student_id += 1;
                let created_at = Utc::now().to_rfc3339();
                tx.execute(
                    "INSERT INTO students (
                        id, nis, nisn, nama, nickname, kelas_id, tanggal_lahir, status,
                        embedding, embedding_quality_score, embedding_updated_at, foto_ref, wa_ortu, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 0, NULL, NULL, ?9, ?10)",
                    params![
                        new_id, nis, nisn, nama, nick_final, kid, dob_final, st_final, wa_final, created_at
                    ],
                )?;

                if !ext_id.is_empty() {
                    tx.execute(
                        "DELETE FROM student_external_mappings
                         WHERE provider = ?1 AND external_id = ?2 AND student_id != ?3",
                        params![SAS_LMS_PROVIDER, ext_id, new_id],
                    )?;
                    tx.execute(
                        "INSERT INTO student_external_mappings (
                            provider, student_id, external_id, external_nisn, external_nis,
                            external_nama, external_kelas, match_method, match_confidence, synced_at, metadata_json
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'CREATED_SYNC', 1.0, ?8, '{}')
                         ON CONFLICT(provider, student_id) DO UPDATE SET
                            external_id = excluded.external_id,
                            synced_at = excluded.synced_at",
                        params![
                            SAS_LMS_PROVIDER,
                            new_id,
                            ext_id,
                            nisn,
                            nis,
                            nama,
                            kname,
                            now_str
                        ],
                    )?;
                    ext_map.insert(ext_id.clone(), new_id);
                }

                existing_vec.push(LocalStu {
                    id: new_id,
                    nis: nis.clone(),
                    nisn: nisn.clone(),
                    nama: nama.clone(),
                    kelas_id: kid,
                    kelas_nama: kname.clone(),
                    tanggal_lahir: dob_final,
                    status: st_final,
                    wa_ortu: wa_final,
                });
                created += 1;
                mutated = true;

                if results.len() < 300 {
                    results.push(json!({
                        "row": row_num,
                        "action": "CREATED",
                        "student_id": new_id,
                        "external_id": if ext_id.is_empty() { Value::Null } else { json!(ext_id) },
                        "nisn": nisn,
                        "nama": nama,
                        "kelas": kname,
                        "match_method": "CREATED_SYNC",
                        "confidence": 1.0,
                    }));
                }
            }

            let summary = json!({
                "total": records.len(),
                "matched": matched,
                "created": created,
                "updated": updated,
                "skipped": skipped,
                "created_classes": created_classes,
            });
            let _ = insert_integration_sync_log_tx(
                &tx,
                SAS_LMS_PROVIDER,
                "INBOUND",
                "STUDENTS_SYNC",
                if skipped > 0 && created == 0 && updated == 0 && matched == 0 {
                    "WARNING"
                } else {
                    "SUCCESS"
                },
                &summary,
                Some(200),
                None,
                &now_str,
            );
            tx.commit()?;

            json!({
                "ok": true,
                "provider": SAS_LMS_PROVIDER,
                "total": records.len(),
                "matched": matched,
                "created": created,
                "updated": updated,
                "skipped": skipped,
                "created_classes": created_classes,
                "errors": errors,
                "results": results,
                "has_changes": mutated,
            })
        };

        if mutated {
            self.bump_version();
        }
        Ok(out)
    }

    pub fn match_sas_students(
        &self,
        records: &[SasStudentInput],
        persist_mapping: bool,
    ) -> Result<Value, DbOpError> {
        if records.is_empty() {
            return Err(DbOpError::BadRequest(
                "Daftar kandidat siswa (students) tidak boleh kosong.".to_string(),
            ));
        }
        if records.len() > 3000 {
            return Err(DbOpError::BadRequest(
                "Maksimal 3000 siswa per permintaan pencocokan.".to_string(),
            ));
        }

        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        let now_str = now_wib_rfc_like();

        struct LocalCandidate {
            id: i64,
            nis: String,
            nisn: String,
            nama: String,
            kelas: String,
            tanggal_lahir: String,
            status: String,
            has_face_embedding: bool,
        }

        let candidates: Vec<LocalCandidate> = {
            let mut stmt = tx.prepare(
                "SELECT s.id, s.nis, s.nisn, s.nama, COALESCE(k.nama, '-'), s.tanggal_lahir, s.status,
                        (s.embedding IS NOT NULL AND length(s.embedding) >= 4)
                 FROM students s
                 LEFT JOIN kelas k ON k.id = s.kelas_id
                 ORDER BY s.id ASC",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(LocalCandidate {
                        id: r.get(0)?,
                        nis: r.get(1)?,
                        nisn: r.get(2)?,
                        nama: r.get(3)?,
                        kelas: r.get(4)?,
                        tanggal_lahir: r.get(5)?,
                        status: r.get(6)?,
                        has_face_embedding: r.get::<_, i64>(7)? != 0,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        let existing_ext: HashMap<String, i64> = {
            let mut stmt = tx.prepare(
                "SELECT external_id, student_id FROM student_external_mappings WHERE provider = ?1",
            )?;
            let rows = stmt
                .query_map(params![SAS_LMS_PROVIDER], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            rows
        };

        let mut matched_count = 0usize;
        let mut unmatched_count = 0usize;
        let mut saved_mappings = 0usize;
        let mut matched_student_ids = HashSet::new();
        let mut matches = Vec::with_capacity(records.len());

        for item in records {
            let ext_id = item.external_id.as_deref().unwrap_or("").trim().to_string();
            let nisn = normalize_code_digits(item.nisn.as_deref().unwrap_or(""));
            let nis = normalize_code_digits(item.nis.as_deref().unwrap_or(""));
            let nama = item.nama.as_deref().unwrap_or("").trim().to_string();
            let kelas = item.kelas.as_deref().unwrap_or("").trim().to_string();
            let parsed_dob = item
                .tanggal_lahir
                .as_deref()
                .and_then(|raw| normalize_excel_birth_date(&ImportCell::Text(raw.to_string())));

            let mapped_sid = if !ext_id.is_empty() {
                existing_ext.get(&ext_id).copied()
            } else {
                None
            };

            let mut best: Option<(&LocalCandidate, &'static str, f64)> = None;
            for cand in &candidates {
                if let Some(score) = score_student_match(
                    mapped_sid,
                    cand.id,
                    &nisn,
                    &cand.nisn,
                    &nis,
                    &cand.nis,
                    &nama,
                    &cand.nama,
                    &kelas,
                    &cand.kelas,
                    parsed_dob.as_deref(),
                    &cand.tanggal_lahir,
                ) {
                    if best
                        .as_ref()
                        .is_none_or(|(_, _, prev)| score.confidence > *prev)
                    {
                        best = Some((cand, score.method, score.confidence));
                    }
                }
            }

            if let Some((cand, method, confidence)) = best {
                matched_count += 1;
                let mut mapping_saved = false;
                if persist_mapping && !ext_id.is_empty() && matched_student_ids.insert(cand.id) {
                    tx.execute(
                        "DELETE FROM student_external_mappings
                         WHERE provider = ?1 AND external_id = ?2 AND student_id != ?3",
                        params![SAS_LMS_PROVIDER, ext_id, cand.id],
                    )?;
                    tx.execute(
                        "INSERT INTO student_external_mappings (
                            provider, student_id, external_id, external_nisn, external_nis,
                            external_nama, external_kelas, match_method, match_confidence, synced_at, metadata_json
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, '{}')
                         ON CONFLICT(provider, student_id) DO UPDATE SET
                            external_id = excluded.external_id,
                            external_nisn = excluded.external_nisn,
                            external_nis = excluded.external_nis,
                            external_nama = excluded.external_nama,
                            external_kelas = excluded.external_kelas,
                            match_method = excluded.match_method,
                            match_confidence = excluded.match_confidence,
                            synced_at = excluded.synced_at",
                        params![
                            SAS_LMS_PROVIDER,
                            cand.id,
                            ext_id,
                            nisn,
                            nis,
                            nama,
                            kelas,
                            method,
                            confidence,
                            now_str
                        ],
                    )?;
                    saved_mappings += 1;
                    mapping_saved = true;
                }

                matches.push(json!({
                    "external_id": if ext_id.is_empty() { Value::Null } else { json!(ext_id) },
                    "matched": true,
                    "match_method": method,
                    "confidence": confidence,
                    "mapping_saved": mapping_saved,
                    "student": {
                        "student_id": cand.id,
                        "nis": cand.nis,
                        "nisn": cand.nisn,
                        "nama": cand.nama,
                        "kelas": cand.kelas,
                        "status": cand.status,
                        "has_face_embedding": cand.has_face_embedding,
                    }
                }));
            } else {
                unmatched_count += 1;
                matches.push(json!({
                    "external_id": if ext_id.is_empty() { Value::Null } else { json!(ext_id) },
                    "matched": false,
                    "match_method": "UNMATCHED",
                    "confidence": 0.0,
                    "mapping_saved": false,
                    "input": {
                        "nisn": nisn,
                        "nis": nis,
                        "nama": nama,
                        "kelas": kelas,
                    },
                    "student": Value::Null,
                }));
            }
        }

        let summary = json!({
            "total": records.len(),
            "matched": matched_count,
            "unmatched": unmatched_count,
            "saved_mappings": saved_mappings,
        });
        let _ = insert_integration_sync_log_tx(
            &tx,
            SAS_LMS_PROVIDER,
            "INBOUND",
            "STUDENTS_MATCH",
            "SUCCESS",
            &summary,
            Some(200),
            None,
            &now_str,
        );
        tx.commit()?;

        Ok(json!({
            "ok": true,
            "provider": SAS_LMS_PROVIDER,
            "total": records.len(),
            "matched": matched_count,
            "unmatched": unmatched_count,
            "saved_mappings": saved_mappings,
            "matches": matches,
        }))
    }

    pub fn match_face_embedding_for_sas(&self, embedding: &[f32]) -> anyhow::Result<SasFaceMatchResult> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let settings = load_settings_tx(&conn)?;
        let threshold = settings["threshold_recognition"].as_f64().unwrap_or(0.60);
        let margin_min = settings["match_margin_min"].as_f64().unwrap_or(0.09);
        let now = JakartaNowParts::now();

        let mut stmt = conn.prepare(
            "SELECT s.id, s.nis, s.nisn, s.nama, s.nickname, COALESCE(k.nama, '-'), s.status,
                    s.embedding, m.external_id
             FROM students s
             LEFT JOIN kelas k ON k.id = s.kelas_id
             LEFT JOIN student_external_mappings m ON m.student_id = s.id AND m.provider = ?1
             WHERE s.status != 'LULUS' AND s.embedding IS NOT NULL AND length(s.embedding) >= 4",
        )?;

        struct ScoredStudent {
            id: i64,
            nis: String,
            nisn: String,
            nama: String,
            nickname: String,
            kelas: String,
            status: String,
            external_id: Option<String>,
            similarity: f64,
        }

        let mut scored: Vec<ScoredStudent> = Vec::new();
        let rows = stmt.query_map(params![SAS_LMS_PROVIDER], |r| {
            let blob: Vec<u8> = r.get(7)?;
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                blob,
                r.get::<_, Option<String>>(8)?,
            ))
        })?;

        for row_res in rows {
            let (id, nis, nisn, nama, nickname, kelas, status, blob, external_id) = row_res?;
            let Some(vec) = decode_embedding_blob(&blob) else {
                continue;
            };
            if vec.len() != embedding.len() {
                continue;
            }
            let sim = cosine_similarity(embedding, &vec);
            scored.push(ScoredStudent {
                id,
                nis,
                nisn,
                nama,
                nickname,
                kelas,
                status,
                external_id,
                similarity: sim,
            });
        }

        scored.sort_by(|a, b| {
            b.similarity
                .partial_cmp(&a.similarity)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let Some(top1) = scored.first() else {
            return Ok(SasFaceMatchResult {
                matched: false,
                similarity: 0.0,
                margin: 0.0,
                threshold,
                margin_threshold: margin_min,
                reason: Some("Belum ada siswa dengan embedding wajah 512-D yang terdaftar.".to_string()),
                student: None,
            });
        };

        let top2_sim = scored.get(1).map(|s| s.similarity).unwrap_or(0.0);
        let margin = (top1.similarity - top2_sim).max(0.0);
        let sim_rounded = (top1.similarity * 10000.0).round() / 10000.0;
        let margin_rounded = (margin * 10000.0).round() / 10000.0;

        if top1.similarity < threshold {
            return Ok(SasFaceMatchResult {
                matched: false,
                similarity: sim_rounded,
                margin: margin_rounded,
                threshold,
                margin_threshold: margin_min,
                reason: Some(format!(
                    "Skor kemiripan wajah ({sim_rounded:.3}) di bawah ambang batas ({threshold:.3})."
                )),
                student: None,
            });
        }
        if scored.len() > 1 && margin < margin_min {
            return Ok(SasFaceMatchResult {
                matched: false,
                similarity: sim_rounded,
                margin: margin_rounded,
                threshold,
                margin_threshold: margin_min,
                reason: Some(format!(
                    "Kandidat ambigu: selisih Top-1 vs Top-2 ({margin_rounded:.3}) < {margin_min:.3}."
                )),
                student: None,
            });
        }

        let today_att: Option<(Option<String>, Option<String>, String)> = conn
            .query_row(
                "SELECT jam_masuk, jam_keluar, status
                 FROM daily_attendance WHERE student_id = ?1 AND tanggal = ?2",
                params![top1.id, now.date_str],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        Ok(SasFaceMatchResult {
            matched: true,
            similarity: sim_rounded,
            margin: margin_rounded,
            threshold,
            margin_threshold: margin_min,
            reason: None,
            student: Some(json!({
                "student_id": top1.id,
                "external_id": top1.external_id,
                "nis": top1.nis,
                "nisn": top1.nisn,
                "nama": top1.nama,
                "nickname": top1.nickname,
                "kelas": top1.kelas,
                "status": top1.status,
                "today_attendance": today_att.map(|(jm, jk, st)| json!({
                    "tanggal": now.date_str,
                    "jam_masuk": jm,
                    "jam_keluar": jk,
                    "status": st,
                })),
            })),
        })
    }

    pub fn lookup_student_for_sas(
        &self,
        student_id: Option<i64>,
        external_id: Option<&str>,
        nisn: Option<&str>,
        nis: Option<&str>,
    ) -> anyhow::Result<Option<Value>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = JakartaNowParts::now();

        let resolved_id: Option<i64> = if let Some(sid) = student_id.filter(|&id| id > 0) {
            Some(sid)
        } else if let Some(ext) = external_id.map(str::trim).filter(|s| !s.is_empty()) {
            conn.query_row(
                "SELECT student_id FROM student_external_mappings WHERE provider = ?1 AND external_id = ?2",
                params![SAS_LMS_PROVIDER, ext],
                |r| r.get(0),
            )
            .optional()?
        } else if let Some(n) = nisn.map(normalize_code_digits).filter(|s| !s.is_empty()) {
            conn.query_row(
                "SELECT id FROM students WHERE nisn = ?1 LIMIT 1",
                params![n],
                |r| r.get(0),
            )
            .optional()?
        } else if let Some(n) = nis.map(normalize_code_digits).filter(|s| !s.is_empty()) {
            conn.query_row(
                "SELECT id FROM students WHERE nis = ?1 LIMIT 1",
                params![n],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };

        let Some(sid) = resolved_id else {
            return Ok(None);
        };

        let row: Option<(i64, String, String, String, String, String, String, Option<String>)> = conn
            .query_row(
                "SELECT s.id, s.nis, s.nisn, s.nama, s.nickname, COALESCE(k.nama, '-'), s.status, m.external_id
                 FROM students s
                 LEFT JOIN kelas k ON k.id = s.kelas_id
                 LEFT JOIN student_external_mappings m ON m.student_id = s.id AND m.provider = ?1
                 WHERE s.id = ?2",
                params![SAS_LMS_PROVIDER, sid],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .optional()?;

        let Some((id, nis, nisn, nama, nickname, kelas, status, ext_id)) = row else {
            return Ok(None);
        };

        let today_att: Option<(Option<String>, Option<String>, String)> = conn
            .query_row(
                "SELECT jam_masuk, jam_keluar, status
                 FROM daily_attendance WHERE student_id = ?1 AND tanggal = ?2",
                params![id, now.date_str],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        Ok(Some(json!({
            "student_id": id,
            "external_id": ext_id,
            "nis": nis,
            "nisn": nisn,
            "nama": nama,
            "nickname": nickname,
            "kelas": kelas,
            "status": status,
            "today_attendance": today_att.map(|(jm, jk, st)| json!({
                "tanggal": now.date_str,
                "jam_masuk": jm,
                "jam_keluar": jk,
                "status": st,
            })),
        })))
    }

    pub fn upsert_sas_attendance_record(
        &self,
        student_id: Option<i64>,
        external_id: Option<&str>,
        nisn: Option<&str>,
        nis: Option<&str>,
        tanggal: &str,
        status: &str,
        jam_masuk: Option<&str>,
        jam_keluar: Option<&str>,
        catatan: Option<&str>,
    ) -> Result<Value, DbOpError> {
        let valid_status = matches!(
            status,
            "HADIR" | "TERLAMBAT" | "ALPA" | "TIDAK_KELUAR" | "IZIN" | "SAKIT"
        );
        if tanggal.trim().is_empty() || !valid_status {
            return Err(DbOpError::BadRequest(
                "Parameter tanggal atau status absensi tidak valid.".to_string(),
            ));
        }

        let resolved = self
            .lookup_student_for_sas(student_id, external_id, nisn, nis)?
            .ok_or_else(|| {
                DbOpError::NotFound("Siswa tidak ditemukan berdasarkan ID/external_id/NISN/NIS.".to_string())
            })?;
        let sid = resolved["student_id"].as_i64().unwrap();
        let now_str = now_wib_rfc_like();

        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM daily_attendance WHERE student_id = ?1 AND tanggal = ?2",
                    params![sid, tanggal],
                    |r| r.get(0),
                )
                .optional()?;

            if let Some(att_id) = existing {
                tx.execute(
                    "UPDATE daily_attendance
                     SET status = ?1,
                         jam_masuk = COALESCE(?2, jam_masuk),
                         jam_keluar = COALESCE(?3, jam_keluar),
                         catatan = COALESCE(?4, catatan),
                         manual_override_at = ?5
                     WHERE id = ?6",
                    params![status, jam_masuk, jam_keluar, catatan, now_str, att_id],
                )?;
            } else {
                let next_id: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(id), 0) + 1 FROM daily_attendance",
                    [],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO daily_attendance (
                        id, student_id, tanggal, jam_masuk, jam_keluar, status,
                        manual_override_by, manual_override_at, catatan
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8)",
                    params![
                        next_id,
                        sid,
                        tanggal,
                        jam_masuk,
                        jam_keluar,
                        status,
                        now_str,
                        catatan
                    ],
                )?;
            }

            let _ = insert_integration_sync_log_tx(
                &tx,
                SAS_LMS_PROVIDER,
                "INBOUND",
                "ATTENDANCE_UPSERT",
                "SUCCESS",
                &json!({
                    "student_id": sid,
                    "tanggal": tanggal,
                    "status": status,
                }),
                Some(200),
                None,
                &now_str,
            );
            tx.commit()?;
        }

        self.bump_version();
        Ok(json!({
            "ok": true,
            "student": resolved,
            "tanggal": tanggal,
            "status": status,
        }))
    }
}

pub fn normalize_sas_student_name(raw: &str) -> String {
    normalize_identity_text(raw)
}
