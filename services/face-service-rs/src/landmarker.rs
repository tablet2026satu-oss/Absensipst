use anyhow::{Context, Result};
use image::{imageops::FilterType, RgbImage};
use ndarray::Array4;
use ort::{session::Session, value::Tensor};

/// MediaPipe Face Landmark 192x192 ONNX extractor -> 5 titik alignment ArcFace
pub struct MediaPipeLandmarker {
    session: Option<Session>,
}

impl MediaPipeLandmarker {
    /// Memuat model MediaPipe Face Landmark ONNX. Jika file tidak ada, fallback ke estimasi 6-keypoint BlazeFace.
    pub fn load_optional(model_path: &str, intra_threads: usize) -> Result<Self> {
        if !std::path::Path::new(model_path).exists() {
            tracing::warn!(
                "Model landmark '{}' tidak ditemukan; menggunakan fallback konversi 6-keypoint BlazeFace.",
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

    /// Mengambil 5 landmark presisi:
    /// [left_eye, right_eye, nose_tip, left_mouth_corner(61), right_mouth_corner(291)]
    pub fn extract_5_landmarks(
        &mut self,
        img: &RgbImage,
        bbox: [f32; 4],
        blazeface_kps6: &[[f32; 2]; 6],
    ) -> Result<[[f32; 2]; 5]> {
        let Some(session) = &mut self.session else {
            return Ok(blazeface_kps6_to_arcface5(blazeface_kps6));
        };

        let bw = (bbox[2] - bbox[0]).max(1.0);
        let bh = (bbox[3] - bbox[1]).max(1.0);
        let side = bw.max(bh) * 1.5; // 25% margin di semua sisi sesuai spec MediaPipe FaceMesh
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

        // Cari tensor output FaceMesh dengan >= 468 * 3 koordinat secara dinamis
        let mut lm_data_vec: Option<Vec<f32>> = None;
        for i in 0..outputs.len() {
            if let Ok((_, data)) = outputs[i].try_extract_tensor::<f32>() {
                if data.len() >= 468 * 3 {
                    lm_data_vec = Some(data.to_vec());
                    break;
                }
            }
        }
        let Some(lm_data) = lm_data_vec else {
            return Ok(blazeface_kps6_to_arcface5(blazeface_kps6));
        };

        // Deteksi otomatis skala output model ([0..1] ter-normalisasi vs [0..192] piksel)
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

        // Rata-rata sudut luar & dalam mata kiri (33, 133) dan kanan (362, 263),
        // hidung (1), sudut bibir kiri (61), sudut bibir kanan (291).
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
        if !are_5_landmarks_valid(&lm5) {
            return Ok(blazeface_kps6_to_arcface5(blazeface_kps6));
        }

        Ok(lm5)
    }
}

pub fn are_5_landmarks_valid(lm5: &[[f32; 2]; 5]) -> bool {
    let left_eye = lm5[0];
    let right_eye = lm5[1];
    let mouth_l = lm5[3];
    let mouth_r = lm5[4];
    let all_finite = lm5
        .iter()
        .all(|p| p[0].is_finite() && p[1].is_finite());
    let inter_eye = (right_eye[0] - left_eye[0]).hypot(right_eye[1] - left_eye[1]);
    all_finite
        && left_eye[0] < right_eye[0]
        && inter_eye >= 4.0
        && mouth_l[0] <= mouth_r[0]
}

/// Konversi 6 keypoint BlazeFace -> 5 titik ArcFace (estimasi sudut bibir dari vektor antar-mata)
pub fn blazeface_kps6_to_arcface5(kps6: &[[f32; 2]; 6]) -> [[f32; 2]; 5] {
    // MediaPipe BlazeFace order: [0: right_eye(viewer left), 1: left_eye(viewer right), 2: nose, 3: mouth_center, ...]
    let eye_left = if kps6[0][0] <= kps6[1][0] { kps6[0] } else { kps6[1] };
    let eye_right = if kps6[0][0] <= kps6[1][0] { kps6[1] } else { kps6[0] };
    let nose = kps6[2];
    let mouth_c = kps6[3];

    let dx = eye_right[0] - eye_left[0];
    let dy = eye_right[1] - eye_left[1];
    // Lebar sudut mulut secara proporsional ~0.42x jarak kedua mata di kedua sisi pusat mulut
    let mouth_left = [mouth_c[0] - 0.42 * dx, mouth_c[1] - 0.42 * dy];
    let mouth_right = [mouth_c[0] + 0.42 * dx, mouth_c[1] + 0.42 * dy];

    [eye_left, eye_right, nose, mouth_left, mouth_right]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_blazeface_kps6_fallback_produces_valid_5_landmarks() {
        let kps6 = [
            [100.0, 120.0],
            [160.0, 120.0],
            [130.0, 150.0],
            [130.0, 180.0],
            [70.0, 130.0],
            [190.0, 130.0],
        ];
        let lm5 = blazeface_kps6_to_arcface5(&kps6);
        assert!(are_5_landmarks_valid(&lm5));
        assert!(lm5[3][0] < lm5[4][0]);
    }
}
