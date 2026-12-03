use anyhow::{anyhow, Context, Result};
use image::{imageops::FilterType, RgbImage};
use ndarray::Array4;
use ort::{session::Session, value::Tensor};

#[derive(Debug, Clone)]
pub struct LandmarkerOutput {
    pub lm5: [[f32; 2]; 5],
    pub ioi_px: f32,
}

/// Menghitung Inter-Ocular Distance / Inter-Ocular Interval (IOI) dalam piksel
/// dari pusat mata kiri dan pusat mata kanan.
pub fn compute_ioi_px(lm5: &[[f32; 2]; 5]) -> f32 {
    (lm5[1][0] - lm5[0][0]).hypot(lm5[1][1] - lm5[0][1])
}

/// MediaPipe Face Landmark 192x192 ONNX extractor + verifikasi face presence & geometri wajah
pub struct MediaPipeLandmarker {
    session: Option<Session>,
}

impl MediaPipeLandmarker {
    pub fn load_optional(model_path: &str, intra_threads: usize) -> Result<Self> {
        if !std::path::Path::new(model_path).exists() {
            tracing::warn!(
                "Model landmark '{}' tidak ditemukan; menggunakan fallback 5-keypoint detektor.",
                model_path
            );
            return Ok(Self { session: None });
        }
        let session = Session::builder()?
            .with_intra_threads(intra_threads.max(1))?
            .with_inter_threads(1)?
            .commit_from_file(model_path)
            .with_context(|| format!("Gagal memuat MediaPipe FaceLandmark ONNX: {model_path}"))?;
        Ok(Self {
            session: Some(session),
        })
    }

    pub fn has_landmark_model(&self) -> bool {
        self.session.is_some()
    }

    pub fn extract_5_landmarks(
        &mut self,
        img: &RgbImage,
        bbox: [f32; 4],
        detector_kps5: Option<&[[f32; 2]; 5]>,
        blazeface_kps6: Option<&[[f32; 2]; 6]>,
    ) -> Result<[[f32; 2]; 5]> {
        Ok(self
            .extract_5_landmarks_with_ioi(img, bbox, detector_kps5, blazeface_kps6)?
            .lm5)
    }

