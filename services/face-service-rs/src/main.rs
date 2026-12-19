use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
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
use image::{imageops::FilterType, DynamicImage, ImageFormat, Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};

mod align;
mod arcface;
mod blazeface;
mod hardware;
mod landmarker;
mod pipeline;
mod quality;
mod rtsp;
mod scrfd;
mod tracker;

use arcface::{cosine_similarity, match_1_to_n, GalleryEntry, GalleryIndex, MatchOutcome};
use pipeline::{
    rank_largest_and_best_faces, AnalyzedFace, FacePipeline, GateDropStats, PipelineRejectionEvent,
    RoiTarget,
};
use quality::{resolve_adaptive_threshold, QualityConfig};
use scrfd::compute_roi_around_bbox;
use tracker::{BBox, BestOfNBuffer, IoUTracker, TrackCandidate, TrackVoteBuffer};

const DEFAULT_STUDENT_COOLDOWN_SEC: f64 = 11.0;
const DEFAULT_ANON_COOLDOWN_SEC: f64 = 2.5;
const DEFAULT_DATA_MAX_BYTES_GB: u64 = 20;

struct PipelinePool {
    sessions: Vec<Arc<Mutex<FacePipeline>>>,
    next: AtomicUsize,
}

impl PipelinePool {
    fn new(pipelines: Vec<FacePipeline>) -> Self {
        Self {
            sessions: pipelines
                .into_iter()
                .map(|p| Arc::new(Mutex::new(p)))
                .collect(),
            next: AtomicUsize::new(0),
        }
    }

    async fn acquire_session(&self) -> tokio::sync::OwnedMutexGuard<FacePipeline> {
        let n = self.sessions.len();
        let start = self.next.fetch_add(1, Ordering::Relaxed) % n;
        for offset in 0..n {
            let idx = (start + offset) % n;
            if let Ok(guard) = Arc::clone(&self.sessions[idx]).try_lock_owned() {
                return guard;
            }
        }
        Arc::clone(&self.sessions[start]).lock_owned().await
    }

    async fn analyze(
        &self,
        rgb: &RgbImage,
        cfg: &QualityConfig,
    ) -> anyhow::Result<(
        Vec<AnalyzedFace>,
        Option<&'static str>,
        GateDropStats,
        Vec<PipelineRejectionEvent>,
    )> {
        let mut pipe = self.acquire_session().await;
        let img_owned = rgb.clone();
        let cfg_owned = cfg.clone();
        tokio::task::spawn_blocking(move || {
            let mut stats = GateDropStats::default();
            let mut rejections = Vec::new();
            let (faces, reason) = pipe.analyze_image_with_rejections(
                &img_owned,
                &cfg_owned,
                &mut stats,
                &mut rejections,
            )?;
            Ok((faces, reason, stats, rejections))
        })
        .await
        .map_err(|e| anyhow::anyhow!("Pipeline worker join error: {e}"))?
    }

    async fn analyze_rtsp_pass(
        &self,
        rgb: &Arc<RgbImage>,
        cfg: &QualityConfig,
        active_rois: &[RoiTarget],
        run_full_scan: bool,
    ) -> anyhow::Result<(
        Vec<AnalyzedFace>,
        Option<&'static str>,
        GateDropStats,
        bool,
        Vec<PipelineRejectionEvent>,
    )> {
        let mut pipe = self.acquire_session().await;
        let img_owned = Arc::clone(rgb);
        let cfg_owned = cfg.clone();
        let rois_owned = active_rois.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut stats = GateDropStats::default();
            let mut rejections = Vec::new();
            let (faces, reason, ran_roi) = pipe.analyze_rtsp_pass_with_rejections(
                &*img_owned,
                &cfg_owned,
                &rois_owned,
                run_full_scan,
                &mut stats,
                &mut rejections,
            )?;
            Ok((faces, reason, stats, ran_roi, rejections))
        })
        .await
        .map_err(|e| anyhow::anyhow!("Pipeline RTSP worker join error: {e}"))?
    }
}

#[derive(Clone)]
struct AppState {
    pipeline_pool: Arc<PipelinePool>,
    http_client: reqwest::Client,
    hw_profile: Arc<hardware::HardwareProfile>,
    pipeline_pool_size: usize,
    detector_name: &'static str,
    detector_runtime: &'static str,
    landmarker_loaded: bool,
    gallery: Arc<RwLock<Vec<GalleryEntry>>>,
    gallery_index: Arc<GalleryIndex>,
    quality_cfg: Arc<RwLock<QualityConfig>>,
    settings_raw: Arc<RwLock<BackendSettings>>,
    backend_url: Arc<RwLock<String>>,
    backend_diag: Arc<RwLock<(bool, Option<String>)>>,
    camera_tasks: Arc<Mutex<HashMap<i64, tokio::sync::watch::Sender<bool>>>>,
    internal_token: String,
    data_dir: PathBuf,
    debug_dir: PathBuf,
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
    min_face_size_tracking_px: f32,
    min_face_size_snapshot_px: f32,
    max_face_size: f32,
    blur_threshold: f32,
    max_yaw_deg: f32,
    max_pitch_deg: f32,
    max_roll_deg: f32,
    ioi_min_px: f32,
    min_face_brightness: f32,
    min_snapshot_quality: f32,
    capture_max_width: u32,
    capture_jpeg_quality: u8,
    weight_confidence: f32,
    weight_size: f32,
    weight_sharpness: f32,
    weight_frontal: f32,
    debug_detection: bool,
}

impl Default for BackendSettings {
    fn default() -> Self {
        Self {
            threshold_confidence: 0.58,
            threshold_recognition: 0.60,
            threshold_clustering: 0.60,
            match_margin_min: 0.09,
            vote_threshold: 0.55,
            vote_window_sec: 2.5,
            adaptive_threshold_enabled: true,
            threshold_high_quality: 0.55,
            threshold_mid_quality: 0.62,
            min_face_size: 95.0,
            min_face_size_tracking_px: 95.0,
            min_face_size_snapshot_px: 110.0,
            max_face_size: 320.0,
            blur_threshold: 85.0,
            max_yaw_deg: 25.0,
            max_pitch_deg: 20.0,
            max_roll_deg: 15.0,
            ioi_min_px: 30.0,
            min_face_brightness: 24.0,
            min_snapshot_quality: 0.75,
            capture_max_width: 0,
            capture_jpeg_quality: 92,
            weight_confidence: 0.30,
            weight_size: 0.20,
            weight_sharpness: 0.30,
            weight_frontal: 0.20,
            debug_detection: false,
        }
    }
}

fn env_f32(key: &str) -> Option<f32> {
    std::env::var(key).ok().and_then(|v| v.trim().parse::<f32>().ok())
}

fn env_f64(key: &str) -> Option<f64> {
    std::env::var(key).ok().and_then(|v| v.trim().parse::<f64>().ok())
}

fn env_u8(key: &str) -> Option<u8> {
    std::env::var(key).ok().and_then(|v| v.trim().parse::<u8>().ok())
}

fn apply_backend_settings_env_overrides(s: &mut BackendSettings) {
    if let Some(v) = env_f64("FACE_VOTE_WINDOW_SEC") {
        s.vote_window_sec = v.clamp(1.0, 60.0);
    }
    if let Some(v) = env_f32("FACE_THRESHOLD_CONFIDENCE").or_else(|| env_f32("FACE_DET_CONFIDENCE_MIN")) {
        s.threshold_confidence = v.clamp(0.30, 0.99);
    }
    if let Some(v) = env_f32("FACE_MIN_FACE_SIZE_TRACKING_PX")
        .or_else(|| env_f32("FACE_MIN_SIZE_TRACKING_PX"))
        .or_else(|| env_f32("FACE_MIN_FACE_SIZE"))
    {
        s.min_face_size_tracking_px = v.clamp(32.0, 640.0);
        s.min_face_size = s.min_face_size_tracking_px;
    } else {
        s.min_face_size_tracking_px = s.min_face_size_tracking_px.max(s.min_face_size).clamp(32.0, 640.0);
        s.min_face_size = s.min_face_size_tracking_px;
    }
    if let Some(v) = env_f32("FACE_MIN_FACE_SIZE_SNAPSHOT_PX").or_else(|| env_f32("FACE_MIN_SIZE_SNAPSHOT_PX")) {
        s.min_face_size_snapshot_px = v.clamp(48.0, 640.0);
    }
    if let Some(v) = env_f32("FACE_MAX_FACE_SIZE").or_else(|| env_f32("FACE_MAX_SIZE_PX")) {
        s.max_face_size = v.clamp(0.0, 1280.0);
    }
    if let Some(v) = env_f32("FACE_THRESHOLD_RECOGNITION").or_else(|| env_f32("FACE_SIMILARITY_1N")) {
        s.threshold_recognition = v.clamp(0.30, 0.98);
    }
    if let Some(v) = env_f32("FACE_MATCH_MARGIN_MIN").or_else(|| env_f32("FACE_MARGIN_TOP1_TOP2")) {
        s.match_margin_min = v.clamp(0.0, 0.50);
    }
    if let Some(v) = env_f32("FACE_VOTE_THRESHOLD").or_else(|| env_f32("FACE_VOTE_SIMILARITY_MIN")) {
        s.vote_threshold = v.clamp(0.30, 0.98);
    }
    if let Some(v) = env_f32("FACE_THRESHOLD_CLUSTERING").or_else(|| env_f32("FACE_CLUSTERING_ANON_THRESHOLD")) {
        s.threshold_clustering = v.clamp(0.30, 0.98);
    }
    if let Some(v) = env_f32("FACE_THRESHOLD_HIGH_QUALITY").or_else(|| env_f32("FACE_ADAPTIVE_HIGH_Q")) {
        s.threshold_high_quality = v.clamp(0.30, 0.95);
    }
    if let Some(v) = env_f32("FACE_THRESHOLD_MID_QUALITY").or_else(|| env_f32("FACE_ADAPTIVE_MID_Q")) {
        s.threshold_mid_quality = v.clamp(0.30, 0.95);
    }
    if let Some(v) = env_f32("FACE_BLUR_THRESHOLD").or_else(|| env_f32("FACE_BLUR_LAPLACIAN_MIN")) {
        s.blur_threshold = v.clamp(5.0, 500.0);
    }
    if let Some(v) = env_f32("FACE_MAX_YAW_DEG").or_else(|| env_f32("FACE_POSE_YAW_MAX")) {
        s.max_yaw_deg = v.clamp(5.0, 80.0);
    }
    if let Some(v) = env_f32("FACE_MAX_PITCH_DEG").or_else(|| env_f32("FACE_POSE_PITCH_MAX")) {
        s.max_pitch_deg = v.clamp(5.0, 80.0);
    }
    if let Some(v) = env_f32("FACE_MAX_ROLL_DEG").or_else(|| env_f32("FACE_POSE_ROLL_MAX")) {
        s.max_roll_deg = v.clamp(5.0, 60.0);
    }
    if let Some(v) = env_f32("FACE_IOI_MIN_PX") {
        s.ioi_min_px = v.clamp(12.0, 200.0);
    }
    if let Some(v) = env_f32("FACE_MIN_SNAPSHOT_QUALITY") {
        s.min_snapshot_quality = v.clamp(0.40, 0.98);
    }
    if let Some(v) = env_u8("FACE_CAPTURE_JPEG_QUALITY").or_else(|| env_u8("FACE_JPEG_QUALITY")) {
        s.capture_jpeg_quality = v.clamp(60, 100);
    }
}

