use std::{collections::HashSet, net::SocketAddr};

use axum::{
    extract::{ConnectInfo, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    config::{now_wib_date_str, now_wib_datetime_str, APP_VERSION},
    db::UserPublic,
    face_ai::{diagnose_ffmpeg_error, resolve_ffmpeg_details},
    routes::{
        face::call_face_service_get,
        portal::is_piper_available,
        wa::get_wa_gateway_health,
        AppState,
    },
    security::{
        build_session_cookie_header, hash_password, is_valid_email, validate_setup_password,
        verify_password, SESSION_COOKIE,
    },
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/setup/status", get(setup_status))
        .route("/api/setup/initialize", post(setup_initialize))
        .route("/api/auth/me", get(auth_me))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/auth/change-password", post(auth_change_password))
}

#[derive(Deserialize)]
struct SetupInitializeReq {
    school_name: Option<String>,
    admin_name: Option<String>,
    admin_email: Option<String>,
    admin_password: Option<String>,
    create_bk: Option<bool>,
    bk_name: Option<String>,
    bk_email: Option<String>,
    bk_password: Option<String>,
}

#[derive(Deserialize)]
struct LoginReq {
    email: Option<String>,
    password: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangePasswordReq {
    old_password: Option<String>,
    new_password: Option<String>,
}

pub(crate) fn json_error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

pub(crate) fn client_ip_from_headers(
    headers: &HeaderMap,
    connect_info: Option<&ConnectInfo<SocketAddr>>,
) -> String {
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        if let Some(first) = xff.split(',').next().map(str::trim).filter(|s| !s.is_empty()) {
            return first.to_string();
        }
    }
    if let Some(xri) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
        let t = xri.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    connect_info
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

pub(crate) fn is_request_https(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|s| s.trim().eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}

pub(crate) fn extract_session_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(tok) = auth.strip_prefix("Bearer ") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    let raw_cookie = headers.get(header::COOKIE).and_then(|v| v.to_str().ok())?;
    for part in raw_cookie.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == SESSION_COOKIE {
                let val = v.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn resolve_authenticated_user(state: &AppState, headers: &HeaderMap) -> Option<(UserPublic, String)> {
    let token = extract_session_token(headers)?;
    let user_id = state.db.get_session_user_id(&token).ok().flatten()?;
    let user = state.db.get_user_by_id(user_id).ok().flatten()?;
    if !user.is_active {
        return None;
    }
    Some((UserPublic::from(&user), token))
}

pub(crate) fn require_auth(
    state: &AppState,
    headers: &HeaderMap,
    allowed_roles: Option<&[&str]>,
) -> Result<UserPublic, Response> {
    let Some((user, _token)) = resolve_authenticated_user(state, headers) else {
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "Sesi login diperlukan. Silakan login terlebih dahulu.",
        ));
    };
    if let Some(roles) = allowed_roles {
        if !roles.iter().any(|r| *r == user.role) {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                "Akses ditolak: Anda tidak memiliki izin untuk fitur ini.",
            ));
        }
    }
    Ok(user)
}

