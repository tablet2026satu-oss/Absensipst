use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::State,
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::Utc;
use chrono_tz::Asia::Jakarta;
use image::{imageops::FilterType, DynamicImage, RgbImage};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};

mod align;
mod arcface;
mod blazeface;
mod landmarker;
mod pipeline;
mod quality;
mod rtsp;
mod tracker;

use arcface::{cosine_similarity, match_1_to_n, GalleryEntry};
use pipeline::{rank_largest_and_best_faces, FacePipeline, GateDropStats};
use quality::{resolve_adaptive_threshold, QualityConfig};
use tracker::{BBox, IoUTracker, TrackVoteBuffer};

#[derive(Clone)]
struct AppState {
    pipeline: Arc<Mutex<FacePipeline>>,
    gallery: Arc<RwLock<Vec<GalleryEntry>>>,
    quality_cfg: Arc<RwLock<QualityConfig>>,
    settings_raw: Arc<RwLock<BackendSettings>>,
    backend_url: Arc<RwLock<String>>,
    backend_diag: Arc<RwLock<(bool, Option<String>)>>,
    camera_tasks: Arc<Mutex<HashMap<i64, tokio::sync::watch::Sender<bool>>>>,
    internal_token: String,
    data_dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct BackendSettings {
    threshold_confidence: f32,
    threshold_recognition: f32,
    threshold_clustering: f32,
    match_margin_min: f32,
    vote_threshold: f32,
    vote_window_sec: f64,
    adaptive_threshold_enabled: bool,
    threshold_high_quality: f32,
    threshold_mid_quality: f32,
    min_face_size: f32,
    max_face_size: f32,
    blur_threshold: f32,
    max_yaw_deg: f32,
    max_pitch_deg: f32,
    min_snapshot_quality: f32,
    capture_max_width: u32,
    capture_jpeg_quality: u8,
    weight_confidence: f32,
    weight_size: f32,
    weight_sharpness: f32,
    weight_frontal: f32,
}

impl Default for BackendSettings {
    fn default() -> Self {
        Self {
            threshold_confidence: 0.60,
            threshold_recognition: 0.70,
            threshold_clustering: 0.70,
            match_margin_min: 0.08,
            vote_threshold: 0.65,
            vote_window_sec: 10.0,
            adaptive_threshold_enabled: true,
            threshold_high_quality: 0.60,
            threshold_mid_quality: 0.75,
            min_face_size: 320.0,
            max_face_size: 0.0,
            blur_threshold: 100.0,
            max_yaw_deg: 30.0,
            max_pitch_deg: 25.0,
            min_snapshot_quality: 0.70,
            capture_max_width: 1920,
            capture_jpeg_quality: 92,
            weight_confidence: 0.30,
            weight_size: 0.25,
            weight_sharpness: 0.25,
            weight_frontal: 0.20,
        }
    }
}

impl From<&BackendSettings> for QualityConfig {
    fn from(s: &BackendSettings) -> Self {
        Self {
            min_confidence: s.threshold_confidence,
            min_face_size: s.min_face_size.max(16.0),
            max_face_size: s.max_face_size,
            blur_threshold: s.blur_threshold,
            max_yaw_deg: s.max_yaw_deg,
            max_pitch_deg: s.max_pitch_deg,
            weight_confidence: s.weight_confidence,
            weight_size: s.weight_size,
            weight_sharpness: s.weight_sharpness,
            weight_frontal: s.weight_frontal,
            adaptive_threshold_enabled: s.adaptive_threshold_enabled,
            threshold_recognition: s.threshold_recognition,
            threshold_high_quality: s.threshold_high_quality,
            threshold_mid_quality: s.threshold_mid_quality,
        }
    }
}

#[derive(Deserialize)]
struct EnrollRequest {
    #[serde(rename = "photoDataUrl")]
    photo_data_url: Option<String>,
    image_base64: Option<String>,
    min_conf: Option<f32>,
}

#[derive(Deserialize)]
struct CompareRequest {
    #[serde(rename = "photo1DataUrl")]
    photo1_data_url: String,
    #[serde(rename = "photo2DataUrl")]
    photo2_data_url: String,
}

#[derive(Deserialize)]
struct ReloadCamerasRequest {
    web_backend_url: Option<String>,
}

#[derive(Serialize)]
struct ErrorBody {
    detail: String,
}

#[derive(Deserialize)]
struct GalleryResponse {
    students: Option<Vec<GalleryStudentRaw>>,
    settings: Option<BackendSettings>,
}

#[derive(Deserialize)]
struct GalleryStudentRaw {
    id: i64,
    embedding: Option<Vec<f32>>,
}

#[derive(Deserialize)]
struct CamerasResponse {
    cameras: Option<Vec<CameraItem>>,
}

#[derive(Clone, Deserialize)]
struct CameraItem {
    id: i64,
    rtsp_url: String,
    resolusi: Option<String>,
    fps: Option<u32>,
    aktif: Option<bool>,
    min_face_size: Option<f32>,
    max_face_size: Option<f32>,
    capture_max_width: Option<u32>,
}

fn now_wib_str() -> String {
    Utc::now().with_timezone(&Jakarta).format("%Y-%m-%d %H:%M:%S").to_string()
}

fn now_epoch_sec() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn decode_image_b64(raw: &str) -> Result<RgbImage, String> {
    let payload = raw.split(',').next_back().unwrap_or(raw).trim();
    let bytes = B64.decode(payload).map_err(|e| format!("Base64 gambar tidak valid: {e}"))?;
    let dyn_img: DynamicImage =
        image::load_from_memory(&bytes).map_err(|e| format!("Gagal decode gambar: {e}"))?;
    Ok(dyn_img.to_rgb8())
}

fn load_internal_token(data_dir: &Path) -> String {
    if let Ok(tok) = std::env::var("INTERNAL_TOKEN") {
        if !tok.trim().is_empty() {
            return tok.trim().to_string();
        }
    }
    let mut candidates = Vec::new();
    if let Ok(tf) = std::env::var("INTERNAL_TOKEN_FILE") {
        if !tf.trim().is_empty() {
            candidates.push(PathBuf::from(tf.trim()));
        }
    }
    candidates.push(PathBuf::from("/app/storage/secrets/internal_token"));
    candidates.push(data_dir.join("secrets/internal_token"));
    for c in candidates {
        if let Ok(txt) = std::fs::read_to_string(&c) {
            let t = txt.trim().to_string();
            if !t.is_empty() {
                return t;
            }
        }
    }
    String::new()
}

async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    let (ok, err) = state.backend_diag.read().await.clone();
    let url = state.backend_url.read().await.clone();
    let g_size = state.gallery.read().await.len();
    let cams = state.camera_tasks.lock().await.len();
    let has_lmk = state.pipeline.lock().await.landmarker.has_landmark_model();

