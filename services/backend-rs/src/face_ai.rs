use std::{
    collections::{HashMap, HashSet},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use chrono::{DateTime, Utc};
use image::{codecs::jpeg::JpegEncoder, imageops::FilterType};
use serde::{Deserialize, Serialize};
use url::Url;

pub const CLUSTER_MAX_HITS: usize = 5;
pub const STORED_SNAPSHOT_MAX_SIDE_PX: u32 = 640;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerCameraStat {
    pub camera_id: i64,
    pub nama_kamera: String,
    pub aktif: bool,
    pub connected: bool,
    pub fps: f64,
    pub target_fps: f64,
    pub frames_decoded: i64,
    pub raw_faces_seen: i64,
    pub dropped_filter: i64,
    pub faces_detected_total: i64,
    pub matched_dispatched: i64,
    pub anonymous_dispatched: i64,
    pub watchdog_restarts: i64,
    pub last_frame_at: Option<String>,
    pub last_face_at: Option<String>,
    pub last_detect_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CameraTelemetryPatch {
    pub connected: bool,
    pub last_error: Option<String>,
    pub fps: Option<f64>,
    pub target_fps: Option<f64>,
    pub frames_decoded: Option<i64>,
    pub raw_faces_seen: Option<i64>,
    pub dropped_filter: Option<i64>,
    pub faces_detected_total: Option<i64>,
    pub matched_dispatched: Option<i64>,
    pub anonymous_dispatched: Option<i64>,
    pub watchdog_restarts: Option<i64>,
    pub last_frame_at: Option<Option<String>>,
    pub last_face_at: Option<Option<String>>,
    pub last_detect_at: Option<Option<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct StoredCameraTelemetry {
    pub connected: bool,
    pub last_error: Option<String>,
    pub fps: f64,
    pub target_fps: Option<f64>,
    pub frames_decoded: i64,
    pub raw_faces_seen: i64,
    pub dropped_filter: i64,
    pub faces_detected_total: i64,
    pub matched_dispatched: i64,
    pub anonymous_dispatched: i64,
    pub watchdog_restarts: i64,
    pub last_frame_at: Option<String>,
    pub last_face_at: Option<String>,
    pub last_detect_at: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FaceRuntimeInner {
    pub python_active: bool,
    pub python_model_loaded: bool,
    pub python_gallery_synced: bool,
    pub backend_url: Option<String>,
    pub backend_error: Option<String>,
    pub detector_name: Option<String>,
    pub detector_runtime: Option<String>,
    pub camera_telemetry: HashMap<i64, StoredCameraTelemetry>,
    pub last_camera_db_persist_ms: HashMap<i64, i64>,
    pub panggil_cooldown_ms: HashMap<String, i64>,
}

#[derive(Clone, Default)]
pub struct FaceRuntimeState {
    pub inner: Arc<Mutex<FaceRuntimeInner>>,
}

impl FaceRuntimeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update_camera_telemetry(&self, camera_id: i64, patch: CameraTelemetryPatch) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.camera_telemetry.entry(camera_id).or_default();
        entry.connected = patch.connected;
        entry.last_error = patch.last_error;
        if let Some(v) = patch.fps {
            entry.fps = v;
        }
        if let Some(v) = patch.target_fps {
            entry.target_fps = Some(v);
        }
        if let Some(v) = patch.frames_decoded {
            entry.frames_decoded = v;
        }
        if let Some(v) = patch.raw_faces_seen {
            entry.raw_faces_seen = v;
        }
        if let Some(v) = patch.dropped_filter {
            entry.dropped_filter = v;
        }
        if let Some(v) = patch.faces_detected_total {
            entry.faces_detected_total = v;
        }
        if let Some(v) = patch.matched_dispatched {
            entry.matched_dispatched = v;
        }
        if let Some(v) = patch.anonymous_dispatched {
            entry.anonymous_dispatched = v;
        }
        if let Some(v) = patch.watchdog_restarts {
            entry.watchdog_restarts = v;
        }
        if let Some(v) = patch.last_frame_at {
            entry.last_frame_at = v;
        }
        if let Some(v) = patch.last_face_at {
            entry.last_face_at = v;
        }
        if let Some(v) = patch.last_detect_at {
            entry.last_detect_at = v;
        }
    }

    pub fn should_persist_heartbeat(&self, camera_id: i64, status_changed: bool, now_ms: i64) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let last = guard
            .last_camera_db_persist_ms
            .get(&camera_id)
            .copied()
            .unwrap_or(0);
        if status_changed || now_ms - last >= 120_000 {
            guard.last_camera_db_persist_ms.insert(camera_id, now_ms);
            true
        } else {
            false
        }
    }

    pub fn set_python_online(&self, online: bool, model_loaded: bool) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.python_active = online;
        guard.python_model_loaded = online && model_loaded;
        if !online {
            guard.backend_error = None;
            guard.python_gallery_synced = false;
            guard.detector_name = None;
            guard.detector_runtime = None;
        }
    }

    pub fn set_detector_info(&self, detector_name: Option<String>, detector_runtime: Option<String>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if detector_name.is_some() {
            guard.detector_name = detector_name;
        }
        if detector_runtime.is_some() {
            guard.detector_runtime = detector_runtime;
        }
    }

    pub fn set_diagnostics(&self, backend_url: Option<String>, backend_error: Option<String>, gallery_synced: Option<bool>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.backend_url = backend_url;
        guard.backend_error = backend_error;
        if let Some(s) = gallery_synced {
            guard.python_gallery_synced = s;
        }
    }

    pub fn snapshot(&self) -> FaceRuntimeInner {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub fn validate_rtsp_stream_url(raw: &str, allow_dummy: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err("URL kamera kosong atau melebihi 512 karakter.".to_string());
    }
    if trimmed.contains('\r') || trimmed.contains('\n') || trimmed.contains('\0') || trimmed.starts_with('-') {
        return Err("Format URL RTSP mengandung karakter tidak valid.".to_string());
    }
    if allow_dummy {
        if let Some(rest) = trimmed
            .strip_prefix("dummy://")
            .or_else(|| trimmed.strip_prefix("DUMMY://"))
        {
            if !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
            {
                return Ok(trimmed.to_string());
            }
        }
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("rtsp://") && !lower.starts_with("rtsps://") {
        return Err("URL stream wajib diawali rtsp:// atau rtsps://.".to_string());
    }
    match Url::parse(trimmed) {
        Ok(parsed)
            if (parsed.scheme() == "rtsp" || parsed.scheme() == "rtsps")
                && parsed.host_str().is_some_and(|h| !h.is_empty()) =>
        {
            Ok(trimmed.to_string())
        }
        Ok(_) => Err("Hostname kamera RTSP tidak valid.".to_string()),
        Err(_) => Err("Format URL RTSP tidak valid.".to_string()),
    }
}

pub fn mask_rtsp_credentials(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return "-".to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut idx = 0usize;
    let bytes = trimmed.as_bytes();
    while idx < trimmed.len() {
        let rest_lower = trimmed[idx..].to_ascii_lowercase();
        let scheme_len = if rest_lower.starts_with("rtsp://") {
            7
        } else if rest_lower.starts_with("rtsps://") {
            8
        } else {
            0
        };
        if scheme_len > 0 {
            let auth_start = idx + scheme_len;
            let mut end = auth_start;
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() {
                end += 1;
            }
            let auth_slice = &trimmed[auth_start..end];
            if let Some(at_rel) = auth_slice.find('@') {
                let user_pass = &auth_slice[..at_rel];
                if let Some(colon_rel) = user_pass.find(':') {
                    out.push_str(&trimmed[idx..auth_start + colon_rel + 1]);
                    out.push_str("****@");
                    out.push_str(&auth_slice[at_rel + 1..]);
                    idx = end;
                    continue;
                }
            }
        }
        let ch = trimmed[idx..].chars().next().unwrap();
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

pub fn parse_resolution_dimensions(resolusi: &str) -> (u32, u32) {
    let mut cur_nums: Vec<u32> = Vec::new();
    let chars: Vec<char> = resolusi.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            if (3..=4).contains(&s.len()) {
                let mut sep_idx = i;
                while sep_idx < chars.len() && chars[sep_idx].is_whitespace() {
                    sep_idx += 1;
                }
                if sep_idx < chars.len() && matches!(chars[sep_idx], 'x' | 'X' | '×') {
                    let mut h_start = sep_idx + 1;
                    while h_start < chars.len() && chars[h_start].is_whitespace() {
                        h_start += 1;
                    }
                    let mut h_end = h_start;
                    while h_end < chars.len() && chars[h_end].is_ascii_digit() {
                        h_end += 1;
                    }
                    let hs: String = chars[h_start..h_end].iter().collect();
                    if (3..=4).contains(&hs.len()) {
                        let w = s.parse::<u32>().unwrap_or(1920).clamp(160, 7680);
                        let h = hs.parse::<u32>().unwrap_or(1080).clamp(120, 4320);
                        cur_nums.push(w);
                        cur_nums.push(h);
                        break;
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    if cur_nums.len() == 2 {
        (cur_nums[0], cur_nums[1])
    } else {
        (1920, 1080)
    }
}

pub fn format_manual_resolution(width: u32, height: u32) -> String {
    let w_clamped = width.clamp(160, 7680);
    let h_clamped = height.clamp(120, 4320);
    let w_even = if w_clamped % 2 == 0 {
        w_clamped
    } else {
        w_clamped - 1
    };
    let h_even = if h_clamped % 2 == 0 {
        h_clamped
    } else {
        h_clamped - 1
    };
    format!("{w_even}x{h_even}")
}

pub fn normalize_min_face_size(raw: f64) -> i64 {
    if !raw.is_finite() {
        return 95;
    }
    (raw.round() as i64).clamp(16, 4096)
}

pub fn normalize_max_face_size(raw: f64, min_face_size: i64) -> i64 {
    if !raw.is_finite() || raw <= 0.0 {
        return 0;
    }
    let clamped = (raw.round() as i64).clamp(16, 4096);
    let min_floor = if min_face_size > 0 {
        normalize_min_face_size(min_face_size as f64)
    } else {
        16
    };
    clamped.max(min_floor)
}

pub fn normalize_capture_max_width(raw: f64) -> i64 {
    if !raw.is_finite() {
        return 0;
    }
    let rounded = raw.round() as i64;
    if rounded <= 0 {
        return 0;
    }
    let clamped = rounded.clamp(320, 7680);
    if clamped % 2 == 0 {
        clamped
    } else {
        clamped - 1
    }
}

pub fn normalize_capture_jpeg_quality(raw: f64) -> i64 {
    if !raw.is_finite() {
        return 92;
    }
    (raw.round() as i64).clamp(50, 98)
}

#[derive(Debug, Clone, Serialize)]
pub struct FfmpegStreamMeta {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub resolusi: String,
    pub fps: f64,
}

pub fn parse_ffmpeg_stream_output(stderr_text: &str) -> FfmpegStreamMeta {
    let lower = stderr_text.to_ascii_lowercase();
    let input_section = match lower.find("output #0") {
        Some(idx) => &stderr_text[..idx],
        None => stderr_text,
    };
    for line in input_section.lines() {
        let line_low = line.to_ascii_lowercase();
        if let Some(pos) = line_low.find("video:") {
            if !line_low[..pos].contains("stream #") {
                continue;
            }
            let after_video = line[pos + 6..].trim();
            let codec = after_video
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_uppercase())
                .unwrap_or_else(|| "UNKNOWN".to_string());

            let (mut width, mut height) = (0u32, 0u32);
            for tok in after_video.split(|c: char| c == ',' || c.is_whitespace()) {
                if let Some((ws, hs)) = tok.split_once('x').or_else(|| tok.split_once('X')) {
                    if (3..=5).contains(&ws.len()) && (3..=5).contains(&hs.len()) {
                        if let (Ok(w), Ok(h)) = (ws.parse::<u32>(), hs.parse::<u32>()) {
                            width = w;
                            height = h;
                            break;
                        }
                    }
                }
            }

            let mut fps = 0.0f64;
            let tokens: Vec<&str> = after_video
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .collect();
            for win in tokens.windows(2) {
                let unit = win[1].to_ascii_lowercase();
                if unit == "fps" || unit == "tbr" {
                    if let Ok(v) = win[0].parse::<f64>() {
                        if v.is_finite() {
                            fps = (v * 10.0).round() / 10.0;
                            break;
                        }
                    }
                }
            }

            let resolusi = if width > 0 && height > 0 {
                format!("{width}x{height}")
            } else {
                "-".to_string()
            };
            return FfmpegStreamMeta {
                codec,
                width,
                height,
                resolusi,
                fps,
            };
        }
    }
    FfmpegStreamMeta {
        codec: "unknown".to_string(),
        width: 0,
        height: 0,
        resolusi: "-".to_string(),
        fps: 0.0,
    }
}

pub fn extract_jpeg_frames_from_chunk(buf: &mut Vec<u8>, chunk: &[u8]) -> Vec<Vec<u8>> {
    buf.extend_from_slice(chunk);
    if buf.len() > 16 * 1024 * 1024 {
        buf.clear();
        return Vec::new();
    }
    let mut frames = Vec::new();
    let mut offset = 0usize;
    while offset + 1 < buf.len() {
        let soi = buf[offset..]
            .windows(2)
            .position(|w| w[0] == 0xFF && w[1] == 0xD8)
            .map(|p| offset + p);
        let Some(soi_idx) = soi else {
            buf.clear();
            return frames;
        };
        let eoi = if soi_idx + 3 < buf.len() {
            buf[soi_idx + 2..]
                .windows(2)
                .position(|w| w[0] == 0xFF && w[1] == 0xD9)
                .map(|p| soi_idx + 2 + p)
        } else {
            None
        };
        let Some(eoi_idx) = eoi else {
            if soi_idx > 0 {
                buf.drain(..soi_idx);
            }
            return frames;
        };
        frames.push(buf[soi_idx..eoi_idx + 2].to_vec());
        offset = eoi_idx + 2;
    }
    if offset > 0 {
        buf.drain(..offset);
    }
    frames
}

pub fn build_ffmpeg_live_preview_args(
    url: &str,
    fps_mode: &str,
    timeout_flag: &str,
    max_width: i64,
) -> Vec<String> {
    let vf_opt: Option<String> = if max_width >= 320 {
        let effective_w = max_width.min(7680);
        let scale = format!("scale='min({effective_w},iw)':-2");
        if fps_mode == "native" {
            Some(scale)
        } else {
            Some(format!("fps=5,{scale}"))
        }
    } else if fps_mode == "native" {
        None
    } else {
        Some("fps=5".to_string())
    };
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-threads".to_string(),
        "2".to_string(),
        "-filter_threads".to_string(),
        "2".to_string(),
        "-rtsp_transport".to_string(),
        "tcp".to_string(),
        timeout_flag.to_string(),
        "7000000".to_string(),
        "-fflags".to_string(),
        "nobuffer".to_string(),
        "-flags".to_string(),
        "low_delay".to_string(),
        "-i".to_string(),
        url.to_string(),
        "-an".to_string(),
        "-sn".to_string(),
        "-dn".to_string(),
    ];
    if let Some(vf) = vf_opt {
        args.push("-vf".to_string());
        args.push(vf);
    }
    let jpeg_q = if fps_mode == "native" { "2" } else { "5" };
    args.extend([
        "-q:v".to_string(),
        jpeg_q.to_string(),
        "-f".to_string(),
        "image2pipe".to_string(),
        "-vcodec".to_string(),
        "mjpeg".to_string(),
        "pipe:1".to_string(),
    ]);
    args
}

#[derive(Debug, Clone, Serialize)]
pub struct FfmpegResolution {
    pub binary: String,
    pub found_executable: bool,
    pub non_executable_paths: Vec<String>,
}

pub fn resolve_ffmpeg_details(exclude: &HashSet<String>) -> FfmpegResolution {
    let mut candidates = Vec::new();
    if let Ok(env_bin) = std::env::var("FFMPEG_PATH") {
        let t = env_bin.trim().to_string();
        if !t.is_empty() {
            candidates.push(t);
        }
    }
    for fixed in [
        "/usr/bin/ffmpeg",
        "/usr/local/bin/ffmpeg",
        "/bin/ffmpeg",
        "/opt/homebrew/bin/ffmpeg",
    ] {
        candidates.push(fixed.to_string());
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(':') {
            let clean = dir.trim();
            if !clean.is_empty() {
                candidates.push(Path::new(clean).join("ffmpeg").to_string_lossy().to_string());
            }
        }
    }

    let mut seen = HashSet::new();
    let mut non_executable = Vec::new();
    for cand in candidates {
        if !seen.insert(cand.clone()) || exclude.contains(&cand) {
            continue;
        }
        let p = Path::new(&cand);
        let Ok(meta) = fs::metadata(p) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mode = meta.permissions().mode();
        if mode & 0o111 != 0 {
            return FfmpegResolution {
                binary: cand,
                found_executable: true,
                non_executable_paths: non_executable,
            };
        }
        non_executable.push(cand);
    }

    FfmpegResolution {
        binary: "ffmpeg".to_string(),
        found_executable: false,
        non_executable_paths: non_executable,
    }
}

pub fn diagnose_ffmpeg_error(raw: &str, res: &FfmpegResolution) -> String {
    let msg = raw.trim();
    let low = msg.to_ascii_lowercase();
    if low.contains("eacces") || low.contains("permission denied") {
        let target = res
            .non_executable_paths
            .first()
            .map(String::as_str)
            .unwrap_or(&res.binary);
        return format!(
            "Izin eksekusi FFmpeg ditolak (EACCES) pada \"{target}\". Jalankan di terminal server: chmod +x \"{target}\" atau install FFmpeg sistem (apt install -y ffmpeg)."
        );
    }
    if low.contains("enoent") || (!res.found_executable && !res.non_executable_paths.is_empty()) {
        if let Some(blocked) = res.non_executable_paths.first() {
            return format!(
                "Binary FFmpeg ada di \"{blocked}\" namun tidak memiliki izin eksekusi (+x). Jalankan: chmod +x \"{blocked}\" atau install FFmpeg sistem (apt install -y ffmpeg)."
            );
        }
        return format!(
            "Binary FFmpeg tidak ditemukan ({}). Install FFmpeg sistem (apt install -y ffmpeg).",
            res.binary
        );
    }
    msg.to_string()
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for i in 0..a.len() {
        let x = f64::from(a[i]);
        let y = f64::from(b[i]);
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom < 1e-12 {
        0.0
    } else {
        ((dot / denom) * 10_000.0).round() / 10_000.0
    }
}

fn normalize_unit_f32(vec: &[f32]) -> Option<Vec<f32>> {
    if vec.is_empty() {
        return None;
    }
    let mut norm_sq = 0.0f64;
    for &v in vec {
        if !v.is_finite() {
            return None;
        }
        norm_sq += f64::from(v) * f64::from(v);
    }
    if norm_sq <= 1e-12 {
        return None;
    }
    let inv = 1.0 / norm_sq.sqrt();
    Some(vec.iter().map(|&v| (f64::from(v) * inv) as f32).collect())
}

#[derive(Debug, Clone)]
pub struct FaceMatchResult {
    pub best_id: Option<i64>,
    pub best_similarity: f64,
    pub top_any_similarity: f64,
    pub second_best_similarity: f64,
    pub margin: f64,
    pub rejected_reason: Option<&'static str>,
    pub dim_mismatch_count: usize,
}

#[inline]
fn update_top2_candidates(
    row_id: i64,
    dot: f64,
    top1_id: &mut Option<i64>,
    top1_sim: &mut f64,
    top2_id: &mut Option<i64>,
    top2_sim: &mut f64,
) {
    let better_than_top1 =
        dot > *top1_sim || (dot == *top1_sim && top1_id.is_none_or(|prev| row_id < prev));
    if better_than_top1 {
        if let Some(prev_id) = *top1_id {
            if prev_id != row_id
                && (*top1_sim > *top2_sim
                    || (*top1_sim == *top2_sim && top2_id.is_none_or(|p2| prev_id < p2)))
            {
                *top2_sim = *top1_sim;
                *top2_id = Some(prev_id);
            }
        }
        *top1_sim = dot;
        *top1_id = Some(row_id);
    } else if Some(row_id) != *top1_id
        && (dot > *top2_sim || (dot == *top2_sim && top2_id.is_none_or(|p2| row_id < p2)))
    {
        *top2_sim = dot;
        *top2_id = Some(row_id);
    }
}

fn finalize_face_match_result(
    top1_id: Option<i64>,
    top1_sim: f64,
    top2_id: Option<i64>,
    top2_sim: f64,
    threshold: f64,
    min_margin: f64,
    dim_mismatch_count: usize,
) -> FaceMatchResult {
    let safe_top1 = if top1_sim.is_finite() {
        top1_sim.max(0.0)
    } else {
        0.0
    };
    let safe_top2 = if top2_id.is_some() && top2_sim.is_finite() {
        top2_sim.max(0.0)
    } else {
        0.0
    };
    let has_runner_up = top2_id.is_some();
    let margin = if has_runner_up {
        (safe_top1 - safe_top2).max(0.0)
    } else {
        safe_top1
    };
    let eff_margin = if min_margin.is_finite() {
        min_margin.max(0.0)
    } else {
        0.09
    };

    if top1_id.is_none() || safe_top1 < threshold {
        return FaceMatchResult {
            best_id: None,
            best_similarity: 0.0,
            top_any_similarity: safe_top1,
            second_best_similarity: safe_top2,
            margin,
            rejected_reason: Some(if top1_id.is_none() {
                "no_match"
            } else {
                "below_threshold"
            }),
            dim_mismatch_count,
        };
    }

    if has_runner_up && eff_margin > 0.0 && margin < eff_margin - 1e-9 {
        return FaceMatchResult {
            best_id: None,
            best_similarity: 0.0,
            top_any_similarity: safe_top1,
            second_best_similarity: safe_top2,
            margin,
            rejected_reason: Some("ambiguous_margin"),
            dim_mismatch_count,
        };
    }

    FaceMatchResult {
        best_id: top1_id,
        best_similarity: safe_top1,
        top_any_similarity: safe_top1,
        second_best_similarity: safe_top2,
        margin,
        rejected_reason: None,
        dim_mismatch_count,
    }
}

pub fn find_best_face_match(
    entries: &[(i64, Vec<f32>)],
    query_embedding: &[f32],
    threshold: f64,
    min_margin: f64,
) -> FaceMatchResult {
    let dim = query_embedding.len();
    let Some(query) = normalize_unit_f32(query_embedding) else {
        return FaceMatchResult {
            best_id: None,
            best_similarity: 0.0,
            top_any_similarity: 0.0,
            second_best_similarity: 0.0,
            margin: 0.0,
            rejected_reason: Some("no_match"),
            dim_mismatch_count: 0,
        };
    };

    let mut dim_mismatch_count = 0usize;
    let mut top1_id: Option<i64> = None;
    let mut top1_sim = f64::NEG_INFINITY;
    let mut top2_id: Option<i64> = None;
    let mut top2_sim = f64::NEG_INFINITY;

    for (row_id, emb) in entries {
        let Some(unit) = normalize_unit_f32(emb) else {
            continue;
        };
        if unit.len() != dim {
            dim_mismatch_count += 1;
            continue;
        }
        let dot: f64 = query
            .iter()
            .zip(unit.iter())
            .map(|(&q, &m)| f64::from(q) * f64::from(m))
            .sum();

        update_top2_candidates(
            *row_id,
            dot,
            &mut top1_id,
            &mut top1_sim,
            &mut top2_id,
            &mut top2_sim,
        );
    }

    finalize_face_match_result(
        top1_id,
        top1_sim,
        top2_id,
        top2_sim,
        threshold,
        min_margin,
        dim_mismatch_count,
    )
}

#[derive(Debug, Default, Clone)]
pub struct ClusterCentroidIndex {
    initialized: bool,
    ids: Vec<i64>,
    unit_centroids: Vec<Vec<f32>>,
    id_to_slot: HashMap<i64, usize>,
}

impl ClusterCentroidIndex {
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn clear(&mut self) {
        self.ids.clear();
        self.unit_centroids.clear();
        self.id_to_slot.clear();
        self.ids.shrink_to_fit();
        self.unit_centroids.shrink_to_fit();
        self.id_to_slot.shrink_to_fit();
        self.initialized = false;
    }

    pub fn rebuild_from_raw(&mut self, entries: Vec<(i64, Vec<f32>)>) {
        self.ids.clear();
        self.unit_centroids.clear();
        self.id_to_slot.clear();
        self.ids.reserve(entries.len());
        self.unit_centroids.reserve(entries.len());
        self.id_to_slot.reserve(entries.len());

        for (cid, raw) in entries {
            let Some(unit) = normalize_unit_f32(&raw) else {
                continue;
            };
            if let Some(&slot) = self.id_to_slot.get(&cid) {
                self.unit_centroids[slot] = unit;
            } else {
                let slot = self.ids.len();
                self.ids.push(cid);
                self.unit_centroids.push(unit);
                self.id_to_slot.insert(cid, slot);
            }
        }
        self.initialized = true;
    }

    pub fn upsert(&mut self, cluster_id: i64, centroid: &[f32]) {
        if !self.initialized {
            return;
        }
        let Some(unit) = normalize_unit_f32(centroid) else {
            self.remove(cluster_id);
            return;
        };
        if let Some(&slot) = self.id_to_slot.get(&cluster_id) {
            self.unit_centroids[slot] = unit;
        } else {
            let slot = self.ids.len();
            self.ids.push(cluster_id);
            self.unit_centroids.push(unit);
            self.id_to_slot.insert(cluster_id, slot);
        }
    }

    pub fn remove(&mut self, cluster_id: i64) {
        if !self.initialized {
            return;
        }
        let Some(slot) = self.id_to_slot.remove(&cluster_id) else {
            return;
        };
        let last = self.ids.len() - 1;
        if slot != last {
            let moved_id = self.ids[last];
            self.ids.swap_remove(slot);
            self.unit_centroids.swap_remove(slot);
            self.id_to_slot.insert(moved_id, slot);
        } else {
            self.ids.pop();
            self.unit_centroids.pop();
        }
        if self.ids.capacity() > 256 && self.ids.len().saturating_mul(4) < self.ids.capacity() {
            self.ids.shrink_to_fit();
            self.unit_centroids.shrink_to_fit();
            self.id_to_slot.shrink_to_fit();
        }
    }

    pub fn find_best_match(
        &self,
        query_embedding: &[f32],
        threshold: f64,
        min_margin: f64,
    ) -> FaceMatchResult {
        let dim = query_embedding.len();
        let Some(query) = normalize_unit_f32(query_embedding) else {
            return FaceMatchResult {
                best_id: None,
                best_similarity: 0.0,
                top_any_similarity: 0.0,
                second_best_similarity: 0.0,
                margin: 0.0,
                rejected_reason: Some("no_match"),
                dim_mismatch_count: 0,
            };
        };

        let mut dim_mismatch_count = 0usize;
        let mut top1_id: Option<i64> = None;
        let mut top1_sim = f64::NEG_INFINITY;
        let mut top2_id: Option<i64> = None;
        let mut top2_sim = f64::NEG_INFINITY;

        for (idx, unit) in self.unit_centroids.iter().enumerate() {
            if unit.len() != dim {
                dim_mismatch_count += 1;
                continue;
            }
            let dot: f64 = query
                .iter()
                .zip(unit.iter())
                .map(|(&q, &m)| f64::from(q) * f64::from(m))
                .sum();
            let row_id = self.ids[idx];
            update_top2_candidates(
                row_id,
                dot,
                &mut top1_id,
                &mut top1_sim,
                &mut top2_id,
                &mut top2_sim,
            );
        }

        finalize_face_match_result(
            top1_id,
            top1_sim,
            top2_id,
            top2_sim,
            threshold,
            min_margin,
            dim_mismatch_count,
        )
    }
}

pub fn round_embedding_for_json(vec: &[f32]) -> Vec<f64> {
    vec.iter()
        .map(|&v| ((f64::from(v) * 100_000.0).round()) / 100_000.0)
        .collect()
}

pub fn compute_drop_ratio(
    total_raw: i64,
    dropped_confidence: i64,
    dropped_landmark: i64,
    dropped_size: i64,
    dropped_blur: i64,
    dropped_pose: i64,
) -> f64 {
    if total_raw <= 0 {
        return 0.0;
    }
    let dropped =
        dropped_confidence + dropped_landmark + dropped_size + dropped_blur + dropped_pose;
    (dropped as f64 / total_raw as f64).clamp(0.0, 1.0)
}

pub fn is_camera_drop_alert(total_raw: i64, drop_ratio: f64) -> bool {
    total_raw > 0 && drop_ratio > 0.70
}

pub fn compute_downscale_dimensions(w: u32, h: u32, max_side: u32) -> (u32, u32, bool) {
    let max_dim = w.max(h);
    if max_side == 0 || max_dim <= max_side {
        return (w, h, false);
    }
    let scale = max_side as f64 / max_dim as f64;
    let nw = ((w as f64 * scale).round() as u32).max(1);
    let nh = ((h as f64 * scale).round() as u32).max(1);
    (nw, nh, true)
}

pub fn remove_snapshot_if_local(data_dir: &Path, rel_path: Option<&str>) {
    let _ = crate::system::move_snapshot_to_trash(data_dir, rel_path);
}

pub fn trash_snapshot_if_local(data_dir: &Path, rel_path: Option<&str>) -> bool {
    crate::system::move_snapshot_to_trash(data_dir, rel_path)
}

pub fn persist_compact_photo_data_url(
    data_dir: &Path,
    raw_data_url: Option<&str>,
    filename_base: &str,
    max_side: u32,
    jpeg_quality: u8,
) -> Option<String> {
    let raw = raw_data_url?.trim();
    if raw.is_empty() {
        return None;
    }
    if !raw.starts_with("data:image/") {
        return if raw.starts_with('/') {
            Some(raw.to_string())
        } else {
            None
        };
    }
    if crate::system::is_snapshot_storage_paused(data_dir) {
        tracing::warn!("[Storage] Kapasitas >= 90%, penulisan snapshot baru dihentikan sementara.");
        return None;
    }
    let after_prefix = raw.strip_prefix("data:image/")?;
    let (ext_raw, b64_part) = after_prefix.split_once(";base64,")?;
    let ext_low = ext_raw.to_ascii_lowercase();
    let decoded_bytes = BASE64_STD.decode(b64_part.trim()).ok()?;
    if decoded_bytes.len() < 32 || decoded_bytes.len() > 15 * 1024 * 1024 {
        return None;
    }

    let snaps_dir = data_dir.join("snapshots");
    fs::create_dir_all(&snaps_dir).ok()?;
    let safe_prefix: String = filename_base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();

    if ext_low == "jpeg" || ext_low == "jpg" {
        if let Ok(img) = image::load_from_memory(&decoded_bytes) {
            let (w, h) = (img.width(), img.height());
            if w > 0 && h > 0 {
                let (tw, th, scaled) = compute_downscale_dimensions(w, h, max_side);
                let out_img = if scaled {
                    img.resize_exact(tw, th, FilterType::Triangle)
                } else {
                    img
                };
                let mut jpg_out = Vec::new();
                let mut encoder = JpegEncoder::new_with_quality(
                    &mut jpg_out,
                    jpeg_quality.clamp(60, 95),
                );
                if encoder.encode_image(&out_img).is_ok() {
                    let fname = format!("{safe_prefix}.jpg");
                    if crate::system::write_bytes_atomic(&snaps_dir.join(&fname), &jpg_out).is_ok() {
                        return Some(format!("/data/snapshots/{fname}"));
                    }
                }
            }
        }
    }

    let clean_ext = match ext_low.as_str() {
        "png" => "png",
        "webp" => "webp",
        _ => "jpg",
    };
    let fname = format!("{safe_prefix}.{clean_ext}");
    crate::system::write_bytes_atomic(&snaps_dir.join(&fname), &decoded_bytes).ok()?;
    Some(format!("/data/snapshots/{fname}"))
}

#[derive(Debug, Clone, Serialize)]
pub struct DebugDetectionFileEntry {
    pub filename: String,
    pub camera_id: Option<i64>,
    pub url: String,
    pub bytes: u64,
    pub created_at: String,
}

pub fn debug_detection_dir(data_dir: &Path) -> PathBuf {
    if let Ok(env_dir) = std::env::var("STORAGE_DEBUG_DIR") {
        let t = env_dir.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    let app_storage = Path::new("/app/storage/debug_detection");
    if app_storage.exists() {
        return app_storage.to_path_buf();
    }
    data_dir.join("../storage/debug_detection")
}

fn is_valid_debug_png_name(name: &str) -> bool {
    name.ends_with(".png")
        && name.len() > 4
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

pub fn list_debug_detection_files(data_dir: &Path) -> Vec<DebugDetectionFileEntry> {
    let dir = debug_detection_dir(data_dir);
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let fname = item.file_name().to_string_lossy().to_string();
        if !is_valid_debug_png_name(&fname) {
            continue;
        }
        let Ok(meta) = item.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let camera_id = fname
            .strip_prefix("cam")
            .and_then(|rest| rest.split('_').next())
            .and_then(|num| num.parse::<i64>().ok());
        let created_at = meta
            .modified()
            .ok()
            .map(|t| DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_default();
        entries.push(DebugDetectionFileEntry {
            url: format!("/api/debug/detection/{fname}"),
            filename: fname,
            camera_id,
            bytes: meta.len(),
            created_at,
        });
    }
    entries.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    entries.truncate(100);
    entries
}

pub fn get_debug_detection_file_path(data_dir: &Path, filename: &str) -> Option<PathBuf> {
    if !is_valid_debug_png_name(filename) {
        return None;
    }
    let full = debug_detection_dir(data_dir).join(filename);
    if full.is_file() {
        Some(full)
    } else {
        None
    }
}

fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for item in rd.flatten() {
        let p = item.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_file() {
            total += meta.len();
        } else if meta.is_dir() {
            total += dir_size_bytes(&p);
        }
    }
    total
}

fn file_size_bytes(p: &Path) -> u64 {
    fs::metadata(p).map(|m| if m.is_file() { m.len() } else { 0 }).unwrap_or(0)
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageBreakdown {
    pub sqlite_bytes: u64,
    pub wal_bytes: u64,
    pub snapshots_bytes: u64,
    pub trash_bytes: u64,
    pub backups_bytes: u64,
    pub tts_cache_bytes: u64,
    pub logs_bytes: u64,
    pub db_logs_bytes: u64,
    pub log_total_bytes: u64,
    pub log_limit_bytes: u64,
    pub log_usage_pct: f64,
    pub log_overwrite_on_full: bool,
    pub log_paused_full: bool,
    pub other_bytes: u64,
    pub total_bytes: u64,
    pub limit_bytes: u64,
    pub usage_pct: f64,
    pub disk_alert_80: bool,
    pub snapshots_paused_90: bool,
    pub rows: StorageRowCounts,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageRowCounts {
    pub attendance_logs: i64,
    pub wa_queue: i64,
    pub notifications: i64,
    pub guest_access_logs: i64,
    pub auth_sessions: i64,
    pub face_rejection_logs: i64,
    pub detection_stats: i64,
}

pub fn compute_storage_files_breakdown(
    data_dir: &Path,
    sqlite_file: &Path,
    rows: StorageRowCounts,
    db_logs_bytes: u64,
    log_limit_bytes: u64,
    log_overwrite_on_full: bool,
) -> StorageBreakdown {
    let sqlite_shm = PathBuf::from(format!("{}-shm", sqlite_file.display()));
    let sqlite_wal = PathBuf::from(format!("{}-wal", sqlite_file.display()));
    let sqlite_bytes = file_size_bytes(sqlite_file) + file_size_bytes(&sqlite_shm);
    let wal_bytes = file_size_bytes(&sqlite_wal);

    let snapshots_dir = data_dir.join("snapshots");
    let trash_dir = data_dir.join(".trash");
    let backups_dir = data_dir.join("backups");
    let tts_cache_dir = data_dir.join("tts_cache");
    let wa_auth_dir = data_dir.join("wa_auth");

    let snapshots_bytes = dir_size_bytes(&snapshots_dir);
    let trash_bytes = dir_size_bytes(&trash_dir);
    let backups_bytes = dir_size_bytes(&backups_dir);
    let tts_cache_bytes = dir_size_bytes(&tts_cache_dir);
    let wa_auth_bytes = dir_size_bytes(&wa_auth_dir);

    let mut logs_bytes = 0u64;
    let mut root_other_bytes = 0u64;
    if let Ok(rd) = fs::read_dir(data_dir) {
        for item in rd.flatten() {
            let p = item.path();
            let name = item.file_name().to_string_lossy().to_string();
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if meta.is_file() {
                if p == sqlite_file || p == sqlite_shm || p == sqlite_wal {
                    continue;
                }
                if crate::system::is_log_filename(&name) {
                    logs_bytes += meta.len();
                } else {
                    root_other_bytes += meta.len();
                }
            } else if meta.is_dir() {
                if p == snapshots_dir || p == trash_dir || p == backups_dir || p == tts_cache_dir || p == wa_auth_dir {
                    continue;
                }
                if name == "logs" {
                    logs_bytes += dir_size_bytes(&p);
                } else {
                    root_other_bytes += dir_size_bytes(&p);
                }
            }
        }
    }

    let other_bytes = wa_auth_bytes + root_other_bytes;
    let total_bytes = sqlite_bytes
        + wal_bytes
        + snapshots_bytes
        + trash_bytes
        + backups_bytes
        + tts_cache_bytes
        + logs_bytes
        + other_bytes;
    let limit_bytes = crate::system::data_max_bytes().max(1);
    let usage_pct = (((total_bytes as f64 / limit_bytes as f64) * 100.0) * 10.0).round() / 10.0;
    let disk_alert_80 = total_bytes >= crate::system::disk_alert_80_bytes();
    let snapshots_paused_90 = total_bytes >= crate::system::disk_stop_snapshots_90_bytes();

    let safe_log_limit = log_limit_bytes.max(1);
    let log_total_bytes = logs_bytes.saturating_add(db_logs_bytes);
    let log_usage_pct = (((log_total_bytes as f64 / safe_log_limit as f64) * 100.0) * 10.0).round() / 10.0;
    let log_paused_full = !log_overwrite_on_full && log_total_bytes >= safe_log_limit;

    StorageBreakdown {
        sqlite_bytes,
        wal_bytes,
        snapshots_bytes,
        trash_bytes,
        backups_bytes,
        tts_cache_bytes,
        logs_bytes,
        db_logs_bytes,
        log_total_bytes,
        log_limit_bytes: safe_log_limit,
        log_usage_pct,
        log_overwrite_on_full,
        log_paused_full,
        other_bytes,
        total_bytes,
        limit_bytes,
        usage_pct,
        disk_alert_80,
        snapshots_paused_90,
        rows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rtsp_validation_and_credential_masking() {
        assert!(validate_rtsp_stream_url("dummy://cam_1", true).is_ok());
        assert!(validate_rtsp_stream_url("dummy://cam_1", false).is_err());
        assert!(validate_rtsp_stream_url("rtsp://admin:pass@192.168.1.10/stream", false).is_ok());
        assert!(validate_rtsp_stream_url("-i evil", false).is_err());
        assert!(validate_rtsp_stream_url("http://192.168.1.10/stream", false).is_err());

        assert_eq!(
            mask_rtsp_credentials("Connection refused rtsp://admin:s3cr3t!!@10.0.0.5:554/stream1"),
            "Connection refused rtsp://admin:****@10.0.0.5:554/stream1"
        );
        assert_eq!(mask_rtsp_credentials("dummy://test"), "dummy://test");
    }

    #[test]
    fn test_ffmpeg_output_parser_and_jpeg_chunk_extractor() {
        let stderr = "Input #0, rtsp, from 'rtsp://...':\n  Stream #0:0: Video: hevc (Main), yuvj420p(pc), 1920x1080, 25 fps, 25 tbr\nOutput #0, image2pipe:";
        let meta = parse_ffmpeg_stream_output(stderr);
        assert_eq!(meta.codec, "HEVC");
        assert_eq!(meta.resolusi, "1920x1080");
        assert_eq!(meta.fps, 25.0);

        let mut buf = Vec::new();
        let f1 = vec![0x00, 0xFF, 0xD8, 0xAA, 0xBB];
        let out1 = extract_jpeg_frames_from_chunk(&mut buf, &f1);
        assert!(out1.is_empty());
        let f2 = vec![0xCC, 0xFF, 0xD9, 0xFF, 0xD8, 0x11, 0x22, 0xFF, 0xD9];
        let out2 = extract_jpeg_frames_from_chunk(&mut buf, &f2);
        assert_eq!(out2.len(), 2);
        assert_eq!(out2[0], vec![0xFF, 0xD8, 0xAA, 0xBB, 0xCC, 0xFF, 0xD9]);
        assert_eq!(out2[1], vec![0xFF, 0xD8, 0x11, 0x22, 0xFF, 0xD9]);
        assert!(buf.is_empty());
    }

    #[test]
    fn test_find_best_face_match_margin_and_threshold() {
        let entries = vec![
            (10, vec![1.0, 0.0, 0.0, 0.0]),
            (20, vec![0.0, 1.0, 0.0, 0.0]),
        ];
        let hit = find_best_face_match(&entries, &[0.99, 0.05, 0.0, 0.0], 0.70, 0.08);
        assert_eq!(hit.best_id, Some(10));
        assert!(hit.rejected_reason.is_none());

        // Ambiguous close runner-up
        let close = find_best_face_match(&entries, &[0.71, 0.70, 0.0, 0.0], 0.70, 0.08);
        assert_eq!(close.best_id, None);
        assert_eq!(close.rejected_reason, Some("ambiguous_margin"));
    }

    #[test]
    fn test_cluster_centroid_index_upsert_remove_and_match_parity() {
        let mut idx = ClusterCentroidIndex::default();
        assert!(!idx.is_initialized());
        assert!(idx.is_empty());

        idx.rebuild_from_raw(vec![
            (1, vec![2.0, 0.0, 0.0, 0.0]),
            (2, vec![0.0, 3.0, 0.0, 0.0]),
            (3, vec![0.0, 0.0, 0.0, 0.0]), // zero vector should be skipped cleanly
        ]);
        assert!(idx.is_initialized());
        assert_eq!(idx.len(), 2);

        let m1 = idx.find_best_match(&[0.98, 0.05, 0.0, 0.0], 0.70, 0.08);
        assert_eq!(m1.best_id, Some(1));

        // Upsert new cluster #4 & remove cluster #1 (tests swap_remove slot consistency)
        idx.upsert(4, &[0.0, 0.0, 1.0, 0.0]);
        assert_eq!(idx.len(), 3);
        idx.remove(1);
        assert_eq!(idx.len(), 2);

        // Cluster #1 must be completely gone, query along X no longer matches #1
        let m_gone = idx.find_best_match(&[1.0, 0.0, 0.0, 0.0], 0.70, 0.08);
        assert_eq!(m_gone.best_id, None);

        // Query along Z must still find #4 even after #1 was swap-removed
        let m4 = idx.find_best_match(&[0.0, 0.0, 0.99, 0.05], 0.70, 0.08);
        assert_eq!(m4.best_id, Some(4));

        // Upsert invalid zero vector removes existing entry without leaving junk
        idx.upsert(4, &[0.0, 0.0, 0.0, 0.0]);
        assert_eq!(idx.len(), 1);

        // Exact tie-break parity with find_best_face_match (lower ID wins regardless of slot order)
        idx.upsert(10, &[1.0, 0.0, 0.0, 0.0]);
        idx.upsert(5, &[1.0, 0.0, 0.0, 0.0]);
        let tie_res = idx.find_best_match(&[1.0, 0.0, 0.0, 0.0], 0.70, 0.0);
        assert_eq!(tie_res.best_id, Some(5));

        idx.clear();
        assert!(!idx.is_initialized());
        assert!(idx.is_empty());
    }

    #[test]
    fn test_native_capture_width_default_and_preview_args() {
        assert_eq!(normalize_capture_max_width(f64::NAN), 0);
        assert_eq!(normalize_capture_max_width(0.0), 0);
        assert_eq!(normalize_capture_max_width(1921.0), 1920);

        let args_native = build_ffmpeg_live_preview_args(
            "rtsp://admin:pass@10.0.0.5/ch1",
            "native",
            "-stimeout",
            0,
        );
        assert!(!args_native.iter().any(|a| a.contains("scale=")));
        assert!(!args_native.iter().any(|a| a == "-vf"));

        let args_5fps_native = build_ffmpeg_live_preview_args(
            "rtsp://admin:pass@10.0.0.5/ch1",
            "5",
            "-stimeout",
            0,
        );
        assert!(args_5fps_native.contains(&"fps=5".to_string()));
        assert!(!args_5fps_native.iter().any(|a| a.contains("scale=")));
    }
}
