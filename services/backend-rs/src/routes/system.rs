use axum::{
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    db::DbOpError,
    routes::{
        auth::{json_error, require_auth},
        master::spawn_face_camera_reload,
        AppState,
    },
    system::{is_valid_snapshot_filename, snapshot_content_type},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/settings", post(update_settings))
        .route("/api/system/activate-production", post(activate_production))
        .route("/api/storage/breakdown", get(storage_breakdown))
        .route("/api/storage/cleanup", post(storage_cleanup))
        .route("/api/logs/prune", post(logs_prune))
        .route("/api/backups", get(list_backups))
        .route("/api/backups/run", post(run_backup))
        .route("/api/backups/{filename}/download", get(download_backup))
        .route(
            "/api/backups/restore",
            post(restore_backup).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/data/snapshots/{filename}", get(serve_snapshot))
}

#[derive(Deserialize, Default)]
struct ActivateProductionReq {
    #[serde(rename = "cleanDemoData")]
    clean_demo_data: Option<bool>,
    production_mode: Option<bool>,
}

#[derive(Deserialize, Default)]
struct RestoreBackupReq {
    #[serde(rename = "fileBase64")]
    file_base64: Option<String>,
}

async fn update_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Option<Json<Value>>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let patch = payload.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    match state.db.update_app_settings(patch) {
        Ok(settings) => {
            spawn_face_camera_reload(&state);
            Json(json!({ "ok": true, "settings": settings })).into_response()
        }
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal memperbarui pengaturan: {e}"),
        ),
    }
}

async fn activate_production(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Option<Json<ActivateProductionReq>>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let req = payload.map(|Json(v)| v).unwrap_or_default();
    let clean_demo = req.clean_demo_data.unwrap_or(true);
    let prod_mode = req.production_mode.unwrap_or(true);

    match state.db.activate_production_mode(clean_demo, prod_mode) {
        Ok((production_mode, remaining_students, remaining_cameras)) => {
            spawn_face_camera_reload(&state);
            Json(json!({
                "ok": true,
                "production_mode": production_mode,
                "remaining_students": remaining_students,
                "remaining_cameras": remaining_cameras,
            }))
            .into_response()
        }
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal mengaktifkan mode produksi: {e}"),
        ),
    }
}

async fn storage_breakdown(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state
        .db
        .build_storage_breakdown(&state.config.data_dir, &state.config.sqlite_file)
    {
        Ok(breakdown) => Json(json!({ "ok": true, "breakdown": breakdown })).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal menghitung rincian storage: {e}"),
        ),
    }
}

async fn storage_cleanup(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state
        .db
        .run_storage_cleanup(&state.config.data_dir, &state.config.sqlite_file, true)
    {
        Ok(res) => Json(json!({
            "ok": true,
            "freed_mb": res.freed_mb,
            "freed_bytes": res.freed_bytes,
            "removed_logs": res.removed_logs,
            "breakdown": res.breakdown,
        }))
        .into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal membersihkan storage: {e}"),
        ),
    }
}

async fn logs_prune(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state
        .db
        .enforce_log_quota(&state.config.data_dir, &state.config.sqlite_file, true)
    {
        Ok(res) => Json(json!({
            "ok": true,
            "freed_mb": res.freed_mb,
            "freed_bytes": res.freed_bytes,
            "removed_logs": res.removed_logs,
            "breakdown": res.breakdown,
        }))
        .into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal memangkas/menimpah log lama: {e}"),
        ),
    }
}

async fn list_backups(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let backups = state.db.list_backups(&state.config.data_dir);
    let total_bytes: u64 = backups.iter().map(|b| b.bytes).sum();
    let (auto_backup_enabled, backup_retention_count) = state.db.get_backup_settings();
    Json(json!({
        "backups": backups,
        "total_bytes": total_bytes,
        "auto_backup_enabled": auto_backup_enabled,
        "backup_retention_count": backup_retention_count,
    }))
    .into_response()
}

async fn run_backup(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let (_, retention) = state.db.get_backup_settings();
    match state.db.run_compact_backup(&state.config.data_dir, retention) {
        Ok(backup) => {
            let backups = state.db.list_backups(&state.config.data_dir);
            Json(json!({ "ok": true, "backup": backup, "backups": backups })).into_response()
        }
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal membuat backup SQLite terkompresi: {e}"),
        ),
    }
}