impl From<&BackendSettings> for QualityConfig {
    fn from(s: &BackendSettings) -> Self {
        Self {
            min_confidence: s.threshold_confidence,
            min_face_size: s.min_face_size_tracking_px.max(s.min_face_size).max(16.0),
            min_face_size_snapshot_px: s.min_face_size_snapshot_px.max(48.0),
            max_face_size: s.max_face_size,
            blur_threshold: s.blur_threshold,
            max_yaw_deg: s.max_yaw_deg,
            max_pitch_deg: s.max_pitch_deg,
            max_roll_deg: s.max_roll_deg,
            ioi_min_px: s.ioi_min_px,
            min_face_brightness: s.min_face_brightness.clamp(16.0, 120.0),
            min_snapshot_quality: s.min_snapshot_quality.clamp(0.40, 0.98),
            weight_confidence: s.weight_confidence,
            weight_size: s.weight_size,
            weight_sharpness: s.weight_sharpness,
            weight_frontal: s.weight_frontal,
            adaptive_threshold_enabled: s.adaptive_threshold_enabled,
            threshold_recognition: s.threshold_recognition,
            threshold_high_quality: s.threshold_high_quality,
            threshold_mid_quality: s.threshold_mid_quality,
            min_quality_threshold: None,
            high_quality_cutoff: None,
        }
    }
}

const LUMA_GRID_W: usize = 32;
const LUMA_GRID_H: usize = 18;
const LUMA_GRID_LEN: usize = LUMA_GRID_W * LUMA_GRID_H;

fn compute_luma_grid_signature(rgb: &RgbImage) -> [u8; LUMA_GRID_LEN] {
    let mut out = [0u8; LUMA_GRID_LEN];
    let w = rgb.width() as usize;
    let h = rgb.height() as usize;
    if w == 0 || h == 0 {
        return out;
    }
    let raw = rgb.as_raw();
    for gy in 0..LUMA_GRID_H {
        let y = ((gy * h + h / 2) / LUMA_GRID_H).min(h - 1);
        let row_off = y * w * 3;
        for gx in 0..LUMA_GRID_W {
            let x = ((gx * w + w / 2) / LUMA_GRID_W).min(w - 1);
            let px = row_off + x * 3;
            let r = raw[px] as u32;
            let g = raw[px + 1] as u32;
            let b = raw[px + 2] as u32;
            out[gy * LUMA_GRID_W + gx] = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
        }
    }
    out
}

fn has_idle_motion(prev: &[u8; LUMA_GRID_LEN], cur: &[u8; LUMA_GRID_LEN]) -> bool {
    let mut diff_sum: u64 = 0;
    let mut changed_cells: usize = 0;
    for i in 0..LUMA_GRID_LEN {
        let d = prev[i].abs_diff(cur[i]);
        diff_sum += d as u64;
        if d >= 20 {
            changed_cells += 1;
        }
    }
    (diff_sum * 1000 >= (LUMA_GRID_LEN as u64) * 255 * 22) || changed_cells >= 28
}

fn evaluate_hnsw_match(
    candidates: &[(i64, f32)],
    gallery_len: usize,
    threshold: f32,
    margin_min: f32,
) -> Option<MatchOutcome> {
    if gallery_len == 0 {
        return Some(MatchOutcome {
            best_id: None,
            best_similarity: 0.0,
            second_similarity: 0.0,
            margin: 0.0,
            reject_reason: None,
        });
    }
    let &(top1_id, top1_sim_raw) = candidates.first()?;
    let top1_sim = top1_sim_raw.max(0.0);
    let has_runner_up = gallery_len > 1 && candidates.len() > 1;
    let top2_sim = if has_runner_up {
        candidates[1].1.max(0.0)
    } else {
        0.0
    };
    let margin = if has_runner_up {
        (top1_sim - top2_sim).max(0.0)
    } else {
        top1_sim
    };
    if top1_sim < threshold {
        return Some(MatchOutcome {
            best_id: None,
            best_similarity: top1_sim,
            second_similarity: top2_sim,
            margin,
            reject_reason: Some("below_threshold"),
        });
    }
    if has_runner_up && margin < margin_min {
        return Some(MatchOutcome {
            best_id: None,
            best_similarity: top1_sim,
            second_similarity: top2_sim,
            margin,
            reject_reason: Some("ambiguous_margin"),
        });
    }
    Some(MatchOutcome {
        best_id: Some(top1_id),
        best_similarity: top1_sim,
        second_similarity: top2_sim,
        margin,
        reject_reason: None,
    })
}

struct CameraWorkerMetrics {
    frames_decoded: u64,
    frame_seq: u64,
    raw_faces_seen: u64,
    dropped_filter: u64,
    faces_detected_total: u64,
    matched_dispatched: u64,
    anonymous_dispatched: u64,
    watchdog_restarts: u64,
    measured_fps: f64,
    last_discovery_sec: f64,
    last_idle_luma: Option<[u8; LUMA_GRID_LEN]>,
    was_idle_motion: bool,
    last_frame_at: Option<String>,
    last_face_at: Option<String>,
    last_detect_at: Option<String>,
    last_hb_sec: f64,
    last_fps_log_sec: f64,
    last_fps_frames: u64,
    scrfd_runs_10s: u64,
    motion_hits_10s: u64,
    last_stats_flush_sec: f64,
    last_drop_log_sec: f64,
    last_debug_png_sec: f64,
    last_storage_check_sec: f64,
    cached_storage_paused_90: bool,
    win_start_wib: String,
    win_stats: GateDropStats,
    rejection_pending: Vec<serde_json::Value>,
    rejection_throttle: HashMap<(u64, String), f64>,
    last_rejection_flush_sec: f64,
}

impl CameraWorkerMetrics {
    fn new(now_sec: f64) -> Self {
        Self {
            frames_decoded: 0,
            frame_seq: 0,
            raw_faces_seen: 0,
            dropped_filter: 0,
            faces_detected_total: 0,
            matched_dispatched: 0,
            anonymous_dispatched: 0,
            watchdog_restarts: 0,
            measured_fps: 0.0,
            last_discovery_sec: 0.0,
            last_idle_luma: None,
            was_idle_motion: false,
            last_frame_at: None,
            last_face_at: None,
            last_detect_at: None,
            last_hb_sec: 0.0,
            last_fps_log_sec: now_sec,
            last_fps_frames: 0,
            scrfd_runs_10s: 0,
            motion_hits_10s: 0,
            last_stats_flush_sec: now_sec,
            last_drop_log_sec: 0.0,
            last_debug_png_sec: 0.0,
            last_storage_check_sec: 0.0,
            cached_storage_paused_90: false,
            win_start_wib: now_wib_str(),
            win_stats: GateDropStats::default(),
            rejection_pending: Vec::with_capacity(32),
            rejection_throttle: HashMap::new(),
            last_rejection_flush_sec: now_sec,
        }
    }

    fn accumulate_gate_stats(&mut self, s: &GateDropStats) {
        self.win_stats.total_raw += s.total_raw;
        self.win_stats.dropped_confidence += s.dropped_confidence;
        self.win_stats.dropped_landmark += s.dropped_landmark;
        self.win_stats.dropped_size += s.dropped_size;
        self.win_stats.dropped_blur += s.dropped_blur;
        self.win_stats.dropped_dark += s.dropped_dark;
        self.win_stats.dropped_pose += s.dropped_pose;
        self.win_stats.passed_embedding += s.passed_embedding;
    }

    #[allow(clippy::too_many_arguments)]
    fn push_rejection(
        &mut self,
        now_sec: f64,
        cam_id: i64,
        throttle_bucket: u64,
        stage: &str,
        pass_mode: &str,
        reason_code: &str,
        reason_label: &str,
        measured_value: f64,
        threshold_value: f64,
        operator: &str,
        unit: &str,
        metrics: serde_json::Value,
        detail_text: String,
    ) {
        if self.rejection_pending.len() >= 80 {
            return;
        }
        let key = (throttle_bucket, reason_code.to_string());
        if let Some(&prev_sec) = self.rejection_throttle.get(&key) {
            if now_sec - prev_sec < 1.5 {
                return;
            }
        }
        self.rejection_throttle.insert(key, now_sec);
        if self.rejection_throttle.len() > 256 {
            self.rejection_throttle
                .retain(|_, ts| now_sec - *ts < 10.0);
        }

        self.rejection_pending.push(serde_json::json!({
            "created_at": now_wib_str(),
            "camera_id": cam_id,
            "stage": stage,
            "pass_mode": pass_mode,
            "reason_code": reason_code,
            "reason_label": reason_label,
            "measured_value": measured_value,
            "threshold_value": threshold_value,
            "operator": operator,
            "unit": unit,
            "metrics": metrics,
            "detail_text": detail_text,
        }));
    }

    fn push_pipeline_rejections(
        &mut self,
        now_sec: f64,
        cam_id: i64,
        events: &[PipelineRejectionEvent],
    ) {
        for ev in events {
            let cx = ((ev.bbox[0] + ev.bbox[2]) * 0.5).max(0.0) as u64;
            let cy = ((ev.bbox[1] + ev.bbox[3]) * 0.5).max(0.0) as u64;
            let bucket = ((cx / 120) << 16) | (cy / 120);
            self.push_rejection(
                now_sec,
                cam_id,
                bucket,
                ev.stage,
                ev.pass_mode,
                ev.reason_code,
                ev.reason_label,
                ev.measured_value,
                ev.threshold_value,
                ev.operator,
                ev.unit,
                ev.metrics.clone(),
                ev.detail_text.clone(),
            );
        }
    }
}

