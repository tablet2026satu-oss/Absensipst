use image::RgbImage;

#[derive(Debug, Clone)]
pub struct QualityConfig {
    pub min_confidence: f32,
    pub min_face_size: f32,
    pub max_face_size: f32,
    pub blur_threshold: f32,
    pub max_yaw_deg: f32,
    pub max_pitch_deg: f32,
    pub min_face_brightness: f32,
    pub weight_confidence: f32,
    pub weight_size: f32,
    pub weight_sharpness: f32,
    pub weight_frontal: f32,
    pub adaptive_threshold_enabled: bool,
    pub threshold_recognition: f32,
    pub threshold_high_quality: f32,
    pub threshold_mid_quality: f32,
    pub min_quality_threshold: Option<f32>,
    pub high_quality_cutoff: Option<f32>,
}

impl Default for QualityConfig {
    fn default() -> Self {
        Self {
            min_confidence: 0.60,
            min_face_size: 320.0,
            max_face_size: 0.0,
            blur_threshold: 100.0,
            max_yaw_deg: 30.0,
            max_pitch_deg: 25.0,
            min_face_brightness: 48.0,
            weight_confidence: 0.30,
            weight_size: 0.25,
            weight_sharpness: 0.25,
            weight_frontal: 0.20,
            adaptive_threshold_enabled: true,
            threshold_recognition: 0.70,
            threshold_high_quality: 0.60,
            threshold_mid_quality: 0.75,
            min_quality_threshold: None,
            high_quality_cutoff: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FaceBrightnessStats {
    pub mean_luma: f32,
    pub luma_std: f32,
    pub dark_ratio: f32,
}

/// Menghitung statistik pencahayaan pada 70% inti tengah wajah (menghindari rambut/tepi latar belakang)
pub fn compute_face_brightness_stats(img: &RgbImage, bbox: [f32; 4]) -> FaceBrightnessStats {
    let w = img.width() as i32;
    let h = img.height() as i32;
    if w < 4 || h < 4 {
        return FaceBrightnessStats {
            mean_luma: 0.0,
            luma_std: 0.0,
            dark_ratio: 1.0,
        };
    }

    let bw = (bbox[2] - bbox[0]).max(4.0);
    let bh = (bbox[3] - bbox[1]).max(4.0);
    let ix1 = ((bbox[0] + bw * 0.15).floor() as i32).clamp(0, w - 1);
    let iy1 = ((bbox[1] + bh * 0.15).floor() as i32).clamp(0, h - 1);
    let ix2 = ((bbox[2] - bw * 0.15).ceil() as i32).clamp(ix1 + 1, w);
    let iy2 = ((bbox[3] - bh * 0.15).ceil() as i32).clamp(iy1 + 1, h);

    let step = ((ix2 - ix1).max(iy2 - iy1) / 48).max(1);
    let mut sum = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut dark_cnt = 0_u64;
    let mut count = 0_u64;

    let mut y = iy1;
    while y < iy2 {
        let mut x = ix1;
        while x < ix2 {
            let p = img.get_pixel(x as u32, y as u32).0;
            let luma = 0.299 * (p[0] as f64) + 0.587 * (p[1] as f64) + 0.114 * (p[2] as f64);
            sum += luma;
            sum_sq += luma * luma;
            if luma < 36.0 {
                dark_cnt += 1;
            }
            count += 1;
            x += step;
        }
        y += step;
    }

    if count == 0 {
        return FaceBrightnessStats {
            mean_luma: 0.0,
            luma_std: 0.0,
            dark_ratio: 1.0,
        };
    }

    let mean = sum / (count as f64);
    let var = ((sum_sq / (count as f64)) - mean * mean).max(0.0);
    FaceBrightnessStats {
        mean_luma: mean as f32,
        luma_std: var.sqrt() as f32,
        dark_ratio: (dark_cnt as f32) / (count as f32),
    }
}

/// Tolak/cancel jika wajah hitam/gelap, siluet backlit parah, atau gambar rata hitam/putih tanpa kontras
pub fn is_face_too_dark_or_flat(stats: FaceBrightnessStats, min_brightness: f32) -> bool {
    let min_luma = min_brightness.clamp(20.0, 120.0);
    if stats.mean_luma < min_luma {
        return true;
    }
    if stats.dark_ratio > 0.70 {
        return true;
    }
    if stats.luma_std < 11.0 {
        return true;
    }
    if stats.mean_luma > 242.0 && stats.luma_std < 12.0 {
        return true;
    }
    false
}

pub fn laplacian_variance(img: &RgbImage, bbox: [f32; 4]) -> f32 {
    let w = img.width() as i32;
    let h = img.height() as i32;
    if w < 4 || h < 4 {
        return 0.0;
    }

    let x1 = (bbox[0].floor() as i32).clamp(0, w - 3);
    let y1 = (bbox[1].floor() as i32).clamp(0, h - 3);
    let x2 = (bbox[2].ceil() as i32).clamp(x1 + 2, w - 1);
    let y2 = (bbox[3].ceil() as i32).clamp(y1 + 2, h - 1);

    let luma = |x: i32, y: i32| -> f32 {
        let p = img.get_pixel(x as u32, y as u32).0;
        0.299 * (p[0] as f32) + 0.587 * (p[1] as f32) + 0.114 * (p[2] as f32)
    };

    let mut sum = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut count = 0_u64;

    for y in (y1 + 1)..y2 {
        for x in (x1 + 1)..x2 {
            let lap =
                luma(x - 1, y) + luma(x + 1, y) + luma(x, y - 1) + luma(x, y + 1) - 4.0 * luma(x, y);
            sum += lap as f64;
            sum_sq += (lap * lap) as f64;
            count += 1;
        }
    }
    if count == 0 {
        return 0.0;
    }
    let mean = sum / (count as f64);
    ((sum_sq / (count as f64)) - mean * mean).max(0.0) as f32
}

/// Menghitung estimasi yaw & pitch (derajat) serta skor frontal [0..1] dari 5 landmark
pub fn estimate_pose_and_frontal(lm: &[[f32; 2]; 5]) -> (f32, f32, f32) {
    let left_eye = lm[0];
    let right_eye = lm[1];
    let nose = lm[2];
    let mouth_l = lm[3];
    let mouth_r = lm[4];

    let eye_cx = 0.5 * (left_eye[0] + right_eye[0]);
    let eye_cy = 0.5 * (left_eye[1] + right_eye[1]);
    let mouth_cy = 0.5 * (mouth_l[1] + mouth_r[1]);
    let inter_eye = ((right_eye[0] - left_eye[0]).hypot(right_eye[1] - left_eye[1])).max(1.0);

    let yaw_ratio = ((nose[0] - eye_cx) / (0.5 * inter_eye)).clamp(-1.5, 1.5);
    let yaw_deg = yaw_ratio.abs() * 35.0;

    let eye_to_mouth = (mouth_cy - eye_cy).max(1.0);
    let nose_rel = ((nose[1] - eye_cy) / eye_to_mouth).clamp(-0.5, 1.5);
    let pitch_deg = (nose_rel - 0.5).abs() * 50.0;

    let roll_rad = (right_eye[1] - left_eye[1]).atan2((right_eye[0] - left_eye[0]).max(1.0));
    let roll_penalty = (roll_rad.abs() / 0.55).min(1.0);

    let frontal = (1.0 - (yaw_deg / 60.0).min(0.6) - (pitch_deg / 60.0).min(0.4))
        * (1.0 - 0.35 * roll_penalty);
    (yaw_deg, pitch_deg, frontal.clamp(0.0, 1.0))
}

pub fn compute_quality_score(
    confidence: f32,
    face_size_px: f32,
    sharpness_norm: f32,
    frontal_score: f32,
    cfg: &QualityConfig,
) -> f32 {
    let conf = confidence.clamp(0.0, 1.0);
    let size_denom = (cfg.min_face_size * 1.5).max(120.0);
    let size_norm = (face_size_px / size_denom).clamp(0.0, 1.0);
    let sharp = sharpness_norm.clamp(0.0, 1.0);
    let frontal = frontal_score.clamp(0.0, 1.0);
    let total_w =
        (cfg.weight_confidence + cfg.weight_size + cfg.weight_sharpness + cfg.weight_frontal)
            .max(1e-6);
    let score = (cfg.weight_confidence * conf
        + cfg.weight_size * size_norm
        + cfg.weight_sharpness * sharp
        + cfg.weight_frontal * frontal)
        / total_w;
    (score.clamp(0.0, 1.0) * 10000.0).round() / 10000.0
}

pub fn resolve_adaptive_threshold(quality: f32, cfg: &QualityConfig) -> (bool, f32, &'static str) {
    let min_q = cfg.min_quality_threshold.unwrap_or(0.50);
    let high_q = cfg.high_quality_cutoff.unwrap_or(0.75);
    if quality < min_q {
        return (false, 1.0, "low_quality");
    }
    if !cfg.adaptive_threshold_enabled {
        return (true, cfg.threshold_recognition, "fixed");
    }
    if quality >= high_q {
        (true, cfg.threshold_high_quality, "high_quality")
    } else {
        (true, cfg.threshold_mid_quality, "mid_quality")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn calibrated_cctv_cfg() -> QualityConfig {
        QualityConfig {
            min_face_size: 120.0,
            blur_threshold: 40.0,
            max_yaw_deg: 42.0,
            max_pitch_deg: 32.0,
            min_face_brightness: 32.0,
            weight_confidence: 0.30,
            weight_size: 0.20,
            weight_sharpness: 0.30,
            weight_frontal: 0.20,
            threshold_recognition: 0.62,
            threshold_high_quality: 0.55,
            threshold_mid_quality: 0.66,
            ..QualityConfig::default()
        }
    }

    #[test]
    fn test_frontal_pose_and_adaptive_threshold() {
        let frontal_lm = [
            [40.0, 50.0],
            [80.0, 50.0],
            [60.0, 72.0],
            [45.0, 94.0],
            [75.0, 94.0],
        ];
        let (yaw, pitch, score) = estimate_pose_and_frontal(&frontal_lm);
        assert!(yaw < 5.0);
        assert!(pitch < 5.0);
        assert!(score > 0.9);

        let cfg = calibrated_cctv_cfg();
        assert_eq!(resolve_adaptive_threshold(0.45, &cfg), (false, 1.0, "low_quality"));
        assert_eq!(resolve_adaptive_threshold(0.80, &cfg), (true, 0.55, "high_quality"));
        assert_eq!(resolve_adaptive_threshold(0.65, &cfg), (true, 0.66, "mid_quality"));
    }

    #[test]
    fn test_compute_quality_score_adaptive_size_norm() {
        let cfg = calibrated_cctv_cfg();
        // min_face_size=120 -> size_denom=180; face_size_px=180 -> size_norm=1.0
        let q180 = compute_quality_score(0.80, 180.0, 0.80, 0.80, &cfg);
        assert!((q180 - 0.84).abs() < 1e-4, "expected 0.84, got {q180}");
        // face_size_px=90 -> size_norm=0.5; delta = 0.20 * (1.0 - 0.5) = 0.10
        let q90 = compute_quality_score(0.80, 90.0, 0.80, 0.80, &cfg);
        assert!((q90 - 0.74).abs() < 1e-4, "expected 0.74, got {q90}");
        let (ok, _, _) = resolve_adaptive_threshold(q90, &cfg);
        assert!(ok);
    }

    #[test]
    fn test_dark_black_face_rejection() {
        let dark_img = RgbImage::from_pixel(200, 200, Rgb([12, 12, 12]));
        let stats = compute_face_brightness_stats(&dark_img, [20.0, 20.0, 180.0, 180.0]);
        assert!(is_face_too_dark_or_flat(stats, 48.0));

        // Wajah normal dengan variasi pencahayaan realistis harus lolos
        let mut lit = RgbImage::from_pixel(200, 200, Rgb([145, 118, 102]));
        for y in 40..160 {
            for x in 40..160 {
                let shade = (((y - 40) * 75) / 120) as u8;
                let cheek = (((x - 40) * 30) / 120) as u8;
                lit.put_pixel(x, y, Rgb([110 + shade, 88 + shade, 75 + cheek]));
            }
        }
        let lit_stats = compute_face_brightness_stats(&lit, [20.0, 20.0, 180.0, 180.0]);
        assert!(
            !is_face_too_dark_or_flat(lit_stats, 48.0),
            "expected lit face to pass, got {:?}",
            lit_stats
        );
    }
}
