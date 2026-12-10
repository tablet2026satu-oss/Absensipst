use std::{
    net::SocketAddr,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    config::now_wib_datetime_str,
    db::DbOpError,
    db_integrations::{SasLmsConfigPatch, SasStudentInput, VerifiedApiKey},
    integrations::{
        default_sas_scopes, extract_api_key_from_headers, extract_sas_students_array_from_json,
        has_required_scope, hmac_sha256_hex, is_auto_sync_due, validate_sas_webhook_url,
        SAS_LMS_PROVIDER,
    },
    routes::{
        auth::{client_ip_from_headers, json_error, require_auth},
        face::{call_face_service_post, FaceServiceResult},
        master::spawn_face_camera_reload,
        AppState,
    },
};

pub fn router() -> Router<AppState> {
    Router::new()
        // Admin UI routes (hanya role ADMIN dengan sesi login)
        .route("/api/integrations/sas-lms/overview", get(admin_overview))
        .route("/api/integrations/sas-lms/keys", post(admin_create_key))
        .route(
            "/api/integrations/sas-lms/keys/{id}/toggle",
            post(admin_toggle_key),
        )
        .route(
            "/api/integrations/sas-lms/keys/{id}/rotate",
            post(admin_rotate_key),
        )
        .route("/api/integrations/sas-lms/keys/{id}", delete(admin_delete_key))
        .route("/api/integrations/sas-lms/config", post(admin_save_config))
        .route(
            "/api/integrations/sas-lms/test-webhook",
            post(admin_test_webhook),
        )
        .route(
            "/api/integrations/sas-lms/mappings/{id}",
            delete(admin_delete_mapping),
        )
        .route(
            "/api/integrations/sas-lms/match-preview",
            post(admin_match_preview),
        )
        .route(
            "/api/integrations/sas-lms/sync-now",
            post(admin_sync_students_now),
        )
        // External SAS LMS API routes (otentikasi via X-API-Key atau Authorization: Bearer)
        .route("/api/integrations/sas-lms/status", get(sas_status))
        .route(
            "/api/integrations/sas-lms/attendance",
            get(sas_get_attendance).post(sas_upsert_attendance),
        )
        .route("/api/integrations/sas-lms/students", get(sas_get_students))
        .route(
            "/api/integrations/sas-lms/students/sync",
            post(sas_sync_students),
        )
        .route(
            "/api/integrations/sas-lms/students/match",
            post(sas_match_students),
        )
        .route("/api/integrations/sas-lms/face-match", post(sas_face_match))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateApiKeyReq {
    label: Option<String>,
    scopes: Option<Vec<String>>,
    #[serde(alias = "expires_days", alias = "expiresDays")]
    expires_days: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveSasConfigReq {
    enabled: Option<bool>,
    #[serde(alias = "webhook_url")]
    webhook_url: Option<String>,
    #[serde(alias = "webhook_secret")]
    webhook_secret: Option<String>,
    #[serde(alias = "clear_webhook_secret")]
    clear_webhook_secret: Option<bool>,
    #[serde(alias = "auto_push_attendance")]
    auto_push_attendance: Option<bool>,
    #[serde(alias = "auto_push_students")]
    auto_push_students: Option<bool>,
    #[serde(alias = "auto_sync_students_enabled")]
    auto_sync_students_enabled: Option<bool>,
    #[serde(alias = "lms_students_pull_url")]
    lms_students_pull_url: Option<String>,
    #[serde(alias = "lms_pull_auth_type")]
    lms_pull_auth_type: Option<String>,
    #[serde(alias = "lms_pull_token")]
    lms_pull_token: Option<String>,
    #[serde(alias = "clear_lms_pull_token")]
    clear_lms_pull_token: Option<bool>,
    #[serde(alias = "auto_sync_interval_minutes")]
    auto_sync_interval_minutes: Option<i64>,
    #[serde(alias = "auto_sync_update_existing")]
    auto_sync_update_existing: Option<bool>,
    #[serde(alias = "auto_sync_create_missing_classes")]
    auto_sync_create_missing_classes: Option<bool>,
}

#[derive(Deserialize)]
struct SasAttendanceQuery {
    tanggal: Option<String>,
    start_date: Option<String>,
    end_date: Option<String>,
    kelas_id: Option<i64>,
    jurusan: Option<String>,
    status: Option<String>,
    include_raw_logs: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Deserialize)]
struct SasStudentsQuery {
    kelas_id: Option<i64>,
    status: Option<String>,
    only_unmapped: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SasSyncStudentsReq {
    students: Option<Vec<SasStudentInput>>,
    #[serde(alias = "update_existing")]
    update_existing: Option<bool>,
    #[serde(alias = "create_missing_classes")]
    create_missing_classes: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SasMatchStudentsReq {
    students: Option<Vec<SasStudentInput>>,
    #[serde(alias = "persist_mapping")]
    persist_mapping: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SasAttendanceUpsertReq {
    #[serde(alias = "student_id")]
    student_id: Option<i64>,
    #[serde(alias = "external_id")]
    external_id: Option<String>,
    nisn: Option<String>,
    nis: Option<String>,
    tanggal: Option<String>,
    status: Option<String>,
    #[serde(alias = "jam_masuk")]
    jam_masuk: Option<String>,
    #[serde(alias = "jam_keluar")]
    jam_keluar: Option<String>,
    catatan: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SasFaceMatchReq {
    #[serde(alias = "photo_data_url", alias = "photoDataUrl")]
    photo_data_url: Option<String>,
    #[serde(alias = "image_base64", alias = "imageBase64")]
    image_base64: Option<String>,
    #[serde(alias = "student_id", alias = "studentId")]
    student_id: Option<i64>,
    #[serde(alias = "external_id", alias = "externalId")]
    external_id: Option<String>,
    nisn: Option<String>,
    nis: Option<String>,
}

fn map_db_err(err: DbOpError) -> Response {
    match err {
        DbOpError::BadRequest(msg) => json_error(StatusCode::BAD_REQUEST, msg),
        DbOpError::NotFound(msg) => json_error(StatusCode::NOT_FOUND, msg),
        DbOpError::Conflict(msg) => json_error(StatusCode::CONFLICT, msg),
        DbOpError::Internal(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Kesalahan database: {e}"),
        ),
    }
}

fn require_sas_api_key(
    state: &AppState,
    headers: &HeaderMap,
    connect_info: Option<&ConnectInfo<SocketAddr>>,
    accepted_any_scopes: &[&str],
) -> Result<VerifiedApiKey, Response> {
    let ip = client_ip_from_headers(headers, connect_info);
    let rl = state.sas_api_limiter.check_and_consume(&format!("sas:{ip}"));
    if !rl.allowed {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, rl.retry_after_sec.to_string())],
            Json(json!({
                "error": "Terlalu banyak permintaan API SAS LMS. Coba lagi sebentar.",
            })),
        )
            .into_response());
    }

    let Some(raw_key) = extract_api_key_from_headers(headers) else {
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "Header X-API-Key atau Authorization: Bearer <API_KEY> wajib disertakan.",
        ));
    };

    // Verifikasi dasar terlebih dulu tanpa scope spesifik jika lebih dari 1 opsi scope diterima
    let map_verify_err = |(code, msg): (u16, String)| {
        let status = StatusCode::from_u16(code).unwrap_or(StatusCode::UNAUTHORIZED);
        json_error(status, msg)
    };
    let first_scope = accepted_any_scopes.first().copied().unwrap_or("");
    if accepted_any_scopes.len() <= 1 {
        state
            .db
            .verify_api_key(&raw_key, first_scope, &ip)
            .map_err(map_verify_err)
    } else {
        let base = state
            .db
            .verify_api_key(&raw_key, "", &ip)
            .map_err(map_verify_err)?;
        let allowed = accepted_any_scopes
            .iter()
            .any(|req_s| has_required_scope(&base.scopes, req_s));
        if !allowed {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                format!(
                    "API Key tidak memiliki salah satu izin scope: {}.",
                    accepted_any_scopes.join(", ")
                ),
            ));
        }
        Ok(base)
    }
}