async fn health(State(state): State<AppState>) -> Response {
    let needs_setup = !state.db.has_active_admin_user().unwrap_or(false);
    let date_wib = now_wib_date_str();
    let now_str = now_wib_datetime_str();
    let (logs_today, daily_today, pending_clusters, ready_clusters) = state
        .db
        .get_today_stats(&date_wib)
        .unwrap_or((0, 0, 0, 0));

    let ffmpeg_res = resolve_ffmpeg_details(&HashSet::new());
    let ffmpeg_error = if ffmpeg_res.found_executable {
        None
    } else {
        let hint = if let Some(first) = ffmpeg_res.non_executable_paths.first() {
            format!("spawn {first} EACCES")
        } else {
            "spawn ffmpeg ENOENT".to_string()
        };
        Some(diagnose_ffmpeg_error(&hint, &ffmpeg_res))
    };

    let (face_health, wa_gateway) = tokio::join!(
        call_face_service_get(&state, "/health", 3),
        get_wa_gateway_health(&state),
    );
    let runtime_snap = state.face_runtime.snapshot();
    let node_worker = state
        .db
        .get_worker_status_json(
            &state.config.data_dir,
            &state.config.sqlite_file,
            &runtime_snap,
            &now_str,
            false,
        )
        .unwrap_or_else(|_| json!({ "engine": "IDLE" }));
    let embedding_dimensions = state
        .db
        .summarize_embedding_dimensions()
        .unwrap_or_else(|_| json!({}));
    let face_service = face_health.unwrap_or_else(|| {
        json!({
            "ok": false,
            "mode": node_worker["engine"],
        })
    });

    Json(json!({
        "ok": true,
        "engine": "RUST_AXUM_MODULAR",
        "module": "module_8_wa_static_complete",
        "version": APP_VERSION,
        "sqlite": true,
        "needs_setup": needs_setup,
        "timezone": "Asia/Jakarta",
        "server_time_wib": now_str,
        "uptime_sec": state.start_instant.elapsed().as_secs(),
        "piper_offline": is_piper_available(),
        "ffmpeg_ready": ffmpeg_res.found_executable,
        "ffmpeg_error": ffmpeg_error,
        "face_service": face_service,
        "node_worker": node_worker,
        "embedding_dimensions": embedding_dimensions,
        "today_stats": {
            "date_wib": date_wib,
            "attendance_logs_today": logs_today,
            "daily_attendance_today": daily_today,
            "anonymous_clusters_pending": pending_clusters,
            "anonymous_clusters_ready": ready_clusters,
        },
        "wa_gateway": wa_gateway,
    }))
    .into_response()
}

async fn setup_status(State(state): State<AppState>) -> Response {
    let needs_setup = !state.db.has_active_admin_user().unwrap_or(false);
    let (school_name, _) = state.db.get_settings_summary().unwrap_or_default();
    Json(json!({
        "needs_setup": needs_setup,
        "school_name": school_name,
    }))
    .into_response()
}

async fn setup_initialize(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<SetupInitializeReq>,
) -> Response {
    let ip = client_ip_from_headers(&headers, connect_info.as_ref().map(|e| &e.0));
    let rl = state.setup_limiter.check_and_consume(&ip);
    if !rl.allowed {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, rl.retry_after_sec.to_string())],
            Json(json!({ "error": "Terlalu banyak percobaan setup. Tunggu beberapa menit sebelum mencoba lagi." })),
        )
            .into_response();
    }

    if state.db.has_active_admin_user().unwrap_or(false) {
        return json_error(
            StatusCode::CONFLICT,
            "Setup awal sudah selesai dan dikunci. Silakan masuk melalui halaman Login.",
        );
    }

    let school_name = body.school_name.unwrap_or_default().trim().to_string();
    let admin_name = body.admin_name.unwrap_or_default().trim().to_string();
    let admin_email = body
        .admin_email
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let admin_password = body.admin_password.unwrap_or_default();
    let create_bk = body.create_bk.unwrap_or(false);
    let bk_name = body
        .bk_name
        .unwrap_or_else(|| "Guru BK Sekolah".to_string())
        .trim()
        .to_string();
    let bk_email = body
        .bk_email
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let bk_password = body.bk_password.unwrap_or_default();

    if school_name.chars().count() < 3 || school_name.chars().count() > 120 {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Nama sekolah wajib diisi (minimal 3 karakter).",
        );
    }
    if admin_name.chars().count() < 2 || admin_name.chars().count() > 80 {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Nama lengkap Administrator wajib diisi (minimal 2 karakter).",
        );
    }
    if !is_valid_email(&admin_email) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Format email Administrator tidak valid.",
        );
    }
    if let Err(reason) = validate_setup_password(&admin_password) {
        return json_error(StatusCode::BAD_REQUEST, reason);
    }

    let bk_payload = if create_bk {
        if !is_valid_email(&bk_email) || bk_email == admin_email {
            return json_error(
                StatusCode::BAD_REQUEST,
                "Email Guru BK tidak valid atau sama dengan email Administrator.",
            );
        }
        if let Err(reason) = validate_setup_password(&bk_password) {
            return json_error(
                StatusCode::BAD_REQUEST,
                format!("Password Guru BK: {reason}"),
            );
        }
        let Ok(bk_hash) = hash_password(&bk_password) else {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Gagal memproses password Guru BK.");
        };
        Some((
            if bk_name.is_empty() {
                "Guru BK".to_string()
            } else {
                bk_name
            },
            bk_email,
            bk_hash,
        ))
    } else {
        None
    };

    let Ok(admin_hash) = hash_password(&admin_password) else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal memproses password Administrator.",
        );
    };

    let bk_ref = bk_payload
        .as_ref()
        .map(|(n, e, h)| (n.as_str(), e.as_str(), h.as_str()));

    let admin_user = match state.db.initialize_setup(
        &school_name,
        &admin_name,
        &admin_email,
        &admin_hash,
        bk_ref,
    ) {
        Ok(u) => u,
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Gagal menyimpan setup awal: {e}"),
            );
        }
    };

    state.setup_limiter.reset(&ip);
    let Ok((token, _)) = state.db.create_auth_session(admin_user.id) else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal membuat sesi login.",
        );
    };

    let cookie = build_session_cookie_header(
        SESSION_COOKIE,
        &token,
        24 * 3600,
        is_request_https(&headers),
    );
    (
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        Json(json!({
            "ok": true,
            "token": token,
            "user": UserPublic::from(&admin_user),
            "school_name": school_name,
        })),
    )
        .into_response()
}