async fn download_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(filename): Path<String>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let Some(file_path) = state
        .db
        .get_backup_file_path(&state.config.data_dir, &filename)
    else {
        return json_error(StatusCode::NOT_FOUND, "File backup tidak ditemukan.");
    };
    let Ok(bytes) = tokio::fs::read(&file_path).await else {
        return json_error(StatusCode::NOT_FOUND, "File backup tidak ditemukan.");
    };
    let safe_name = file_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("absensi-backup.sqlite.gz");

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/gzip"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
        resp_headers.insert(header::CONTENT_DISPOSITION, cd);
    }
    (StatusCode::OK, resp_headers, bytes).into_response()
}

async fn restore_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Option<Json<RestoreBackupReq>>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let req = payload.map(|Json(v)| v).unwrap_or_default();
    let Some(file_base64) = req.file_base64.filter(|s| !s.trim().is_empty()) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "File backup (.sqlite.gz atau .sqlite) wajib diunggah.",
        );
    };

    match state.db.restore_from_backup_buffer(
        &state.config.sqlite_file,
        &state.config.data_dir,
        &file_base64,
    ) {
        Ok((students, users)) => {
            spawn_face_camera_reload(&state);
            Json(json!({ "ok": true, "students": students, "users": users })).into_response()
        }
        Err(DbOpError::BadRequest(msg)) => json_error(StatusCode::BAD_REQUEST, msg),
        Err(DbOpError::NotFound(msg)) => json_error(StatusCode::NOT_FOUND, msg),
        Err(DbOpError::Conflict(msg)) => json_error(StatusCode::CONFLICT, msg),
        Err(DbOpError::Internal(err)) => json_error(
            StatusCode::BAD_REQUEST,
            format!("Gagal me-restore database backup: {err}"),
        ),
    }
}

