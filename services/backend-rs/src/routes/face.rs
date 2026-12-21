use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex as StdMutex, OnceLock,
    },
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, DefaultBodyLimit, Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Extension, Json, Router,
};
use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{io::AsyncReadExt, process::Command, sync::mpsc};
use tokio_stream::{wrappers::ReceiverStream, Stream};

use crate::{
    attendance::{compute_quality_score, deterministic_vec_from_seed, JakartaNowParts},
    config::{now_epoch_ms, now_wib_datetime_str},
    db::DbOpError,
    db_face::{FaceEventInput, FaceRejectionLogInput, FACE_REJECTION_LOG_CAP},
    face_ai::{
        build_ffmpeg_live_preview_args, cosine_similarity, diagnose_ffmpeg_error,
        extract_jpeg_frames_from_chunk, format_manual_resolution, get_debug_detection_file_path,
        list_debug_detection_files, mask_rtsp_credentials, normalize_capture_max_width,
        parse_ffmpeg_stream_output, parse_resolution_dimensions, persist_compact_photo_data_url,
        resolve_ffmpeg_details, validate_rtsp_stream_url, CameraTelemetryPatch,
    },
    routes::{
        auth::{json_error, require_auth},
        master::spawn_face_camera_reload,
        AppState,
    },
    security::is_authorized_internal_request,
};

const FACE_OFFLINE_MSG: &str =
    "Engine AI Wajah Rust (MediaPipe + ArcFace 512-D) sedang offline atau masih memuat model ONNX. Periksa log service rust-face-service di dalam container (supervisorctl status).";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/gates", post(create_gate))
        .route("/api/gates/{id}", delete(delete_gate))
        .route("/api/cameras", post(create_camera))
        .route("/api/cameras/probe", post(probe_camera))
        .route("/api/cameras/preview-stream", get(preview_stream))
        .route("/api/cameras/preview-stop", post(preview_stop))
        .route("/api/cameras/{id}", put(update_camera).delete(delete_camera))
        .route("/api/students/{id}/enroll", post(enroll_student))
        .route("/api/students/enroll-batch", post(enroll_batch))
        .route("/api/compare-face", post(compare_face))
        .route("/api/internal/cameras", get(internal_cameras))
        .route("/api/internal/gallery", get(internal_gallery))
        .route(
            "/api/internal/cameras/{id}/heartbeat",
            post(internal_camera_heartbeat),
        )
        .route(
            "/api/internal/detection-stats",
            post(internal_detection_stats),
        )
        .route("/api/internal/face-event", post(internal_face_event))
        .route(
            "/api/internal/face-rejection-logs",
            post(internal_face_rejection_logs),
        )
        .route(
            "/api/face-rejection-logs",
            get(get_face_rejection_logs).delete(delete_face_rejection_logs),
        )
        .route("/api/worker/status", get(worker_status))
        .route("/api/debug/detection", get(debug_detection_list))
        .route("/api/debug/detection/{filename}", get(debug_detection_file))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
}

#[derive(Deserialize)]
struct FaceRejectionLogsQuery {
    stage: Option<String>,
    reason_code: Option<String>,
    camera_id: Option<i64>,
    q: Option<String>,
    limit: Option<i64>,
}

#[derive(Deserialize)]
struct PreviewStreamQuery {
    camera_id: Option<String>,
    rtsp_url: Option<String>,
    fps_mode: Option<String>,
    max_width: Option<String>,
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

fn val_f64(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn val_bool(v: Option<&Value>) -> Option<bool> {
    match v {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Number(n)) => n.as_i64().map(|i| i != 0),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn parse_nullable_i64_patch(body: &Value, key: &str) -> Option<Option<i64>> {
    let obj = body.as_object()?;
    let raw = obj.get(key)?;
    match raw {
        Value::Null => Some(None),
        Value::String(s) if s.trim().is_empty() => Some(None),
        _ => val_i64(Some(raw)).map(Some),
    }
}

pub(crate) fn require_internal_access(
    state: &AppState,
    headers: &HeaderMap,
    connect_info: Option<&ConnectInfo<SocketAddr>>,
) -> Result<(), Response> {
    let has_proxy_forwarding = ["x-forwarded-for", "x-real-ip", "forwarded", "cf-connecting-ip"]
        .iter()
        .any(|h| {
            headers
                .get(*h)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| !s.trim().is_empty())
        });
    let provided_token = headers
        .get("x-internal-token")
        .and_then(|v| v.to_str().ok());
    let remote_ip = connect_info.map(|c| c.0.ip());
    if !is_authorized_internal_request(
        remote_ip,
        provided_token,
        has_proxy_forwarding,
        &state.config.internal_token,
    ) {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "Akses endpoint internal dibatasi khusus layanan lokal.",
        ));
    }
    Ok(())
}

pub enum FaceServiceResult {
    Ok(Value),
    HttpError(StatusCode, String),
    Unreachable,
}

pub async fn call_face_service_post(
    state: &AppState,
    endpoint: &str,
    payload: Value,
    timeout_secs: u64,
) -> FaceServiceResult {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
    else {
        return FaceServiceResult::Unreachable;
    };
    let url = format!(
        "{}{}",
        state.config.face_service_url.trim_end_matches('/'),
        endpoint
    );
    let resp = match client
        .post(&url)
        .header("x-internal-token", &state.config.internal_token)
        .json(&payload)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return FaceServiceResult::Unreachable,
    };

    let status = resp.status();
    let parsed = resp.json::<Value>().await.unwrap_or_else(|_| json!({}));
    if status.is_success() {
        return FaceServiceResult::Ok(parsed);
    }

    let detail = parsed
        .get("detail")
        .or_else(|| parsed.get("error"))
        .or_else(|| parsed.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("Face AI Service HTTP {}", status.as_u16()));
    let out_status = if (400..500).contains(&status.as_u16()) {
        StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY)
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    FaceServiceResult::HttpError(out_status, detail)
}

pub async fn call_face_service_get(
    state: &AppState,
    endpoint: &str,
    timeout_secs: u64,
) -> Option<Value> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .ok()?;
    let url = format!(
        "{}{}",
        state.config.face_service_url.trim_end_matches('/'),
        endpoint
    );
    let resp = client
        .get(&url)
        .header("x-internal-token", &state.config.internal_token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok()
}

// =========================================================================
// GATES
// =========================================================================

