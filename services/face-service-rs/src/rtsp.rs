use std::{
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use image::{imageops::FilterType, ImageFormat, RgbImage};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use retina::client::{Credentials, PlayOptions, Session, SessionOptions, SetupOptions, Transport};
use retina::codec::{CodecItem, FrameFormat, ParametersRef};
use tokio::{io::AsyncReadExt, process::Command};
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetinaOutcome {
    Stopped,
    Reconnect(String),
    FallbackFfmpeg(String),
    UnsupportedCodec(String),
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_rtsp_url_and_creds(raw_url: &str) -> Result<(Url, Option<Credentials>)> {
    let mut parsed = Url::parse(raw_url.trim())
        .with_context(|| format!("URL RTSP tidak valid: {}", raw_url.trim()))?;
    let creds = if !parsed.username().is_empty() || parsed.password().is_some() {
        let username = percent_decode_str(parsed.username());
        let password = parsed.password().map(percent_decode_str).unwrap_or_default();
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        Some(Credentials { username, password })
    } else {
        None
    };
    Ok((parsed, creds))
}

pub fn downscale_rgb_if_needed(rgb: RgbImage, capture_max_width: u32) -> RgbImage {
    if capture_max_width == 0 {
        return rgb;
    }
    let max_w = capture_max_width.max(320);
    let w = rgb.width();
    let h = rgb.height();
    if w <= max_w || w == 0 || h == 0 {
        return rgb;
    }
    let scale = (max_w as f32) / (w as f32);
    let mut new_h = ((h as f32) * scale).round().max(2.0) as u32;
    if new_h % 2 == 1 {
        new_h = new_h.saturating_sub(1).max(2);
    }
    image::imageops::resize(&rgb, max_w, new_h, FilterType::Triangle)
}

/// Konversi AVCDecoderConfigurationRecord (`extra_data` out-of-band SDP/MP4) -> Annex B (0x00000001 + SPS/PPS)
pub fn avcc_extradata_to_annex_b(extra_data: &[u8]) -> Vec<u8> {
    if extra_data.len() < 7 || extra_data[0] != 1 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(extra_data.len() + 16);
    let mut idx = 5;
    let num_sps = (extra_data[idx] & 0x1F) as usize;
    idx += 1;

    for _ in 0..num_sps {
        if idx + 2 > extra_data.len() {
            return out;
        }
        let len = u16::from_be_bytes([extra_data[idx], extra_data[idx + 1]]) as usize;
        idx += 2;
        if idx + len > extra_data.len() {
            return out;
        }
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        out.extend_from_slice(&extra_data[idx..idx + len]);
        idx += len;
    }

    if idx >= extra_data.len() {
        return out;
    }
    let num_pps = extra_data[idx] as usize;
    idx += 1;

    for _ in 0..num_pps {
        if idx + 2 > extra_data.len() {
            return out;
        }
        let len = u16::from_be_bytes([extra_data[idx], extra_data[idx + 1]]) as usize;
        idx += 2;
        if idx + len > extra_data.len() {
            return out;
        }
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        out.extend_from_slice(&extra_data[idx..idx + len]);
        idx += len;
    }

    out
}

/// Konversi extra_data RTSP (Annex B langsung atau AVCDecoderConfigurationRecord) -> Annex B (0x00000001 + SPS/PPS)
pub fn extradata_to_annex_b(extra_data: &[u8]) -> Vec<u8> {
    if extra_data.starts_with(&[0x00, 0x00, 0x00, 0x01])
        || extra_data.starts_with(&[0x00, 0x00, 0x01])
    {
        return extra_data.to_vec();
    }
    avcc_extradata_to_annex_b(extra_data)
}

pub fn extract_jpeg_frames_from_chunk(buf: &mut Vec<u8>, chunk: &[u8]) -> Vec<Vec<u8>> {
    buf.extend_from_slice(chunk);
    let mut frames = Vec::new();
    let mut search_from = 0usize;

    loop {
        let Some(soi_rel) = buf[search_from..].windows(2).position(|w| w == [0xFF, 0xD8]) else {
            if buf.len() > 2 * 1024 * 1024 {
                buf.clear();
            }
            break;
        };
        let soi = search_from + soi_rel;
        if let Some(eoi_rel) = buf[soi + 2..].windows(2).position(|w| w == [0xFF, 0xD9]) {
            let eoi = soi + 2 + eoi_rel + 2;
            frames.push(buf[soi..eoi].to_vec());
            search_from = eoi;
        } else {
            if soi > 0 {
                buf.drain(0..soi);
            }
            if buf.len() > 8 * 1024 * 1024 {
                buf.clear();
            }
            return frames;
        }
    }

    if search_from > 0 && search_from <= buf.len() {
        buf.drain(0..search_from);
    }
    frames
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
        "-timeout" => Some("-rw_timeout"),
        "-rw_timeout" => Some("-stimeout"),
        _ => None,
    }
}

pub fn resolve_ffmpeg_bin() -> String {
    if let Ok(bin) = std::env::var("FFMPEG_BIN") {
        let t = bin.trim();
        if !t.is_empty() && std::path::Path::new(t).exists() {
            return t.to_string();
        }
    }
    for cand in ["/usr/bin/ffmpeg", "/usr/local/bin/ffmpeg"] {
        if std::path::Path::new(cand).exists() {
            return cand.to_string();
        }
    }
    "ffmpeg".to_string()
}

pub async fn run_retina_h264_session(
    cam_id: i64,
    rtsp_url: &str,
    fps: u32,
    capture_max_width: u32,
    stop_rx: &mut tokio::sync::watch::Receiver<bool>,
    frame_tx: tokio::sync::mpsc::Sender<Arc<RgbImage>>,
) -> RetinaOutcome {
    if *stop_rx.borrow() {
        return RetinaOutcome::Stopped;
    }

    let (clean_url, creds) = match parse_rtsp_url_and_creds(rtsp_url) {
        Ok(res) => res,
        Err(e) => return RetinaOutcome::UnsupportedCodec(format!("URL RTSP tidak valid: {e}")),
    };

    let describe_fut = Session::describe(
        clean_url,
        SessionOptions::default()
            .creds(creds)
            .user_agent("AbsensiSMK-FaceAI/1.0".to_owned()),
    );

    let mut session = tokio::select! {
        _ = async { drop(stop_rx.wait_for(|v| *v).await); } => return RetinaOutcome::Stopped,
        res = tokio::time::timeout(Duration::from_secs(10), describe_fut) => match res {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return RetinaOutcome::Reconnect(format!("Retina DESCRIBE gagal: {e}")),
            Err(_) => return RetinaOutcome::Reconnect("Retina DESCRIBE timeout (10s)".into()),
        }
    };

    let video_info = session
        .streams()
        .iter()
        .enumerate()
        .find(|(_, s)| s.media().eq_ignore_ascii_case("video"))
        .map(|(idx, s)| (idx, s.encoding_name().to_ascii_lowercase()));

    let Some((video_idx, encoding_name)) = video_info else {
        return RetinaOutcome::Reconnect("Stream video tidak ditemukan di SDP".into());
    };

    if encoding_name != "h264" {
        return RetinaOutcome::FallbackFfmpeg(format!(
            "Codec RTSP '{encoding_name}' bukan H.264; dialihkan otomatis ke FFmpeg decoder"
        ));
    }

    let setup_opts = SetupOptions::default()
        .transport(Transport::Tcp(Default::default()))
        .frame_format(FrameFormat::SIMPLE);

    tokio::select! {
        _ = async { drop(stop_rx.wait_for(|v| *v).await); } => return RetinaOutcome::Stopped,
        res = tokio::time::timeout(Duration::from_secs(10), session.setup(video_idx, setup_opts)) => match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return RetinaOutcome::Reconnect(format!("Retina SETUP gagal: {e}")),
            Err(_) => return RetinaOutcome::Reconnect("Retina SETUP timeout (10s)".into()),
        }
    }

    let playing = tokio::select! {
        _ = async { drop(stop_rx.wait_for(|v| *v).await); } => return RetinaOutcome::Stopped,
        res = tokio::time::timeout(Duration::from_secs(10), session.play(PlayOptions::default())) => match res {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => return RetinaOutcome::Reconnect(format!("Retina PLAY gagal: {e}")),
            Err(_) => return RetinaOutcome::Reconnect("Retina PLAY timeout (10s)".into()),
        }
    };

    let mut demuxed = match playing.demuxed() {
        Ok(d) => d,
        Err(e) => {
            return RetinaOutcome::Reconnect(format!("Retina demuxer gagal: {e}"));
        }
    };

    let mut h264_decoder = match Decoder::new() {
        Ok(d) => Some(d),
        Err(e) => {
            return RetinaOutcome::FallbackFfmpeg(format!("Inisialisasi OpenH264 gagal: {e}"));
        }
    };

    tracing::info!("Camera #{cam_id}: terhubung via Rust Retina (H.264)");

    let min_interval = Duration::from_secs_f64(1.0 / (fps.clamp(1, 15) as f64));
    let jitter_slack = (min_interval / 3).min(Duration::from_millis(25));
    let mut next_emit_at: Option<Instant> = None;
    let mut seen_keyframe = false;
    let mut skipped_before_keyframe: u32 = 0;
    let mut sent_extradata = false;
    let mut pending_new_params = false;
    let mut video_packets_seen: u64 = 0;
    let mut decode_errors: u64 = 0;
    let mut frames_decoded: u64 = 0;
    let session_started = Instant::now();

    loop {
        tokio::select! {
            _ = async { drop(stop_rx.wait_for(|v| *v).await); } => return RetinaOutcome::Stopped,
            item_res = tokio::time::timeout(Duration::from_secs(20), demuxed.next()) => {
                let item = match item_res {
                    Ok(Some(Ok(it))) => it,
                    Ok(Some(Err(e))) => {
                        return RetinaOutcome::Reconnect(format!("Retina stream error: {e}"));
                    }
                    Ok(None) => {
                        return RetinaOutcome::Reconnect("Retina stream selesai (EOF)".into());
                    }
                    Err(_) => {
                        return RetinaOutcome::Reconnect("Retina tidak menerima frame H.264 selama 20s".into());
                    }
                };

                let CodecItem::VideoFrame(frame) = item else {
                    continue;
                };

                video_packets_seen += 1;
                pending_new_params |= frame.has_new_parameters();

                if !seen_keyframe {
                    if frame.is_random_access_point() || skipped_before_keyframe >= 60 {
                        seen_keyframe = true;
                    } else {
                        skipped_before_keyframe += 1;
                        continue;
                    }
                }

                let now = Instant::now();
                let due_for_emit = next_emit_at
                    .map(|due| now + jitter_slack >= due)
                    .unwrap_or(true);
                let should_emit = due_for_emit && frame_tx.capacity() > 0;

                let extradata_annex_b = if !sent_extradata || pending_new_params {
                    sent_extradata = true;
                    pending_new_params = false;
                    if let Some(ParametersRef::Video(v)) =
                        demuxed.streams().get(frame.stream_id()).and_then(|s| s.parameters())
                    {
                        extradata_to_annex_b(v.extra_data())
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };

                let Some(mut dec) = h264_decoder.take() else {
                    return RetinaOutcome::Reconnect("Decoder OpenH264 tidak tersedia".into());
                };

                let payload = frame.data().to_vec();
                let decode_res = tokio::task::spawn_blocking(move || {
                    if !extradata_annex_b.is_empty() {
                        for nal in openh264::nal_units(&extradata_annex_b) {
                            let _ = dec.decode(nal);
                        }
                    }
                    let mut latest_rgb: Option<RgbImage> = None;
                    let mut ok_count: u64 = 0;
                    let mut err_count: u64 = 0;
                    for nal in openh264::nal_units(&payload) {
                        match dec.decode(nal) {
                            Ok(Some(yuv)) => {
                                ok_count += 1;
                                if should_emit {
                                    let (w, h) = yuv.dimensions();
                                    if w > 0 && h > 0 {
                                        let mut rgb_raw = vec![0_u8; yuv.rgb8_len()];
                                        yuv.write_rgb8(&mut rgb_raw);
                                        if let Some(img) =
                                            RgbImage::from_raw(w as u32, h as u32, rgb_raw)
                                        {
                                            latest_rgb = Some(downscale_rgb_if_needed(
                                                img,
                                                capture_max_width,
                                            ));
                                        }
                                    }
                                }
                            }
                            Ok(None) => {}
                            Err(_) => {
                                err_count += 1;
                            }
                        }
                    }
                    (dec, latest_rgb, ok_count, err_count)
                })
                .await;

                match decode_res {
                    Ok((dec, maybe_rgb, ok_cnt, err_cnt)) => {
                        h264_decoder = Some(dec);
                        frames_decoded += ok_cnt;
                        decode_errors += err_cnt;

                        if let Some(rgb) = maybe_rgb {
                            let next_due = match next_emit_at {
                                Some(prev_due) => {
                                    let cand = prev_due + min_interval;
                                    if cand > now { cand } else { now + min_interval }
                                }
                                None => now + min_interval,
                            };
                            next_emit_at = Some(next_due);
                            if let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) =
                                frame_tx.try_send(Arc::new(rgb))
                            {
                                return RetinaOutcome::Stopped;
                            }
                        } else if frames_decoded == 0
                            && ((video_packets_seen >= 35
                                && decode_errors > 0
                                && session_started.elapsed() >= Duration::from_secs(6))
                                || (video_packets_seen >= 60
                                    && session_started.elapsed() >= Duration::from_secs(10)))
                        {
                            return RetinaOutcome::FallbackFfmpeg(format!(
                                "OpenH264 gagal mendekode H.264 profil Main/High (paket={video_packets_seen}, decode_err={decode_errors}); beralih ke FFmpeg"
                            ));
                        }
                    }
                    Err(e) => {
                        return RetinaOutcome::Reconnect(format!(
                            "Worker decode H.264 panic: {e}"
                        ));
                    }
                }
            }
        }
    }
}

