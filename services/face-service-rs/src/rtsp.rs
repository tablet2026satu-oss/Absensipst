use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use image::{imageops::FilterType, RgbImage};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use retina::client::{Credentials, PlayOptions, Session, SessionOptions, SetupOptions, Transport};
use retina::codec::{CodecItem, FrameFormat, ParametersRef};
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetinaOutcome {
    Stopped,
    Reconnect(String),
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

pub async fn run_retina_h264_session(
    cam_id: i64,
    rtsp_url: &str,
    fps: u32,
    capture_max_width: u32,
    stop_rx: &mut tokio::sync::watch::Receiver<bool>,
    frame_tx: tokio::sync::mpsc::Sender<RgbImage>,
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
        return RetinaOutcome::UnsupportedCodec(format!(
            "Codec kamera '{encoding_name}' tidak didukung (hanya H.264). Ubah pengaturan kamera CCTV ke H.264."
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
            return RetinaOutcome::Reconnect(format!("Inisialisasi OpenH264 gagal: {e}"));
        }
    };

    tracing::info!("Camera #{cam_id}: terhubung via Rust Retina (H.264)");

    let min_interval = Duration::from_secs_f64(1.0 / (fps.clamp(1, 15) as f64));
    let mut last_emit: Option<Instant> = None;
    let mut seen_keyframe = false;
    let mut skipped_before_keyframe: u32 = 0;
    let mut sent_extradata = false;
    let mut pending_new_params = false;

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

                pending_new_params |= frame.has_new_parameters();

                if !seen_keyframe {
                    if frame.is_random_access_point() || skipped_before_keyframe >= 90 {
                        seen_keyframe = true;
                    } else {
                        skipped_before_keyframe += 1;
                        continue;
                    }
                }

                let now = Instant::now();
                let should_emit = last_emit
                    .map(|prev| now.duration_since(prev) >= min_interval)
                    .unwrap_or(true);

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
                    for nal in openh264::nal_units(&payload) {
                        if let Ok(Some(yuv)) = dec.decode(nal) {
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
                    }
                    (dec, latest_rgb)
                })
                .await;

                match decode_res {
                    Ok((dec, maybe_rgb)) => {
                        h264_decoder = Some(dec);
                        if let Some(rgb) = maybe_rgb {
                            last_emit = Some(now);
                            if let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) =
                                frame_tx.try_send(rgb)
                            {
                                return RetinaOutcome::Stopped;
                            }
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
        // AVCDecoderConfigurationRecord: 1 SPS (3 bytes) + 1 PPS (2 bytes)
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
}