async fn create_gate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let nama_gerbang = val_str(body.get("nama_gerbang"));
    if nama_gerbang.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Nama gerbang wajib diisi.");
    }
    let lokasi = val_str(body.get("lokasi"));
    let tipe = val_opt_nonempty_str(body.get("tipe")).unwrap_or_else(|| "BOTH".to_string());

    match state.db.create_gate(&nama_gerbang, &lokasi, &tipe) {
        Ok(gate) => Json(json!({ "ok": true, "gate": gate })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn delete_gate(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.delete_gate(id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

// =========================================================================
// CAMERAS CRUD, PROBE & LIVE MJPEG PREVIEW
// =========================================================================

async fn create_camera(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let raw_rtsp = val_str(body.get("rtsp_url"));
    let rtsp_url = match validate_rtsp_stream_url(&raw_rtsp, true) {
        Ok(u) => u,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };
    let nama_kamera =
        val_opt_nonempty_str(body.get("nama_kamera")).unwrap_or_else(|| "Kamera Gerbang".into());
    let gate_id = val_i64(body.get("gate_id")).unwrap_or(1);
    let raw_res = val_opt_nonempty_str(body.get("resolusi")).unwrap_or_else(|| "1920x1080".into());
    let (w, h) = parse_resolution_dimensions(&raw_res);
    let norm_res = format_manual_resolution(w, h);
    let fps = val_i64(body.get("fps")).unwrap_or(5).clamp(1, 30);
    let aktif = val_bool(body.get("aktif")).unwrap_or(true);

    let min_face_size = parse_nullable_i64_patch(&body, "min_face_size").flatten();
    let max_face_size = parse_nullable_i64_patch(&body, "max_face_size").flatten();
    let capture_max_width = parse_nullable_i64_patch(&body, "capture_max_width").flatten();

    match state.db.create_camera(
        &nama_kamera,
        gate_id,
        &rtsp_url,
        &norm_res,
        fps,
        aktif,
        min_face_size,
        max_face_size,
        capture_max_width,
        &now_wib_datetime_str(),
    ) {
        Ok(cam) => {
            spawn_face_camera_reload(&state);
            Json(json!({ "ok": true, "camera": cam })).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn update_camera(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }

    let rtsp_patch = if body.get("rtsp_url").is_some() {
        let raw_rtsp = val_str(body.get("rtsp_url"));
        match validate_rtsp_stream_url(&raw_rtsp, true) {
            Ok(u) => Some(u),
            Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
        }
    } else {
        None
    };

    let resolusi_patch = val_opt_nonempty_str(body.get("resolusi")).map(|raw| {
        let (w, h) = parse_resolution_dimensions(&raw);
        format_manual_resolution(w, h)
    });

    let nama_patch = body
        .get("nama_kamera")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string());
    let gate_patch = val_i64(body.get("gate_id")).filter(|&g| g > 0);
    let fps_patch = val_i64(body.get("fps"));
    let aktif_patch = body.get("aktif").and_then(|v| val_bool(Some(v)));
    let min_face_patch = parse_nullable_i64_patch(&body, "min_face_size");
    let max_face_patch = parse_nullable_i64_patch(&body, "max_face_size");
    let cap_width_patch = parse_nullable_i64_patch(&body, "capture_max_width");
    let is_calibration_save = resolusi_patch.is_some()
        || min_face_patch.is_some()
        || max_face_patch.is_some()
        || cap_width_patch.is_some()
        || fps_patch.is_some();

    let old_rtsp_url = state
        .db
        .get_camera_by_id(id)
        .ok()
        .flatten()
        .map(|c| c.rtsp_url);

    match state.db.update_camera(
        id,
        nama_patch,
        gate_patch,
        rtsp_patch.clone(),
        resolusi_patch,
        fps_patch,
        aktif_patch,
        min_face_patch,
        max_face_patch,
        cap_width_patch,
    ) {
        Ok(cam) => {
            if is_calibration_save || rtsp_patch.is_some() || aktif_patch == Some(false) {
                if let Some(ref prev_url) = old_rtsp_url {
                    let _ = cancel_previews_for_url(prev_url);
                }
                let _ = cancel_previews_for_url(&cam.rtsp_url);
            }
            spawn_face_camera_reload(&state);
            Json(json!({ "ok": true, "camera": cam })).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn delete_camera(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.delete_camera(id) {
        Ok(()) => {
            spawn_face_camera_reload(&state);
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn run_ffmpeg_probe_capture(
    bin: &str,
    timeout_flag: &str,
    target_url: &str,
) -> Result<std::process::Output, String> {
    let mut cmd = Command::new(bin);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "info",
        "-threads",
        "2",
        "-rtsp_transport",
        "tcp",
        timeout_flag,
        "7000000",
        "-i",
        target_url,
        "-an",
        "-sn",
        "-dn",
        "-frames:v",
        "1",
        "-q:v",
        "2",
        "-f",
        "image2pipe",
        "-vcodec",
        "mjpeg",
        "pipe:1",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    match tokio::time::timeout(Duration::from_secs(14), cmd.output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(format!("spawn {bin}: {e}")),
        Err(_) => Err("Timeout 14s saat mengambil frame RTSP.".to_string()),
    }
}

pub fn is_ffmpeg_unsupported_timeout_option(stderr_txt: &str) -> bool {
    let low = stderr_txt.to_ascii_lowercase();
    low.contains("unrecognized option")
        || low.contains("error splitting the argument list")
        || low.contains("option stimeout not found")
        || low.contains("option timeout not found")
        || low.contains("option rw_timeout not found")
}

pub fn next_ffmpeg_timeout_flag(current_flag: &str, stderr_txt: &str) -> Option<&'static str> {
    if !is_ffmpeg_unsupported_timeout_option(stderr_txt) {
        return None;
    }
    match current_flag {
        "-stimeout" => Some("-timeout"),
        "-timeout" => Some("-rw_timeout"),
        _ => None,
    }
}

async fn probe_camera(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    let camera_id = val_i64(body.get("camera_id")).filter(|&id| id > 0);
    let cam = camera_id.and_then(|cid| state.db.get_camera_by_id(cid).ok().flatten());
    let raw_url = val_opt_nonempty_str(body.get("rtsp_url"))
        .or_else(|| cam.as_ref().map(|c| c.rtsp_url.clone()))
        .unwrap_or_default();

    let target_url = match validate_rtsp_stream_url(&raw_url, false) {
        Ok(u) => u,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };

    let started = Instant::now();
    let empty_excl = HashSet::new();
    let mut active_res = resolve_ffmpeg_details(&empty_excl);

    let probe_with_timeout_fallback = |bin: String, url: String| async move {
        let mut flag = "-stimeout";
        loop {
            match run_ffmpeg_probe_capture(&bin, flag, &url).await {
                Ok(out) => {
                    let err_txt = String::from_utf8_lossy(&out.stderr);
                    if !out.status.success() {
                        if let Some(next_flag) = next_ffmpeg_timeout_flag(flag, &err_txt) {
                            flag = next_flag;
                            continue;
                        }
                    }
                    return Ok(out);
                }
                Err(e) => return Err(e),
            }
        }
    };

    let mut attempt = probe_with_timeout_fallback(active_res.binary.clone(), target_url.clone()).await;
    if let Err(ref msg) = attempt {
        let low = msg.to_ascii_lowercase();
        if low.contains("permission denied") || low.contains("no such file") || low.contains("not found") {
            let mut excl = HashSet::new();
            excl.insert(active_res.binary.clone());
            let fallback_res = resolve_ffmpeg_details(&excl);
            if fallback_res.found_executable && fallback_res.binary != active_res.binary {
                active_res = fallback_res;
                attempt = probe_with_timeout_fallback(active_res.binary.clone(), target_url.clone()).await;
            }
        }
    }

    match attempt {
        Ok(out) if out.status.success() && out.stdout.len() >= 100 => {
            let stderr_txt = String::from_utf8_lossy(&out.stderr);
            let meta = parse_ffmpeg_stream_output(&stderr_txt);
            let latency_ms = started.elapsed().as_millis() as u64;
            let snapshot_data_url =
                format!("data:image/jpeg;base64,{}", BASE64_STD.encode(&out.stdout));

            if let Some(ref c) = cam {
                let _ = state.db.mark_camera_probe_success(
                    c.id,
                    &meta.resolusi,
                    meta.fps,
                    &now_wib_datetime_str(),
                );
            }

            let face_health = call_face_service_get(&state, "/health", 2).await;
            let face_service_online = face_health
                .and_then(|v| v.get("ok").and_then(Value::as_bool))
                .unwrap_or(false);

            Json(json!({
                "ok": true,
                "online": true,
                "camera_id": cam.as_ref().map(|c| c.id),
                "codec": meta.codec,
                "width": meta.width,
                "height": meta.height,
                "resolusi": meta.resolusi,
                "fps": meta.fps,
                "latency_ms": latency_ms,
                "snapshotDataUrl": snapshot_data_url,
                "face_service_online": face_service_online,
            }))
            .into_response()
        }
        other => {
            let raw_msg = match other {
                Ok(out) => {
                    let stderr_txt = String::from_utf8_lossy(&out.stderr);
                    let tail: Vec<&str> = stderr_txt
                        .trim()
                        .lines()
                        .rev()
                        .take(2)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    let joined = tail.join(" ").trim().to_string();
                    if joined.is_empty() {
                        "Stream terhubung namun tidak mengirim frame gambar.".to_string()
                    } else {
                        joined
                    }
                }
                Err(e) => e,
            };
            let diagnosed = diagnose_ffmpeg_error(&raw_msg, &active_res);
            let masked = mask_rtsp_credentials(&diagnosed);
            let safe_msg: String = masked.chars().take(220).collect();

            if let Some(ref c) = cam {
                let _ = state.db.mark_camera_probe_error(c.id, &safe_msg);
            }

            (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "ok": false,
                    "online": false,
                    "error": format!("Koneksi RTSP gagal: {safe_msg}"),
                })),
            )
                .into_response()
        }
    }
}

const PREVIEW_EMPTY_GRACE: Duration = Duration::from_millis(2500);
const PREVIEW_STALL_TIMEOUT: Duration = Duration::from_secs(15);
const PREVIEW_VIEWER_EVICT_AFTER: Duration = Duration::from_secs(15);
const PREVIEW_TICK_INTERVAL: Duration = Duration::from_millis(250);

type PreviewSubscriber = (u64, Instant, mpsc::Sender<Result<Bytes, std::io::Error>>);

struct PreviewHub {
    id: u64,
    key: String,
    target_url: String,
    fps_mode: String,
    max_width: i64,
    removed: AtomicBool,
    cancel_tx: tokio::sync::watch::Sender<bool>,
    latest_frame: StdMutex<Option<Bytes>>,
    subscribers: StdMutex<Vec<PreviewSubscriber>>,
    last_empty_at: StdMutex<Option<Instant>>,
}

impl PreviewHub {
    fn add_subscriber(
        &self,
        viewer_id: u64,
        tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
    ) {
        if let Ok(latest) = self.latest_frame.lock() {
            if let Some(frame) = latest.as_ref() {
                let _ = tx.try_send(Ok(frame.clone()));
            }
        }
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.push((viewer_id, Instant::now(), tx));
        }
        if let Ok(mut empty) = self.last_empty_at.lock() {
            *empty = None;
        }
    }

    fn remove_subscriber(&self, viewer_id: u64) {
        let now_empty = if let Ok(mut subs) = self.subscribers.lock() {
            subs.retain(|(id, _, _)| *id != viewer_id);
            subs.is_empty()
        } else {
            false
        };
        if now_empty {
            if let Ok(mut empty) = self.last_empty_at.lock() {
                if empty.is_none() {
                    *empty = Some(Instant::now());
                }
            }
        }
    }

    fn broadcast_frame_tracked(&self, payload: Bytes) {
        if let Ok(mut latest) = self.latest_frame.lock() {
            *latest = Some(payload.clone());
        }
        let now = Instant::now();
        let became_empty = if let Ok(mut subs) = self.subscribers.lock() {
            let had_any = !subs.is_empty();
            subs.retain_mut(|(_, last_sent, sub_tx)| {
                if sub_tx.is_closed() {
                    return false;
                }
                match sub_tx.try_send(Ok(payload.clone())) {
                    Ok(()) => {
                        *last_sent = now;
                        true
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => false,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        now.duration_since(*last_sent) < PREVIEW_VIEWER_EVICT_AFTER
                    }
                }
            });
            had_any && subs.is_empty()
        } else {
            false
        };
        if became_empty {
            if let Ok(mut empty) = self.last_empty_at.lock() {
                if empty.is_none() {
                    *empty = Some(now);
                }
            }
        }
    }

    fn prune_closed_subscribers(&self) -> bool {
        let now = Instant::now();
        let became_empty = if let Ok(mut subs) = self.subscribers.lock() {
            let had_any = !subs.is_empty();
            subs.retain(|(_, _, sub_tx)| !sub_tx.is_closed());
            had_any && subs.is_empty()
        } else {
            false
        };
        if became_empty {
            if let Ok(mut empty) = self.last_empty_at.lock() {
                if empty.is_none() {
                    *empty = Some(now);
                }
            }
        }
        self.subscribers
            .lock()
            .map(|s| s.is_empty())
            .unwrap_or(true)
    }
}

struct ViewerGuard {
    hub: Arc<PreviewHub>,
    viewer_id: u64,
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.hub.remove_subscriber(self.viewer_id);
    }
}

struct GuardedStream<S> {
    inner: S,
    _guard: ViewerGuard,
}

impl<S: Stream + Unpin> Stream for GuardedStream<S> {
    type Item = S::Item;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.inner).poll_next(cx)
    }
}

static ACTIVE_PREVIEW_HUBS: OnceLock<StdMutex<HashMap<String, Arc<PreviewHub>>>> = OnceLock::new();
static NEXT_PREVIEW_HUB_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_PREVIEW_VIEWER_ID: AtomicU64 = AtomicU64::new(1);

fn active_preview_hubs() -> &'static StdMutex<HashMap<String, Arc<PreviewHub>>> {
    ACTIVE_PREVIEW_HUBS.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn format_mjpeg_frame(frame: &[u8]) -> Bytes {
    let hdr = format!(
        "--ffmpegframe\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
        frame.len()
    );
    let mut payload = Vec::with_capacity(hdr.len() + frame.len() + 2);
    payload.extend_from_slice(hdr.as_bytes());
    payload.extend_from_slice(frame);
    payload.extend_from_slice(b"\r\n");
    Bytes::from(payload)
}

fn should_shutdown_hub_if_empty(hub: &Arc<PreviewHub>) -> bool {
    let Ok(mut map) = active_preview_hubs().lock() else {
        return false;
    };
    let is_empty_past_grace = {
        let subs_empty = hub.subscribers.lock().map(|s| s.is_empty()).unwrap_or(true);
        let empty_elapsed = hub
            .last_empty_at
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|t| t.elapsed() >= PREVIEW_EMPTY_GRACE);
        subs_empty && empty_elapsed
    };
    if is_empty_past_grace {
        hub.removed.store(true, Ordering::SeqCst);
        if map.get(&hub.key).is_some_and(|cur| cur.id == hub.id) {
            map.remove(&hub.key);
        }
        return true;
    }
    false
}

fn remove_hub_from_map(hub: &Arc<PreviewHub>) {
    hub.removed.store(true, Ordering::SeqCst);
    if let Ok(mut map) = active_preview_hubs().lock() {
        if map.get(&hub.key).is_some_and(|cur| cur.id == hub.id) {
            map.remove(&hub.key);
        }
    }
}

fn cancel_previews_for_url(target_url: &str) -> usize {
    let mut stopped = 0usize;
    if let Ok(mut map) = active_preview_hubs().lock() {
        let keys: Vec<String> = map
            .iter()
            .filter(|(_, hub)| hub.target_url == target_url)
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            if let Some(hub) = map.remove(&key) {
                hub.removed.store(true, Ordering::SeqCst);
                let _ = hub.cancel_tx.send(true);
                stopped += 1;
            }
        }
    }
    stopped
}

fn cancel_all_active_previews() -> usize {
    let mut stopped = 0usize;
    if let Ok(mut map) = active_preview_hubs().lock() {
        for (_, hub) in map.drain() {
            hub.removed.store(true, Ordering::SeqCst);
            let _ = hub.cancel_tx.send(true);
            stopped += 1;
        }
    }
    stopped
}

async fn run_preview_hub_worker(
    hub: Arc<PreviewHub>,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
) {
    let mut blocked_bins: HashSet<String> = HashSet::new();
    let mut timeout_flag = "-stimeout".to_string();
    let mut backoff_ms: u64 = 1000;
    let mut tick = tokio::time::interval(PREVIEW_TICK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if *cancel_rx.borrow() || should_shutdown_hub_if_empty(&hub) {
            break;
        }
        hub.prune_closed_subscribers();

        let resolution = resolve_ffmpeg_details(&blocked_bins);
        let args = build_ffmpeg_live_preview_args(
            &hub.target_url,
            &hub.fps_mode,
            &timeout_flag,
            hub.max_width,
        );
        let mut cmd = Command::new(&resolution.binary);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let Ok(mut child) = cmd.spawn() else {
            blocked_bins.insert(resolution.binary);
            if blocked_bins.len() >= 4 {
                blocked_bins.clear();
            }
            let wait_until = Instant::now() + Duration::from_millis(backoff_ms);
            while Instant::now() < wait_until {
                tokio::select! {
                    _ = async { drop(cancel_rx.wait_for(|v| *v).await); } => {
                        remove_hub_from_map(&hub);
                        return;
                    }
                    _ = tick.tick() => {
                        hub.prune_closed_subscribers();
                        if should_shutdown_hub_if_empty(&hub) {
                            return;
                        }
                    }
                }
            }
            backoff_ms = (backoff_ms * 2).min(5000);
            continue;
        };

        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            let _ = child.wait().await;
            break;
        };
        let stderr_opt = child.stderr.take();
        let stderr_handle = tokio::spawn(async move {
            let mut acc = String::new();
            if let Some(mut se) = stderr_opt {
                let mut buf = [0u8; 2048];
                while let Ok(n) = se.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    acc.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if acc.len() > 2000 {
                        let start = acc.len() - 1000;
                        acc = acc[start..].to_string();
                    }
                }
            }
            acc
        });

        let mut jpeg_buf: Vec<u8> = Vec::new();
        let mut read_buf = [0u8; 32 * 1024];
        let mut got_any_frame = false;
        let mut last_data_at = Instant::now();
        let mut stop_hub = false;

        loop {
            tokio::select! {
                _ = async { drop(cancel_rx.wait_for(|v| *v).await); } => {
                    stop_hub = true;
                    break;
                }
                _ = tick.tick() => {
                    hub.prune_closed_subscribers();
                    if should_shutdown_hub_if_empty(&hub) {
                        stop_hub = true;
                        break;
                    }
                    if last_data_at.elapsed() >= PREVIEW_STALL_TIMEOUT {
                        break;
                    }
                }
                read_res = stdout.read(&mut read_buf) => {
                    match read_res {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            last_data_at = Instant::now();
                            let frames = extract_jpeg_frames_from_chunk(&mut jpeg_buf, &read_buf[..n]);
                            for frame in frames {
                                got_any_frame = true;
                                backoff_ms = 1000;
                                hub.broadcast_frame_tracked(format_mjpeg_frame(&frame));
                            }
                        }
                    }
                }
            }
        }

        let _ = child.kill().await;
        let _ = child.wait().await;
        let stderr_tail = if stop_hub {
            stderr_handle.abort();
            String::new()
        } else {
            stderr_handle.await.unwrap_or_default()
        };

        if stop_hub || *cancel_rx.borrow() {
            break;
        }
        if !got_any_frame {
            if let Some(next_flag) = next_ffmpeg_timeout_flag(&timeout_flag, &stderr_tail) {
                timeout_flag = next_flag.to_string();
                continue;
            }
        }

        // Sambung ulang otomatis selama masih ada browser/TV yang menonton
        let wait_until = Instant::now() + Duration::from_millis(backoff_ms);
        while Instant::now() < wait_until {
            tokio::select! {
                _ = async { drop(cancel_rx.wait_for(|v| *v).await); } => {
                    remove_hub_from_map(&hub);
                    return;
                }
                _ = tick.tick() => {
                    hub.prune_closed_subscribers();
                    if should_shutdown_hub_if_empty(&hub) {
                        return;
                    }
                }
            }
        }
        backoff_ms = (backoff_ms * 2).min(5000);
    }

    remove_hub_from_map(&hub);
}

