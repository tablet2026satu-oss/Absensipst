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
        let (_, lm_data) = outputs[0].try_extract_tensor::<f32>()?;

        // MediaPipe FaceMesh 468 landmark x 3 (x, y, z) dalam ruang 192x192
        if lm_data.len() < 468 * 3 {
            return Ok(blazeface_kps6_to_arcface5(blazeface_kps6));
        }

        let pt = |idx: usize| -> [f32; 2] {
            let nx = (lm_data[idx * 3] / 192.0).clamp(0.0, 1.0);
            let ny = (lm_data[idx * 3 + 1] / 192.0).clamp(0.0, 1.0);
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

        Ok([left_eye, right_eye, nose_tip, mouth_left, mouth_right])
    }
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