    Json(serde_json::json!({
        "ok": true,
        "engine": "MEDIAPIPE_ARCFACE_RUST",
        "model": "mediapipe_blazeface+arcface_512d",
        "rtsp_ingest": "retina_h264",
        "landmarker_loaded": has_lmk,
        "rust_accel": true,
        "active_camera_workers": cams,
        "gallery_size": g_size,
        "web_backend_url": url,
        "backend_reachable": ok,
        "backend_error": err,
    }))
}

async fn enroll_or_embed(
    State(state): State<AppState>,
    Json(req): Json<EnrollRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorBody>)> {
    let raw = req
        .photo_data_url
        .or(req.image_base64)
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(ErrorBody {
                    detail: "photoDataUrl atau image_base64 wajib diisi.".into(),
                }),
            )
        })?;

    let img = decode_image_b64(&raw).map_err(|msg| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorBody { detail: msg }),
        )
    })?;

    let mut cfg = state.quality_cfg.read().await.clone();
    // Untuk unggah foto profil statis (enroll/embed), izinkan wajah >= 120px agar pas-foto tetap terbaca
    cfg.min_face_size = cfg.min_face_size.min(120.0);
    if let Some(mc) = req.min_conf {
        cfg.min_confidence = mc.clamp(0.30, 0.99);
    }

    let mut stats = GateDropStats::default();
    let (faces, reject_reason) = {
        let mut pipe = state.pipeline.lock().await;
        pipe.analyze_image(&img, &cfg, &mut stats).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorBody {
                    detail: format!("Inference error: {e}"),
                }),
            )
        })?
    };

    if faces.is_empty() {
        let msg = if let Some(r) = reject_reason {
            format!("Wajah ditolak filter kualitas ({r}).")
        } else {
            "Wajah tidak terdeteksi pada foto.".to_string()
        };
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorBody { detail: msg }),
        ));
    }

    // faces sudah terurut oleh analyze_image: terbesar & terbaik berada di indeks 0
    let best = faces.into_iter().next().unwrap();

    Ok(Json(serde_json::json!({
        "ok": true,
        "confidence": (best.confidence * 10000.0).round() / 10000.0,
        "face_size_px": best.face_size_px.round() as i32,
        "quality_score": best.quality_score,
        "quality": best.quality_score,
        "bbox": best.bbox,
        "embedding": best.embedding,
    })))
}