async fn preview_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK", "DISPLAY"])) {
        return resp;
    }
    let body: Value = serde_json::from_slice(&raw_body).unwrap_or_else(|_| json!({}));
    let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);
    let scope = body.get("scope").and_then(Value::as_str).unwrap_or("");
    let stopped = if force {
        cancel_all_active_previews()
    } else if scope == "calibration" {
        // Biarkan ViewerGuard menutup stream kalibrasi tanpa memutus Live Display TV aktif
        0
    } else if let Some(cid) = body.get("camera_id").and_then(Value::as_i64).filter(|&v| v > 0) {
        if let Ok(Some(cam)) = state.db.get_camera_by_id(cid) {
            cancel_previews_for_url(&cam.rtsp_url)
        } else {
            0
        }
    } else {
        0
    };
    Json(json!({ "ok": true, "stopped": stopped })).into_response()
}

async fn preview_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<PreviewStreamQuery>,
) -> Response {
    let auth_user = match require_auth(&state, &headers, Some(&["ADMIN", "BK", "DISPLAY"])) {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let cam_id = q
        .camera_id
        .as_deref()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&id| id > 0);
    let cam = cam_id.and_then(|cid| state.db.get_camera_by_id(cid).ok().flatten());
    let cam_cap_w = cam
        .as_ref()
        .and_then(|c| c.capture_max_width)
        .map(|v| normalize_capture_max_width(v as f64));
    let raw_url = if auth_user.role == "DISPLAY" {
        cam.map(|c| c.rtsp_url).unwrap_or_default()
    } else {
        q.rtsp_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| cam.map(|c| c.rtsp_url))
            .unwrap_or_default()
    };

    let target_url = match validate_rtsp_stream_url(&raw_url, false) {
        Ok(u) => u,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, msg),
    };

    let fps_mode = if q.fps_mode.as_deref().map(str::trim) == Some("native") {
        "native".to_string()
    } else {
        "5".to_string()
    };

    let settings = state
        .db
        .get_recognition_settings()
        .unwrap_or_else(|_| json!({}));
    let default_cap_w = settings["capture_max_width"]
        .as_f64()
        .map(normalize_capture_max_width)
        .unwrap_or(0);
    let max_width = q
        .max_width
        .as_deref()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map(normalize_capture_max_width)
        .or(cam_cap_w)
        .unwrap_or(default_cap_w);

    let hub_key = format!("{target_url}\0{fps_mode}\0{max_width}");
    let viewer_id = NEXT_PREVIEW_VIEWER_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(2);

    let (hub, spawn_cancel_rx) = {
        let mut map = match active_preview_hubs().lock() {
            Ok(g) => g,
            Err(_) => {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Gagal mengakses hub stream CCTV.",
                )
            }
        };
        let existing_live = map
            .get(&hub_key)
            .filter(|h| !h.removed.load(Ordering::SeqCst))
            .cloned();
        if let Some(existing) = existing_live {
            existing.add_subscriber(viewer_id, tx);
            (existing, None)
        } else {
            let hub_id = NEXT_PREVIEW_HUB_ID.fetch_add(1, Ordering::Relaxed);
            let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
            let created = Arc::new(PreviewHub {
                id: hub_id,
                key: hub_key.clone(),
                target_url,
                fps_mode,
                max_width,
                removed: AtomicBool::new(false),
                cancel_tx,
                latest_frame: StdMutex::new(None),
                subscribers: StdMutex::new(Vec::new()),
                last_empty_at: StdMutex::new(None),
            });
            created.add_subscriber(viewer_id, tx);
            map.insert(hub_key, Arc::clone(&created));
            (created, Some(cancel_rx))
        }
    };

    if let Some(cancel_rx) = spawn_cancel_rx {
        tokio::spawn(run_preview_hub_worker(Arc::clone(&hub), cancel_rx));
    }

    let guarded_stream = GuardedStream {
        inner: ReceiverStream::new(rx),
        _guard: ViewerGuard { hub, viewer_id },
    };

    let mut resp = Response::new(Body::from_stream(guarded_stream));
    *resp.status_mut() = StatusCode::OK;
    let hdrs = resp.headers_mut();
    hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("multipart/x-mixed-replace; boundary=ffmpegframe"),
    );
    hdrs.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate, proxy-revalidate"),
    );
    hdrs.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    hdrs.insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