async fn admin_overview(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }

    let config = match state.db.get_sas_lms_config_public() {
        Ok(c) => c,
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Gagal memuat konfigurasi SAS LMS: {e}"),
            )
        }
    };
    let api_keys = state
        .db
        .list_api_keys(SAS_LMS_PROVIDER)
        .unwrap_or_default();
    let mappings = state
        .db
        .list_student_external_mappings(SAS_LMS_PROVIDER)
        .unwrap_or_default();
    let logs = state
        .db
        .list_integration_sync_logs(SAS_LMS_PROVIDER, 80)
        .unwrap_or_default();

    let (total_students, embedded_students) = state
        .db
        .with_conn(|conn| {
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM students WHERE status != 'LULUS'",
                [],
                |r| r.get(0),
            )?;
            let emb: i64 = conn.query_row(
                "SELECT COUNT(*) FROM students WHERE status != 'LULUS' AND embedding IS NOT NULL AND length(embedding) >= 4",
                [],
                |r| r.get(0),
            )?;
            Ok((total, emb))
        })
        .unwrap_or((0, 0));

    Json(json!({
        "ok": true,
        "provider": SAS_LMS_PROVIDER,
        "config": config,
        "api_keys": api_keys,
        "mappings": mappings,
        "logs": logs,
        "stats": {
            "total_students": total_students,
            "embedded_students": embedded_students,
            "mapped_students": mappings.len(),
            "active_keys": api_keys.iter().filter(|k| k.is_active).count(),
        },
    }))
    .into_response()
}