async fn auth_me(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let needs_setup = !state.db.has_active_admin_user().unwrap_or(false);
    let (school_name, production_mode) = state.db.get_settings_summary().unwrap_or_default();
    let auth = resolve_authenticated_user(&state, &headers);
    Json(json!({
        "authenticated": auth.is_some(),
        "needs_setup": needs_setup,
        "user": auth.map(|(u, _)| u),
        "school_name": school_name,
        "production_mode": production_mode,
    }))
    .into_response()
}

async fn auth_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<LoginReq>,
) -> Response {
    if !state.db.has_active_admin_user().unwrap_or(false) {
        return json_error(
            StatusCode::FORBIDDEN,
            "Setup awal belum selesai. Silakan buat akun Administrator utama terlebih dahulu.",
        );
    }

    let email = body.email.unwrap_or_default();
    let password = body.password.unwrap_or_default();
    if email.trim().is_empty() || password.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Email dan password wajib diisi.");
    }

    let ip = client_ip_from_headers(&headers, connect_info.as_ref().map(|e| &e.0));
    let rl = state.login_limiter.check_and_consume(&ip);
    if !rl.allowed {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, rl.retry_after_sec.to_string())],
            Json(json!({ "error": "Terlalu banyak percobaan login gagal. Coba lagi dalam 15 menit." })),
        )
            .into_response();
    }

    let user_opt = state.db.get_user_by_email(&email).ok().flatten();
    let Some(user) = user_opt else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "Email atau password salah, atau akun tidak aktif.",
        );
    };
    if !user.is_active || !verify_password(&password, Some(&user.password_hash)) {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "Email atau password salah, atau akun tidak aktif.",
        );
    }

    state.login_limiter.reset(&ip);
    let Ok((token, _)) = state.db.create_auth_session(user.id) else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal membuat sesi login.",
        );
    };

    let cookie = build_session_cookie_header(
        SESSION_COOKIE,
        &token,
        24 * 3600,
        is_request_https(&headers),
    );
    (
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        Json(json!({
            "ok": true,
            "token": token,
            "user": UserPublic::from(&user),
        })),
    )
        .into_response()
}