// =========================================================================
// FACE ENROLLMENT & COMPARISON
// =========================================================================

async fn enroll_student(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    let auth_user = match require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let Ok(Some(nisn)) = state.db.get_student_nisn(id) else {
        return json_error(StatusCode::NOT_FOUND, "Siswa tidak ditemukan.");
    };

    let photo_data_url = val_opt_nonempty_str(body.get("photoDataUrl"));
    let settings = state
        .db
        .get_recognition_settings()
        .unwrap_or_else(|_| json!({}));

    let (q_score, emb): (f64, Vec<f32>) = if let Some(ref photo) = photo_data_url {
        match call_face_service_post(&state, "/enroll", json!({ "photoDataUrl": photo }), 8).await {
            FaceServiceResult::Unreachable => {
                return json_error(StatusCode::SERVICE_UNAVAILABLE, FACE_OFFLINE_MSG);
            }
            FaceServiceResult::HttpError(st, msg) => return json_error(st, msg),
            FaceServiceResult::Ok(data) => {
                let q = data["quality_score"].as_f64().unwrap_or(0.0);
                let vec: Vec<f32> = data["embedding"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_f64)
                            .map(|f| f as f32)
                            .collect()
                    })
                    .unwrap_or_default();
                if vec.is_empty() {
                    return json_error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "Embedding wajah dari Face AI Service kosong.",
                    );
                }
                (q, vec)
            }
        }
    } else {
        let confidence = val_f64(body.get("confidence")).unwrap_or(0.93);
        let face_size_px = val_f64(body.get("faceSizePx")).unwrap_or(210.0);
        let thresh_conf = settings["threshold_confidence"].as_f64().unwrap_or(0.58);
        if confidence < thresh_conf {
            let now_str = now_wib_datetime_str();
            let _ = state.db.insert_face_rejection_logs(
                &[FaceRejectionLogInput {
                    created_at: Some(now_str.clone()),
                    camera_id: 0,
                    camera_name: Some("Upload / Foto Statis".to_string()),
                    stage: "DETECTION".to_string(),
                    pass_mode: "STATIC_IMAGE".to_string(),
                    reason_code: "low_confidence".to_string(),
                    reason_label: "Confidence Deteksi Terlalu Rendah".to_string(),
                    measured_value: confidence,
                    threshold_value: thresh_conf,
                    operator: "<".to_string(),
                    unit: "score".to_string(),
                    metrics: json!({
                        "student_id": id,
                        "confidence": (confidence * 1000.0).round() / 1000.0,
                        "face_h_px": face_size_px,
                    }),
                    detail_text: format!(
                        "Enrollment siswa #{id} ditolak: confidence {confidence:.3} < threshold {thresh_conf:.3}."
                    ),
                }],
                &now_str,
            );
            return json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("Confidence {confidence} < threshold {thresh_conf}. Wajah diabaikan."),
            );
        }
        let q = compute_quality_score(
            confidence,
            face_size_px,
            0.88,
            0.91,
            settings["weight_confidence"].as_f64().unwrap_or(0.35),
            settings["weight_size"].as_f64().unwrap_or(0.25),
            settings["weight_sharpness"].as_f64().unwrap_or(0.20),
            settings["weight_frontal"].as_f64().unwrap_or(0.20),
        );
        let vec = deterministic_vec_from_seed(&format!("{nisn}:{}", now_epoch_ms()));
        (q, vec)
    };

    let compact_photo = persist_compact_photo_data_url(
        &state.config.data_dir,
        photo_data_url.as_deref(),
        &format!("stu_{id}_profile"),
        640,
        92,
    );

    match state.db.save_enrolled_student_face(
        &state.config.data_dir,
        id,
        &emb,
        q_score,
        compact_photo.as_deref(),
        auth_user.id,
        &now_wib_datetime_str(),
        true,
    ) {
        Ok(student) => {
            spawn_face_camera_reload(&state);
            Json(json!({
                "ok": true,
                "quality_score": q_score,
                "student": student,
            }))
            .into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn enroll_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let auth_user = match require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    let entries = body
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let settings = state
        .db
        .get_recognition_settings()
        .unwrap_or_else(|_| json!({}));
    let now_str = now_wib_datetime_str();
    let mut success = 0usize;
    let mut failed: Vec<Value> = Vec::new();

    for item in &entries {
        let filename = val_str(item.get("filename"));
        let base_name = Path::new(&filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let stem = base_name.split('_').next().unwrap_or("").trim().to_string();

        let student_id = state
            .db
            .find_student_id_by_nis_or_nisn(&stem)
            .ok()
            .flatten();
        let Some(sid) = student_id else {
            failed.push(json!({
                "file": filename,
                "error": format!("NISN/NIS {stem} tidak ditemukan di database.")
            }));
            continue;
        };
        let nisn = state
            .db
            .get_student_nisn(sid)
            .ok()
            .flatten()
            .unwrap_or_else(|| stem.clone());

        let photo_data_url = val_opt_nonempty_str(item.get("photoDataUrl"));
        let (q_score, emb): (f64, Vec<f32>) = if let Some(ref photo) = photo_data_url {
            match call_face_service_post(&state, "/enroll", json!({ "photoDataUrl": photo }), 8)
                .await
            {
                FaceServiceResult::Unreachable => {
                    failed.push(json!({ "file": filename, "error": FACE_OFFLINE_MSG }));
                    continue;
                }
                FaceServiceResult::HttpError(_, msg) => {
                    failed.push(json!({ "file": filename, "error": msg }));
                    continue;
                }
                FaceServiceResult::Ok(data) => {
                    let q = data["quality_score"].as_f64().unwrap_or(0.0);
                    let vec: Vec<f32> = data["embedding"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_f64)
                                .map(|f| f as f32)
                                .collect()
                        })
                        .unwrap_or_default();
                    (q, vec)
                }
            }
        } else {
            let q = compute_quality_score(
                0.91,
                195.0,
                0.86,
                0.89,
                settings["weight_confidence"].as_f64().unwrap_or(0.35),
                settings["weight_size"].as_f64().unwrap_or(0.25),
                settings["weight_sharpness"].as_f64().unwrap_or(0.20),
                settings["weight_frontal"].as_f64().unwrap_or(0.20),
            );
            let vec = deterministic_vec_from_seed(&format!("{nisn}:{filename}"));
            (q, vec)
        };

        let compact_photo = persist_compact_photo_data_url(
            &state.config.data_dir,
            photo_data_url.as_deref(),
            &format!("stu_{sid}_profile"),
            640,
            92,
        );

        match state.db.save_enrolled_student_face(
            &state.config.data_dir,
            sid,
            &emb,
            q_score,
            compact_photo.as_deref(),
            auth_user.id,
            &now_str,
            false,
        ) {
            Ok(_) => success += 1,
            Err(e) => {
                let msg = match e {
                    DbOpError::BadRequest(m)
                    | DbOpError::NotFound(m)
                    | DbOpError::Conflict(m) => m,
                    DbOpError::Internal(err) => err.to_string(),
                };
                failed.push(json!({ "file": filename, "error": msg }));
            }
        }
    }

    spawn_face_camera_reload(&state);
    Json(json!({
        "processed": entries.len(),
        "success": success,
        "failed": failed,
    }))
    .into_response()
}