async fn admin_create_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateApiKeyReq>,
) -> Response {
    let auth_user = match require_auth(&state, &headers, Some(&["ADMIN"])) {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let label = body.label.unwrap_or_default();
    let scopes = body
        .scopes
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_sas_scopes);

    match state.db.create_api_key(
        SAS_LMS_PROVIDER,
        &label,
        &scopes,
        body.expires_days,
        Some(auth_user.id),
    ) {
        Ok((api_key, raw_key)) => Json(json!({
            "ok": true,
            "api_key": api_key,
            "raw_key": raw_key,
        }))
        .into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn admin_toggle_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.toggle_api_key(id) {
        Ok(api_key) => Json(json!({ "ok": true, "api_key": api_key })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn admin_rotate_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.rotate_api_key(id) {
        Ok((api_key, raw_key)) => Json(json!({
            "ok": true,
            "api_key": api_key,
            "raw_key": raw_key,
        }))
        .into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn admin_delete_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.delete_api_key(id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn admin_save_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SaveSasConfigReq>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.save_sas_lms_config(SasLmsConfigPatch {
        enabled: body.enabled,
        webhook_url: body.webhook_url,
        webhook_secret: body.webhook_secret,
        clear_webhook_secret: body.clear_webhook_secret.unwrap_or(false),
        auto_push_attendance: body.auto_push_attendance,
        auto_push_students: body.auto_push_students,
        auto_sync_students_enabled: body.auto_sync_students_enabled,
        lms_students_pull_url: body.lms_students_pull_url,
        lms_pull_auth_type: body.lms_pull_auth_type,
        lms_pull_token: body.lms_pull_token,
        clear_lms_pull_token: body.clear_lms_pull_token.unwrap_or(false),
        auto_sync_interval_minutes: body.auto_sync_interval_minutes,
        auto_sync_update_existing: body.auto_sync_update_existing,
        auto_sync_create_missing_classes: body.auto_sync_create_missing_classes,
    }) {
        Ok(config) => Json(json!({ "ok": true, "config": config })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn send_webhook_payload(
    webhook_url: &str,
    webhook_secret: &str,
    event_name: &str,
    payload: &Value,
) -> (bool, Option<i64>, Option<String>) {
    let clean_url = match validate_sas_webhook_url(webhook_url) {
        Ok(u) if !u.is_empty() => u,
        Ok(_) => return (false, None, Some("URL Webhook SAS LMS belum diisi.".to_string())),
        Err(msg) => return (false, None, Some(msg)),
    };

    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
    else {
        return (
            false,
            None,
            Some("Gagal membuat HTTP client webhook keluar.".to_string()),
        );
    };

    let envelope = json!({
        "event": event_name,
        "provider": SAS_LMS_PROVIDER,
        "sent_at_wib": now_wib_datetime_str(),
        "data": payload,
    });
    let body_bytes = serde_json::to_vec(&envelope).unwrap_or_else(|_| b"{}".to_vec());

    let mut req = client
        .post(&clean_url)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-sas-event", event_name);
    if !webhook_secret.trim().is_empty() {
        let sig = hmac_sha256_hex(webhook_secret.trim(), &body_bytes);
        req = req.header("x-sas-signature", format!("sha256={sig}"));
    }

    match req.body(body_bytes).send().await {
        Ok(resp) => {
            let st = resp.status().as_u16() as i64;
            if resp.status().is_success() {
                (true, Some(st), None)
            } else {
                (
                    false,
                    Some(st),
                    Some(format!("Server SAS LMS membalas HTTP {st}.")),
                )
            }
        }
        Err(e) => (
            false,
            None,
            Some(format!("Gagal menghubungi Webhook SAS LMS: {e}")),
        ),
    }
}

pub(crate) fn spawn_sas_attendance_webhook(state: &AppState, payload: Value) {
    let Ok(cfg) = state.db.get_sas_lms_config_internal() else {
        return;
    };
    if !cfg.enabled || !cfg.auto_push_attendance || cfg.webhook_url.trim().is_empty() {
        return;
    }
    let db = state.db.clone();
    tokio::spawn(async move {
        let (ok, http_st, err_msg) = send_webhook_payload(
            &cfg.webhook_url,
            &cfg.webhook_secret,
            "attendance.recorded",
            &payload,
        )
        .await;
        db.record_integration_sync_log(
            SAS_LMS_PROVIDER,
            "OUTBOUND",
            "ATTENDANCE_WEBHOOK",
            if ok { "SUCCESS" } else { "FAILED" },
            json!({
                "student_id": payload.get("student_id"),
                "nisn": payload.get("nisn"),
                "status": payload.get("status"),
                "tipe": payload.get("tipe"),
            }),
            http_st,
            err_msg.as_deref(),
        );
    });
}

async fn admin_test_webhook(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let Ok(cfg) = state.db.get_sas_lms_config_internal() else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal membaca konfigurasi webhook.",
        );
    };
    if cfg.webhook_url.trim().is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Isi URL Webhook SAS LMS terlebih dahulu sebelum menguji.",
        );
    }

    let payload = json!({
        "test": true,
        "message": "Ping koneksi dari Absensi SMK Face AI ke SAS LMS",
    });
    let (ok, http_st, err_msg) =
        send_webhook_payload(&cfg.webhook_url, &cfg.webhook_secret, "sas.ping", &payload).await;

    state.db.record_integration_sync_log(
        SAS_LMS_PROVIDER,
        "OUTBOUND",
        "WEBHOOK_TEST",
        if ok { "SUCCESS" } else { "FAILED" },
        json!({ "url": cfg.webhook_url }),
        http_st,
        err_msg.as_deref(),
    );

    if ok {
        Json(json!({
            "ok": true,
            "http_status": http_st,
            "message": format!("Webhook test berhasil diterima SAS LMS (HTTP {}).", http_st.unwrap_or(200)),
        }))
        .into_response()
    } else {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "ok": false,
                "http_status": http_st,
                "error": err_msg.unwrap_or_else(|| "Gagal mengirim webhook uji.".to_string()),
            })),
        )
            .into_response()
    }
}