    /// Mengambil 5 landmark presisi + IOI (Inter-Ocular Distance dalam piksel frame):
    /// [left_eye, right_eye, nose_tip, left_mouth_corner(61), right_mouth_corner(291)]
    /// Sekaligus memvalidasi face-presence score agar kepala belakang / bahu / objek non-wajah ditolak.
    pub fn extract_5_landmarks_with_ioi(
        &mut self,
        img: &RgbImage,
        bbox: [f32; 4],
        detector_kps5: Option<&[[f32; 2]; 5]>,
        blazeface_kps6: Option<&[[f32; 2]; 6]>,
    ) -> Result<LandmarkerOutput> {
        let Some(session) = &mut self.session else {
            let fallback = fallback_5_landmarks(detector_kps5, blazeface_kps6)
                .ok_or_else(|| anyhow!("Tidak ada landmark detektor yang tersedia"))?;
            if !are_5_landmarks_valid(&fallback, bbox) {
                return Err(anyhow!("Geometri 5 landmark detektor tidak valid"));
            }
            let ioi_px = compute_ioi_px(&fallback);
            return Ok(LandmarkerOutput { lm5: fallback, ioi_px });
        };

        let bw = (bbox[2] - bbox[0]).max(1.0);
        let bh = (bbox[3] - bbox[1]).max(1.0);
        let side = bw.max(bh) * 1.45;
        let cx = 0.5 * (bbox[0] + bbox[2]);
        let cy = 0.5 * (bbox[1] + bbox[3]);

        let img_w = img.width() as f32;
        let img_h = img.height() as f32;
        let rx1 = (cx - 0.5 * side).max(0.0);
        let ry1 = (cy - 0.5 * side).max(0.0);
        let rx2 = (cx + 0.5 * side).min(img_w);
        let ry2 = (cy + 0.5 * side).min(img_h);
        let rw = (rx2 - rx1).round().max(8.0) as u32;
        let rh = (ry2 - ry1).round().max(8.0) as u32;

        let roi = image::imageops::crop_imm(img, rx1 as u32, ry1 as u32, rw, rh).to_image();
        let resized = image::imageops::resize(&roi, 192, 192, FilterType::Triangle);

        let mut input = Array4::<f32>::zeros((1, 3, 192, 192));
        for (x, y, p) in resized.enumerate_pixels() {
            input[[0, 0, y as usize, x as usize]] = (p[0] as f32) / 255.0;
            input[[0, 1, y as usize, x as usize]] = (p[1] as f32) / 255.0;
            input[[0, 2, y as usize, x as usize]] = (p[2] as f32) / 255.0;
        }

        let tensor = Tensor::from_array(input)?;
        let outputs = session.run(ort::inputs![tensor])?;

        let mut lm_data_vec: Option<Vec<f32>> = None;
        let mut score_logit: Option<f32> = None;
        for i in 0..outputs.len() {
            if let Ok((_, data)) = outputs[i].try_extract_tensor::<f32>() {
                if data.len() >= 468 * 3 && lm_data_vec.is_none() {
                    lm_data_vec = Some(data.to_vec());
                } else if !data.is_empty() && data.len() <= 4 && score_logit.is_none() {
                    score_logit = Some(data[0]);
                }
            }
        }

        if let Some(logit) = score_logit {
            let prob = 1.0 / (1.0 + (-logit.clamp(-50.0, 50.0)).exp());
            if prob < 0.25 {
                return Err(anyhow!(
                    "FaceMesh face-presence sangat rendah ({prob:.3}, kemungkinan belakang kepala/non-wajah)"
                ));
            }
            if prob < 0.55 {
                if let Some(kps5) = detector_kps5 {
                    if are_5_landmarks_valid(kps5, bbox) {
                        return Ok(LandmarkerOutput {
                            lm5: *kps5,
                            ioi_px: compute_ioi_px(kps5),
                        });
                    }
                }
                return Err(anyhow!(
                    "FaceMesh face-presence rendah ({prob:.3}) dan tidak ada 5-keypoint valid"
                ));
            }
        }

        let Some(lm_data) = lm_data_vec else {
            if let Some(kps5) = detector_kps5 {
                if are_5_landmarks_valid(kps5, bbox) {
                    return Ok(LandmarkerOutput {
                        lm5: *kps5,
                        ioi_px: compute_ioi_px(kps5),
                    });
                }
            }
            return Err(anyhow!("Output landmark FaceMesh tidak ditemukan"));
        };

        let mut max_coord = 0.0_f32;
        for idx in [1_usize, 33, 61, 133, 263, 291, 362] {
            max_coord = max_coord
                .max(lm_data[idx * 3].abs())
                .max(lm_data[idx * 3 + 1].abs());
        }
        let denom = if max_coord <= 2.0 { 1.0 } else { 192.0 };

        let pt = |idx: usize| -> [f32; 2] {
            let nx = (lm_data[idx * 3] / denom).clamp(0.0, 1.0);
            let ny = (lm_data[idx * 3 + 1] / denom).clamp(0.0, 1.0);
            [rx1 + nx * (rw as f32), ry1 + ny * (rh as f32)]
        };

        let l_outer = pt(33);
        let l_inner = pt(133);
        let left_eye = [0.5 * (l_outer[0] + l_inner[0]), 0.5 * (l_outer[1] + l_inner[1])];

        let r_inner = pt(362);
        let r_outer = pt(263);
        let right_eye = [0.5 * (r_inner[0] + r_outer[0]), 0.5 * (r_inner[1] + r_outer[1])];

        let nose_tip = pt(1);
        let mouth_left = pt(61);
        let mouth_right = pt(291);

        let lm5 = [left_eye, right_eye, nose_tip, mouth_left, mouth_right];
        if !are_5_landmarks_valid(&lm5, bbox) {
            if let Some(kps5) = detector_kps5 {
                if are_5_landmarks_valid(kps5, bbox) {
                    return Ok(LandmarkerOutput {
                        lm5: *kps5,
                        ioi_px: compute_ioi_px(kps5),
                    });
                }
            }
            return Err(anyhow!("Geometri 5 landmark wajah tidak proporsional"));
        }

        let ioi_px = compute_ioi_px(&lm5);
        Ok(LandmarkerOutput { lm5, ioi_px })
    }
}