async fn auth_logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(tok) = extract_session_token(&headers) {
        let _ = state.db.delete_auth_session(&tok);
    }
    let cookie =
        build_session_cookie_header(SESSION_COOKIE, "", 0, is_request_https(&headers));
    (
        StatusCode::OK,
        [(header::SET_COOKIE, cookie)],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

async fn auth_change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordReq>,
) -> Response {
    let Some((auth_user, _)) = resolve_authenticated_user(&state, &headers) else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "Sesi login diperlukan. Silakan login terlebih dahulu.",
        );
    };

    let old_password = body.old_password.unwrap_or_default();
    let new_password = body.new_password.unwrap_or_default();
    if old_password.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Password lama wajib diisi.");
    }
    if let Err(reason) = validate_setup_password(&new_password) {
        return json_error(StatusCode::BAD_REQUEST, reason);
    }

    let Some(user) = state.db.get_user_by_id(auth_user.id).ok().flatten() else {
        return json_error(StatusCode::UNAUTHORIZED, "Pengguna tidak ditemukan.");
    };
    if !verify_password(&old_password, Some(&user.password_hash)) {
        return json_error(StatusCode::BAD_REQUEST, "Password lama tidak sesuai.");
    }

    let Ok(new_hash) = hash_password(&new_password) else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal memproses password baru.",
        );
    };
    if state.db.update_user_password(user.id, &new_hash).is_err() {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal memperbarui password di database.",
        );
    }

    Json(json!({ "ok": true })).into_response()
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

    async fn read_json(resp: Response) -> (StatusCode, serde_json::Value) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, val)
    }

    #[tokio::test]
    async fn test_module1_health_setup_auth_full_flow() {
        let (_tmp, app) = test_app();

        // 1. Health check awal -> needs_setup = true
        let (st, health_body) = read_json(
            app.clone()
                .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(health_body["ok"], true);
        assert_eq!(health_body["sqlite"], true);
        assert_eq!(health_body["needs_setup"], true);

        // 2. Setup status sebelum inisialisasi
        let (st, setup_st) = read_json(
            app.clone()
                .oneshot(Request::get("/api/setup/status").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(setup_st["needs_setup"], true);

        // 3. Setup password lemah harus ditolak (400)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/setup/initialize")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "school_name": "SMK Negeri 1",
                                "admin_name": "Admin",
                                "admin_email": "admin@smk.sch.id",
                                "admin_password": "admin123"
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

        // 4. Setup valid berhasil + keluarkan token sesi
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/setup/initialize")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "school_name": "SMK Negeri 1 Maju",
                            "admin_name": "Kepala IT",
                            "admin_email": "admin@smk.sch.id",
                            "admin_password": "Admin@SMK2026!"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let set_cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(set_cookie.contains("absensi_sid="));
        let (st, init_body) = read_json(resp).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(init_body["ok"], true);
        let token = init_body["token"].as_str().unwrap().to_string();

        // 5. Setup kedua harus ditolak (409)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/setup/initialize")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "school_name": "SMK Lain",
                                "admin_name": "Hacker",
                                "admin_email": "x@smk.sch.id",
                                "admin_password": "Admin@SMK2026!"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);

        // 6. Cek /api/auth/me dengan Bearer token
        let (st, me_body) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/auth/me")
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(me_body["authenticated"], true);
        assert_eq!(me_body["user"]["role"], "ADMIN");
        assert_eq!(me_body["school_name"], "SMK Negeri 1 Maju");

        // 7. Ganti password & verifikasi login ulang dengan password baru
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/change-password")
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "oldPassword": "Admin@SMK2026!",
                                "newPassword": "Baru@SMK2026!!"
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

        // 8. Password lama gagal (401), password baru berhasil (200)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "email": "admin@smk.sch.id",
                                "password": "Admin@SMK2026!"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        let (st, login_body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "email": "admin@smk.sch.id",
                                "password": "Baru@SMK2026!!"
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
        let new_token = login_body["token"].as_str().unwrap().to_string();

        // 9. CSRF cross-origin dengan cookie harus ditolak (403)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/logout")
                        .header(header::COOKIE, format!("absensi_sid={new_token}"))
                        .header(header::ORIGIN, "https://attacker.example")
                        .header(header::HOST, "absensi.smk.sch.id")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // 10. Logout resmi menghapus sesi
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/logout")
                        .header(header::AUTHORIZATION, format!("Bearer {new_token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, me_after) = read_json(
            app.oneshot(
                Request::get("/api/auth/me")
                    .header(header::AUTHORIZATION, format!("Bearer {new_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(me_after["authenticated"], false);
    }
}