async fn admin_delete_mapping(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.delete_student_external_mapping(id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn admin_match_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SasMatchStudentsReq>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let students = body.students.unwrap_or_default();
    let persist = body.persist_mapping.unwrap_or(false);
    match state.db.match_sas_students(&students, persist) {
        Ok(res) => Json(res).into_response(),
        Err(e) => map_db_err(e),
    }
}

struct AutoSyncGuard<'a>(&'a AtomicBool);
impl<'a> Drop for AutoSyncGuard<'a> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub async fn run_sas_lms_student_pull_sync(state: &AppState, manual: bool) -> Result<Value, String> {
    let cfg = state
        .db
        .get_sas_lms_config_internal()
        .map_err(|e| format!("Gagal membaca konfigurasi SAS LMS: {e}"))?;

    if !manual {
        if !cfg.auto_sync_students_enabled || cfg.lms_students_pull_url.trim().is_empty() {
            return Ok(json!({ "ok": true, "did_run": false }));
        }
        if !is_auto_sync_due(
            cfg.last_auto_sync_at.as_deref(),
            cfg.auto_sync_interval_minutes,
            chrono::Utc::now(),
        ) {
            return Ok(json!({ "ok": true, "did_run": false }));
        }
    }

    let clean_url = match validate_sas_webhook_url(&cfg.lms_students_pull_url) {
        Ok(u) if !u.is_empty() => u,
        Ok(_) => return Err("URL Endpoint Data Siswa SAS LMS belum diisi.".to_string()),
        Err(msg) => return Err(msg),
    };

