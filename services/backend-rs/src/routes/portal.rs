use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, Path as AxumPath, Query, State,
    },
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    sync::broadcast,
    time::timeout,
};

use crate::{
    attendance::JakartaNowParts,
    config::now_epoch_ms,
    db::DbOpError,
    portal::{
        enforce_dir_quota, normalize_tts_text, should_deliver_ws_event, tts_cache_wav_path,
        GUEST_RATE_LIMIT_MAX, TTS_CACHE_MAX_BYTES,
    },
    routes::{
        auth::{
            client_ip_from_headers, extract_session_token, is_request_https, json_error,
            require_auth,
        },
        AppState,
    },
    security::{build_session_cookie_header, SESSION_COOKIE},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/ws", get(ws_handler))
        .route("/api/display/cameras", get(get_display_cameras))
        .route("/api/display/state", get(get_display_state))
        .route("/api/kiosk/{cameraId}", get(get_kiosk))
        .route("/api/tts", get(get_tts))
        .route("/api/notifications/read-all", post(notifications_read_all))
        .route("/api/notifications/{id}/read", post(notifications_read_one))
        .route("/api/guest/lookup", post(guest_lookup))
}

#[derive(Deserialize)]
struct WsQuery {
    camera_id: Option<String>,
}

#[derive(Deserialize)]
struct DisplayStateQuery {
    camera_id: Option<i64>,
}

#[derive(Deserialize)]
struct TtsQuery {
    text: Option<String>,
}

fn val_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn val_f64(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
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

// =========================================================================
// WEBSOCKET BROADCAST (/ws)
// =========================================================================

async fn ws_handler(
    ws: WebSocketUpgrade,
    Query(query): Query<WsQuery>,
    State(state): State<AppState>,
) -> Response {
    let camera_id = query
        .camera_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    ws.on_upgrade(move |socket| handle_ws_socket(socket, camera_id, state))
}

async fn handle_ws_socket(mut socket: WebSocket, camera_id: Option<String>, state: AppState) {
    let connected_msg = json!({
        "event": "connected",
        "camera_id": camera_id,
    })
    .to_string();
    if socket
        .send(Message::Text(connected_msg.into()))
        .await
        .is_err()
    {
        return;
    }

    let mut rx = state.ws_tx.subscribe();
    let mut ping_interval = tokio::time::interval(Duration::from_secs(25));
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Lewati tick pertama yang langsung fired saat dibuat
    ping_interval.tick().await;
    loop {
        tokio::select! {
            _ = ping_interval.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            recv_res = rx.recv() => {
                match recv_res {
                    Ok(payload) => {
                        if should_deliver_ws_event(camera_id.as_deref(), &payload)
                            && socket
                                .send(Message::Text(payload.to_string().into()))
                                .await
                                .is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            client_msg = socket.recv() => {
                match client_msg {
                    Some(Ok(Message::Ping(bytes))) => {
                        if socket.send(Message::Pong(bytes)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

// =========================================================================
// KIOSK & TTS
// =========================================================================

async fn get_kiosk(State(state): State<AppState>, AxumPath(raw_id): AxumPath<String>) -> Response {
    let cid = raw_id.trim().parse::<i64>().unwrap_or(1);
    match state.db.get_kiosk_config(cid) {
        Ok(val) => Json(val).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal memuat konfigurasi display: {e}"),
        ),
    }
}

async fn get_display_cameras(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK", "GURU", "DISPLAY"])) {
        return resp;
    }
    match state.db.get_display_cameras() {
        Ok(val) => Json(val).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal memuat daftar kamera display: {e}"),
        ),
    }
}

async fn get_display_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<DisplayStateQuery>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK", "GURU", "DISPLAY"])) {
        return resp;
    }
    let refreshed_cookie = if let Some(tok) = extract_session_token(&headers) {
        if state
            .db
            .touch_auth_session_if_expiring_soon(&tok, 12 * 3_600_000, 24 * 3_600_000)
            .unwrap_or(false)
        {
            Some(build_session_cookie_header(
                SESSION_COOKIE,
                &tok,
                24 * 3600,
                is_request_https(&headers),
            ))
        } else {
            None
        }
    } else {
        None
    };
    let cid = query.camera_id.unwrap_or(0);
    let now = JakartaNowParts::now();
    match state.db.get_display_state(cid, &now.date_str) {
        Ok(val) => {
            if let Some(cookie) = refreshed_cookie {
                (StatusCode::OK, [(header::SET_COOKIE, cookie)], Json(val)).into_response()
            } else {
                Json(val).into_response()
            }
        }
        Err(e) => map_db_err(e),
    }
}

pub(crate) fn resolve_piper_paths() -> Option<(PathBuf, PathBuf)> {
    let bin = PathBuf::from(
        std::env::var("PIPER_BIN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/usr/local/piper/piper".to_string()),
    );
    let model = PathBuf::from(
        std::env::var("PIPER_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/app/models/piper/id_ID-news_tts-medium.onnx".to_string()),
    );
    if !bin.is_file() || !model.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&bin) {
            let mode = meta.permissions().mode();
            if mode & 0o111 == 0 {
                let _ = std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755));
            }
        }
    }
    Some((bin, model))
}

pub(crate) fn is_piper_available() -> bool {
    resolve_piper_paths().is_some()
}

fn wav_response(bytes: Vec<u8>) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("audio/wav")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400"),
            ),
        ],
        bytes,
    )
        .into_response()
}