fn fallback_5_landmarks(
    detector_kps5: Option<&[[f32; 2]; 5]>,
    blazeface_kps6: Option<&[[f32; 2]; 6]>,
) -> Option<[[f32; 2]; 5]> {
    if let Some(k5) = detector_kps5 {
        return Some(*k5);
    }
    blazeface_kps6.map(blazeface_kps6_to_arcface5)
}

pub fn are_5_landmarks_valid(lm5: &[[f32; 2]; 5], bbox: [f32; 4]) -> bool {
    let bw = (bbox[2] - bbox[0]).max(1.0);
    let bh = (bbox[3] - bbox[1]).max(1.0);
    let margin_x = bw * 0.20;
    let margin_y = bh * 0.20;

    let all_finite_and_in_box = lm5.iter().all(|p| {
        p[0].is_finite()
            && p[1].is_finite()
            && p[0] >= bbox[0] - margin_x
            && p[0] <= bbox[2] + margin_x
            && p[1] >= bbox[1] - margin_y
            && p[1] <= bbox[3] + margin_y
    });
    if !all_finite_and_in_box {
        return false;
    }

    let left_eye = lm5[0];
    let right_eye = lm5[1];
    let nose = lm5[2];
    let mouth_l = lm5[3];
    let mouth_r = lm5[4];

    if left_eye[0] >= right_eye[0] || mouth_l[0] >= mouth_r[0] {
        return false;
    }

    let inter_eye = (right_eye[0] - left_eye[0]).hypot(right_eye[1] - left_eye[1]);
    let mouth_w = (mouth_r[0] - mouth_l[0]).hypot(mouth_r[1] - mouth_l[1]);
    if inter_eye < (bw * 0.12).max(4.0) || mouth_w < (bw * 0.10).max(3.0) {
        return false;
    }

    let eye_cy = 0.5 * (left_eye[1] + right_eye[1]);
    let mouth_cy = 0.5 * (mouth_l[1] + mouth_r[1]);
    let eye_to_mouth = mouth_cy - eye_cy;
    if eye_to_mouth < inter_eye * 0.30 || eye_to_mouth > inter_eye * 2.6 {
        return false;
    }

    if nose[1] < eye_cy - 0.20 * inter_eye || nose[1] > mouth_cy + 0.20 * inter_eye {
        return false;
    }

    true
}

pub fn blazeface_kps6_to_arcface5(kps6: &[[f32; 2]; 6]) -> [[f32; 2]; 5] {
    let eye_left = if kps6[0][0] <= kps6[1][0] { kps6[0] } else { kps6[1] };
    let eye_right = if kps6[0][0] <= kps6[1][0] { kps6[1] } else { kps6[0] };
    let nose = kps6[2];
    let mouth_c = kps6[3];

    let dx = eye_right[0] - eye_left[0];
    let dy = eye_right[1] - eye_left[1];
    let mouth_left = [mouth_c[0] - 0.42 * dx, mouth_c[1] - 0.42 * dy];
    let mouth_right = [mouth_c[0] + 0.42 * dx, mouth_c[1] + 0.42 * dy];

    [eye_left, eye_right, nose, mouth_left, mouth_right]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_blazeface_kps6_fallback_produces_valid_5_landmarks_and_ioi() {
        let bbox = [60.0, 70.0, 200.0, 230.0];
        let kps6 = [
            [100.0, 120.0],
            [160.0, 120.0],
            [130.0, 150.0],
            [130.0, 180.0],
            [70.0, 130.0],
            [190.0, 130.0],
        ];
        let lm5 = blazeface_kps6_to_arcface5(&kps6);
        assert!(are_5_landmarks_valid(&lm5, bbox));
        assert!(lm5[3][0] < lm5[4][0]);
        assert!((compute_ioi_px(&lm5) - 60.0).abs() < 1e-4);
    }

    #[test]
    fn test_are_5_landmarks_valid_rejects_collapsed_or_inverted_geometry() {
        let bbox = [0.0, 0.0, 200.0, 240.0];
        let bad = [
            [99.0, 80.0],
            [102.0, 80.0],
            [100.0, 120.0],
            [90.0, 160.0],
            [110.0, 160.0],
        ];
        assert!(!are_5_landmarks_valid(&bad, bbox));
    }
}