    if state
        .sas_auto_sync_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return if manual {
            Err("Sinkronisasi otomatis SAS LMS sedang berjalan. Tunggu beberapa detik.".to_string())
        } else {
            Ok(json!({ "ok": true, "did_run": false, "busy": true }))
        };
    }
    let _guard = AutoSyncGuard(&state.sas_auto_sync_running);

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "Gagal menyiapkan HTTP client sinkronisasi SAS LMS.".to_string())?;

    let mut req = client.get(&clean_url).header(header::ACCEPT, "application/json");
    let tok = cfg.lms_pull_token.trim();
    if !tok.is_empty() {
        match cfg.lms_pull_auth_type.as_str() {
            "BEARER" => {
                let auth_val = if tok.to_ascii_lowercase().starts_with("bearer ") {
                    tok.to_string()
                } else {
                    format!("Bearer {tok}")
                };
                req = req.header(header::AUTHORIZATION, auth_val);
            }
            "X_API_KEY" => {
                req = req.header("x-api-key", tok);
            }
            _ => {}
        }
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            let msg = format!("Gagal mengambil data siswa dari SAS LMS: {e}");
            state.db.update_sas_lms_auto_sync_status("FAILED", &msg);
            state.db.record_integration_sync_log(
                SAS_LMS_PROVIDER,
                "INBOUND",
                "AUTO_STUDENT_PULL",
                "FAILED",
                json!({ "url": clean_url, "manual": manual }),
                None,
                Some(&msg),
            );
            return Err(msg);
        }
    };

    let http_status = resp.status().as_u16() as i64;
    if !resp.status().is_success() {
        let msg = format!("Server SAS LMS membalas HTTP {http_status} saat tarik data siswa.");
        state.db.update_sas_lms_auto_sync_status("FAILED", &msg);
        state.db.record_integration_sync_log(
            SAS_LMS_PROVIDER,
            "INBOUND",
            "AUTO_STUDENT_PULL",
            "FAILED",
            json!({ "url": clean_url, "manual": manual }),
            Some(http_status),
            Some(&msg),
        );
        return Err(msg);
    }

    let body_val: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("Respons endpoint SAS LMS bukan JSON valid: {e}");
            state.db.update_sas_lms_auto_sync_status("FAILED", &msg);
            state.db.record_integration_sync_log(
                SAS_LMS_PROVIDER,
                "INBOUND",
                "AUTO_STUDENT_PULL",
                "FAILED",
                json!({ "url": clean_url, "manual": manual }),
                Some(http_status),
                Some(&msg),
            );
            return Err(msg);
        }
    };

    let Some(raw_arr) = extract_sas_students_array_from_json(&body_val) else {
        let msg = "Payload JSON SAS LMS tidak memuat array siswa (students/data/items/rows).".to_string();
        state.db.update_sas_lms_auto_sync_status("FAILED", &msg);
        state.db.record_integration_sync_log(
            SAS_LMS_PROVIDER,
            "INBOUND",
            "AUTO_STUDENT_PULL",
            "FAILED",
            json!({ "url": clean_url, "manual": manual }),
            Some(http_status),
            Some(&msg),
        );
        return Err(msg);
    };

    if raw_arr.is_empty() {
        let summary_txt = "0 data siswa dari SAS LMS — tidak ada perubahan.".to_string();
        state.db.update_sas_lms_auto_sync_status("WARNING", &summary_txt);
        return Ok(json!({
            "ok": true,
            "did_run": true,
            "total": 0,
            "matched": 0,
            "created": 0,
            "updated": 0,
            "skipped": 0,
            "summary": summary_txt,
        }));
    }

    let mut parsed_students: Vec<SasStudentInput> = Vec::with_capacity(raw_arr.len().min(3000));
    for entry in raw_arr.iter().take(3000) {
        if let Ok(stu) = serde_json::from_value::<SasStudentInput>(entry.clone()) {
            parsed_students.push(stu);
        }
    }
    if parsed_students.is_empty() {
        let msg = "Format objek siswa pada payload SAS LMS tidak sesuai skema JSON.".to_string();
        state.db.update_sas_lms_auto_sync_status("FAILED", &msg);
        state.db.record_integration_sync_log(
            SAS_LMS_PROVIDER,
            "INBOUND",
            "AUTO_STUDENT_PULL",
            "FAILED",
            json!({ "url": clean_url, "manual": manual }),
            Some(http_status),
            Some(&msg),
        );
        return Err(msg);
    }

    match state.db.sync_sas_students_batch(
        &parsed_students,
        cfg.auto_sync_update_existing,
        cfg.auto_sync_create_missing_classes,
    ) {
        Ok(mut sync_res) => {
            let total = sync_res["total"].as_u64().unwrap_or(0);
            let matched = sync_res["matched"].as_u64().unwrap_or(0);
            let created = sync_res["created"].as_u64().unwrap_or(0);
            let updated = sync_res["updated"].as_u64().unwrap_or(0);
            let skipped = sync_res["skipped"].as_u64().unwrap_or(0);
            let summary_txt = format!(
                "{total} diproses: {matched} cocok ({updated} diperbarui), {created} baru, {skipped} dilewati"
            );
            state
                .db
                .update_sas_lms_auto_sync_status("SUCCESS", &summary_txt);
            state.db.record_integration_sync_log(
                SAS_LMS_PROVIDER,
                "INBOUND",
                "AUTO_STUDENT_PULL",
                "SUCCESS",
                json!({
                    "manual": manual,
                    "total": total,
                    "matched": matched,
                    "updated": updated,
                    "created": created,
                    "skipped": skipped,
                }),
                Some(http_status),
                None,
            );
            if sync_res["has_changes"].as_bool() == Some(true) {
                spawn_face_camera_reload(state);
                state.broadcast_ws(json!({
                    "event": "attendance_updated",
                    "source": "sas_auto_sync",
                }));
            }
            if let Some(obj) = sync_res.as_object_mut() {
                obj.insert("did_run".to_string(), Value::Bool(true));
                obj.insert("summary".to_string(), Value::String(summary_txt));
            }
            Ok(sync_res)
        }
        Err(e) => {
            let msg = format!("Gagal memproses batch siswa SAS LMS: {e:?}");
            state.db.update_sas_lms_auto_sync_status("FAILED", &msg);
            Err(msg)
        }
    }
}