async fn synthesize_indonesian_wav(
    data_dir: &Path,
    clean_text: &str,
    piper_bin: &Path,
    piper_model: &Path,
    wav_path: &Path,
) -> Option<Vec<u8>> {
    if let Some(parent) = wav_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp_path = PathBuf::from(format!(
        "{}.{}.{}.tmp",
        wav_path.display(),
        std::process::id(),
        now_epoch_ms()
    ));

    let mut cmd = Command::new(piper_bin);
    cmd.args(["--model"])
        .arg(piper_model)
        .args(["--output_file"])
        .arg(&tmp_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let Ok(mut child) = cmd.spawn() else {
        return None;
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(format!("{clean_text}\n").as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let ok = match timeout(Duration::from_secs(15), child.wait_with_output()).await {
        Ok(Ok(out)) => out.status.success() && tmp_path.is_file(),
        Ok(Err(_)) => false,
        Err(_) => false,
    };

    if !ok {
        let _ = std::fs::remove_file(&tmp_path);
        return None;
    }

    if std::fs::rename(&tmp_path, wav_path).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return None;
    }

    enforce_dir_quota(&data_dir.join("tts_cache"), TTS_CACHE_MAX_BYTES);
    tokio::fs::read(wav_path).await.ok()
}

async fn get_tts(State(state): State<AppState>, Query(query): Query<TtsQuery>) -> Response {
    let Some(clean) = normalize_tts_text(query.text.as_deref().unwrap_or("")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    let wav_path = tts_cache_wav_path(&state.config.data_dir, &clean);
    if wav_path.is_file() {
        if let Ok(bytes) = tokio::fs::read(&wav_path).await {
            return wav_response(bytes);
        }
    }

    let Some((piper_bin, piper_model)) = resolve_piper_paths() else {
        return StatusCode::NO_CONTENT.into_response();
    };

    match synthesize_indonesian_wav(
        &state.config.data_dir,
        &clean,
        &piper_bin,
        &piper_model,
        &wav_path,
    )
    .await
    {
        Some(bytes) => wav_response(bytes),
        None => StatusCode::NO_CONTENT.into_response(),
    }
}

// =========================================================================
// NOTIFICATIONS & GUEST PORTAL
// =========================================================================

async fn notifications_read_all(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, None) {
        return resp;
    }
    match state.db.mark_all_notifications_read() {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal menandai notifikasi: {e}"),
        ),
    }
}

async fn notifications_read_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, None) {
        return resp;
    }
    match state.db.mark_notification_read(id) {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal menandai notifikasi: {e}"),
        ),
    }
}