async fn compare_faces(
    State(state): State<AppState>,
    Json(req): Json<CompareRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorBody>)> {
    let img1 = decode_image_b64(&req.photo1_data_url)
        .map_err(|m| (StatusCode::BAD_REQUEST, Json(ErrorBody { detail: m })))?;
    let img2 = decode_image_b64(&req.photo2_data_url)
        .map_err(|m| (StatusCode::BAD_REQUEST, Json(ErrorBody { detail: m })))?;

    let mut cfg = state.quality_cfg.read().await.clone();
    cfg.min_face_size = cfg.min_face_size.min(120.0);
    let (faces1, r1, faces2, r2) = {
        let mut pipe = state.pipeline.lock().await;
        let mut s1 = GateDropStats::default();
        let mut s2 = GateDropStats::default();
        let (f1, rej1) = pipe.analyze_image(&img1, &cfg, &mut s1).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorBody {
                    detail: format!("Error foto 1: {e}"),
                }),
            )
        })?;
        let (f2, rej2) = pipe.analyze_image(&img2, &cfg, &mut s2).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorBody {
                    detail: format!("Error foto 2: {e}"),
                }),
            )
        })?;
        (f1, rej1, f2, rej2)
    };

    if faces1.is_empty() || faces2.is_empty() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ErrorBody {
                detail: format!(
                    "Pastikan kedua foto menampilkan wajah yang jelas ({}).",
                    r1.or(r2).unwrap_or("no_face")
                ),
            }),
        ));
    }

    let f1 = &faces1[0];
    let f2 = &faces2[0];
    let sim = cosine_similarity(&f1.embedding, &f2.embedding);
    let threshold = cfg.threshold_recognition;
    let is_match = sim >= threshold;

    Ok(Json(serde_json::json!({
        "similarity": (sim * 10000.0).round() / 10000.0,
        "threshold": threshold,
        "match": is_match,
        "status": if is_match { "COCOK (IDENTITAS SAMA)" } else { "TIDAK COCOK (BERBEDA)" }
    })))
}

async fn sync_gallery_and_settings(state: &AppState) {
    let url = state.backend_url.read().await.clone();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap_or_default();

    let mut req = client.get(format!("{url}/api/internal/gallery"));
    if !state.internal_token.is_empty() {
        req = req.header("X-Internal-Token", &state.internal_token);
    }

    match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(body) = resp.json::<GalleryResponse>().await {
                if let Some(s) = body.settings {
                    *state.quality_cfg.write().await = QualityConfig::from(&s);
                    *state.settings_raw.write().await = s;
                }
                if let Some(students) = body.students {
                    let entries: Vec<GalleryEntry> = students
                        .into_iter()
                        .filter_map(|st| {
                            let emb = st.embedding?;
                            if emb.len() == 512 {
                                Some(GalleryEntry {
                                    id: st.id,
                                    embedding: emb,
                                })
                            } else {
                                None
                            }
                        })
                        .collect();
                    *state.gallery.write().await = entries;
                }
                *state.backend_diag.write().await = (true, None);
            }
        }
        Ok(resp) => {
            *state.backend_diag.write().await =
                (false, Some(format!("HTTP {}", resp.status().as_u16())));
        }
        Err(e) => {
            *state.backend_diag.write().await = (false, Some(e.to_string()));
        }
    }
}