async fn compare_face(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, None) {
        return resp;
    }
    let name1 = val_str(body.get("name1"));
    let name2 = val_str(body.get("name2"));
    if name1.is_empty() || name2.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Kedua foto wajib diunggah.");
    }

    let photo1 = val_opt_nonempty_str(body.get("photo1DataUrl"));
    let photo2 = val_opt_nonempty_str(body.get("photo2DataUrl"));
    if let (Some(p1), Some(p2)) = (photo1, photo2) {
        match call_face_service_post(
            &state,
            "/compare",
            json!({ "photo1DataUrl": p1, "photo2DataUrl": p2 }),
            8,
        )
        .await
        {
            FaceServiceResult::Unreachable => {
                return json_error(StatusCode::SERVICE_UNAVAILABLE, FACE_OFFLINE_MSG);
            }
            FaceServiceResult::HttpError(st, msg) => return json_error(st, msg),
            FaceServiceResult::Ok(data) => return Json(data).into_response(),
        }
    }

    let size1 = val_f64(body.get("size1")).unwrap_or(1000.0);
    let size2 = val_f64(body.get("size2")).unwrap_or(1000.0);
    let stem1 = Path::new(&name1)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem2 = Path::new(&name2)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let v1 = deterministic_vec_from_seed(&format!("{stem1}:{}", (size1 / 100.0).floor() as i64));
    let v2 = if stem1 == stem2 {
        v1.clone()
    } else {
        deterministic_vec_from_seed(&format!("{stem2}:{}", (size2 / 100.0).floor() as i64))
    };

    let similarity = cosine_similarity(&v1, &v2);
    let settings = state
        .db
        .get_recognition_settings()
        .unwrap_or_else(|_| json!({}));
    let threshold = settings["threshold_recognition"].as_f64().unwrap_or(0.60);
    let matched = similarity >= threshold;
    if !matched {
        let now_str = now_wib_datetime_str();
        let _ = state.db.insert_face_rejection_logs(
            &[FaceRejectionLogInput {
                created_at: Some(now_str.clone()),
                camera_id: 0,
                camera_name: Some("Upload / Foto Statis".to_string()),
                stage: "MATCHING".to_string(),
                pass_mode: "STATIC_IMAGE".to_string(),
                reason_code: "compare_below_threshold".to_string(),
                reason_label: "Perbandingan Dua Foto Tidak Cocok".to_string(),
                measured_value: similarity,
                threshold_value: threshold,
                operator: "<".to_string(),
                unit: "cos".to_string(),
                metrics: json!({
                    "top1_sim": (similarity * 1000.0).round() / 1000.0,
                    "rec_thresh": (threshold * 1000.0).round() / 1000.0,
                }),
                detail_text: format!(
                    "Compare {name1} vs {name2}: cosine {similarity:.3} < threshold {threshold:.3}."
                ),
            }],
            &now_str,
        );
    }

    Json(json!({
        "similarity": similarity,
        "threshold": threshold,
        "match": matched,
        "status": if matched { "COCOK (IDENTITAS SAMA)" } else { "TIDAK COCOK (BERBEDA)" },
    }))
    .into_response()
}