async fn admin_sync_students_now(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match run_sas_lms_student_pull_sync(&state, true).await {
        Ok(res) => Json(res).into_response(),
        Err(msg) => json_error(StatusCode::BAD_GATEWAY, msg),
    }
}

// =========================================================================
// EXTERNAL SAS LMS API ENDPOINTS (X-API-Key / Bearer)
// =========================================================================

async fn sas_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    let key = match require_sas_api_key(&state, &headers, connect_info.as_ref().map(|e| &e.0), &[])
    {
        Ok(k) => k,
        Err(resp) => return resp,
    };

    let (school_name, _) = state.db.get_settings_summary().unwrap_or_default();
    let now_str = now_wib_datetime_str();
    let today = now_str.split(' ').next().unwrap_or("");
    let (logs_today, daily_today, _, _) = state.db.get_today_stats(today).unwrap_or((0, 0, 0, 0));

    Json(json!({
        "ok": true,
        "provider": SAS_LMS_PROVIDER,
        "school_name": school_name,
        "timezone": "Asia/Jakarta",
        "server_time_wib": now_str,
        "api_key": {
            "id": key.id,
            "label": key.label,
            "prefix": key.key_prefix,
            "scopes": key.scopes,
        },
        "today_stats": {
            "tanggal": today,
            "attendance_logs_today": logs_today,
            "daily_attendance_today": daily_today,
        },
    }))
    .into_response()
}

async fn sas_get_attendance(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Query(q): Query<SasAttendanceQuery>,
) -> Response {
    if let Err(resp) = require_sas_api_key(
        &state,
        &headers,
        connect_info.as_ref().map(|e| &e.0),
        &["attendance:read"],
    ) {
        return resp;
    }

    let include_raw = q
        .include_raw_logs
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let limit = q.limit.unwrap_or(500);
    let offset = q.offset.unwrap_or(0);

    match state.db.query_sas_attendance(
        q.tanggal.as_deref(),
        q.start_date.as_deref(),
        q.end_date.as_deref(),
        q.kelas_id,
        q.jurusan.as_deref(),
        q.status.as_deref(),
        include_raw,
        limit,
        offset,
    ) {
        Ok(payload) => Json(payload).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal membaca data kehadiran SAS LMS: {e}"),
        ),
    }
}