async fn guest_lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<Value>,
) -> Response {
    let ip = client_ip_from_headers(&headers, connect_info.as_ref().map(|e| &e.0));
    let now_ms = now_epoch_ms();

    let recent_attempts = state
        .db
        .count_recent_guest_attempts(&ip, now_ms)
        .unwrap_or(0);
    if recent_attempts >= GUEST_RATE_LIMIT_MAX {
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Batas 10 percobaan per jam tercapai. Silakan coba lagi nanti.",
        );
    }

    let nisn = val_str(body.get("nisn"));
    let tanggal_lahir = val_str(body.get("tanggal_lahir"));
    let now_rfc3339 = Utc::now().to_rfc3339();

    let captcha_ans = val_f64(body.get("captchaAnswer"));
    let captcha_exp = val_f64(body.get("captchaExpected"));
    let captcha_valid = match (captcha_ans, captcha_exp) {
        (Some(a), Some(e)) => a.is_finite() && e.is_finite() && (a - e).abs() < 1e-9,
        _ => false,
    };
    if !captcha_valid {
        let _ = state.db.record_guest_attempt(&ip, false, &nisn, &now_rfc3339);
        return json_error(
            StatusCode::BAD_REQUEST,
            "Jawaban CAPTCHA matematika salah.",
        );
    }

    let target_month = {
        let m = val_str(body.get("month"));
        if m.is_empty() {
            JakartaNowParts::now()
                .date_str
                .chars()
                .take(7)
                .collect::<String>()
        } else {
            m
        }
    };

    match state
        .db
        .lookup_guest_attendance(&ip, &nisn, &tanggal_lahir, &target_month, &now_rfc3339)
    {
        Ok(payload) => Json(payload).into_response(),
        Err(e) => map_db_err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tempfile::TempDir;
    use tokio::io::AsyncReadExt;
    use tower::ServiceExt;

    use crate::{config::AppConfig, db::DbPool, routes::build_router};

    fn test_app() -> (TempDir, AppConfig, DbPool, AppState, Router) {
        let tmp = TempDir::new().unwrap();
        let cfg = AppConfig::for_tests(tmp.path());
        let db = DbPool::open(&cfg.sqlite_file).unwrap();
        let state = AppState::new(cfg.clone(), db.clone());
        let router = build_router(state.clone());
        (tmp, cfg, db, state, router)
    }

    async fn read_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, val)
    }

    async fn read_ws_text_frame(
        stream: &mut tokio::net::TcpStream,
        leftover: &mut Vec<u8>,
    ) -> Value {
        loop {
            if leftover.len() >= 2 {
                let payload_len_byte = leftover[1] & 0x7f;
                let (header_len, payload_len) = if payload_len_byte < 126 {
                    (2usize, payload_len_byte as usize)
                } else if payload_len_byte == 126 {
                    if leftover.len() < 4 {
                        let mut buf = [0u8; 4096];
                        let n = timeout(Duration::from_secs(3), stream.read(&mut buf))
                            .await
                            .unwrap()
                            .unwrap();
                        assert!(n > 0);
                        leftover.extend_from_slice(&buf[..n]);
                        continue;
                    }
                    let len = u16::from_be_bytes([leftover[2], leftover[3]]) as usize;
                    (4usize, len)
                } else {
                    panic!("Unexpected >64KB frame in test");
                };

                if leftover.len() >= header_len + payload_len {
                    let payload = leftover[header_len..header_len + payload_len].to_vec();
                    leftover.drain(..header_len + payload_len);
                    return serde_json::from_slice(&payload).unwrap();
                }
            }

            let mut buf = [0u8; 4096];
            let n = timeout(Duration::from_secs(3), stream.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0, "WS connection closed unexpectedly");
            leftover.extend_from_slice(&buf[..n]);
        }
    }

    #[tokio::test]
    async fn test_module6_kiosk_tts_notifications_guest_and_websocket() {
        let (_tmp, cfg, db, _state, app) = test_app();

        // Setup Admin + data siswa
        let (_, init_b) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/setup/initialize")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "school_name": "SMK Portal Mod6",
                                "admin_name": "Admin Mod6",
                                "admin_email": "admin@mod6.sch.id",
                                "admin_password": "Admin@Mod62026!"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let admin_tok = init_b["token"].as_str().unwrap().to_string();

        let jur = db.create_jurusan("M6PR", "Portal Mod6").unwrap();
        let kls = db.create_kelas(jur.id, "XII", "XII M6 1", "PAGI").unwrap();
        let stu = db
            .create_student(
                "202660",
                "0060123456",
                "Siti Rahma",
                "Siti",
                kls.id,
                "2008-05-14",
                "AKTIF",
                "628123450000",
            )
            .unwrap();
        let cam1 = db
            .create_camera(
                "Kamera Utama",
                1,
                "dummy://cam1",
                "1280x720",
                5,
                true,
                None,
                None,
                None,
                "2026-11-29 07:00:00",
            )
            .unwrap();

        // 1. GET /api/kiosk/1 -> school_name, camera, gate, demo_student_id
        let (st, kiosk_body) = read_json(
            app.clone()
                .oneshot(Request::get("/api/kiosk/1").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(kiosk_body["school_name"], "SMK Portal Mod6");
        assert_eq!(kiosk_body["camera"]["id"], cam1.id);
        assert_eq!(kiosk_body["demo_student_id"], stu.id);

        // 2. GET /api/tts -> empty 400, no piper -> 204, pre-cached wav -> 200 audio/wav
        let resp_empty = app
            .clone()
            .oneshot(Request::get("/api/tts").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp_empty.status(), StatusCode::BAD_REQUEST);

        let resp_uncached = app
            .clone()
            .oneshot(
                Request::get("/api/tts?text=Selamat%20Pagi")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            resp_uncached.status() == StatusCode::NO_CONTENT
                || resp_uncached.status() == StatusCode::OK
        );

        let cached_wav = tts_cache_wav_path(&cfg.data_dir, "Halo Siti");
        std::fs::create_dir_all(cached_wav.parent().unwrap()).unwrap();
        std::fs::write(&cached_wav, b"RIFFfakewav").unwrap();
        let resp_cached = app
            .clone()
            .oneshot(
                Request::get("/api/tts?text=Halo%20Siti")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_cached.status(), StatusCode::OK);
        assert_eq!(
            resp_cached.headers().get(header::CONTENT_TYPE).unwrap(),
            "audio/wav"
        );

        // 3. Notifications read & read-all
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO notifications (id, user_id, role_target, type, title, message, is_read, created_at)
                 VALUES (701, NULL, 'ADMIN', 'INFO', 'Notif 1', 'Pesan 1', 0, '2026-11-29 07:00:00')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO notifications (id, user_id, role_target, type, title, message, is_read, created_at)
                 VALUES (702, NULL, 'ADMIN', 'INFO', 'Notif 2', 'Pesan 2', 0, '2026-11-29 07:05:00')",
                [],
            )
            .unwrap();
        }
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/notifications/701/read")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        let (st, r_one) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/notifications/701/read")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(r_one["ok"], true);

        let (st, r_all) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/notifications/read-all")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(r_all["ok"], true);

        let unread_count: i64 = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM notifications WHERE is_read = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unread_count, 0);

        // 4. Guest lookup: CAPTCHA salah (400), tidak cocok (404), valid (200), dan rate limit 10/jam (429)
        let now_parts = JakartaNowParts::now();
        let today_month: String = now_parts.date_str.chars().take(7).collect();
        let guest_sample_date = if now_parts.date_str.ends_with("-10") {
            format!("{today_month}-09")
        } else {
            format!("{today_month}-10")
        };
        db.override_daily_attendance(
            stu.id,
            &guest_sample_date,
            "HADIR",
            true,
            Some("Hadir tepat waktu".to_string()),
            1,
            "2026-11-29 07:10:00",
        )
        .unwrap();

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/guest/lookup")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("x-forwarded-for", "10.20.30.40")
                        .body(Body::from(
                            json!({
                                "nisn": "0060123456",
                                "tanggal_lahir": "2008-05-14",
                                "captchaAnswer": 99,
                                "captchaExpected": 12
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

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/guest/lookup")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("x-forwarded-for", "10.20.30.40")
                        .body(Body::from(
                            json!({
                                "nisn": "9999999999",
                                "tanggal_lahir": "2008-05-14",
                                "captchaAnswer": 12,
                                "captchaExpected": 12
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        let (st, guest_ok) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/guest/lookup")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("x-forwarded-for", "10.20.30.40")
                        .body(Body::from(
                            json!({
                                "nisn": "0060123456",
                                "tanggal_lahir": "2008-05-14",
                                "captchaAnswer": 12,
                                "captchaExpected": 12,
                                "month": today_month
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
        assert_eq!(guest_ok["student"]["nama"], "Siti Rahma");
        assert_eq!(guest_ok["percentage"], 100.0);
        assert_eq!(guest_ok["records"].as_array().unwrap().len(), 1);

        // Habiskan sisa kuota sampai 10, lalu ke-11 harus 429
        for _ in 0..7 {
            let (st_loop, _) = read_json(
                app.clone()
                    .oneshot(
                        Request::post("/api/guest/lookup")
                            .header(header::CONTENT_TYPE, "application/json")
                            .header("x-forwarded-for", "10.20.30.40")
                            .body(Body::from(
                                json!({
                                    "nisn": "0060123456",
                                    "tanggal_lahir": "2008-05-14",
                                    "captchaAnswer": 12,
                                    "captchaExpected": 12
                                })
                                .to_string(),
                            ))
                            .unwrap(),
                    )
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(st_loop, StatusCode::OK);
        }
        let (st_429, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/guest/lookup")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("x-forwarded-for", "10.20.30.40")
                        .body(Body::from(
                            json!({
                                "nisn": "0060123456",
                                "tanggal_lahir": "2008-05-14",
                                "captchaAnswer": 12,
                                "captchaExpected": 12
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st_429, StatusCode::TOO_MANY_REQUESTS);

        // 5. Real WebSocket /ws?camera_id=1 + siaran event live
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_app = app.clone();
        let srv_handle = tokio::spawn(async move {
            axum::serve(
                listener,
                server_app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });

        let mut ws_stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let upgrade_req = format!(
            "GET /ws?camera_id={} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            cam1.id, addr
        );
        ws_stream.write_all(upgrade_req.as_bytes()).await.unwrap();

        let mut leftover = Vec::new();
        loop {
            let mut buf = [0u8; 2048];
            let n = timeout(Duration::from_secs(3), ws_stream.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            leftover.extend_from_slice(&buf[..n]);
            if let Some(pos) = leftover.windows(4).position(|w| w == b"\r\n\r\n") {
                let hdr_txt = String::from_utf8_lossy(&leftover[..pos]).to_string();
                assert!(hdr_txt.contains("101 Switching Protocols"));
                leftover.drain(..pos + 4);
                break;
            }
        }

        let hello = read_ws_text_frame(&mut ws_stream, &mut leftover).await;
        assert_eq!(hello["event"], "connected");
        assert_eq!(hello["camera_id"], cam1.id.to_string());

        // Trigger simulate-recognition via HTTP -> harus mengirim attendance_updated + student_recognized ke WS
        let (st, sim_body) = read_json(
            app.oneshot(
                Request::post("/api/simulate-recognition")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "camera_id": cam1.id,
                            "student_id": stu.id,
                            "confidence": 0.96,
                            "faceSizePx": 220,
                            "simulatedTime": "07:05:00",
                            "forceCall": true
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
        assert_eq!(sim_body["deduplicated"], false);

        let ev1 = read_ws_text_frame(&mut ws_stream, &mut leftover).await;
        let ev2 = read_ws_text_frame(&mut ws_stream, &mut leftover).await;
        let events = [ev1["event"].as_str(), ev2["event"].as_str()];
        assert!(events.contains(&Some("attendance_updated")));
        assert!(events.contains(&Some("student_recognized")));

        srv_handle.abort();
    }

    #[tokio::test]
    async fn test_display_role_and_camera_isolation() {
        let (_tmp, _cfg, db, _state, app) = test_app();

        // Setup Admin
        let (_, init_b) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/setup/initialize")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "school_name": "SMK Display Isolation",
                                "admin_name": "Admin Display",
                                "admin_email": "admin@disp.sch.id",
                                "admin_password": "Admin@Disp2026!"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let admin_tok = init_b["token"].as_str().unwrap().to_string();

        // Buat user role DISPLAY lewat /api/users
        let (st, create_disp) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/users")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "name": "TV Gerbang Depan",
                                "email": "display@disp.sch.id",
                                "password": "Display@2026!",
                                "role": "DISPLAY"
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
        assert_eq!(create_disp["ok"], true);

        // Login sebagai DISPLAY
        let (st, login_disp) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "email": "display@disp.sch.id",
                                "password": "Display@2026!"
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
        assert_eq!(login_disp["user"]["role"], "DISPLAY");
        let disp_tok = login_disp["token"].as_str().unwrap().to_string();

        // DISPLAY dilarang mengakses endpoint admin (/api/users)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/users")
                        .header(header::AUTHORIZATION, format!("Bearer {disp_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({}).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Buat 2 kamera dan 2 siswa, lalu catat event terpisah di Cam 1 & Cam 2
        let jur = db.create_jurusan("DSP1", "Display Test").unwrap();
        let kls = db.create_kelas(jur.id, "XI", "XI DSP 1", "PAGI").unwrap();
        let stu1 = db
            .create_student("3001", "003001", "Budi CamSatu", "Budi", kls.id, "2008-01-01", "AKTIF", "628111111")
            .unwrap();
        let stu2 = db
            .create_student("3002", "003002", "Rani CamDua", "Rani", kls.id, "2008-02-02", "AKTIF", "628222222")
            .unwrap();
        let gate2 = db.create_gate("Gerbang Belakang", "Timur", "BOTH").unwrap();
        let cam1 = db
            .create_camera("Kamera Depan", 1, "dummy://cam1", "1920x1080", 5, true, None, None, None, "2026-12-01 07:00:00")
            .unwrap();
        let cam2 = db
            .create_camera("Kamera Belakang", gate2.id, "dummy://cam2", "1920x1080", 5, true, None, None, None, "2026-12-01 07:00:00")
            .unwrap();

        let _ = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/simulate-recognition")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam1.id,
                                "student_id": stu1.id,
                                "confidence": 0.94,
                                "simulatedTime": "07:05:00",
                                "forceCall": true
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;

        let _ = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/simulate-recognition")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam2.id,
                                "student_id": stu2.id,
                                "confidence": 0.91,
                                "simulatedTime": "07:06:00",
                                "forceCall": true
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;

        let (st, cams_body) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/display/cameras")
                        .header(header::AUTHORIZATION, format!("Bearer {disp_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(cams_body["cameras"].as_array().unwrap().len(), 2);

        let (st, state_cam1) = read_json(
            app.clone()
                .oneshot(
                    Request::get(format!("/api/display/state?camera_id={}", cam1.id))
                        .header(header::AUTHORIZATION, format!("Bearer {disp_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(state_cam1["camera"]["id"], cam1.id);
        let matches1 = state_cam1["recent_matches"].as_array().unwrap();
        assert_eq!(matches1.len(), 1);
        assert_eq!(matches1[0]["student_id"], stu1.id);
        assert_eq!(matches1[0]["camera_id"], cam1.id);

        let (st, state_cam2) = read_json(
            app.clone()
                .oneshot(
                    Request::get(format!("/api/display/state?camera_id={}", cam2.id))
                        .header(header::AUTHORIZATION, format!("Bearer {disp_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let matches2 = state_cam2["recent_matches"].as_array().unwrap();
        assert_eq!(matches2.len(), 1);
        assert_eq!(matches2[0]["student_id"], stu2.id);
        assert_eq!(matches2[0]["camera_id"], cam2.id);
    }
}