// =========================================================================
// INTERNAL SERVICE HOOKS
// =========================================================================

async fn internal_cameras(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    if let Err(resp) = require_internal_access(&state, &headers, connect_info.as_ref().map(|e| &e.0))
    {
        return resp;
    }
    match state.db.list_cameras() {
        Ok(cameras) => Json(json!({ "cameras": cameras })).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal memuat kamera: {e}"),
        ),
    }
}

async fn internal_gallery(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    if let Err(resp) = require_internal_access(&state, &headers, connect_info.as_ref().map(|e| &e.0))
    {
        return resp;
    }
    match state.db.get_internal_gallery() {
        Ok((students, settings)) => Json(json!({
            "students": students,
            "settings": settings,
        }))
        .into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal memuat galeri internal: {e}"),
        ),
    }
}

async fn internal_camera_heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_internal_access(&state, &headers, connect_info.as_ref().map(|e| &e.0))
    {
        return resp;
    }

    let online = val_bool(body.get("online")).unwrap_or(false);
    let err_opt = val_opt_nonempty_str(body.get("error"));
    let now_str = now_wib_datetime_str();
    let now_ms = now_epoch_ms();
    let rt = state.face_runtime.clone();

    let _ = state.db.apply_camera_heartbeat(
        id,
        online,
        err_opt.as_deref(),
        &now_str,
        |status_changed| rt.should_persist_heartbeat(id, status_changed, now_ms),
    );

    let opt_str_patch = |key: &str| -> Option<Option<String>> {
        body.as_object()
            .and_then(|o| o.get(key))
            .map(|v| v.as_str().map(str::to_string))
    };

    state.face_runtime.set_detector_info(
        val_opt_nonempty_str(body.get("detector_name")),
        val_opt_nonempty_str(body.get("detector_runtime")),
    );

    state.face_runtime.update_camera_telemetry(
        id,
        CameraTelemetryPatch {
            connected: online,
            last_error: err_opt.clone(),
            fps: val_f64(body.get("fps")),
            target_fps: val_f64(body.get("target_fps")),
            frames_decoded: val_i64(body.get("frames_decoded")),
            raw_faces_seen: val_i64(body.get("raw_faces_seen")),
            dropped_filter: val_i64(body.get("dropped_filter")),
            faces_detected_total: val_i64(body.get("faces_detected_total")),
            matched_dispatched: val_i64(body.get("matched_dispatched")),
            anonymous_dispatched: val_i64(body.get("anonymous_dispatched")),
            watchdog_restarts: val_i64(body.get("watchdog_restarts")),
            last_frame_at: opt_str_patch("last_frame_at"),
            last_face_at: opt_str_patch("last_face_at"),
            last_detect_at: opt_str_patch("last_detect_at"),
        },
    );

    state.broadcast_ws(json!({
        "event": "camera_heartbeat",
        "camera_id": id,
        "online": online,
        "error": err_opt,
    }));

    Json(json!({ "ok": true })).into_response()
}

async fn internal_detection_stats(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_internal_access(&state, &headers, connect_info.as_ref().map(|e| &e.0))
    {
        return resp;
    }

    let Some(cam_id) = val_i64(body.get("camera_id")).filter(|&id| id > 0) else {
        return json_error(StatusCode::BAD_REQUEST, "camera_id tidak valid.");
    };
    let now_str = now_wib_datetime_str();
    let window_start = val_opt_nonempty_str(body.get("window_start")).unwrap_or_else(|| now_str.clone());
    let window_end = val_opt_nonempty_str(body.get("window_end")).unwrap_or(now_str);

    if let Err(e) = state.db.record_detection_stats_window(
        cam_id,
        &window_start,
        &window_end,
        val_i64(body.get("total_raw")).unwrap_or(0),
        val_i64(body.get("dropped_confidence")).unwrap_or(0),
        val_i64(body.get("dropped_landmark")).unwrap_or(0),
        val_i64(body.get("dropped_size")).unwrap_or(0),
        val_i64(body.get("dropped_blur")).unwrap_or(0),
        val_i64(body.get("dropped_pose")).unwrap_or(0),
        val_i64(body.get("passed_embedding")).unwrap_or(0),
    ) {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal menyimpan statistik deteksi: {e}"),
        );
    }

    Json(json!({ "ok": true })).into_response()
}

