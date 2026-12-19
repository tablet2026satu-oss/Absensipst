use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    attendance::{validate_and_normalize_schedule_times, JakartaNowParts},
    config::now_epoch_ms,
    db::DbOpError,
    db_attendance::SimulateOutcome,
    routes::{
        auth::{json_error, require_auth},
        master::spawn_face_camera_reload,
        AppState,
    },
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/schedules", post(create_schedule))
        .route(
            "/api/schedules/{id}",
            put(update_schedule).delete(delete_schedule),
        )
        .route("/api/schedules/override", post(create_kelas_override))
        .route(
            "/api/schedules/override/{id}",
            put(update_kelas_override).delete(delete_kelas_override),
        )
        .route("/api/schedules/exception", post(create_schedule_exception))
        .route(
            "/api/schedules/exception/{id}",
            put(update_schedule_exception).delete(delete_schedule_exception),
        )
        .route("/api/attendance/override", post(override_attendance))
        .route("/api/simulate-recognition", post(simulate_recognition))
        .route("/api/hadir", get(get_hadir))
        .route("/api/reports/csv", get(get_reports_csv))
        .route("/api/wa/dispatch-daily-now", post(dispatch_daily_now))
}

#[derive(Deserialize)]
struct CsvReportQuery {
    start: Option<String>,
    end: Option<String>,
    jurusan_id: Option<String>,
    kelas_id: Option<String>,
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

fn val_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn val_opt_nonempty_str(v: Option<&Value>) -> Option<String> {
    let s = val_str(v);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn val_i64(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn val_positive_i64(v: Option<&Value>) -> Option<i64> {
    val_i64(v).filter(|&n| n > 0)
}

fn val_f64(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

async fn create_schedule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let (m1, m2, k1, k2) = match validate_and_normalize_schedule_times(
        &val_str(body.get("jam_masuk_mulai")),
        &val_str(body.get("jam_masuk_selesai")),
        &val_str(body.get("jam_keluar_mulai")),
        &val_str(body.get("jam_keluar_selesai")),
    ) {
        Ok(times) => times,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };

    let Some(hari) = val_i64(body.get("hari")).filter(|&h| (1..=7).contains(&h)) else {
        return json_error(StatusCode::BAD_REQUEST, "Hari jadwal harus 1..7.");
    };
    let jurusan_id = val_positive_i64(body.get("jurusan_id"));
    let toleransi = val_i64(body.get("toleransi_terlambat_menit"))
        .unwrap_or(5)
        .max(0);

    match state
        .db
        .create_schedule(jurusan_id, hari, &m1, &m2, &k1, &k2, toleransi)
    {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn update_schedule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let (m1, m2, k1, k2) = match validate_and_normalize_schedule_times(
        &val_str(body.get("jam_masuk_mulai")),
        &val_str(body.get("jam_masuk_selesai")),
        &val_str(body.get("jam_keluar_mulai")),
        &val_str(body.get("jam_keluar_selesai")),
    ) {
        Ok(times) => times,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };

    let jurusan_id = val_positive_i64(body.get("jurusan_id"));
    let hari = val_i64(body.get("hari")).filter(|&h| (1..=7).contains(&h));
    let toleransi = val_i64(body.get("toleransi_terlambat_menit")).map(|t| t.max(0));

    match state
        .db
        .update_schedule(id, jurusan_id, hari, &m1, &m2, &k1, &k2, toleransi)
    {
        Ok(sc) => Json(json!({ "ok": true, "schedule": sc })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn delete_schedule(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    match state.db.delete_schedule(id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn create_kelas_override(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let (m1, m2, k1, k2) = match validate_and_normalize_schedule_times(
        &val_str(body.get("jam_masuk_mulai")),
        &val_str(body.get("jam_masuk_selesai")),
        &val_str(body.get("jam_keluar_mulai")),
        &val_str(body.get("jam_keluar_selesai")),
    ) {
        Ok(times) => times,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };

    let Some(kelas_id) = val_positive_i64(body.get("kelas_id")) else {
        return json_error(StatusCode::BAD_REQUEST, "Kelas wajib dipilih.");
    };
    let Some(hari) = val_i64(body.get("hari")).filter(|&h| (1..=7).contains(&h)) else {
        return json_error(StatusCode::BAD_REQUEST, "Hari jadwal harus 1..7.");
    };
    let alasan = val_str(body.get("alasan"));

    match state
        .db
        .create_kelas_override(kelas_id, hari, &m1, &m2, &k1, &k2, &alasan)
    {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn update_kelas_override(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let (m1, m2, k1, k2) = match validate_and_normalize_schedule_times(
        &val_str(body.get("jam_masuk_mulai")),
        &val_str(body.get("jam_masuk_selesai")),
        &val_str(body.get("jam_keluar_mulai")),
        &val_str(body.get("jam_keluar_selesai")),
    ) {
        Ok(times) => times,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };

    let kelas_id = val_positive_i64(body.get("kelas_id"));
    let hari = val_i64(body.get("hari")).filter(|&h| (1..=7).contains(&h));
    let alasan = body.get("alasan").map(|v| val_str(Some(v)));

    match state
        .db
        .update_kelas_override(id, kelas_id, hari, &m1, &m2, &k1, &k2, alasan)
    {
        Ok(ov) => Json(json!({ "ok": true, "override": ov })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn delete_kelas_override(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    match state.db.delete_kelas_override(id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn create_schedule_exception(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let tanggal = val_str(body.get("tanggal"));
    if tanggal.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Tanggal exception wajib diisi.");
    }
    let scope = if val_str(body.get("scope")) == "JURUSAN" {
        "JURUSAN"
    } else {
        "GLOBAL"
    };
    let ref_id = if scope == "JURUSAN" {
        val_positive_i64(body.get("ref_id"))
    } else {
        None
    };
    let tipe = val_opt_nonempty_str(body.get("tipe")).unwrap_or_else(|| "LIBUR".to_string());
    let catatan = val_str(body.get("catatan"));
    let jam_masuk_override = val_opt_nonempty_str(body.get("jam_masuk_override"));
    let jam_keluar_override = val_opt_nonempty_str(body.get("jam_keluar_override"));

    match state.db.create_schedule_exception(
        &tanggal,
        scope,
        ref_id,
        &tipe,
        &catatan,
        jam_masuk_override,
        jam_keluar_override,
    ) {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn update_schedule_exception(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let tanggal = val_opt_nonempty_str(body.get("tanggal"));
    let scope = if val_str(body.get("scope")) == "JURUSAN" {
        "JURUSAN"
    } else {
        "GLOBAL"
    };
    let ref_id = val_positive_i64(body.get("ref_id"));
    let tipe = val_opt_nonempty_str(body.get("tipe"));
    let catatan = body.get("catatan").map(|v| val_str(Some(v)));
    let jam_masuk_override = val_opt_nonempty_str(body.get("jam_masuk_override"));
    let jam_keluar_override = val_opt_nonempty_str(body.get("jam_keluar_override"));

    match state.db.update_schedule_exception(
        id,
        tanggal,
        scope,
        ref_id,
        tipe,
        catatan,
        jam_masuk_override,
        jam_keluar_override,
    ) {
        Ok(ex) => Json(json!({ "ok": true, "exception": ex })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn delete_schedule_exception(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    match state.db.delete_schedule_exception(id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn override_attendance(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let auth_user = match require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let Some(student_id) = val_positive_i64(body.get("student_id")) else {
        return json_error(StatusCode::BAD_REQUEST, "Parameter override tidak valid.");
    };
    let tanggal = val_str(body.get("tanggal"));
    let status = val_str(body.get("status"));
    let valid_status = matches!(
        status.as_str(),
        "HADIR" | "TERLAMBAT" | "ALPA" | "TIDAK_KELUAR" | "IZIN" | "SAKIT"
    );
    if tanggal.is_empty() || !valid_status {
        return json_error(StatusCode::BAD_REQUEST, "Parameter override tidak valid.");
    }

    let catatan_field = body.get("catatan");
    let catatan_provided = catatan_field.is_some();
    let clean_catatan = match catatan_field {
        Some(Value::Null) | None => None,
        Some(v) => {
            let trimmed: String = val_str(Some(v)).chars().take(240).collect();
            Some(trimmed)
        }
    };

    let now_str = JakartaNowParts::now().date_time_str;
    match state.db.override_daily_attendance(
        student_id,
        &tanggal,
        &status,
        catatan_provided,
        clean_catatan,
        auth_user.id,
        &now_str,
    ) {
        Ok(()) => {
            crate::routes::integrations::spawn_sas_attendance_webhook(
                &state,
                json!({
                    "student_id": student_id,
                    "tanggal": tanggal,
                    "status": status,
                    "tipe": "MANUAL_OVERRIDE",
                    "timestamp": now_str,
                }),
            );
            Json(json!({ "ok": true, "by_role": auth_user.role })).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn simulate_recognition(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, None) {
        return resp;
    }

    let camera_id = val_positive_i64(body.get("camera_id")).unwrap_or(1);
    let student_id = val_positive_i64(body.get("student_id"));
    let anonymous = body
        .get("anonymous")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let confidence = val_f64(body.get("confidence")).unwrap_or(0.93);
    let face_size_px = val_f64(body.get("faceSizePx"))
        .or_else(|| val_f64(body.get("face_size_px")))
        .unwrap_or(200.0);
    let simulated_time = val_opt_nonempty_str(body.get("simulatedTime"))
        .or_else(|| val_opt_nonempty_str(body.get("simulated_time")));
    let force_call = body
        .get("forceCall")
        .or_else(|| body.get("force_call"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let now = JakartaNowParts::now();
    match state.db.simulate_recognition(
        camera_id,
        student_id,
        anonymous,
        confidence,
        face_size_px,
        simulated_time.as_deref(),
        &now,
    ) {
        Ok(SimulateOutcome::Ignored {
            reason,
            quality_score,
        }) => {
            let mut obj = serde_json::Map::new();
            obj.insert("ignored".into(), Value::Bool(true));
            obj.insert("reason".into(), Value::String(reason));
            if let Some(q) = quality_score {
                obj.insert("quality_score".into(), json!(q));
            }
            Json(Value::Object(obj)).into_response()
        }
        Ok(SimulateOutcome::Anonymous {
            gate_id,
            confidence: sim_conf,
            quality_score,
            cluster_id,
            promoted_ready,
            time_now,
        }) => {
            if promoted_ready {
                if let Some(cid) = cluster_id {
                    state.broadcast_ws(json!({
                        "event": "anonymous_cluster_ready",
                        "cluster_id": cid,
                        "camera_id": camera_id,
                    }));
                }
            }
            state.broadcast_ws(json!({
                "event": "face_detected",
                "camera_id": camera_id,
                "gate_id": gate_id,
                "anonymous": true,
                "confidence": sim_conf,
                "message": "Wajah baru terdeteksi. Menunggu verifikasi.",
                "timestamp": time_now,
            }));
            Json(json!({
                "ok": true,
                "anonymous": true,
                "quality_score": quality_score,
            }))
            .into_response()
        }
        Ok(SimulateOutcome::Recognized {
            deduplicated,
            log_type,
            log_status,
            confidence: sim_conf,
            similarity: sim_similarity,
            quality_score,
            embedding_updated,
            maintenance_optimal,
            student_id: sid,
            gate_id,
            nama,
            nickname,
            nisn,
            kelas_nama,
            foto_ref,
            snapshot_path,
            time_now,
        }) => {
            if embedding_updated {
                spawn_face_camera_reload(&state);
            }
            if !deduplicated {
                crate::routes::integrations::spawn_sas_attendance_webhook(
                    &state,
                    json!({
                        "student_id": sid,
                        "nisn": nisn,
                        "nama": nama,
                        "kelas": kelas_nama,
                        "gate_id": gate_id,
                        "camera_id": camera_id,
                        "tipe": log_type,
                        "status": log_status,
                        "timestamp": time_now,
                    }),
                );
                state.broadcast_ws(json!({
                    "event": "attendance_updated",
                    "camera_id": camera_id,
                    "student_id": sid,
                    "tipe": log_type,
                    "status": log_status,
                    "timestamp": time_now,
                }));
            }
            if state.panggil_cooldown.should_emit_student_recognized(
                sid,
                camera_id,
                force_call,
                now_epoch_ms(),
            ) {
                state.broadcast_ws(json!({
                    "event": "student_recognized",
                    "camera_id": camera_id,
                    "gate_id": gate_id,
                    "student_id": sid,
                    "nama": nama,
                    "nickname": nickname,
                    "nisn": nisn,
                    "kelas": kelas_nama,
                    "tipe": log_type,
                    "status": log_status,
                    "confidence": sim_conf,
                    "similarity": sim_similarity,
                    "foto_ref": foto_ref,
                    "snapshot_path": snapshot_path,
                    "timestamp": time_now,
                }));
            }
            Json(json!({
                "ok": true,
                "deduplicated": deduplicated,
                "logType": log_type,
                "logStatus": log_status,
                "quality_score": quality_score,
                "embeddingUpdated": embedding_updated,
                "maintenanceOptimal": maintenance_optimal,
            }))
            .into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn get_hadir(State(state): State<AppState>) -> Response {
    let now = JakartaNowParts::now();
    let now_ms = now_epoch_ms();
    let db_ver = state.db.get_db_version();

    {
        let cache = state
            .hadir_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((cached_date, cached_ver, expires_at, payload)) = cache.as_ref() {
            if cached_date == &now.date_str && *cached_ver == db_ver && now_ms < *expires_at {
                return (
                    StatusCode::OK,
                    [
                        ("x-robots-tag", "noindex, nofollow"),
                        ("cache-control", "no-store"),
                    ],
                    Json(payload.clone()),
                )
                    .into_response();
            }
        }
    }

    let payload = match state.db.build_hadir_roster(&now.date_str, &now.date_time_str) {
        Ok(p) => p,
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Gagal memuat daftar hadir: {e}"),
            )
        }
    };

    {
        let mut cache = state
            .hadir_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *cache = Some((now.date_str, db_ver, now_ms + 5_000, payload.clone()));
    }

    (
        StatusCode::OK,
        [
            ("x-robots-tag", "noindex, nofollow"),
            ("cache-control", "no-store"),
        ],
        Json(payload),
    )
        .into_response()
}

async fn get_reports_csv(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CsvReportQuery>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, None) {
        return resp;
    }

    let start = q.start.as_deref().unwrap_or("").trim();
    let end = q.end.as_deref().unwrap_or("").trim();
    let jurusan_id = q
        .jurusan_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<i64>().ok());
    let kelas_id = q
        .kelas_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<i64>().ok());

    match state
        .db
        .build_attendance_csv(start, end, jurusan_id, kelas_id)
    {
        Ok(csv) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"laporan_absensi_smk.csv\"",
                ),
            ],
            csv,
        )
            .into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal mengekspor laporan CSV: {e}"),
        ),
    }
}

async fn dispatch_daily_now(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let now = JakartaNowParts::now();
    match state.db.run_daily_schedule_and_wa_tick(true, &now) {
        Ok(res) => Json(json!({
            "ok": true,
            "queued": res.queued,
            "markedAlpa": res.marked_alpa,
            "markedNoCheckout": res.marked_no_checkout,
        }))
        .into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal menjalankan dispatch harian: {e}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use rusqlite::{params, Connection};
    use tempfile::TempDir;
    use tower::ServiceExt;

    use crate::{config::AppConfig, db::DbPool, routes::build_router};

    fn test_app() -> (TempDir, std::path::PathBuf, DbPool, Router) {
        let tmp = TempDir::new().unwrap();
        let cfg = AppConfig::for_tests(tmp.path());
        let sqlite_path = cfg.sqlite_file.clone();
        let db = DbPool::open(&sqlite_path).unwrap();
        let state = AppState::new(cfg, db.clone());
        (tmp, sqlite_path, db, build_router(state))
    }

    async fn read_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, val)
    }

    async fn setup_and_login_admin(app: &Router) -> String {
        let (st, body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/setup/initialize")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "school_name": "SMK Negeri 1 Uji",
                                "admin_name": "Admin Uji",
                                "admin_email": "admin@uji.sch.id",
                                "admin_password": "Admin@Uji2026!",
                                "create_bk": true,
                                "bk_name": "BK Uji",
                                "bk_email": "bk@uji.sch.id",
                                "bk_password": "Bk@Uji2026!"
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
    async fn test_module3_schedules_override_simulate_hadir_csv_and_daily_tick() {
        let (_tmp, sqlite_path, db, app) = test_app();
        let admin_tok = setup_and_login_admin(&app).await;

        // Buat user GURU
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/users")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "name": "Guru Uji",
                                "email": "guru@uji.sch.id",
                                "role": "GURU",
                                "password": "Guru@Uji2026!"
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

        let (_, bk_login) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "email": "bk@uji.sch.id", "password": "Bk@Uji2026!" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let bk_tok = bk_login["token"].as_str().unwrap().to_string();

        let (_, guru_login) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "email": "guru@uji.sch.id", "password": "Guru@Uji2026!" })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let guru_tok = guru_login["token"].as_str().unwrap().to_string();

        // 1. Setup Jurusan, Kelas, dan 2 Siswa aktif
        let (_, jur_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/jurusans")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "kode": "TJKT", "nama": "Teknik Jaringan Komputer" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let jur_id = jur_res["jurusan"]["id"].as_i64().unwrap();

        let (_, kls_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/kelas")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "jurusan_id": jur_id, "tingkat": "X", "nama": "X TJKT 1", "shift": "PAGI" })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let kelas_id = kls_res["kelas"]["id"].as_i64().unwrap();

        let (_, st1_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/students")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "nis": "3001", "nisn": "0030001", "nama": "Bima Sakti",
                                "kelas_id": kelas_id, "tanggal_lahir": "2009-05-01",
                                "wa_ortu": "628111111111"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let sid1 = st1_res["student"]["id"].as_i64().unwrap();

        let (_, st2_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/students")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "nis": "3002", "nisn": "0030002", "nama": "Sinta Dewi",
                                "kelas_id": kelas_id, "tanggal_lahir": "2009-06-15",
                                "wa_ortu": "628222222222"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let sid2 = st2_res["student"]["id"].as_i64().unwrap();

        // 2. RBAC & Jadwal CRUD (GURU -> 403, BK/ADMIN -> 200)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/schedules")
                        .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "hari": 1,
                                "jam_masuk_mulai": "06:00",
                                "jam_masuk_selesai": "07:00",
                                "jam_keluar_mulai": "14:00",
                                "jam_keluar_selesai": "16:00"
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

        // Jam tidak valid (masuk selesai <= mulai) -> 400
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/schedules")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "hari": 1,
                                "jam_masuk_mulai": "08:00",
                                "jam_masuk_selesai": "07:00",
                                "jam_keluar_mulai": "14:00",
                                "jam_keluar_selesai": "16:00"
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

        let jkt_now = JakartaNowParts::now();
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/schedules")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "jurusan_id": jur_id,
                                "hari": jkt_now.day_iso,
                                "jam_masuk_mulai": "06:00",
                                "jam_masuk_selesai": "07:00",
                                "jam_keluar_mulai": "14:00",
                                "jam_keluar_selesai": "17:00",
                                "toleransi_terlambat_menit": 5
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

        // Buat kelas override + update + exception
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/schedules/override")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "kelas_id": kelas_id,
                                "hari": jkt_now.day_iso,
                                "jam_masuk_mulai": "06:00",
                                "jam_masuk_selesai": "07:15",
                                "jam_keluar_mulai": "14:00",
                                "jam_keluar_selesai": "17:00",
                                "alasan": "Praktik Bengkel"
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

        let (st, ov_upd) = read_json(
            app.clone()
                .oneshot(
                    Request::put("/api/schedules/override/1")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "kelas_id": kelas_id,
                                "hari": jkt_now.day_iso,
                                "jam_masuk_mulai": "06:00",
                                "jam_masuk_selesai": "07:00",
                                "jam_keluar_mulai": "14:00",
                                "jam_keluar_selesai": "17:00",
                                "alasan": "Normal"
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
        assert_eq!(ov_upd["override"]["alasan"], "Normal");

        // Exception untuk tanggal lain (tidak mengganggu hari ini)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/schedules/exception")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "tanggal": "2099-12-31",
                                "scope": "GLOBAL",
                                "tipe": "LIBUR",
                                "catatan": "Tahun Baru"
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

        // 3. Seed gate/camera jika belum ada dari seed awal (route gates/cameras di Modul 4)
        {
            let conn = Connection::open(&sqlite_path).unwrap();
            conn.execute(
                "INSERT OR IGNORE INTO gates (id, nama_gerbang, lokasi, tipe)
                 VALUES (1, 'Gerbang Utama', 'Depan', 'BOTH')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT OR IGNORE INTO cameras (id, nama_kamera, gate_id, rtsp_url, resolusi, fps, aktif, status)
                 VALUES (1, 'Kamera 1', 1, 'rtsp://127.0.0.1/test', '1280x720', 5, 1, 'ONLINE')",
                [],
            )
            .unwrap();
        }

        // 4. Simulate recognition: confidence rendah -> ignored
        let (st, sim_low) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/simulate-recognition")
                        .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "camera_id": 1, "student_id": sid1, "confidence": 0.40 }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(sim_low["ignored"], true);

        // Simulate recognition MASUK tepat waktu (06:45:00)
        let (st, sim_in) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/simulate-recognition")
                        .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": 1,
                                "student_id": sid1,
                                "confidence": 0.94,
                                "faceSizePx": 220,
                                "simulatedTime": "06:45:00"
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
        assert_eq!(sim_in["ok"], true);
        assert_eq!(sim_in["deduplicated"], false);
        assert_eq!(sim_in["logType"], "MASUK");
        assert_eq!(sim_in["logStatus"], "HADIR");
        assert_eq!(sim_in["embeddingUpdated"], true);

        // Deduplikasi (scan ulang 15 detik kemudian)
        let (st, sim_dup) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/simulate-recognition")
                        .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": 1,
                                "student_id": sid1,
                                "confidence": 0.94,
                                "faceSizePx": 220,
                                "simulatedTime": "06:45:15"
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
        assert_eq!(sim_dup["deduplicated"], true);

        // Override kehadiran siswa ke-2 menjadi TERLAMBAT oleh BK
        let (st, ov_att) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/attendance/override")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "student_id": sid2,
                                "tanggal": jkt_now.date_str,
                                "status": "TERLAMBAT",
                                "catatan": "Macet pagi"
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
        assert_eq!(ov_att["by_role"], "BK");

        // 5. GET /api/hadir (publik, no auth, X-Robots-Tag noindex, tanpa PII nisn/wa_ortu)
        let hadir_resp = app
            .clone()
            .oneshot(Request::get("/api/hadir").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(hadir_resp.status(), StatusCode::OK);
        assert_eq!(
            hadir_resp
                .headers()
                .get("x-robots-tag")
                .unwrap()
                .to_str()
                .unwrap(),
            "noindex, nofollow"
        );
        let hadir_bytes = hadir_resp.into_body().collect().await.unwrap().to_bytes();
        let hadir_json: Value = serde_json::from_slice(&hadir_bytes).unwrap();
        assert_eq!(hadir_json["total_hadir"], 2);
        assert_eq!(hadir_json["tepat_waktu"], 1);
        assert_eq!(hadir_json["terlambat"], 1);
        assert_eq!(hadir_json["groups"].as_array().unwrap().len(), 1);
        assert!(hadir_json["items"][0].get("nisn").is_none());
        assert!(hadir_json["items"][0].get("wa_ortu").is_none());

        // 6. GET /api/reports/csv
        let csv_resp = app
            .clone()
            .oneshot(
                Request::get(format!("/api/reports/csv?kelas_id={kelas_id}"))
                    .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(csv_resp.status(), StatusCode::OK);
        let csv_body = String::from_utf8(
            csv_resp
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(csv_body.starts_with("NISN,Nama,Kelas,Hadir,Terlambat,Alpa,Izin/Sakit,Persentase"));
        assert!(csv_body.contains("0030001,\"Bima Sakti\",\"X TJKT 1\",1,0,0,0,100%"));
        assert!(csv_body.contains("0030002,\"Sinta Dewi\",\"X TJKT 1\",1,1,0,0,100%"));

        // 7. POST /api/wa/dispatch-daily-now & uji scheduler ALPA pada pukul 10:00 WIB
        let (st, disp_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/wa/dispatch-daily-now")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(disp_res["queued"], 2);

        // Uji tick langsung dengan siswa baru tanpa catatan jam 10:00 -> ditandai ALPA
        let (_, st3_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/students")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "nis": "3003", "nisn": "0030003", "nama": "Andi Alfa",
                                "kelas_id": kelas_id, "tanggal_lahir": "2009-07-20",
                                "wa_ortu": "628333333333"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let sid3 = st3_res["student"]["id"].as_i64().unwrap();

        let late_morning = JakartaNowParts {
            date_str: jkt_now.date_str.clone(),
            time_str: "10:00:00".to_string(),
            date_time_str: format!("{} 10:00:00", jkt_now.date_str),
            day_iso: jkt_now.day_iso,
            month: jkt_now.month,
            year: jkt_now.year,
        };
        let tick_res = db
            .run_daily_schedule_and_wa_tick(false, &late_morning)
            .unwrap();
        assert_eq!(tick_res.marked_alpa, 1);

        let conn = Connection::open(&sqlite_path).unwrap();
        let alpa_status: String = conn
            .query_row(
                "SELECT status FROM daily_attendance WHERE student_id = ?1 AND tanggal = ?2",
                params![sid3, jkt_now.date_str],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(alpa_status, "ALPA");
    }
}