async fn refresh_camera_workers(state: &AppState) -> usize {
    let url = state.backend_url.read().await.clone();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap_or_default();

    let mut req = client.get(format!("{url}/api/internal/cameras"));
    if !state.internal_token.is_empty() {
        req = req.header("X-Internal-Token", &state.internal_token);
    }

    let Ok(resp) = req.send().await else {
        return state.camera_tasks.lock().await.len();
    };
    let Ok(data) = resp.json::<CamerasResponse>().await else {
        return state.camera_tasks.lock().await.len();
    };

    let active_cams: Vec<CameraItem> = data
        .cameras
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.aktif.unwrap_or(false) && !c.rtsp_url.starts_with("dummy://"))
        .collect();

    let active_ids: Vec<i64> = active_cams.iter().map(|c| c.id).collect();
    let mut tasks = state.camera_tasks.lock().await;

    tasks.retain(|id, stop_tx| {
        if active_ids.contains(id) {
            true
        } else {
            let _ = stop_tx.send(true);
            false
        }
    });

    for cam in active_cams {
        if tasks.contains_key(&cam.id) {
            continue;
        }
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        tasks.insert(cam.id, stop_tx);
        let st = state.clone();
        tokio::spawn(async move {
            run_rtsp_camera_worker(st, cam, stop_rx).await;
        });
    }

    tasks.len()
}