async fn internal_face_event(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_internal_access(&state, &headers, connect_info.as_ref().map(|e| &e.0))
    {
        return resp;
    }

    let Some(camera_id) = val_i64(body.get("camera_id")).filter(|&id| id > 0) else {
        return json_error(StatusCode::BAD_REQUEST, "camera_id tidak valid.");
    };
    let student_id = val_i64(body.get("student_id")).filter(|&id| id > 0);
    let similarity = val_f64(body.get("similarity")).unwrap_or(0.0);
    let confidence = val_f64(body.get("confidence")).unwrap_or(0.9);
    let quality_score = val_f64(body.get("quality_score")).unwrap_or(0.7);
    let snapshot_rel_path = val_opt_nonempty_str(body.get("snapshot_rel_path"));
    let bbox_val = body.get("bbox").and_then(Value::as_array).and_then(|arr| {
        if arr.len() == 4 {
            let nums: Vec<f64> = arr.iter().filter_map(Value::as_f64).collect();
            if nums.len() == 4 {
                Some(json!(nums))
            } else {
                None
            }
        } else {
            None
        }
    });
    let track_id = val_i64(body.get("track_id"));
    let embedding = body.get("embedding").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_f64)
            .map(|f| f as f32)
            .collect::<Vec<f32>>()
    });

    let input = FaceEventInput {
        camera_id,
        student_id,
        similarity,
        confidence,
        quality_score,
        embedding,
        snapshot_rel_path,
    };

    match state.db.process_internal_face_event_with_ws(
        &state.config.data_dir,
        input,
        &JakartaNowParts::now(),
    ) {
        Ok(outcome) => {
            let is_new_attendance = outcome
                .http_body
                .get("deduplicated")
                .and_then(Value::as_bool)
                == Some(false);
            for mut ev in outcome.ws_events {
                if ev.get("event").and_then(Value::as_str) == Some("face_detected") {
                    if let Some(obj) = ev.as_object_mut() {
                        if let Some(ref b) = bbox_val {
                            obj.insert("bbox".to_string(), b.clone());
                        }
                        if let Some(tid) = track_id {
                            obj.insert("track_id".to_string(), json!(tid));
                        }
                    }
                }
                state.broadcast_ws(ev);
            }
            if let Some(pm) = outcome.panggil_meta {
                if is_new_attendance {
                    crate::routes::integrations::spawn_sas_attendance_webhook(
                        &state,
                        json!({
                            "student_id": pm.student_id,
                            "nisn": pm.nisn,
                            "nama": pm.nama,
                            "kelas": pm.kelas,
                            "gate_id": pm.gate_id,
                            "camera_id": pm.camera_id,
                            "tipe": pm.tipe,
                            "status": pm.status,
                            "similarity": pm.similarity,
                            "timestamp": pm.timestamp,
                        }),
                    );
                }
                if state.panggil_cooldown.should_emit_student_recognized(
                    pm.student_id,
                    pm.camera_id,
                    false,
                    now_epoch_ms(),
                ) {
                    state.broadcast_ws(json!({
                        "event": "student_recognized",
                        "camera_id": pm.camera_id,
                        "gate_id": pm.gate_id,
                        "track_id": track_id,
                        "student_id": pm.student_id,
                        "nama": pm.nama,
                        "nickname": pm.nickname,
                        "nisn": pm.nisn,
                        "kelas": pm.kelas,
                        "tipe": pm.tipe,
                        "status": pm.status,
                        "confidence": pm.confidence,
                        "similarity": pm.similarity,
                        "foto_ref": pm.foto_ref,
                        "snapshot_path": pm.snapshot_path,
                        "bbox": bbox_val,
                        "timestamp": pm.timestamp,
                    }));
                }
            }
            Json(outcome.http_body).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn internal_face_rejection_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_internal_access(&state, &headers, connect_info.as_ref().map(|e| &e.0))
    {
        return resp;
    }

    let entries: Vec<FaceRejectionLogInput> = if let Some(arr) = body.get("logs") {
        serde_json::from_value(arr.clone()).unwrap_or_default()
    } else if body.is_array() {
        serde_json::from_value(body).unwrap_or_default()
    } else {
        serde_json::from_value::<FaceRejectionLogInput>(body)
            .map(|item| vec![item])
            .unwrap_or_default()
    };

    if entries.is_empty() {
        return Json(json!({
            "ok": true,
            "inserted": 0,
            "cap": FACE_REJECTION_LOG_CAP,
        }))
        .into_response();
    }

    let now_str = now_wib_datetime_str();
    match state.db.insert_face_rejection_logs(&entries, &now_str) {
        Ok(inserted) => Json(json!({
            "ok": true,
            "inserted": inserted,
            "cap": FACE_REJECTION_LOG_CAP,
        }))
        .into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn get_face_rejection_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FaceRejectionLogsQuery>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let limit = query.limit.unwrap_or(FACE_REJECTION_LOG_CAP);
    match state.db.query_face_rejection_logs(
        query.stage.as_deref(),
        query.reason_code.as_deref(),
        query.camera_id,
        query.q.as_deref(),
        limit,
    ) {
        Ok(payload) => Json(payload).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn delete_face_rejection_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.clear_face_rejection_logs() {
        Ok(deleted) => Json(json!({
            "ok": true,
            "deleted": deleted,
        }))
        .into_response(),
        Err(e) => map_db_err(e),
    }
}

// =========================================================================
// WORKER STATUS & DEBUG SNAPSHOTS
// =========================================================================

async fn worker_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, None) {
        return resp;
    }
    let mut runtime = state.face_runtime.snapshot();
    if !runtime.python_active || runtime.detector_runtime.is_none() {
        if let Some(py_health) = call_face_service_get(&state, "/health", 2).await {
            if py_health.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                state.face_runtime.set_python_online(true, true);
                let det_name = py_health
                    .get("detector")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let det_runtime = py_health
                    .get("detector_runtime")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                state.face_runtime.set_detector_info(det_name, det_runtime);
                let web_url = py_health
                    .get("web_backend_url")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let err_str = py_health
                    .get("backend_error")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                state.face_runtime.set_diagnostics(web_url, err_str, Some(true));
                runtime = state.face_runtime.snapshot();
            }
        }
    }
    match state.db.get_worker_status_json(
        &state.config.data_dir,
        &state.config.sqlite_file,
        &runtime,
        &now_wib_datetime_str(),
        true,
    ) {
        Ok(val) => Json(val).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal memuat status worker: {e}"),
        ),
    }
}

async fn debug_detection_list(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let settings = state
        .db
        .get_recognition_settings()
        .unwrap_or_else(|_| json!({}));
    let files = list_debug_detection_files(&state.config.data_dir);
    Json(json!({
        "debug_detection": settings["debug_detection"].as_bool().unwrap_or(false),
        "files": files,
    }))
    .into_response()
}