fn spawn_post_rejection_logs(
    url: String,
    internal_token: String,
    client: reqwest::Client,
    logs: Vec<serde_json::Value>,
) {
    if logs.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let mut req = client
            .post(format!("{url}/api/internal/face-rejection-logs"))
            .json(&serde_json::json!({ "logs": logs }));
        if !internal_token.is_empty() {
            req = req.header("X-Internal-Token", internal_token);
        }
        if let Err(e) = req.send().await {
            tracing::debug!("Gagal mengirim batch face-rejection-logs: {e}");
        }
    });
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
    Utc::now()
        .with_timezone(&Jakarta)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn now_epoch_sec() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn data_max_bytes_limit() -> u64 {
    let gb = std::env::var("DATA_MAX_BYTES_GB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_DATA_MAX_BYTES_GB)
        .clamp(1, 2000);
    gb.saturating_mul(1024 * 1024 * 1024)
}

fn sum_dir_bytes_bounded(dir: &Path, depth: usize) -> u64 {
    if depth > 4 || !dir.exists() {
        return 0;
    }
    let mut total = 0_u64;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total = total.saturating_add(sum_dir_bytes_bounded(&p, depth + 1));
            } else if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn is_snapshot_storage_paused(data_dir: &Path) -> bool {
    let total = sum_dir_bytes_bounded(data_dir, 0);
    let stop_bytes = (data_max_bytes_limit() * 90) / 100;
    total >= stop_bytes
}

fn decode_image_b64(raw: &str) -> Result<RgbImage, String> {
    let payload = raw.split(',').next_back().unwrap_or(raw).trim();
    let bytes = B64
        .decode(payload)
        .map_err(|e| format!("Base64 gambar tidak valid: {e}"))?;
    let dyn_img: DynamicImage =
        image::load_from_memory(&bytes).map_err(|e| format!("Gagal decode gambar: {e}"))?;
    Ok(dyn_img.to_rgb8())
}

fn resolve_debug_detection_dir(data_dir: &Path) -> PathBuf {
    if let Ok(env_dir) = std::env::var("STORAGE_DEBUG_DIR") {
        let t = env_dir.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    let app_storage = Path::new("/app/storage");
    if app_storage.exists() {
        return app_storage.join("debug_detection");
    }
    data_dir.join("../storage/debug_detection")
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
    let has_lmk = state.landmarker_loaded;
    let detector_name = state.detector_name;
    let detector_runtime = state.detector_runtime;

    Json(serde_json::json!({
        "ok": true,
        "engine": "MEDIAPIPE_ARCFACE_RUST",
        "detector": detector_name,
        "detector_runtime": detector_runtime,
        "model": format!("{detector_name}+facemesh+arcface_512d"),
        "rtsp_ingest": "retina_h264+ffmpeg_fallback",
        "landmarker_loaded": has_lmk,
        "rust_accel": true,
        "cpu_cores": state.hw_profile.cpu_physical_cores,
        "cpu_threads": state.hw_profile.cpu_logical_threads,
        "pool_size": state.pipeline_pool_size,
        "gpu_vendor": state.hw_profile.gpu_vendor.as_str(),
        "gpu_name": state.hw_profile.gpu_name,
        "hwaccel_mode": state.hw_profile.hwaccel_mode,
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

    let img = decode_image_b64(&raw)
        .map_err(|msg| (StatusCode::BAD_REQUEST, Json(ErrorBody { detail: msg })))?;

    let mut cfg = state.quality_cfg.read().await.clone();
    cfg.min_face_size = cfg.min_face_size.min(95.0);
    if let Some(mc) = req.min_conf {
        cfg.min_confidence = mc.clamp(0.30, 0.99);
    }

    let (faces, reject_reason, _, rejections) = state
        .pipeline_pool
        .analyze(&img, &cfg)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorBody {
                    detail: format!("Inference error: {e}"),
                }),
            )
        })?;

    if faces.is_empty() {
        let url = state.backend_url.read().await.clone();
        let logs: Vec<serde_json::Value> = if rejections.is_empty() {
            vec![serde_json::json!({
                "created_at": now_wib_str(),
                "camera_id": 0,
                "stage": "DETECTION",
                "pass_mode": "STATIC_IMAGE",
                "reason_code": "no_face_detected",
                "reason_label": "Tidak Ada Wajah Terdeteksi pada Foto",
                "measured_value": 0.0,
                "threshold_value": cfg.min_confidence,
                "operator": "<",
                "unit": "score",
                "metrics": {},
                "detail_text": "Detektor tidak menemukan wajah pada foto yang diunggah (/enroll)."
            })]
        } else {
            rejections
                .iter()
                .take(4)
                .map(|ev| {
                    serde_json::json!({
                        "created_at": now_wib_str(),
                        "camera_id": 0,
                        "stage": ev.stage,
                        "pass_mode": "STATIC_IMAGE",
                        "reason_code": ev.reason_code,
                        "reason_label": ev.reason_label,
                        "measured_value": ev.measured_value,
                        "threshold_value": ev.threshold_value,
                        "operator": ev.operator,
                        "unit": ev.unit,
                        "metrics": ev.metrics,
                        "detail_text": ev.detail_text,
                    })
                })
                .collect()
        };
        spawn_post_rejection_logs(
            url,
            state.internal_token.clone(),
            state.http_client.clone(),
            logs,
        );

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

    let best = faces.into_iter().next().unwrap();

    Ok(Json(serde_json::json!({
        "ok": true,
        "confidence": (best.confidence * 10000.0).round() / 10000.0,
        "face_size_px": best.face_size_px.round() as i32,
        "ioi_px": (best.ioi_px * 100.0).round() / 100.0,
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
    cfg.min_face_size = cfg.min_face_size.min(95.0);
    let (faces1, r1, _, rej1) = state
        .pipeline_pool
        .analyze(&img1, &cfg)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorBody {
                    detail: format!("Error foto 1: {e}"),
                }),
            )
        })?;
    let (faces2, r2, _, rej2) = state
        .pipeline_pool
        .analyze(&img2, &cfg)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorBody {
                    detail: format!("Error foto 2: {e}"),
                }),
            )
        })?;

    if faces1.is_empty() || faces2.is_empty() {
        let url = state.backend_url.read().await.clone();
        let mut logs = Vec::new();
        for ev in rej1.iter().chain(rej2.iter()).take(4) {
            logs.push(serde_json::json!({
                "created_at": now_wib_str(),
                "camera_id": 0,
                "stage": ev.stage,
                "pass_mode": "STATIC_IMAGE",
                "reason_code": ev.reason_code,
                "reason_label": ev.reason_label,
                "measured_value": ev.measured_value,
                "threshold_value": ev.threshold_value,
                "operator": ev.operator,
                "unit": ev.unit,
                "metrics": ev.metrics,
                "detail_text": ev.detail_text,
            }));
        }
        spawn_post_rejection_logs(
            url,
            state.internal_token.clone(),
            state.http_client.clone(),
            logs,
        );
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
    if !is_match {
        let url = state.backend_url.read().await.clone();
        spawn_post_rejection_logs(
            url,
            state.internal_token.clone(),
            state.http_client.clone(),
            vec![serde_json::json!({
                "created_at": now_wib_str(),
                "camera_id": 0,
                "stage": "MATCHING",
                "pass_mode": "STATIC_IMAGE",
                "reason_code": "compare_below_threshold",
                "reason_label": "Perbandingan Dua Foto Tidak Cocok",
                "measured_value": sim,
                "threshold_value": threshold,
                "operator": "<",
                "unit": "cos",
                "metrics": {
                    "top1_sim": (sim * 1000.0).round() / 1000.0,
                    "rec_thresh": (threshold * 1000.0).round() / 1000.0,
                    "q1": (f1.quality_score * 1000.0).round() / 1000.0,
                    "q2": (f2.quality_score * 1000.0).round() / 1000.0,
                },
                "detail_text": format!(
                    "Compare dua foto (/compare): cosine {sim:.3} < threshold {threshold:.3}."
                ),
            })],
        );
    }

    Ok(Json(serde_json::json!({
        "similarity": (sim * 10000.0).round() / 10000.0,
        "threshold": threshold,
        "match": is_match,
        "status": if is_match { "COCOK (IDENTITAS SAMA)" } else { "TIDAK COCOK (BERBEDA)" }
    })))
}