async fn serve_snapshot(
    State(state): State<AppState>,
    Path(filename): Path<String>,
) -> Response {
    if !is_valid_snapshot_filename(&filename) {
        return (StatusCode::NOT_FOUND, "Snapshot tidak ditemukan.").into_response();
    }
    let full = state.config.data_dir.join("snapshots").join(&filename);
    let Ok(bytes) = tokio::fs::read(&full).await else {
        return (StatusCode::NOT_FOUND, "Snapshot tidak ditemukan.").into_response();
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(snapshot_content_type(&filename)),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    (StatusCode::OK, headers, bytes).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
    use http_body_util::BodyExt;
    use rusqlite::params;
    use tempfile::TempDir;
    use tower::ServiceExt;

    use crate::{
        config::AppConfig,
        db::DbPool,
        routes::build_router,
        security::hash_password,
    };

    fn setup_state_with_admin_and_bk() -> (TempDir, AppState, Router, String, String) {
        let tmp = TempDir::new().unwrap();
        let cfg = AppConfig::for_tests(tmp.path());
        let db = DbPool::open(&cfg.sqlite_file).unwrap();
        let admin_hash = hash_password("Admin@SMK2026!").unwrap();
        let bk_hash = hash_password("BkPass@SMK2026!").unwrap();
        let admin = db
            .initialize_setup(
                "SMKN 1 Modul7",
                "Admin Utama",
                "admin@smk.sch.id",
                &admin_hash,
                Some(("Guru BK", "bk@smk.sch.id", &bk_hash)),
            )
            .unwrap();
        let bk = db.get_user_by_email("bk@smk.sch.id").unwrap().unwrap();
        let (admin_tok, _) = db.create_auth_session(admin.id).unwrap();
        let (bk_tok, _) = db.create_auth_session(bk.id).unwrap();
        let state = AppState::new(cfg, db);
        let app = build_router(state.clone());
        (tmp, state, app, admin_tok, bk_tok)
    }

    async fn read_json(resp: Response) -> (StatusCode, Value) {
        let st = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (st, val)
    }

    #[tokio::test]
    async fn test_module7_settings_prod_storage_backup_restore_and_snapshots() {
        let (tmp, state, app, admin_tok, bk_tok) = setup_state_with_admin_and_bk();

        // 1. RBAC: BK tidak boleh ubah settings / cleanup / backup (403)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/settings")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "school_name": "Hack" }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/backups")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // 2. ADMIN update settings dengan normalisasi nilai
        let (st, set_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/settings")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "school_name": "SMKN 1 Produksi",
                                "min_snapshot_quality": 0.40,
                                "capture_max_width": 1921,
                                "capture_jpeg_quality": 105,
                                "backup_retention_count": 2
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
        assert_eq!(set_res["settings"]["school_name"], "SMKN 1 Produksi");
        assert_eq!(set_res["settings"]["min_snapshot_quality"], 0.5);
        assert_eq!(set_res["settings"]["capture_max_width"], 1920);
        assert_eq!(set_res["settings"]["capture_jpeg_quality"], 98);

        // 3. Seed demo student + real student + demo camera + log + expired session
        {
            let conn = state.db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO students (id, nis, nisn, nama, nickname, kelas_id, tanggal_lahir, status, wa_ortu, created_at)
                 VALUES (1, '1001', '0081122001', 'Demo Siswa', 'Demo', 1, '2009-01-01', 'AKTIF', '', '2026-01-01 07:00:00')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO students (id, nis, nisn, nama, nickname, kelas_id, tanggal_lahir, status, wa_ortu, created_at)
                 VALUES (2, '1002', '0099990001', 'Siswa Asli', 'Asli', 1, '2009-01-01', 'AKTIF', '', '2026-11-01 07:00:00')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO cameras (id, nama_kamera, gate_id, rtsp_url, resolusi, fps, aktif, status)
                 VALUES (1, 'Cam Demo', 1, 'dummy://cam1', '1280x720', 5, 1, 'ONLINE')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO auth_sessions (token, user_id, expires_at, created_at)
                 VALUES ('expired_tok_1', 1, 100, '2025-01-01T00:00:00Z')",
                [],
            )
            .unwrap();
        }

        // 4. Backup SQLite sebelum wipe/restore test
        let (st, bk_run) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/backups/run")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let bk_filename = bk_run["backup"]["filename"].as_str().unwrap().to_string();
        assert!(bk_filename.ends_with(".sqlite.gz"));

        // Download backup
        let dl_resp = app
            .clone()
            .oneshot(
                Request::get(format!("/api/backups/{bk_filename}/download"))
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dl_resp.status(), StatusCode::OK);
        let dl_bytes = dl_resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&dl_bytes[..2], &[0x1F, 0x8B]); // gzip magic

        // 5. Activate production -> hapus siswa/kamera demo, pertahankan siswa asli
        let (st, prod_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/system/activate-production")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "cleanDemoData": true, "production_mode": true }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(prod_res["production_mode"], true);
        assert_eq!(prod_res["remaining_students"], 1);
        assert_eq!(prod_res["remaining_cameras"], 0);

        // 6. Storage breakdown & cleanup (write dummy .log > 1 MB + snapshot static file)
        std::fs::write(tmp.path().join("auto-update.log"), "logline\n".repeat(160_000)).unwrap();
        std::fs::create_dir_all(tmp.path().join("snapshots")).unwrap();
        std::fs::write(tmp.path().join("snapshots/test_face.jpg"), b"\xFF\xD8\xFF\xE0JPEGDATA").unwrap();

        let (st, brk) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/storage/breakdown")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(brk["breakdown"]["total_bytes"].as_u64().unwrap() > 0);
        assert_eq!(brk["breakdown"]["log_limit_bytes"].as_u64().unwrap(), 1024 * 1024 * 1024);
        assert_eq!(brk["breakdown"]["log_overwrite_on_full"], true);

        let (st, cln) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/storage/cleanup")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(cln["removed_logs"]["auth_sessions"].as_u64().unwrap() >= 1);
        assert_eq!(cln["removed_logs"]["log_files_truncated"], 1);

        let (st, prune_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/logs/prune")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(prune_res["ok"], true);

        // 7. Static snapshot endpoint + dotfile protection
        let snap_resp = app
            .clone()
            .oneshot(
                Request::get("/data/snapshots/test_face.jpg")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(snap_resp.status(), StatusCode::OK);
        assert_eq!(
            snap_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/jpeg"
        );

        let dot_resp = app
            .clone()
            .oneshot(
                Request::get("/data/snapshots/.secret.jpg")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dot_resp.status(), StatusCode::NOT_FOUND);

        // 8. Restore backup -> invalid payload returns 400, valid gzip backup restores 2 students!
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/backups/restore")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "fileBase64": BASE64_STD.encode(b"bad_sqlite_data") }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, rest_res) = read_json(
            app.oneshot(
                Request::post("/api/backups/restore")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "fileBase64": format!("data:application/gzip;base64,{}", BASE64_STD.encode(&dl_bytes))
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
        assert_eq!(rest_res["students"], 2);
        assert_eq!(rest_res["users"], 2);
        // Check active session from before still works or DB count verified via direct query
        let count_after: i64 = state
            .db
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM students WHERE nisn = ?1", params!["0081122001"], |r| r.get(0))
            .unwrap();
        assert_eq!(count_after, 1);
    }
}