async fn debug_detection_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(filename): AxumPath<String>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let Some(path) = get_debug_detection_file_path(&state.config.data_dir, &filename) else {
        return json_error(StatusCode::NOT_FOUND, "Snapshot debug tidak ditemukan.");
    };
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return json_error(StatusCode::NOT_FOUND, "Snapshot debug tidak ditemukan.");
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static("image/png"))],
        bytes,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tempfile::TempDir;
    use tower::ServiceExt;

    use crate::{config::AppConfig, db::DbPool, routes::build_router};

    fn test_app() -> (TempDir, AppConfig, DbPool, Router) {
        let tmp = TempDir::new().unwrap();
        let cfg = AppConfig::for_tests(tmp.path());
        let db = DbPool::open(&cfg.sqlite_file).unwrap();
        let state = AppState::new(cfg.clone(), db.clone());
        let router = build_router(state);
        (tmp, cfg, db, router)
    }

    async fn read_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, val)
    }

    async fn setup_admin_and_roles(app: &Router) -> (String, String, String) {
        let (_, b) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/setup/initialize")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "school_name": "SMK Uji Mod4",
                                "admin_name": "Admin Mod4",
                                "admin_email": "admin@mod4.sch.id",
                                "admin_password": "Admin@Mod42026!",
                                "create_bk": true,
                                "bk_name": "Guru BK Mod4",
                                "bk_email": "bk@mod4.sch.id",
                                "bk_password": "Bk@Mod42026!"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let admin_tok = b["token"].as_str().unwrap().to_string();

        let (_, bk_login) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "email": "bk@mod4.sch.id", "password": "Bk@Mod42026!" })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let bk_tok = bk_login["token"].as_str().unwrap().to_string();

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/users")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "name": "Guru Mod4",
                                "email": "guru@mod4.sch.id",
                                "role": "GURU",
                                "password": "Guru@Mod42026!"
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

        let (_, guru_login) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "email": "guru@mod4.sch.id", "password": "Guru@Mod42026!" })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let guru_tok = guru_login["token"].as_str().unwrap().to_string();

        (admin_tok, bk_tok, guru_tok)
    }

    #[tokio::test]
    async fn test_module4_gates_cameras_enroll_compare_internal_events_and_worker() {
        let (_tmp, cfg, db, app) = test_app();
        let (admin_tok, bk_tok, guru_tok) = setup_admin_and_roles(&app).await;

        // 1. RBAC & CRUD Gerbang + Kamera + Validasi RTSP
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/gates")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "nama_gerbang": "Gerbang Timur" }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, gate_body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/gates")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "nama_gerbang": "Gerbang Selatan", "lokasi": "Parkiran", "tipe": "MASUK" })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let gate_id = gate_body["gate"]["id"].as_i64().unwrap();

        // URL RTSP berbahaya harus ditolak 400
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/cameras")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "nama_kamera": "Cam Evil",
                                "gate_id": gate_id,
                                "rtsp_url": "-i evil"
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

        // Create kamera valid (dummy://cam_mod4)
        let (st, cam_body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/cameras")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "nama_kamera": "Cam Selatan 1",
                                "gate_id": gate_id,
                                "rtsp_url": "dummy://cam_mod4",
                                "resolusi": "1280 x 720",
                                "fps": 10,
                                "min_face_size": 240,
                                "max_face_size": 900,
                                "capture_max_width": 1280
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
        let cam_id = cam_body["camera"]["id"].as_i64().unwrap();
        assert_eq!(cam_body["camera"]["resolusi"], "1280x720");
        assert_eq!(cam_body["camera"]["status"], "OFFLINE");

        // Probe dummy:// harus ditolak 400
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/cameras/probe")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "camera_id": cam_id }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Update kamera ke rtsp:// valid
        let (st, upd_cam) = read_json(
            app.clone()
                .oneshot(
                    Request::put(format!("/api/cameras/{cam_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "rtsp_url": "rtsp://admin:pass@192.168.1.99:554/stream1",
                                "min_face_size": null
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
        assert_eq!(upd_cam["camera"]["status"], "ONLINE");
        assert!(upd_cam["camera"]["min_face_size"].is_null());

        // 2. Buat jurusan/kelas/siswa -> test enroll + enroll-batch + compare-face
        let jur = db.create_jurusan("M4AI", "Rekayasa AI Modul 4").unwrap();
        let kls = db.create_kelas(jur.id, "X", "X M4AI 1", "PAGI").unwrap();
        let stu = db
            .create_student(
                "202699",
                "0099123456",
                "Andi Pratama",
                "Andi",
                kls.id,
                "2009-04-12",
                "AKTIF",
                "6281234567890",
            )
            .unwrap();

        // Enroll confidence rendah -> 422
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/students/{}/enroll", stu.id))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "confidence": 0.40 }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

        // Enroll metadata deterministik -> 200
        let (st, enr_body) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/students/{}/enroll", stu.id))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "confidence": 0.94, "faceSizePx": 220 }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(enr_body["ok"], true);
        assert!(enr_body["quality_score"].as_f64().unwrap() > 0.8);

        // Enroll batch
        let (st, batch_body) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/students/enroll-batch")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "entries": [
                                    { "filename": "0099123456_depan.jpg" },
                                    { "filename": "9999999999_unknown.jpg" }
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
        assert_eq!(batch_body["processed"], 2);
        assert_eq!(batch_body["success"], 1);
        assert_eq!(batch_body["failed"].as_array().unwrap().len(), 1);

        // Compare face (GURU boleh akses karena require_auth())
        let (st, cmp_same) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/compare-face")
                        .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "name1": "andi.jpg",
                                "size1": 2400,
                                "name2": "andi.png",
                                "size2": 2450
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
        assert_eq!(cmp_same["match"], true);

        // 3. Internal hooks: tanpa token harus 403, dengan token harus 200
        let (st, _) = read_json(
            app.clone()
                .oneshot(Request::get("/api/internal/cameras").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let tok = cfg.internal_token.clone();
        let (st, int_cams) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/internal/cameras")
                        .header("x-internal-token", &tok)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(!int_cams["cameras"].as_array().unwrap().is_empty());

        let (st, gal_body) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/internal/gallery")
                        .header("x-internal-token", &tok)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(gal_body["students"].as_array().unwrap().len(), 1);

        // Heartbeat + detection stats -> reflected di /api/worker/status
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/internal/cameras/{cam_id}/heartbeat"))
                        .header("x-internal-token", &tok)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "online": true,
                                "fps": 5.0,
                                "frames_decoded": 250,
                                "faces_detected_total": 12,
                                "matched_dispatched": 10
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

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/internal/detection-stats")
                        .header("x-internal-token", &tok)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam_id,
                                "total_raw": 100,
                                "dropped_confidence": 30,
                                "dropped_blur": 50,
                                "passed_embedding": 20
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

        let (st, worker_body) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/worker/status")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(worker_body["indexed_students"], 1);
        assert_eq!(worker_body["detection_stats"][0]["bad_quality_alert"], true);
        assert!(worker_body["storage_breakdown"]["sqlite_bytes"].as_u64().unwrap() > 0);

        // 4. Internal face-event: siswa dikenali -> catat attendance_logs; anonim -> buat cluster
        let (st, ev_stu) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/internal/face-event")
                        .header("x-internal-token", &tok)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam_id,
                                "student_id": stu.id,
                                "similarity": 0.89,
                                "confidence": 0.96,
                                "quality_score": 0.92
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
        assert_eq!(ev_stu["ok"], true);
        assert_eq!(ev_stu["deduplicated"], false);

        let (st, ev_anon) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/internal/face-event")
                        .header("x-internal-token", &tok)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam_id,
                                "student_id": null,
                                "confidence": 0.95,
                                "quality_score": 0.90,
                                "embedding": [0.9, 0.1, 0.2, 0.3]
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
        assert_eq!(ev_anon["anonymous"], true);
        assert!(ev_anon["cluster_id"].as_i64().unwrap() > 0);

        // 5. Debug detection listing & path traversal guard
        let (st, dbg_list) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/debug/detection")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(dbg_list["files"].is_array());

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/debug/detection/..%2Fabsensi.sqlite")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // 6. Delete camera & gate cascade cleanup
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::delete(format!("/api/cameras/{cam_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, _) = read_json(
            app.oneshot(
                Request::delete(format!("/api/gates/{gate_id}"))
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    #[test]
    fn test_ffmpeg_timeout_option_cascade_handles_bookworm_stimeout_error() {
        let bookworm_err = "Unrecognized option 'stimeout'.\nError splitting the argument list: Option not found\n";
        assert!(is_ffmpeg_unsupported_timeout_option(bookworm_err));
        assert_eq!(next_ffmpeg_timeout_flag("-stimeout", bookworm_err), Some("-timeout"));
        assert_eq!(
            next_ffmpeg_timeout_flag("-timeout", "Unrecognized option 'timeout'.\nError splitting the argument list: Option not found"),
            Some("-rw_timeout")
        );
        assert_eq!(next_ffmpeg_timeout_flag("-rw_timeout", bookworm_err), None);
        assert_eq!(
            next_ffmpeg_timeout_flag("-stimeout", "Connection refused"),
            None
        );
    }
}