async fn sync_gallery_and_settings(state: &AppState) {
    let url = state.backend_url.read().await.clone();
    let mut req = state.http_client.get(format!("{url}/api/internal/gallery"));
    if !state.internal_token.is_empty() {
        req = req.header("X-Internal-Token", &state.internal_token);
    }

    match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(body) = resp.json::<GalleryResponse>().await {
                if let Some(mut s) = body.settings {
                    apply_backend_settings_env_overrides(&mut s);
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
                    *state.gallery.write().await = entries.clone();
                    let idx_ref = Arc::clone(&state.gallery_index);
                    match tokio::task::spawn_blocking(move || idx_ref.rebuild(entries)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => tracing::warn!("Gagal rebuild HNSW GalleryIndex: {e}"),
                        Err(e) => tracing::warn!("GalleryIndex rebuild task error: {e}"),
                    }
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
    let mut req = state.http_client.get(format!("{url}/api/internal/cameras"));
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

async fn send_online_heartbeat(
    state: &AppState,
    client: &reqwest::Client,
    cam_id: i64,
    target_fps: u32,
    ingest_mode: &str,
    m: &CameraWorkerMetrics,
) {
    let url = state.backend_url.read().await.clone();
    let measured_fps_rounded = (m.measured_fps * 10.0).round() / 10.0;
    let res = client
        .post(format!("{url}/api/internal/cameras/{cam_id}/heartbeat"))
        .header("X-Internal-Token", &state.internal_token)
        .json(&serde_json::json!({
            "online": true,
            "connected": true,
            "fps": measured_fps_rounded,
            "target_fps": target_fps,
            "detector_name": state.detector_name,
            "detector_runtime": state.detector_runtime,
            "ingest_mode": ingest_mode,
            "frames_decoded": m.frames_decoded,
            "raw_faces_seen": m.raw_faces_seen,
            "dropped_filter": m.dropped_filter,
            "faces_detected_total": m.faces_detected_total,
            "matched_dispatched": m.matched_dispatched,
            "anonymous_dispatched": m.anonymous_dispatched,
            "watchdog_restarts": m.watchdog_restarts,
            "last_frame_at": m.last_frame_at,
            "last_face_at": m.last_face_at,
            "last_detect_at": m.last_detect_at,
        }))
        .send()
        .await;
    if let Err(e) = res {
        tracing::debug!("Camera #{cam_id}: heartbeat gagal dikirim: {e}");
    }
}

async fn flush_detection_stats_if_due(
    state: &AppState,
    client: &reqwest::Client,
    cam_id: i64,
    now_sec: f64,
    m: &mut CameraWorkerMetrics,
) {
    if now_sec - m.last_stats_flush_sec < 20.0 {
        return;
    }
    m.last_stats_flush_sec = now_sec;
    let end_wib = now_wib_str();
    let start_wib = std::mem::replace(&mut m.win_start_wib, end_wib.clone());
    let ws = std::mem::take(&mut m.win_stats);
    if ws.total_raw == 0 {
        return;
    }

    let url = state.backend_url.read().await.clone();
    let res = client
        .post(format!("{url}/api/internal/detection-stats"))
        .header("X-Internal-Token", &state.internal_token)
        .json(&serde_json::json!({
            "camera_id": cam_id,
            "window_start": start_wib,
            "window_end": end_wib,
            "total_raw": ws.total_raw,
            "dropped_confidence": ws.dropped_confidence,
            "dropped_landmark": ws.dropped_landmark,
            "dropped_size": ws.dropped_size,
            "dropped_blur": ws.dropped_blur + ws.dropped_dark,
            "dropped_pose": ws.dropped_pose,
            "passed_embedding": ws.passed_embedding,
        }))
        .send()
        .await;
    if let Err(e) = res {
        tracing::debug!("Camera #{cam_id}: gagal mengirim /api/internal/detection-stats: {e}");
    }
}

async fn flush_rejection_logs_if_due(
    state: &AppState,
    client: &reqwest::Client,
    now_sec: f64,
    m: &mut CameraWorkerMetrics,
) {
    if m.rejection_pending.is_empty() {
        return;
    }
    if m.rejection_pending.len() < 25 && (now_sec - m.last_rejection_flush_sec) < 2.0 {
        return;
    }
    m.last_rejection_flush_sec = now_sec;
    let batch = std::mem::take(&mut m.rejection_pending);
    let url = state.backend_url.read().await.clone();
    spawn_post_rejection_logs(url, state.internal_token.clone(), client.clone(), batch);
}

fn draw_rect_outline(img: &mut RgbImage, bbox: [f32; 4], color: Rgb<u8>) {
    let w = img.width() as i32;
    let h = img.height() as i32;
    if w < 4 || h < 4 {
        return;
    }
    let x1 = (bbox[0].floor() as i32).clamp(0, w - 1);
    let y1 = (bbox[1].floor() as i32).clamp(0, h - 1);
    let x2 = (bbox[2].ceil() as i32).clamp(x1, w - 1);
    let y2 = (bbox[3].ceil() as i32).clamp(y1, h - 1);
    for t in 0..3 {
        let lx = (x1 + t).clamp(0, w - 1);
        let rx = (x2 - t).clamp(0, w - 1);
        let ty = (y1 + t).clamp(0, h - 1);
        let by = (y2 - t).clamp(0, h - 1);
        for x in lx..=rx {
            img.put_pixel(x as u32, ty as u32, color);
            img.put_pixel(x as u32, by as u32, color);
        }
        for y in ty..=by {
            img.put_pixel(lx as u32, y as u32, color);
            img.put_pixel(rx as u32, y as u32, color);
        }
    }
}

fn save_debug_detection_png(
    debug_dir: &Path,
    cam_id: i64,
    now_ms: u64,
    rgb: &RgbImage,
    bboxes: &[[f32; 4]],
) {
    if std::fs::create_dir_all(debug_dir).is_err() {
        return;
    }
    let mut annotated = rgb.clone();
    for &b in bboxes {
        draw_rect_outline(&mut annotated, b, Rgb([16, 220, 120]));
    }
    let out_path = debug_dir.join(format!("cam{cam_id}_{now_ms}.png"));
    let _ = annotated.save_with_format(&out_path, ImageFormat::Png);

    if let Ok(rd) = std::fs::read_dir(debug_dir) {
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) != Some("png") {
                    return None;
                }
                let mtime = e.metadata().ok()?.modified().ok()?;
                Some((mtime, p))
            })
            .collect();
        if files.len() > 30 {
            files.sort_by_key(|(t, _)| *t);
            for (_, p) in files.iter().take(files.len() - 30) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_face_event(
    state: &AppState,
    client: &reqwest::Client,
    url: &str,
    cam_id: i64,
    tid: u64,
    now_sec: f64,
    recognized_id: Option<i64>,
    similarity: f32,
    cand: &TrackCandidate,
    jpeg_quality: u8,
    metrics: &mut CameraWorkerMetrics,
) {
    if now_sec - metrics.last_storage_check_sec >= 15.0 {
        metrics.last_storage_check_sec = now_sec;
        metrics.cached_storage_paused_90 = is_snapshot_storage_paused(&state.data_dir);
    }

    let mut snapshot_rel_path: Option<String> = None;
    if cand.snapshot_gate_ok && !metrics.cached_storage_paused_90 {
        if let Some(crop_img) = &cand.portrait_crop {
            let now_ms = (now_sec * 1000.0).round() as u64;
            let snap_name = format!("cam{cam_id}_t{tid}_{now_ms}.jpg");
            let snap_dir = state.data_dir.join("snapshots");
            let _ = std::fs::create_dir_all(&snap_dir);
            if save_face_crop_atomic(crop_img, &snap_dir.join(&snap_name), jpeg_quality) {
                snapshot_rel_path = Some(format!("/data/snapshots/{snap_name}"));
            }
        }
    }

    if recognized_id.is_none() && snapshot_rel_path.is_none() {
        // Klaster anonim tidak dibuat bila penyimpanan >= 90% atau foto gagal Snapshot Gate
        return;
    }

    let resp = client
        .post(format!("{url}/api/internal/face-event"))
        .header("X-Internal-Token", &state.internal_token)
        .json(&serde_json::json!({
            "camera_id": cam_id,
            "track_id": tid,
            "student_id": recognized_id,
            "similarity": similarity,
            "confidence": cand.confidence,
            "quality_score": cand.quality_score,
            "face_h_px": cand.face_h_px,
            "ioi_px": cand.ioi_px,
            "bbox": cand.bbox,
            "from_roi": cand.from_roi,
            "embedding": cand.embedding,
            "snapshot_rel_path": snapshot_rel_path,
        }))
        .send()
        .await;

    match resp {
        Ok(r) => {
            let status = r.status();
            let body = r.json::<serde_json::Value>().await.unwrap_or_default();
            if status.is_success() {
                if body.get("skipped").and_then(|v| v.as_bool()) == Some(true) {
                    tracing::warn!(
                        "Camera #{cam_id}: /api/internal/face-event dilewati backend: {}",
                        body.get("reason").and_then(|v| v.as_str()).unwrap_or("unknown")
                    );
                } else {
                    metrics.last_detect_at = Some(now_wib_str());
                    if recognized_id.is_some() {
                        metrics.matched_dispatched += 1;
                    } else {
                        metrics.anonymous_dispatched += 1;
                    }
                    tracing::info!(
                        "Camera #{cam_id}: face-event terkirim (tid={tid}, student_id={:?}, cluster_id={}, q={:.3}, face_h={:.0}px, ioi={:.1}px, sim={:.3})",
                        recognized_id,
                        body.get("cluster_id")
                            .or_else(|| body.get("anonymous_cluster_id"))
                            .and_then(|v| v.as_i64())
                            .map(|id| id.to_string())
                            .unwrap_or_else(|| "-".to_string()),
                        cand.quality_score,
                        cand.face_h_px,
                        cand.ioi_px,
                        similarity
                    );
                }
            } else {
                tracing::warn!(
                    "Camera #{cam_id}: /api/internal/face-event HTTP {}: {}",
                    status.as_u16(),
                    body
                );
            }
        }
        Err(e) => {
            tracing::warn!("Camera #{cam_id}: gagal kirim /api/internal/face-event: {e}");
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn flush_exited_tracks(
    state: &AppState,
    client: &reqwest::Client,
    url: &str,
    cam_id: i64,
    now_sec: f64,
    exited_tids: Vec<u64>,
    tracker: &mut IoUTracker,
    vote_buf: &mut TrackVoteBuffer,
    best_of_n: &mut BestOfNBuffer,
    jpeg_quality: u8,
    student_cooldown_sec: f64,
    anon_cooldown_sec: f64,
    vote_window_sec: f64,
    metrics: &mut CameraWorkerMetrics,
) {
    for etid in exited_tids {
        let partial_vote = vote_buf.peek_unconfirmed_vote(etid);
        vote_buf.remove_track(etid);
        let (best_cand_opt, pending_student) = best_of_n.drain_on_exit(etid);
        if pending_student.is_none() {
            if let Some((v_sid, v_count)) = partial_vote {
                if v_count < 2 {
                    metrics.push_rejection(
                        now_sec,
                        cam_id,
                        etid,
                        "VOTING",
                        "ROI_320",
                        "vote_insufficient_on_exit",
                        "Vote Belum Terpenuhi Saat Tracklet Keluar",
                        v_count as f64,
                        2.0,
                        "<",
                        "votes",
                        serde_json::json!({
                            "track_id": etid,
                            "student_id": v_sid,
                            "votes": v_count,
                            "min_votes": 2,
                            "vote_window_sec": vote_window_sec,
                        }),
                        format!(
                            "Track #{etid} keluar frame sebelum 2 vote terpenuhi (hanya {v_count}/2 vote untuk siswa #{v_sid} dalam {vote_window_sec:.1}s)."
                        ),
                    );
                }
            }
        }
        let Some(cand) = best_cand_opt else {
            continue;
        };
        if let Some((sid, sim)) = pending_student {
            if tracker.can_dispatch_kind(etid, now_sec, true, student_cooldown_sec, anon_cooldown_sec)
            {
                tracker.mark_dispatched_kind(etid, now_sec, true);
                dispatch_face_event(
                    state,
                    client,
                    url,
                    cam_id,
                    etid,
                    now_sec,
                    Some(sid),
                    sim,
                    &cand,
                    jpeg_quality,
                    metrics,
                )
                .await;
            }
        } else if cand.snapshot_gate_ok
            && tracker.can_dispatch_kind(
                etid,
                now_sec,
                false,
                student_cooldown_sec,
                anon_cooldown_sec,
            )
        {
            tracker.mark_dispatched_kind(etid, now_sec, false);
            dispatch_face_event(
                state,
                client,
                url,
                cam_id,
                etid,
                now_sec,
                None,
                0.0,
                &cand,
                jpeg_quality,
                metrics,
            )
            .await;
        }
    }
}

#[derive(Clone, Copy)]
struct RuntimeCameraKnobs {
    student_cooldown_sec: f64,
    anon_cooldown_sec: f64,
    scrfd_interval: u64,
    discovery_interval: u64,
    track_ttl: f64,
    idle_heartbeat_sec: f64,
    roi_half_w: f32,
    roi_half_h: f32,
}

fn runtime_camera_knobs() -> &'static RuntimeCameraKnobs {
    static KNOBS: std::sync::OnceLock<RuntimeCameraKnobs> = std::sync::OnceLock::new();
    KNOBS.get_or_init(|| RuntimeCameraKnobs {
        student_cooldown_sec: env_f64("STUDENT_TRACK_COOLDOWN_SEC")
            .unwrap_or(DEFAULT_STUDENT_COOLDOWN_SEC)
            .clamp(3.0, 60.0),
        anon_cooldown_sec: env_f64("ANON_TRACK_COOLDOWN_SEC")
            .unwrap_or(DEFAULT_ANON_COOLDOWN_SEC)
            .clamp(1.0, 30.0),
        scrfd_interval: std::env::var("SCRFD_FRAME_INTERVAL")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(3)
            .clamp(1, 8),
        discovery_interval: std::env::var("SCRFD_ACTIVE_DISCOVERY_INTERVAL")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(15),
        track_ttl: env_f64("TRACKER_TTL_SEC").unwrap_or(1.0).clamp(0.6, 2.0),
        idle_heartbeat_sec: env_f64("SCRFD_IDLE_HEARTBEAT_SEC")
            .unwrap_or(2.5)
            .clamp(0.4, 5.0),
        roi_half_w: env_f32("SCRFD_ROI_HALF_W")
            .unwrap_or(300.0)
            .clamp(160.0, 640.0),
        roi_half_h: env_f32("SCRFD_ROI_HALF_H")
            .unwrap_or(400.0)
            .clamp(180.0, 720.0),
    })
}

#[allow(clippy::too_many_arguments)]
async fn process_camera_rgb_frame(
    state: &AppState,
    cam: &CameraItem,
    fps: u32,
    req_cap_w: u32,
    ingest_mode: &str,
    rgb: &Arc<RgbImage>,
    tracker: &mut IoUTracker,
    vote_buf: &mut TrackVoteBuffer,
    best_of_n: &mut BestOfNBuffer,
    client: &reqwest::Client,
    metrics: &mut CameraWorkerMetrics,
) {
    let cam_id = cam.id;
    let now_sec = now_epoch_sec();
    let now_wib = now_wib_str();
    metrics.frames_decoded += 1;
    metrics.frame_seq += 1;
    metrics.last_frame_at = Some(now_wib.clone());

    let dt_fps = now_sec - metrics.last_fps_log_sec;
    if dt_fps >= 3.0 && metrics.measured_fps <= 0.0 {
        let delta_frames = metrics.frames_decoded.saturating_sub(metrics.last_fps_frames);
        metrics.measured_fps = (delta_frames as f64) / dt_fps.max(0.1);
    }
    if dt_fps >= 10.0 {
        let delta_frames = metrics.frames_decoded.saturating_sub(metrics.last_fps_frames);
        let eff_fps = (delta_frames as f64) / dt_fps.max(0.1);
        metrics.measured_fps = eff_fps;
        let scrfd_10s = std::mem::replace(&mut metrics.scrfd_runs_10s, 0);
        let motion_10s = std::mem::replace(&mut metrics.motion_hits_10s, 0);
        let should_log = metrics.last_fps_frames == 0 || ((now_sec as u64) / 60 != (metrics.last_fps_log_sec as u64) / 60);
        if should_log {
            tracing::info!(
                "Camera #{cam_id}: effective_fps={eff_fps:.2} ({}x{}, frames_decoded_10s={delta_frames}, scrfd_10s={scrfd_10s}, motion_10s={motion_10s}, total_decoded={}, detector={}, runtime={}, active_tracks={})",
                rgb.width(),
                rgb.height(),
                metrics.frames_decoded,
                state.detector_name,
                state.detector_runtime,
                if tracker.has_active_tracks() { "active" } else { "idle" }
            );
        }
        metrics.last_fps_log_sec = now_sec;
        metrics.last_fps_frames = metrics.frames_decoded;
    }

    let mut cfg = state.quality_cfg.read().await.clone();
    let s_raw_now = state.settings_raw.read().await.clone();
    let cam_min_face = cam.min_face_size.unwrap_or(cfg.min_face_size).max(16.0);
    let cam_max_face = cam.max_face_size.unwrap_or(cfg.max_face_size);
    let scale_ratio = if req_cap_w == 0 {
        1.0
    } else {
        let nom_w = parse_camera_width(cam.resolusi.as_deref());
        if nom_w > 0.0 && (rgb.width() as f32) < nom_w {
            ((rgb.width() as f32) / nom_w).clamp(0.1, 1.0)
        } else {
            1.0
        }
    };
    cfg.min_face_size = (cam_min_face * scale_ratio).max(16.0);
    cfg.min_face_size_snapshot_px = (cfg.min_face_size_snapshot_px * scale_ratio).max(48.0);
    if cam_max_face > 0.0 {
        cfg.max_face_size = (cam_max_face * scale_ratio).max(cfg.min_face_size);
    } else {
        cfg.max_face_size = 0.0;
    }

    let knobs = runtime_camera_knobs();
    let student_cooldown_sec = knobs.student_cooldown_sec;
    let anon_cooldown_sec = knobs.anon_cooldown_sec;
    let scrfd_interval = knobs.scrfd_interval;
    let discovery_interval = knobs.discovery_interval;

    let url = state.backend_url.read().await.clone();
    let track_ttl = knobs.track_ttl;

    // Tier 1: Update & prediksi posisi ByteTrack tiap frame (~1-2ms) + flush tracklet yang keluar
    let (active_preds, exited_on_tick) = tracker.predict_and_expire(now_sec, Some(track_ttl));
    if !exited_on_tick.is_empty() {
        flush_exited_tracks(
            state,
            client,
            &url,
            cam_id,
            now_sec,
            exited_on_tick,
            tracker,
            vote_buf,
            best_of_n,
            s_raw_now.capture_jpeg_quality,
            student_cooldown_sec,
            anon_cooldown_sec,
            s_raw_now.vote_window_sec,
            metrics,
        )
        .await;
    }

    let idle_heartbeat_sec = knobs.idle_heartbeat_sec;
    let cur_luma = compute_luma_grid_signature(rgb);
    let motion_detected = metrics
        .last_idle_luma
        .as_ref()
        .map(|prev| has_idle_motion(prev, &cur_luma))
        .unwrap_or(true);
    metrics.last_idle_luma = Some(cur_luma);
    if motion_detected {
        metrics.motion_hits_10s += 1;
    }

    let needs_roi_refine = active_preds.iter().any(|(_, _, refine)| *refine);
    let discovery_due = if active_preds.is_empty() {
        let static_to_motion = motion_detected && !metrics.was_idle_motion;
        let interval_hit = motion_detected && (metrics.frame_seq % scrfd_interval == 0);
        let heartbeat_due = (now_sec - metrics.last_discovery_sec) >= idle_heartbeat_sec;
        metrics.was_idle_motion = motion_detected;
        static_to_motion || interval_hit || heartbeat_due
    } else {
        metrics.was_idle_motion = true;
        false
    };

    let run_scrfd = discovery_due
        || (!active_preds.is_empty()
            && (needs_roi_refine || (metrics.frame_seq % scrfd_interval == 0)));

    if !run_scrfd {
        flush_detection_stats_if_due(state, client, cam_id, now_sec, metrics).await;
        flush_rejection_logs_if_due(state, client, now_sec, metrics).await;
        if now_sec - metrics.last_hb_sec >= 10.0 {
            metrics.last_hb_sec = now_sec;
            send_online_heartbeat(state, client, cam_id, fps, ingest_mode, metrics).await;
        }
        return;
    }
    metrics.scrfd_runs_10s += 1;

    let run_full_scan = active_preds.is_empty()
        || (!needs_roi_refine && discovery_interval > 0 && (metrics.frame_seq % discovery_interval == 0));
    if run_full_scan {
        metrics.last_discovery_sec = now_sec;
    }

    let roi_half_w = knobs.roi_half_w;
    let roi_half_h = knobs.roi_half_h;

    let active_rois: Vec<RoiTarget> = if run_full_scan {
        Vec::new()
    } else {
        let keepalive_step = scrfd_interval.max(1) * 2;
        let mut prioritized: Vec<(u8, RoiTarget)> = active_preds
            .iter()
            .filter_map(|(tid, pred_box, refine)| {
                let in_cd = tracker.is_in_student_cooldown(*tid, now_sec, student_cooldown_sec);
                if in_cd && !*refine && (metrics.frame_seq % keepalive_step != 0) {
                    return None;
                }
                let rect = compute_roi_around_bbox(
                    pred_box.as_array(),
                    rgb.width(),
                    rgb.height(),
                    roi_half_w,
                    roi_half_h,
                )?;
                let prio = if !in_cd && *refine {
                    0
                } else if !in_cd {
                    1
                } else {
                    2
                };
                Some((
                    prio,
                    RoiTarget {
                        rect,
                        track_bbox: pred_box.as_array(),
                        in_student_cooldown: in_cd,
                    },
                ))
            })
            .collect();
        prioritized.sort_by_key(|(prio, _)| *prio);
        prioritized.into_iter().take(6).map(|(_, t)| t).collect()
    };

    if !run_full_scan && active_rois.is_empty() {
        flush_detection_stats_if_due(state, client, cam_id, now_sec, metrics).await;
        flush_rejection_logs_if_due(state, client, now_sec, metrics).await;
        if now_sec - metrics.last_hb_sec >= 10.0 {
            metrics.last_hb_sec = now_sec;
            send_online_heartbeat(state, client, cam_id, fps, ingest_mode, metrics).await;
        }
        return;
    }

    let analyze_res = state
        .pipeline_pool
        .analyze_rtsp_pass(rgb, &cfg, &active_rois, run_full_scan)
        .await;

    let (faces, ran_roi_pass) = match analyze_res {
        Ok((f, _, stats, ran_roi, rejections)) => {
            metrics.raw_faces_seen += stats.total_raw;
            let dropped_here = stats.dropped_confidence
                + stats.dropped_landmark
                + stats.dropped_size
                + stats.dropped_blur
                + stats.dropped_dark
                + stats.dropped_pose;
            metrics.dropped_filter += dropped_here;
            metrics.accumulate_gate_stats(&stats);
            metrics.push_pipeline_rejections(now_sec, cam_id, &rejections);

            if stats.total_raw > 0 && f.is_empty() && now_sec - metrics.last_drop_log_sec >= 15.0 {
                metrics.last_drop_log_sec = now_sec;
                tracing::info!(
                    "Camera #{cam_id} ({}x{}, min_track={:.0}px, roi={}): {} wajah mentah ditolak [size={}, blur={}, dark={}, pose={}, conf={}, lmk={}]",
                    rgb.width(),
                    rgb.height(),
                    cfg.min_face_size,
                    ran_roi,
                    stats.total_raw,
                    stats.dropped_size,
                    stats.dropped_blur,
                    stats.dropped_dark,
                    stats.dropped_pose,
                    stats.dropped_confidence,
                    stats.dropped_landmark
                );
            }
            (f, ran_roi)
        }
        Err(e) => {
            tracing::warn!("Camera #{cam_id}: face pipeline error: {e}");
            flush_detection_stats_if_due(state, client, cam_id, now_sec, metrics).await;
            flush_rejection_logs_if_due(state, client, now_sec, metrics).await;
            if now_sec - metrics.last_hb_sec >= 10.0 {
                metrics.last_hb_sec = now_sec;
                send_online_heartbeat(state, client, cam_id, fps, ingest_mode, metrics).await;
            }
            return;
        }
    };

    if s_raw_now.debug_detection && now_sec - metrics.last_debug_png_sec >= 30.0 {
        metrics.last_debug_png_sec = now_sec;
        let boxes_dbg: Vec<[f32; 4]> = faces.iter().map(|f| f.bbox).collect();
        let dir_dbg = state.debug_dir.clone();
        let rgb_dbg = Arc::clone(rgb);
        let ts_ms = (now_sec * 1000.0).round() as u64;
        tokio::task::spawn_blocking(move || {
            save_debug_detection_png(&dir_dbg, cam_id, ts_ms, &rgb_dbg, &boxes_dbg);
        });
    }

    if faces.is_empty() {
        flush_detection_stats_if_due(state, client, cam_id, now_sec, metrics).await;
        flush_rejection_logs_if_due(state, client, now_sec, metrics).await;
        if now_sec - metrics.last_hb_sec >= 10.0 {
            metrics.last_hb_sec = now_sec;
            send_online_heartbeat(state, client, cam_id, fps, ingest_mode, metrics).await;
        }
        return;
    }

    metrics.faces_detected_total += faces.len() as u64;
    metrics.last_face_at = Some(now_wib.clone());

    let valid_faces = rank_largest_and_best_faces(faces, 0.40);
    if valid_faces.is_empty() {
        flush_detection_stats_if_due(state, client, cam_id, now_sec, metrics).await;
        flush_rejection_logs_if_due(state, client, now_sec, metrics).await;
        if now_sec - metrics.last_hb_sec >= 10.0 {
            metrics.last_hb_sec = now_sec;
            send_online_heartbeat(state, client, cam_id, fps, ingest_mode, metrics).await;
        }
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
    let (tids, exited_after_match) =
        tracker.assign_tracks_with_exited(&boxes, now_sec, Some(track_ttl), ran_roi_pass);

    if !exited_after_match.is_empty() {
        flush_exited_tracks(
            state,
            client,
            &url,
            cam_id,
            now_sec,
            exited_after_match,
            tracker,
            vote_buf,
            best_of_n,
            s_raw_now.capture_jpeg_quality,
            student_cooldown_sec,
            anon_cooldown_sec,
            s_raw_now.vote_window_sec,
            metrics,
        )
        .await;
    }

    // Full-frame discovery pass TIDAK BOLEH dipakai untuk face_h/IOI gate snapshot atau ArcFace
    if !ran_roi_pass {
        flush_detection_stats_if_due(state, client, cam_id, now_sec, metrics).await;
        flush_rejection_logs_if_due(state, client, now_sec, metrics).await;
        if now_sec - metrics.last_hb_sec >= 10.0 {
            metrics.last_hb_sec = now_sec;
            send_online_heartbeat(state, client, cam_id, fps, ingest_mode, metrics).await;
        }
        return;
    }

    vote_buf.clear_expired(now_sec, s_raw_now.vote_window_sec);
    let index_len = state.gallery_index.len();

    for (f, tid) in valid_faces.iter().zip(tids.into_iter()) {
        if !f.from_roi || f.embedding.len() != 512 {
            continue;
        }

        let portrait_crop = if f.snapshot_gate_ok {
            crop_portrait_for_buffer(rgb, f.bbox)
        } else {
            None
        };

        best_of_n.push(
            tid,
            TrackCandidate {
                frame_id: metrics.frame_seq,
                ts_sec: now_sec,
                bbox: f.bbox,
                from_roi: f.from_roi,
                face_h_px: f.face_h_px,
                ioi_px: f.ioi_px,
                confidence: f.confidence,
                quality_score: f.quality_score,
                lap_var: f.lap_var,
                yaw_deg: f.yaw_deg,
                pitch_deg: f.pitch_deg,
                roll_deg: f.roll_deg,
                embedding: f.embedding.clone(),
                snapshot_gate_ok: f.snapshot_gate_ok,
                portrait_crop,
            },
        );

        let (adaptive_ok, rec_thresh, band_label) = resolve_adaptive_threshold(f.quality_score, &cfg);
        if !adaptive_ok {
            metrics.push_rejection(
                now_sec,
                cam_id,
                tid,
                "MATCHING",
                "ROI_320",
                "adaptive_quality_too_low",
                "Kualitas Kandidat Terlalu Rendah untuk Matching 1:N",
                f.quality_score as f64,
                0.50,
                "<",
                "score",
                serde_json::json!({
                    "track_id": tid,
                    "quality": (f.quality_score * 1000.0).round() / 1000.0,
                    "face_h_px": f.face_h_px.round(),
                    "blur": (f.lap_var * 10.0).round() / 10.0,
                    "band": band_label,
                }),
                format!(
                    "Track #{tid}: quality {:.3} < 0.500 (band={band_label}), pencocokan 1:N dilewati.",
                    f.quality_score
                ),
            );
            continue;
        }

        let (m, gallery_non_empty) = if index_len > 0 {
            let hnsw_candidates = state.gallery_index.search(&f.embedding, 5);
            if let Some(outcome) = evaluate_hnsw_match(
                &hnsw_candidates,
                index_len,
                rec_thresh,
                s_raw_now.match_margin_min,
            ) {
                (outcome, true)
            } else {
                let gallery_guard = state.gallery.read().await;
                (
                    match_1_to_n(
                        &f.embedding,
                        &gallery_guard,
                        rec_thresh,
                        s_raw_now.match_margin_min,
                    ),
                    !gallery_guard.is_empty(),
                )
            }
        } else {
            let gallery_guard = state.gallery.read().await;
            (
                match_1_to_n(
                    &f.embedding,
                    &gallery_guard,
                    rec_thresh,
                    s_raw_now.match_margin_min,
                ),
                !gallery_guard.is_empty(),
            )
        };

        tracing::debug!(
            "Camera #{}: ROI candidate tid={} h={:.0}px ioi={:.1}px q={:.3} gate_ok={} best_id={:?} sim={:.3}",
            cam_id,
            tid,
            f.face_h_px,
            f.ioi_px,
            f.quality_score,
            f.snapshot_gate_ok,
            m.best_id,
            m.best_similarity
        );

        if m.best_id.is_none() && gallery_non_empty {
            match m.reject_reason {
                Some("below_threshold") => {
                    metrics.push_rejection(
                        now_sec,
                        cam_id,
                        tid,
                        "MATCHING",
                        "ROI_320",
                        "match_below_threshold",
                        "Cosine Similarity di Bawah Ambang Pengenalan",
                        m.best_similarity as f64,
                        rec_thresh as f64,
                        "<",
                        "cos",
                        serde_json::json!({
                            "track_id": tid,
                            "top1_sim": (m.best_similarity * 1000.0).round() / 1000.0,
                            "top2_sim": (m.second_similarity * 1000.0).round() / 1000.0,
                            "margin": (m.margin * 1000.0).round() / 1000.0,
                            "rec_thresh": (rec_thresh * 1000.0).round() / 1000.0,
                            "quality": (f.quality_score * 1000.0).round() / 1000.0,
                            "band": band_label,
                        }),
                        format!(
                            "Track #{tid}: Top-1 cosine {:.3} < threshold efektif {:.3} (band={band_label}, q={:.3}).",
                            m.best_similarity, rec_thresh, f.quality_score
                        ),
                    );
                }
                Some("ambiguous_margin") => {
                    metrics.push_rejection(
                        now_sec,
                        cam_id,
                        tid,
                        "MATCHING",
                        "ROI_320",
                        "match_ambiguous_margin",
                        "Margin Top-1 vs Top-2 Terlalu Rapat (Ambigu)",
                        m.margin as f64,
                        s_raw_now.match_margin_min as f64,
                        "<",
                        "cos",
                        serde_json::json!({
                            "track_id": tid,
                            "top1_sim": (m.best_similarity * 1000.0).round() / 1000.0,
                            "top2_sim": (m.second_similarity * 1000.0).round() / 1000.0,
                            "margin": (m.margin * 1000.0).round() / 1000.0,
                            "rec_thresh": (rec_thresh * 1000.0).round() / 1000.0,
                            "quality": (f.quality_score * 1000.0).round() / 1000.0,
                        }),
                        format!(
                            "Track #{tid}: selisih Top-1 ({:.3}) dan Top-2 ({:.3}) = {:.3} < margin minimal {:.3}.",
                            m.best_similarity, m.second_similarity, m.margin, s_raw_now.match_margin_min
                        ),
                    );
                }
                _ => {}
            }
        }

        if let Some(sid) = m.best_id {
            if !tracker.can_dispatch_kind(tid, now_sec, true, student_cooldown_sec, anon_cooldown_sec)
            {
                continue;
            }
            if m.best_similarity < s_raw_now.vote_threshold {
                metrics.push_rejection(
                    now_sec,
                    cam_id,
                    tid,
                    "VOTING",
                    "ROI_320",
                    "vote_similarity_too_low",
                    "Similarity di Bawah Ambang Konfirmasi Vote",
                    m.best_similarity as f64,
                    s_raw_now.vote_threshold as f64,
                    "<",
                    "cos",
                    serde_json::json!({
                        "track_id": tid,
                        "student_id": sid,
                        "top1_sim": (m.best_similarity * 1000.0).round() / 1000.0,
                        "quality": (f.quality_score * 1000.0).round() / 1000.0,
                    }),
                    format!(
                        "Track #{tid} (siswa #{sid}): cosine {:.3} < vote_threshold {:.3}.",
                        m.best_similarity, s_raw_now.vote_threshold
                    ),
                );
            }
            let (confirmed, _) = vote_buf.record_and_evaluate(
                tid,
                metrics.frame_seq,
                sid,
                m.best_similarity,
                now_sec,
                s_raw_now.vote_threshold,
                s_raw_now.vote_window_sec,
                2,
            );
            if confirmed {
                best_of_n.set_pending_student(tid, sid, m.best_similarity);
            }
            if let Some((psid, psim)) = best_of_n.pending_student(tid) {
                if let Some(best_cand) = best_of_n.take_best_snapshot_candidate(tid) {
                    tracker.mark_dispatched_kind(tid, now_sec, true);
                    dispatch_face_event(
                        state,
                        client,
                        &url,
                        cam_id,
                        tid,
                        now_sec,
                        Some(psid),
                        psim,
                        &best_cand,
                        s_raw_now.capture_jpeg_quality,
                        metrics,
                    )
                    .await;
                }
            }
        } else if tracker.can_dispatch_kind(
            tid,
            now_sec,
            false,
            student_cooldown_sec,
            anon_cooldown_sec,
        ) && best_of_n.pending_student(tid).is_none()
            && best_of_n.has_snapshot_candidate(tid)
            && best_of_n.roi_sample_count(tid) >= 3
        {
            if let Some(best_cand) = best_of_n.take_best_snapshot_candidate(tid) {
                tracker.mark_dispatched_kind(tid, now_sec, false);
                dispatch_face_event(
                    state,
                    client,
                    &url,
                    cam_id,
                    tid,
                    now_sec,
                    None,
                    0.0,
                    &best_cand,
                    s_raw_now.capture_jpeg_quality,
                    metrics,
                )
                .await;
            }
        }
    }

    flush_detection_stats_if_due(state, client, cam_id, now_sec, metrics).await;
    flush_rejection_logs_if_due(state, client, now_sec, metrics).await;
    if now_sec - metrics.last_hb_sec >= 10.0 {
        metrics.last_hb_sec = now_sec;
        send_online_heartbeat(state, client, cam_id, fps, ingest_mode, metrics).await;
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
    let fps = cam.fps.unwrap_or(6).clamp(1, 15);
    let mut tracker = IoUTracker::new(0.25, 2.5, DEFAULT_STUDENT_COOLDOWN_SEC);
    let mut vote_buf = TrackVoteBuffer::new();
    let mut best_of_n = BestOfNBuffer::new(12);
    let client = state.http_client.clone();
    let mut metrics = CameraWorkerMetrics::new(now_epoch_sec());
    let mut use_ffmpeg = false;
    let mut consecutive_reconnects: u32 = 0;

    while !*stop_rx.borrow() {
        let session_frames_before = metrics.frames_decoded;
        let s_raw = state.settings_raw.read().await.clone();
        let req_cap_w = cam.capture_max_width.unwrap_or(s_raw.capture_max_width);
        let ingest_mode = if use_ffmpeg {
            match state.hw_profile.hwaccel_mode {
                "nvidia_cuda" => "ffmpeg_nvidia_cuda",
                "amd_vaapi" => "ffmpeg_amd_vaapi",
                "intel_vaapi" => "ffmpeg_intel_vaapi",
                _ => "ffmpeg_rtsp",
            }
        } else {
            "retina_h264"
        };

        let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<Arc<RgbImage>>(2);
        let mut producer_stop = stop_rx.clone();
        let rtsp_url_clone = cam.rtsp_url.clone();
        let hwaccel = state.hw_profile.ffmpeg_hwaccel;
        let hwaccel_device = state.hw_profile.ffmpeg_hwaccel_device.clone();
        let producer_handle = tokio::spawn(async move {
            if use_ffmpeg {
                rtsp::run_ffmpeg_rtsp_session(
                    cam_id,
                    &rtsp_url_clone,
                    fps,
                    req_cap_w,
                    hwaccel,
                    hwaccel_device.as_deref(),
                    &mut producer_stop,
                    frame_tx,
                )
                .await
            } else {
                rtsp::run_retina_h264_session(
                    cam_id,
                    &rtsp_url_clone,
                    fps,
                    req_cap_w,
                    &mut producer_stop,
                    frame_tx,
                )
                .await
            }
        });

        loop {
            let next_msg = tokio::select! {
                _ = async { drop(stop_rx.wait_for(|v| *v).await); } => None,
                msg = frame_rx.recv() => msg,
            };
            let Some(rgb) = next_msg else {
                break;
            };
            process_camera_rgb_frame(
                &state,
                &cam,
                fps,
                req_cap_w,
                ingest_mode,
                &rgb,
                &mut tracker,
                &mut vote_buf,
                &mut best_of_n,
                &client,
                &mut metrics,
            )
            .await;
        }
        drop(frame_rx);

        let outcome = producer_handle.await.unwrap_or_else(|e| {
            rtsp::RetinaOutcome::Reconnect(format!("RTSP ingest worker panic: {e}"))
        });
        if metrics.frames_decoded > session_frames_before.saturating_add(5) {
            consecutive_reconnects = 0;
        }

        match outcome {
            rtsp::RetinaOutcome::Stopped => return,
            rtsp::RetinaOutcome::FallbackFfmpeg(reason) => {
                tracing::warn!("Camera #{cam_id}: {reason}");
                use_ffmpeg = true;
                metrics.watchdog_restarts += 1;
                metrics.last_hb_sec = 0.0;
                tokio::select! {
                    _ = async { drop(stop_rx.wait_for(|v| *v).await); } => return,
                    _ = tokio::time::sleep(Duration::from_millis(300)) => {}
                }
            }
            rtsp::RetinaOutcome::Reconnect(reason) => {
                let backoff_sec = match consecutive_reconnects {
                    0 => 4,
                    1 => 8,
                    2 => 15,
                    _ => 30,
                };
                consecutive_reconnects = consecutive_reconnects.saturating_add(1);
                tracing::warn!(
                    "Camera #{cam_id} ({ingest_mode}): {reason}; reconnect dalam {backoff_sec} detik..."
                );
                metrics.watchdog_restarts += 1;
                send_camera_offline_heartbeat(&state, &client, cam_id, &reason).await;
                metrics.last_hb_sec = 0.0;
                tokio::select! {
                    _ = async { drop(stop_rx.wait_for(|v| *v).await); } => return,
                    _ = tokio::time::sleep(Duration::from_secs(backoff_sec)) => {}
                }
            }
            rtsp::RetinaOutcome::UnsupportedCodec(reason) => {
                tracing::error!("Camera #{cam_id}: {reason}");
                send_camera_offline_heartbeat(&state, &client, cam_id, &reason).await;
                metrics.last_hb_sec = 0.0;
                tokio::select! {
                    _ = async { drop(stop_rx.wait_for(|v| *v).await); } => return,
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

fn compute_portrait_crop_bounds(
    frame_w: u32,
    frame_h: u32,
    bbox: [f32; 4],
) -> Option<(u32, u32, u32, u32)> {
    let w = frame_w as f32;
    let h = frame_h as f32;
    let side = (bbox[2] - bbox[0]).max(bbox[3] - bbox[1]).max(4.0);
    let pad_x = side * 0.25;
    let pad_top = side * 0.35;
    let pad_bottom = side * 0.28;

    let x1 = (bbox[0] - pad_x).max(0.0).floor() as u32;
    let y1 = (bbox[1] - pad_top).max(0.0).floor() as u32;
    let x2 = (bbox[2] + pad_x).min(w).ceil() as u32;
    let y2 = (bbox[3] + pad_bottom).min(h).ceil() as u32;
    if x2 <= x1 + 4 || y2 <= y1 + 4 {
        return None;
    }
    Some((x1, y1, x2 - x1, y2 - y1))
}

fn crop_portrait_for_buffer(rgb: &RgbImage, bbox: [f32; 4]) -> Option<RgbImage> {
    let (x1, y1, cw, ch) = compute_portrait_crop_bounds(rgb.width(), rgb.height(), bbox)?;
    Some(image::imageops::crop_imm(rgb, x1, y1, cw, ch).to_image())
}

/// Menulis JPEG potret wajah secara atomik (tulis ke file sementara -> sync_all -> rename)
fn save_face_crop_atomic(crop: &RgbImage, out_path: &Path, jpeg_quality: u8) -> bool {
    let longest = crop.width().max(crop.height());
    let resized = if longest < 320 {
        let s = 320.0 / (longest as f32);
        image::imageops::resize(
            crop,
            ((crop.width() as f32) * s).round().max(2.0) as u32,
            ((crop.height() as f32) * s).round().max(2.0) as u32,
            FilterType::CatmullRom,
        )
    } else if longest > 640 {
        let s = 640.0 / (longest as f32);
        image::imageops::resize(
            crop,
            ((crop.width() as f32) * s).round().max(2.0) as u32,
            ((crop.height() as f32) * s).round().max(2.0) as u32,
            FilterType::Lanczos3,
        )
    } else {
        crop.clone()
    };

    let mut jpeg_buf: Vec<u8> = Vec::with_capacity(32 * 1024);
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
        &mut jpeg_buf,
        jpeg_quality.clamp(75, 95),
    );
    if resized.write_with_encoder(encoder).is_err() || jpeg_buf.is_empty() {
        return false;
    }

    let Some(parent) = out_path.parent() else {
        return false;
    };
    let fname = out_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("snap.jpg");
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(".tmp-{}-{}-{}", std::process::id(), ns, fname));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(&jpeg_buf)?;
        f.sync_all()?;
        std::fs::rename(&tmp_path, out_path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return false;
    }
    true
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

#[allow(dead_code)]
fn is_plausible_face(
    bbox: [f32; 4],
    _frame_w: u32,
    frame_h: u32,
    min_px: f32,
) -> Option<&'static str> {
    let bw = bbox[2] - bbox[0];
    let bh = bbox[3] - bbox[1];
    if bw < min_px || bh < min_px {
        return Some("too_small");
    }
    let ratio = bw / bh.max(1.0);
    if !(0.55..=1.55).contains(&ratio) {
        return Some("aspect_ratio");
    }
    let cy = ((bbox[1] + bbox[3]) * 0.5) / (frame_h.max(1) as f32);
    if !(0.04..=0.94).contains(&cy) {
        return Some("position_y");
    }
    if bh > (frame_h as f32) * 0.60 {
        return Some("too_large");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_portrait_crop_bounds_wide_and_clamped() {
        let bounds =
            compute_portrait_crop_bounds(1920, 1080, [800.0, 300.0, 1120.0, 620.0]).unwrap();
        assert_eq!(bounds, (720, 188, 480, 522));
    }

    #[test]
    fn test_atomic_jpeg_save_leaves_no_tmp_files() {
        let dir = std::env::temp_dir().join(format!("snap_atomic_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let crop = RgbImage::from_pixel(160, 180, Rgb([120, 110, 100]));
        let dest = dir.join("cam1_t1.jpg");
        assert!(save_face_crop_atomic(&crop, &dest, 92));
        assert!(dest.is_file());
        let left_tmp = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".tmp-"));
        assert!(!left_tmp);
        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn test_is_plausible_face_filters_non_face_regions() {
        assert_eq!(
            is_plausible_face([500.0, 300.0, 660.0, 480.0], 1920, 1080, 120.0),
            None
        );
        assert_eq!(
            is_plausible_face([0.0, 1000.0, 200.0, 1100.0], 1920, 1080, 120.0),
            Some("too_small")
        );
        assert_eq!(
            is_plausible_face([100.0, 960.0, 250.0, 1100.0], 1920, 1080, 120.0),
            Some("position_y")
        );
        assert_eq!(
            is_plausible_face([400.0, 100.0, 1100.0, 900.0], 1920, 1080, 120.0),
            Some("too_large")
        );
    }

    #[test]
    fn test_hnsw_match_evaluates_thresholds_and_margin_without_gallery_clone() {
        let m_ok = evaluate_hnsw_match(&[(10, 0.72), (11, 0.58)], 250, 0.60, 0.09).unwrap();
        assert_eq!(m_ok.best_id, Some(10));
        assert_eq!(m_ok.reject_reason, None);

        let m_low = evaluate_hnsw_match(&[(10, 0.55), (11, 0.40)], 250, 0.60, 0.09).unwrap();
        assert_eq!(m_low.best_id, None);
        assert_eq!(m_low.reject_reason, Some("below_threshold"));

        let m_amb = evaluate_hnsw_match(&[(10, 0.68), (11, 0.64)], 250, 0.60, 0.09).unwrap();
        assert_eq!(m_amb.best_id, None);
        assert_eq!(m_amb.reject_reason, Some("ambiguous_margin"));

        let m_empty = evaluate_hnsw_match(&[], 0, 0.60, 0.09).unwrap();
        assert_eq!(m_empty.best_id, None);
        assert_eq!(m_empty.reject_reason, None);

        assert!(evaluate_hnsw_match(&[], 50, 0.60, 0.09).is_none());
    }

    #[test]
    fn test_idle_luma_grid_distinguishes_static_scene_vs_localized_walk() {
        let base = RgbImage::from_pixel(640, 360, Rgb([90, 95, 100]));
        let slightly_noisy = RgbImage::from_pixel(640, 360, Rgb([91, 96, 101]));
        let mut with_person = base.clone();
        for y in 60..240 {
            for x in 240..360 {
                with_person.put_pixel(x, y, Rgb([195, 175, 165]));
            }
        }
        let g_base = compute_luma_grid_signature(&base);
        let g_noise = compute_luma_grid_signature(&slightly_noisy);
        let g_walk = compute_luma_grid_signature(&with_person);
        assert!(!has_idle_motion(&g_base, &g_noise));
        assert!(has_idle_motion(&g_base, &g_walk));
    }
}

struct FaceRollingLogState {
    logs_dir: PathBuf,
    active_path: PathBuf,
    file: Option<std::fs::File>,
    current_bytes: u64,
}

impl FaceRollingLogState {
    fn open_or_init(&mut self) {
        if self.file.is_some() {
            return;
        }
        let _ = std::fs::create_dir_all(&self.logs_dir);
        self.current_bytes = std::fs::metadata(&self.active_path)
            .map(|m| m.len())
            .unwrap_or(0);
        if let Ok(f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.active_path)
        {
            self.file = Some(f);
        }
    }

    fn rotate_if_needed(&mut self) {
        if self.current_bytes < 64 * 1024 * 1024 {
            return;
        }
        self.file.take();
        let stamp = Utc::now().format("%Y%m%d-%H%M%S-%3f").to_string();
        let rotated = self.logs_dir.join(format!("face-service.{stamp}.log"));
        let _ = std::fs::rename(&self.active_path, rotated);
        self.current_bytes = 0;
        self.open_or_init();
    }
}

#[derive(Clone)]
struct FaceRollingMakeWriter(Arc<std::sync::Mutex<FaceRollingLogState>>);

struct FaceRollingWriter(Arc<std::sync::Mutex<FaceRollingLogState>>);

impl Write for FaceRollingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stdout().write_all(buf);
        if let Ok(mut guard) = self.0.lock() {
            guard.open_or_init();
            if let Some(f) = guard.file.as_mut() {
                if f.write_all(buf).is_ok() {
                    guard.current_bytes = guard.current_bytes.saturating_add(buf.len() as u64);
                }
            }
            guard.rotate_if_needed();
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stdout().flush();
        if let Ok(mut guard) = self.0.lock() {
            if let Some(f) = guard.file.as_mut() {
                let _ = f.flush();
            }
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for FaceRollingMakeWriter {
    type Writer = FaceRollingWriter;
    fn make_writer(&'a self) -> Self::Writer {
        FaceRollingWriter(Arc::clone(&self.0))
    }
}

fn main() -> anyhow::Result<()> {
    let data_dir_log = PathBuf::from(
        std::env::var("DATA_DIR").unwrap_or_else(|_| "/app/data".to_string()),
    );
    let logs_dir = data_dir_log.join("logs");
    let mut init_state = FaceRollingLogState {
        active_path: logs_dir.join("face-service.log"),
        logs_dir,
        file: None,
        current_bytes: 0,
    };
    init_state.open_or_init();
    let log_writer = FaceRollingMakeWriter(Arc::new(std::sync::Mutex::new(init_state)));

    tracing_subscriber::fmt()
        .with_writer(log_writer)
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string()),
        )
        .init();

    let phys_cores = num_cpus::get_physical().max(1);
    let tokio_workers = std::env::var("FACE_TOKIO_WORKERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| phys_cores.clamp(2, 4))
        .clamp(1, 8);
    let pool_size = std::env::var("FACE_PIPELINE_POOL_SIZE")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| {
            if phys_cores >= 4 {
                2
            } else {
                1
            }
        })
        .max(1);
    let max_blocking = std::env::var("FACE_MAX_BLOCKING_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| (pool_size * 2 + 10).clamp(8, 20))
        .clamp(4, 32);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(tokio_workers)
        .max_blocking_threads(max_blocking)
        .thread_keep_alive(Duration::from_secs(15))
        .thread_name("face-rs")
        .enable_all()
        .build()?;

    rt.block_on(async_main(phys_cores, pool_size, tokio_workers, max_blocking))
}

async fn async_main(
    phys_cores: usize,
    pool_size: usize,
    tokio_workers: usize,
    max_blocking: usize,
) -> anyhow::Result<()> {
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
    let scrfd_path = std::env::var("SCRFD_DETECTOR_ONNX")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("{model_dir}/det_10g.onnx"));
    let lmk_path = std::env::var("MEDIAPIPE_LANDMARK_ONNX")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| format!("{model_dir}/face_landmark_192.onnx"));
    let arc_path = std::env::var("ARCFACE_ONNX")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| format!("{model_dir}/w600k_r50.onnx"));

    let data_dir = PathBuf::from(std::env::var("DATA_DIR").unwrap_or_else(|_| "/app/data".into()));
    let debug_dir = resolve_debug_detection_dir(&data_dir);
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

    let ffmpeg_bin = rtsp::resolve_ffmpeg_bin();
    let hw_profile = Arc::new(hardware::detect_hardware_profile(&ffmpeg_bin));

    let intra_threads = std::env::var("FACE_INTRA_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| (phys_cores / pool_size).clamp(2, 3))
        .max(1);
    let mut pipelines = Vec::with_capacity(pool_size);
    for _ in 0..pool_size {
        pipelines.push(FacePipeline::load(
            Some(&scrfd_path),
            &det_path,
            &lmk_path,
            &arc_path,
            intra_threads,
            full_range,
        )?);
    }
    let detector_name = pipelines[0].detector_name;
    let detector_runtime = pipelines[0].detector_runtime;
    let landmarker_loaded = pipelines[0].landmarker.has_landmark_model();
    let mut default_settings = BackendSettings::default();
    apply_backend_settings_env_overrides(&mut default_settings);
    let default_quality = QualityConfig::from(&default_settings);
    tracing::info!(
        "face-service-rs v4 hardware: cpu={}c/{}t, gpu={} ({}), hwaccel={}, tokio_workers={}, max_blocking={}, pool={}, intra_threads={}, runtime={}, capture_max_width={}, min_track={:.0}px, min_snap={:.0}px",
        hw_profile.cpu_physical_cores,
        hw_profile.cpu_logical_threads,
        hw_profile.gpu_vendor.as_str(),
        hw_profile.gpu_name,
        hw_profile.hwaccel_mode,
        tokio_workers,
        max_blocking,
        pool_size,
        intra_threads,
        detector_runtime,
        default_settings.capture_max_width,
        default_settings.min_face_size_tracking_px,
        default_settings.min_face_size_snapshot_px
    );

    let http_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(4)
        .build()
        .unwrap_or_default();

    let gallery_index = Arc::new(GalleryIndex::new()?);
    let state = AppState {
        pipeline_pool: Arc::new(PipelinePool::new(pipelines)),
        http_client,
        hw_profile,
        pipeline_pool_size: pool_size,
        detector_name,
        detector_runtime,
        landmarker_loaded,
        gallery: Arc::new(RwLock::new(Vec::new())),
        gallery_index,
        quality_cfg: Arc::new(RwLock::new(default_quality)),
        settings_raw: Arc::new(RwLock::new(default_settings)),
        backend_url: Arc::new(RwLock::new(backend_url.trim_end_matches('/').to_string())),
        backend_diag: Arc::new(RwLock::new((false, None))),
        camera_tasks: Arc::new(Mutex::new(HashMap::new())),
        internal_token,
        data_dir,
        debug_dir,
    };

    let bg_state = state.clone();
    tokio::spawn(async move {
        let mut startup_fast_retries = 0u32;
        loop {
            sync_gallery_and_settings(&bg_state).await;
            let _ = refresh_camera_workers(&bg_state).await;
            let (backend_ok, _) = *bg_state.backend_diag.read().await;
            let delay = if !backend_ok && startup_fast_retries < 15 {
                startup_fast_retries += 1;
                Duration::from_secs(2)
            } else {
                Duration::from_secs(30)
            };
            tokio::time::sleep(delay).await;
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
    tracing::info!(
        "face-service-rs ({detector_name}/{detector_runtime} + ArcFace 512-D) listening on http://{addr}"
    );
    axum::serve(listener, app).await?;
    Ok(())
}