async fn sas_upsert_attendance(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<SasAttendanceUpsertReq>,
) -> Response {
    if let Err(resp) = require_sas_api_key(
        &state,
        &headers,
        connect_info.as_ref().map(|e| &e.0),
        &["attendance:write"],
    ) {
        return resp;
    }

    let tanggal = body.tanggal.unwrap_or_default();
    let status = body.status.unwrap_or_default().trim().to_ascii_uppercase();

    match state.db.upsert_sas_attendance_record(
        body.student_id,
        body.external_id.as_deref(),
        body.nisn.as_deref(),
        body.nis.as_deref(),
        &tanggal,
        &status,
        body.jam_masuk.as_deref(),
        body.jam_keluar.as_deref(),
        body.catatan.as_deref(),
    ) {
        Ok(res) => Json(res).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn sas_get_students(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Query(q): Query<SasStudentsQuery>,
) -> Response {
    if let Err(resp) = require_sas_api_key(
        &state,
        &headers,
        connect_info.as_ref().map(|e| &e.0),
        &["students:read"],
    ) {
        return resp;
    }

    let only_unmapped = q
        .only_unmapped
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    match state
        .db
        .export_sas_students(q.kelas_id, q.status.as_deref(), only_unmapped)
    {
        Ok(payload) => Json(payload).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal mengekspor data siswa SAS LMS: {e}"),
        ),
    }
}

async fn sas_sync_students(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<SasSyncStudentsReq>,
) -> Response {
    if let Err(resp) = require_sas_api_key(
        &state,
        &headers,
        connect_info.as_ref().map(|e| &e.0),
        &["students:sync"],
    ) {
        return resp;
    }

    let students = body.students.unwrap_or_default();
    let update_existing = body.update_existing.unwrap_or(true);
    let create_missing_classes = body.create_missing_classes.unwrap_or(true);

    match state
        .db
        .sync_sas_students_batch(&students, update_existing, create_missing_classes)
    {
        Ok(res) => {
            if res["has_changes"].as_bool() == Some(true) {
                spawn_face_camera_reload(&state);
            }
            Json(res).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn sas_match_students(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<SasMatchStudentsReq>,
) -> Response {
    let persist = body.persist_mapping.unwrap_or(true);
    let required: &[&str] = if persist {
        &["students:sync"]
    } else {
        &["students:read", "students:sync"]
    };
    if let Err(resp) = require_sas_api_key(
        &state,
        &headers,
        connect_info.as_ref().map(|e| &e.0),
        required,
    ) {
        return resp;
    }

    let students = body.students.unwrap_or_default();
    match state.db.match_sas_students(&students, persist) {
        Ok(res) => Json(res).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn sas_face_match(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<SasFaceMatchReq>,
) -> Response {
    if let Err(resp) = require_sas_api_key(
        &state,
        &headers,
        connect_info.as_ref().map(|e| &e.0),
        &["face:match"],
    ) {
        return resp;
    }

    let raw_photo = body
        .photo_data_url
        .or(body.image_base64)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(photo) = raw_photo {
        match call_face_service_post(&state, "/enroll", json!({ "photoDataUrl": photo }), 8).await {
            FaceServiceResult::Unreachable => {
                return json_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Engine AI Wajah sedang offline atau memuat model.",
                );
            }
            FaceServiceResult::HttpError(st, msg) => return json_error(st, msg),
            FaceServiceResult::Ok(data) => {
                let emb: Vec<f32> = data["embedding"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_f64)
                            .map(|f| f as f32)
                            .collect()
                    })
                    .unwrap_or_default();
                if emb.is_empty() {
                    return json_error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "Embedding wajah dari foto tidak ditemukan.",
                    );
                }
                match state.db.match_face_embedding_for_sas(&emb) {
                    Ok(res) => {
                        state.db.record_integration_sync_log(
                            SAS_LMS_PROVIDER,
                            "INBOUND",
                            "FACE_MATCH",
                            if res.matched { "SUCCESS" } else { "NO_MATCH" },
                            json!({
                                "matched": res.matched,
                                "similarity": res.similarity,
                                "margin": res.margin,
                            }),
                            Some(200),
                            res.reason.as_deref(),
                        );
                        return Json(json!({
                            "ok": true,
                            "mode": "FACE_1N",
                            "matched": res.matched,
                            "similarity": res.similarity,
                            "margin": res.margin,
                            "threshold": res.threshold,
                            "margin_threshold": res.margin_threshold,
                            "reason": res.reason,
                            "student": res.student,
                        }))
                        .into_response();
                    }
                    Err(e) => {
                        return json_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("Gagal mencocokkan wajah: {e}"),
                        )
                    }
                }
            }
        }
    }

    match state.db.lookup_student_for_sas(
        body.student_id,
        body.external_id.as_deref(),
        body.nisn.as_deref(),
        body.nis.as_deref(),
    ) {
        Ok(Some(student)) => Json(json!({
            "ok": true,
            "mode": "IDENTITY_LOOKUP",
            "matched": true,
            "student": student,
        }))
        .into_response(),
        Ok(None) => Json(json!({
            "ok": true,
            "mode": "IDENTITY_LOOKUP",
            "matched": false,
            "reason": "Siswa tidak ditemukan berdasarkan parameter yang dikirim.",
            "student": Value::Null,
        }))
        .into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal mencari identitas siswa: {e}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tempfile::TempDir;
    use tower::ServiceExt;

    use crate::{config::AppConfig, db::DbPool, routes::build_router};

    fn test_app() -> (TempDir, Router) {
        let tmp = TempDir::new().unwrap();
        let cfg = AppConfig::for_tests(tmp.path());
        let db = DbPool::open(&cfg.sqlite_file).unwrap();
        let state = AppState::new(cfg, db);
        (tmp, build_router(state))
    }

    async fn read_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, val)
    }

    async fn setup_admin(app: &Router) -> String {
        let (st, body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/setup/initialize")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "school_name": "SMK Negeri 1 Percut Sei Tuan",
                                "admin_name": "Admin IT",
                                "admin_email": "admin@smkn1.sch.id",
                                "admin_password": "Admin@SMKN12026!"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        body["token"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn test_sas_lms_api_key_sync_match_and_attendance_flow() {
        let (_tmp, app) = test_app();
        let admin_tok = setup_admin(&app).await;

        // 1. Tanpa API Key -> 401
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/integrations/sas-lms/status")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // 2. Admin buat API Key SAS LMS dengan scope terbatas (tanpa attendance:write)
        let (st, key_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/integrations/sas-lms/keys")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "label": "Produksi SAS LMS",
                                "scopes": ["attendance:read", "students:read", "students:sync", "face:match"],
                                "expiresDays": 365
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let key_id = key_res["api_key"]["id"].as_i64().unwrap();
        let raw_key = key_res["raw_key"].as_str().unwrap().to_string();
        assert!(raw_key.starts_with("sas_live_"));

        // 3. Overview Admin hanya tampilkan prefix (bukan raw_key atau hash)
        let (st, ov_res) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/integrations/sas-lms/overview")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(ov_res["api_keys"].as_array().unwrap().len(), 1);
        assert!(ov_res["api_keys"][0].get("key_hash").is_none());

        // 4. Status handshake via X-API-Key berhasil
        let (st, status_res) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/integrations/sas-lms/status")
                        .header("x-api-key", &raw_key)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(status_res["school_name"], "SMK Negeri 1 Percut Sei Tuan");

        // 5. Endpoint di luar scope (POST /attendance butuh attendance:write) ditolak 403
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/integrations/sas-lms/attendance")
                        .header("x-api-key", &raw_key)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "nisn": "0099112233",
                                "tanggal": "2026-12-08",
                                "status": "IZIN"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // 6. Sync siswa dari SAS LMS -> buat kelas & mapping external_id otomatis
        let (st, sync_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/integrations/sas-lms/students/sync")
                        .header("x-api-key", &raw_key)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "updateExisting": true,
                                "createMissingClasses": true,
                                "students": [
                                    {
                                        "externalId": "SAS-USR-101",
                                        "nis": "24001",
                                        "nisn": "0088112201",
                                        "nama": "Alya Putri",
                                        "kelas": "X TKJ 1",
                                        "tanggalLahir": "2009-04-12",
                                        "waOrtu": "081234567890"
                                    }
                                ]
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(sync_res["created"], 1);

        // 7. Match siswa dari SAS LMS -> mengenali siswa via externalId & NISN
        let (st, match_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/integrations/sas-lms/students/match")
                        .header("x-api-key", &raw_key)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "persistMapping": true,
                                "students": [
                                    { "externalId": "SAS-USR-101", "nama": "Alya Putri" },
                                    { "externalId": "SAS-USR-999", "nisn": "0000000000", "nama": "Tidak Ada" }
                                ]
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(match_res["matched"], 1);
        assert_eq!(match_res["unmatched"], 1);

        // 8. Export siswa via GET /students memuat external_id & has_face_embedding
        let (st, stu_res) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/integrations/sas-lms/students")
                        .header(header::AUTHORIZATION, format!("Bearer {raw_key}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(stu_res["mapped_count"], 1);
        assert_eq!(stu_res["students"][0]["external_id"], "SAS-USR-101");

        // 9. Lookup identitas siswa via /face-match tanpa foto
        let (st, fm_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/integrations/sas-lms/face-match")
                        .header("x-api-key", &raw_key)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "externalId": "SAS-USR-101" }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(fm_res["matched"], true);
        assert_eq!(fm_res["student"]["nisn"], "0088112201");

        // 10. Rotate API Key -> kunci lama langsung ditolak (401), kunci baru diterima
        let (st, rot_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/integrations/sas-lms/keys/{key_id}/rotate"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let new_raw_key = rot_res["raw_key"].as_str().unwrap().to_string();
        assert_ne!(raw_key, new_raw_key);

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/integrations/sas-lms/status")
                        .header("x-api-key", &raw_key)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/integrations/sas-lms/status")
                        .header("x-api-key", &new_raw_key)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // 11. Validasi URL webhook menolak SSRF loopback/metadata
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/integrations/sas-lms/config")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "enabled": true,
                                "webhookUrl": "http://169.254.169.254/latest/meta-data"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
}