async fn reload_cameras(
    State(state): State<AppState>,
    req: Option<Json<ReloadCamerasRequest>>,
) -> Json<serde_json::Value> {
    if let Some(Json(body)) = req {
        if let Some(u) = body.web_backend_url {
            if !u.trim().is_empty() {
                *state.backend_url.write().await = u.trim().trim_end_matches('/').to_string();
            }
        }
    }
    sync_gallery_and_settings(&state).await;
    let count = refresh_camera_workers(&state).await;
    let (ok, err) = state.backend_diag.read().await.clone();
    let url = state.backend_url.read().await.clone();
    let g_size = state.gallery.read().await.len();

    Json(serde_json::json!({
        "ok": true,
        "active_camera_workers": count,
        "gallery_size": g_size,
        "web_backend_url": url,
        "backend_reachable": ok,
        "backend_error": err,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn process_camera_rgb_frame(
    state: &AppState,
    cam: &CameraItem,
    fps: u32,
    ingest_mode: &str,
    rgb: &RgbImage,
    tracker: &mut IoUTracker,
    vote_buf: &mut TrackVoteBuffer,
    client: &reqwest::Client,
    last_hb: &mut f64,
) {
    let cam_id = cam.id;
    let now_sec = now_epoch_sec();
    if now_sec - *last_hb >= 15.0 {
        *last_hb = now_sec;
        let url = state.backend_url.read().await.clone();
        let _ = client
            .post(format!("{url}/api/internal/cameras/{cam_id}/heartbeat"))
            .header("X-Internal-Token", &state.internal_token)
            .json(&serde_json::json!({
                "online": true,
                "connected": true,
                "fps": fps,
                "ingest_mode": ingest_mode,
                "last_frame_at": now_wib_str()
            }))
            .send()
            .await;
    }

    let mut cfg = state.quality_cfg.read().await.clone();
    let s_raw_now = state.settings_raw.read().await.clone();
    let cam_min_face = cam.min_face_size.unwrap_or(cfg.min_face_size).max(16.0);
    let cam_max_face = cam.max_face_size.unwrap_or(cfg.max_face_size);
    let nom_w = parse_camera_width(cam.resolusi.as_deref());
    let scale_ratio = if nom_w > 0.0 && (rgb.width() as f32) < nom_w {
        ((rgb.width() as f32) / nom_w).clamp(0.1, 1.0)
    } else {
        1.0
    };
    cfg.min_face_size = (cam_min_face * scale_ratio).max(16.0);
    if cam_max_face > 0.0 {
        cfg.max_face_size = (cam_max_face * scale_ratio).max(cfg.min_face_size);
    }

    let mut stats = GateDropStats::default();
    let faces = {
        let mut pipe = state.pipeline.lock().await;
        pipe.analyze_image(rgb, &cfg, &mut stats).ok().map(|x| x.0)
    };
    let Some(faces) = faces else {
        return;
    };

    let valid_faces = rank_largest_and_best_faces(faces, 0.55);
    if valid_faces.is_empty() {
        return;
    }

    let boxes: Vec<BBox> = valid_faces
        .iter()
        .map(|f| BBox {
            x1: f.bbox[0],
            y1: f.bbox[1],
            x2: f.bbox[2],
            y2: f.bbox[3],
        })
        .collect();
    let tids = tracker.assign_tracks(&boxes, now_sec, Some(s_raw_now.vote_window_sec));
    vote_buf.clear_expired(now_sec, s_raw_now.vote_window_sec);
    let gallery = state.gallery.read().await.clone();
    let url = state.backend_url.read().await.clone();

    for (f, tid) in valid_faces.iter().zip(tids.into_iter()) {
        if !tracker.can_dispatch(tid, now_sec) {
            continue;
        }
        let (adaptive_ok, rec_thresh, _) = resolve_adaptive_threshold(f.quality_score, &cfg);
        if f.quality_score < s_raw_now.min_snapshot_quality || !adaptive_ok {
            continue;
        }

        let m = match_1_to_n(
            &f.embedding,
            &gallery,
            rec_thresh,
            s_raw_now.match_margin_min,
        );
        let recognized_id = if let Some(sid) = m.best_id {
            let (confirmed, _) = vote_buf.record_and_evaluate(
                tid,
                sid,
                m.best_similarity,
                now_sec,
                s_raw_now.vote_threshold,
                s_raw_now.vote_window_sec,
                2,
            );
            if !confirmed {
                continue;
            }
            Some(sid)
        } else {
            None
        };

        tracker.mark_dispatched(tid, now_sec);
        let snap_name = format!("cam{cam_id}_t{tid}_{}.jpg", now_sec as u64);
        let snap_dir = state.data_dir.join("snapshots");
        let _ = std::fs::create_dir_all(&snap_dir);
        save_face_crop(
            rgb,
            f.bbox,
            &snap_dir.join(&snap_name),
            s_raw_now.capture_jpeg_quality,
        );

        let _ = client
            .post(format!("{url}/api/internal/face-event"))
            .header("X-Internal-Token", &state.internal_token)
            .json(&serde_json::json!({
                "camera_id": cam_id,
                "student_id": recognized_id,
                "similarity": m.best_similarity,
                "confidence": f.confidence,
                "quality_score": f.quality_score,
                "embedding": f.embedding,
                "snapshot_rel_path": format!("/data/snapshots/{snap_name}")
            }))
            .send()
            .await;
    }
}

async fn send_camera_offline_heartbeat(
    state: &AppState,
    client: &reqwest::Client,
    cam_id: i64,
    error_msg: &str,
) {
    let url = state.backend_url.read().await.clone();
    let _ = client
        .post(format!("{url}/api/internal/cameras/{cam_id}/heartbeat"))
        .header("X-Internal-Token", &state.internal_token)
        .json(&serde_json::json!({
            "online": false,
            "connected": false,
            "error": error_msg
        }))
        .send()
        .await;
}

async fn run_rtsp_camera_worker(
    state: AppState,
    cam: CameraItem,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let cam_id = cam.id;
    let fps = cam.fps.unwrap_or(5).clamp(1, 15);
    let mut tracker = IoUTracker::new(0.25, 4.0, 12.0);
    let mut vote_buf = TrackVoteBuffer::new();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap_or_default();
    let mut last_hb = 0.0_f64;

    while !*stop_rx.borrow() {
        let s_raw = state.settings_raw.read().await.clone();
        let req_cap_w = cam.capture_max_width.unwrap_or(s_raw.capture_max_width);

        let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<RgbImage>(2);
        let mut producer_stop = stop_rx.clone();
        let rtsp_url_clone = cam.rtsp_url.clone();
        let producer_handle = tokio::spawn(async move {
            rtsp::run_retina_h264_session(
                cam_id,
                &rtsp_url_clone,
                fps,
                req_cap_w,
                &mut producer_stop,
                frame_tx,
            )
            .await
        });

        loop {
            let next_msg = tokio::select! {
                _ = stop_rx.wait_for(|v| *v) => None,
                msg = frame_rx.recv() => msg,
            };
            let Some(rgb) = next_msg else {
                break;
            };
            process_camera_rgb_frame(
                &state,
                &cam,
                fps,
                "retina_h264",
                &rgb,
                &mut tracker,
                &mut vote_buf,
                &client,
                &mut last_hb,
            )
            .await;
        }
        drop(frame_rx);

        let outcome = producer_handle.await.unwrap_or_else(|e| {
            rtsp::RetinaOutcome::Reconnect(format!("Retina H.264 worker panic: {e}"))
        });

        match outcome {
            rtsp::RetinaOutcome::Stopped => return,
            rtsp::RetinaOutcome::Reconnect(reason) => {
                tracing::warn!("Camera #{cam_id}: {reason}; reconnect Retina H.264 dalam 4 detik...");
                send_camera_offline_heartbeat(&state, &client, cam_id, &reason).await;
                last_hb = 0.0;
                tokio::select! {
                    _ = stop_rx.wait_for(|v| *v) => return,
                    _ = tokio::time::sleep(Duration::from_secs(4)) => {}
                }
            }
            rtsp::RetinaOutcome::UnsupportedCodec(reason) => {
                tracing::error!("Camera #{cam_id}: {reason}");
                send_camera_offline_heartbeat(&state, &client, cam_id, &reason).await;
                last_hb = 0.0;
                tokio::select! {
                    _ = stop_rx.wait_for(|v| *v) => return,
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                }
            }
        }
    }
}

fn parse_camera_width(resolusi: Option<&str>) -> f32 {
    let raw = resolusi.unwrap_or("1920x1080");
    if let Some((w_part, _)) = raw.split_once(['x', 'X']) {
        if let Ok(w) = w_part.trim().parse::<f32>() {
            if w >= 160.0 {
                return w;
            }
        }
    }
    1920.0
}

fn compute_portrait_crop_bounds(frame_w: u32, frame_h: u32, bbox: [f32; 4]) -> Option<(u32, u32, u32, u32)> {
    let w = frame_w as f32;
    let h = frame_h as f32;
    let side = (bbox[2] - bbox[0]).max(bbox[3] - bbox[1]).max(4.0);
    // Framing portrait lebar & luas agar rambut, telinga, dagu, dan bahu atas ikut utuh
    let pad_x = side * 0.75;
    let pad_top = side * 0.70;
    let pad_bottom = side * 0.95;

    let x1 = (bbox[0] - pad_x).max(0.0).floor() as u32;
    let y1 = (bbox[1] - pad_top).max(0.0).floor() as u32;
    let x2 = (bbox[2] + pad_x).min(w).ceil() as u32;
    let y2 = (bbox[3] + pad_bottom).min(h).ceil() as u32;
    if x2 <= x1 + 4 || y2 <= y1 + 4 {
        return None;
    }
    Some((x1, y1, x2 - x1, y2 - y1))
}

fn save_face_crop(rgb: &RgbImage, bbox: [f32; 4], out_path: &Path, jpeg_quality: u8) {
    let Some((x1, y1, cw, ch)) = compute_portrait_crop_bounds(rgb.width(), rgb.height(), bbox) else {
        return;
    };
    let crop = image::imageops::crop_imm(rgb, x1, y1, cw, ch).to_image();
    let longest = crop.width().max(crop.height());
    let resized = if longest < 320 {
        let s = 320.0 / (longest as f32);
        image::imageops::resize(
            &crop,
            ((crop.width() as f32) * s).round().max(2.0) as u32,
            ((crop.height() as f32) * s).round().max(2.0) as u32,
            FilterType::CatmullRom,
        )
    } else if longest > 640 {
        let s = 640.0 / (longest as f32);
        image::imageops::resize(
            &crop,
            ((crop.width() as f32) * s).round().max(2.0) as u32,
            ((crop.height() as f32) * s).round().max(2.0) as u32,
            FilterType::Lanczos3,
        )
    } else {
        crop
    };

    if let Ok(file) = std::fs::File::create(out_path) {
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
            std::io::BufWriter::new(file),
            jpeg_quality.clamp(85, 95),
        );
        if resized.write_with_encoder(encoder).is_err() {
            let _ = resized.save(out_path);
        }
    }
}

fn resolve_blazeface_detector_config(
    model_dir: &str,
    requested_full_range: bool,
    explicit_det_path: Option<String>,
) -> (String, bool, Option<String>) {
    let preferred_name = if requested_full_range {
        "blazeface_full_range.onnx"
    } else {
        "blazeface_short_range.onnx"
    };
    let primary_path = explicit_det_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{model_dir}/{preferred_name}"));

    if std::path::Path::new(&primary_path).is_file() {
        return (primary_path, requested_full_range, None);
    }

    let short_path = format!("{model_dir}/blazeface_short_range.onnx");
    if std::path::Path::new(&short_path).is_file() {
        let warn = format!(
            "Model '{primary_path}' tidak ditemukan; fallback otomatis ke '{short_path}' (short-range 128x128)."
        );
        return (short_path, false, Some(warn));
    }

    let full_path = format!("{model_dir}/blazeface_full_range.onnx");
    if std::path::Path::new(&full_path).is_file() {
        let warn = format!(
            "Model '{primary_path}' tidak ditemukan; fallback otomatis ke '{full_path}' (full-range 192x192)."
        );
        return (full_path, true, Some(warn));
    }

    (primary_path, requested_full_range, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_portrait_crop_bounds_wide_and_clamped() {
        let bounds = compute_portrait_crop_bounds(1920, 1080, [800.0, 300.0, 1120.0, 620.0]).unwrap();
        // bbox side = 320 -> pad_x = 240, pad_top = 224, pad_bottom = 304 -> width = 800, height = 848
        assert_eq!(bounds, (560, 76, 800, 848));
    }

    #[test]
    fn test_resolve_blazeface_falls_back_from_missing_full_range_to_short_range() {
        let dir = std::env::temp_dir().join(format!("blazeface_cfg_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let short_file = dir.join("blazeface_short_range.onnx");
        std::fs::write(&short_file, b"onnx").unwrap();

        let (path, full_range, warn) =
            resolve_blazeface_detector_config(&dir.to_string_lossy(), true, None);
        assert_eq!(path, short_file.to_string_lossy());
        assert!(!full_range);
        assert!(warn.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let model_dir = std::env::var("MEDIAPIPE_MODEL_DIR")
        .unwrap_or_else(|_| "/app/models/mediapipe_arcface".to_string());
    let requested_full_range =
        std::env::var("BLAZEFACE_FULL_RANGE").unwrap_or_else(|_| "0".into()) == "1";
    let explicit_det = std::env::var("MEDIAPIPE_DETECTOR_ONNX").ok();
    let (det_path, full_range, fallback_warn) =
        resolve_blazeface_detector_config(&model_dir, requested_full_range, explicit_det);
    if let Some(msg) = fallback_warn {
        tracing::warn!("{msg}");
    }
    let lmk_path = std::env::var("MEDIAPIPE_LANDMARK_ONNX")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| format!("{model_dir}/face_landmark_192.onnx"));
    let arc_path = std::env::var("ARCFACE_ONNX")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| format!("{model_dir}/w600k_r50.onnx"));

    let data_dir = PathBuf::from(std::env::var("DATA_DIR").unwrap_or_else(|_| "/app/data".into()));
    let internal_token = load_internal_token(&data_dir);
    let backend_url = std::env::var("WEB_BACKEND_URL").unwrap_or_else(|_| {
        format!(
            "http://127.0.0.1:{}",
            std::env::var("RUST_BACKEND_PORT")
                .or_else(|_| std::env::var("PORT"))
                .unwrap_or_else(|_| "80".into())
        )
    });
    let face_port = std::env::var("FACE_PORT").unwrap_or_else(|_| "8001".into());

    let pipeline = FacePipeline::load(&det_path, &lmk_path, &arc_path, 4, full_range)?;
    let state = AppState {
        pipeline: Arc::new(Mutex::new(pipeline)),
        gallery: Arc::new(RwLock::new(Vec::new())),
        quality_cfg: Arc::new(RwLock::new(QualityConfig::default())),
        settings_raw: Arc::new(RwLock::new(BackendSettings::default())),
        backend_url: Arc::new(RwLock::new(backend_url.trim_end_matches('/').to_string())),
        backend_diag: Arc::new(RwLock::new((false, None))),
        camera_tasks: Arc::new(Mutex::new(HashMap::new())),
        internal_token,
        data_dir,
    };

    let bg_state = state.clone();
    tokio::spawn(async move {
        loop {
            sync_gallery_and_settings(&bg_state).await;
            let _ = refresh_camera_workers(&bg_state).await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });

    let app = Router::new()
        .route("/health", get(health))
        .route("/cameras/reload", post(reload_cameras))
        .route("/enroll", post(enroll_or_embed))
        .route("/embed", post(enroll_or_embed))
        .route("/compare", post(compare_faces))
        .with_state(state);

    let addr = format!("127.0.0.1:{face_port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("face-service-rs (MediaPipe + ArcFace 512-D) listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}