pub async fn run_ffmpeg_rtsp_session(
    cam_id: i64,
    rtsp_url: &str,
    fps: u32,
    capture_max_width: u32,
    hwaccel: Option<&str>,
    hwaccel_device: Option<&str>,
    stop_rx: &mut tokio::sync::watch::Receiver<bool>,
    frame_tx: tokio::sync::mpsc::Sender<Arc<RgbImage>>,
) -> RetinaOutcome {
    if *stop_rx.borrow() {
        return RetinaOutcome::Stopped;
    }

    let ffmpeg_bin = resolve_ffmpeg_bin();
    let fps_clamped = fps.clamp(1, 15);
    let vf_arg = if capture_max_width > 0 {
        let max_w = capture_max_width.max(320);
        format!("fps={fps_clamped},scale='min({max_w},iw)':-2")
    } else {
        format!("fps={fps_clamped}")
    };

    let mut timeout_flag = "-timeout".to_string();
    let mut use_hwaccel = hwaccel.map(|s| s.to_string());

    for _attempt in 0..4 {
        if *stop_rx.borrow() {
            return RetinaOutcome::Stopped;
        }

        let mut args: Vec<String> = vec![
            "-hide_banner".into(),
            "-loglevel".into(),
            "warning".into(),
            "-threads".into(),
            "2".into(),
            "-filter_threads".into(),
            "2".into(),
        ];
        if let Some(ref acc) = use_hwaccel {
            args.push("-hwaccel".into());
            args.push(acc.clone());
            if acc == "vaapi" {
                if let Some(dev) = hwaccel_device {
                    args.push("-hwaccel_device".into());
                    args.push(dev.to_string());
                }
            }
        }
        args.extend([
            "-rtsp_transport".into(),
            "tcp".into(),
            timeout_flag.clone(),
            "10000000".into(),
            "-fflags".into(),
            "nobuffer".into(),
            "-flags".into(),
            "low_delay".into(),
            "-i".into(),
            rtsp_url.to_string(),
            "-an".into(),
            "-sn".into(),
            "-dn".into(),
            "-vf".into(),
            vf_arg.clone(),
            "-q:v".into(),
            "4".into(),
            "-f".into(),
            "image2pipe".into(),
            "-vcodec".into(),
            "mjpeg".into(),
            "pipe:1".into(),
        ]);

        let mut cmd = Command::new(&ffmpeg_bin);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                if use_hwaccel.is_some() {
                    use_hwaccel = None;
                    continue;
                }
                return RetinaOutcome::Reconnect(format!(
                    "Gagal menjalankan FFmpeg ({ffmpeg_bin}): {e}"
                ));
            }
        };

        tracing::info!(
            "Camera #{cam_id}: terhubung via FFmpeg RTSP fallback (flag={timeout_flag}, fps={fps_clamped}, hwaccel={})",
            use_hwaccel.as_deref().unwrap_or("cpu")
        );

        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return RetinaOutcome::Reconnect("FFmpeg stdout pipe tidak tersedia".into());
        };
        let stderr_opt = child.stderr.take();
        let stderr_task = tokio::spawn(async move {
            let mut acc = String::new();
            if let Some(mut se) = stderr_opt {
                let mut buf = [0_u8; 2048];
                while let Ok(n) = se.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    acc.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if acc.len() > 2048 {
                        let start = acc.len() - 1024;
                        acc = acc[start..].to_string();
                    }
                }
            }
            acc
        });

        let mut jpeg_buf = Vec::with_capacity(128 * 1024);
        let mut read_buf = [0_u8; 32 * 1024];
        let mut got_any_frame = false;

        loop {
            tokio::select! {
                _ = async { drop(stop_rx.wait_for(|v| *v).await); } => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    stderr_task.abort();
                    return RetinaOutcome::Stopped;
                }
                read_res = tokio::time::timeout(Duration::from_secs(20), stdout.read(&mut read_buf)) => {
                    match read_res {
                        Ok(Ok(0)) => break,
                        Ok(Ok(n)) => {
                            let jpegs = extract_jpeg_frames_from_chunk(&mut jpeg_buf, &read_buf[..n]);
                            for jpg in jpegs {
                                got_any_frame = true;
                                if frame_tx.capacity() == 0 {
                                    continue;
                                }
                                let rgb_res = tokio::task::spawn_blocking(move || {
                                    image::load_from_memory_with_format(&jpg, ImageFormat::Jpeg)
                                        .ok()
                                        .map(|dyn_img| downscale_rgb_if_needed(dyn_img.to_rgb8(), capture_max_width))
                                })
                                .await;
                                if let Ok(Some(rgb)) = rgb_res {
                                    if let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) =
                                        frame_tx.try_send(Arc::new(rgb))
                                    {
                                        let _ = child.kill().await;
                                        let _ = child.wait().await;
                                        stderr_task.abort();
                                        return RetinaOutcome::Stopped;
                                    }
                                }
                            }
                        }
                        Ok(Err(e)) => {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            stderr_task.abort();
                            return RetinaOutcome::Reconnect(format!("FFmpeg stdout read error: {e}"));
                        }
                        Err(_) => {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            stderr_task.abort();
                            return RetinaOutcome::Reconnect("FFmpeg RTSP tidak menerima frame selama 20s".into());
                        }
                    }
                }
            }
        }

        let _ = child.wait().await;
        let stderr_tail = stderr_task.await.unwrap_or_default();
        if !got_any_frame {
            if let Some(next_flag) = next_ffmpeg_timeout_flag(&timeout_flag, &stderr_tail) {
                timeout_flag = next_flag.to_string();
                continue;
            }
            if let Some(failed_hw) = use_hwaccel.take() {
                tracing::warn!(
                    "Camera #{cam_id}: FFmpeg GPU hwaccel '{failed_hw}' gagal sebelum menerima frame ({}); fallback otomatis ke decode CPU",
                    stderr_tail.lines().last().unwrap_or("unknown").trim()
                );
                continue;
            }
        }
        let reason = stderr_tail
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(str::trim)
            .unwrap_or("FFmpeg RTSP stream berhenti")
            .to_string();
        return RetinaOutcome::Reconnect(reason);
    }

    RetinaOutcome::Reconnect("FFmpeg fallback gagal setelah mencoba semua opsi timeout".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_rtsp_url_extracts_credentials_and_strips_userinfo() {
        let (url, creds) =
            parse_rtsp_url_and_creds("rtsp://admin:pass%40123@192.168.1.50:554/Streaming/Channels/101")
                .unwrap();
        assert_eq!(url.as_str(), "rtsp://192.168.1.50:554/Streaming/Channels/101");
        let c = creds.unwrap();
        assert_eq!(c.username, "admin");
        assert_eq!(c.password, "pass@123");
    }

    #[test]
    fn test_parse_rtsp_url_without_credentials() {
        let (url, creds) = parse_rtsp_url_and_creds("rtsp://10.0.0.10:554/live").unwrap();
        assert_eq!(url.as_str(), "rtsp://10.0.0.10:554/live");
        assert!(creds.is_none());
    }

    #[test]
    fn test_downscale_rgb_respects_max_width() {
        let big = RgbImage::new(2560, 1440);
        let scaled = downscale_rgb_if_needed(big, 1920);
        assert_eq!(scaled.dimensions(), (1920, 1080));

        let same = RgbImage::new(1280, 720);
        let kept = downscale_rgb_if_needed(same, 1920);
        assert_eq!(kept.dimensions(), (1280, 720));

        let native = RgbImage::new(2560, 1440);
        let kept_native = downscale_rgb_if_needed(native, 0);
        assert_eq!(kept_native.dimensions(), (2560, 1440));
    }

    #[test]
    fn test_avcc_extradata_to_annex_b_parses_sps_and_pps() {
        let avcc = [
            0x01, 0x64, 0x00, 0x28, 0xFF, // header
            0xE1, 0x00, 0x03, 0x67, 0x64, 0x00, // 1 SPS
            0x01, 0x00, 0x02, 0x68, 0xEE, // 1 PPS
        ];
        let annex_b = extradata_to_annex_b(&avcc);
        assert_eq!(
            annex_b,
            vec![
                0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, // SPS
                0x00, 0x00, 0x00, 0x01, 0x68, 0xEE // PPS
            ]
        );
    }

    #[test]
    fn test_extradata_to_annex_b_preserves_existing_annex_b() {
        let annex = [0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x00, 0x00, 0x01, 0x68, 0xCE];
        assert_eq!(extradata_to_annex_b(&annex), annex.to_vec());
    }

    #[test]
    fn test_extract_jpeg_frames_and_timeout_flag_cascade() {
        let mut buf = Vec::new();
        assert!(extract_jpeg_frames_from_chunk(&mut buf, &[0x12, 0xFF, 0xD8, 0xAA]).is_empty());
        let out = extract_jpeg_frames_from_chunk(
            &mut buf,
            &[0xBB, 0xFF, 0xD9, 0xFF, 0xD8, 0x11, 0x22, 0xFF, 0xD9],
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], vec![0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9]);
        assert_eq!(out[1], vec![0xFF, 0xD8, 0x11, 0x22, 0xFF, 0xD9]);
        assert!(buf.is_empty());

        assert_eq!(
            next_ffmpeg_timeout_flag("-timeout", "Unrecognized option 'timeout'."),
            Some("-rw_timeout")
        );
        assert_eq!(
            next_ffmpeg_timeout_flag("-rw_timeout", "Unrecognized option 'rw_timeout'."),
            Some("-stimeout")
        );
        assert_eq!(
            next_ffmpeg_timeout_flag("-stimeout", "Option stimeout not found."),
            None
        );
    }
}
