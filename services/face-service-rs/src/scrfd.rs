use anyhow::{anyhow, Context, Result};
use image::{imageops::FilterType, RgbImage};
use ndarray::Array4;
use openvino::{Core, DeviceType, ElementType, InferRequest, RwPropertyKey, Shape, Tensor as OvTensor};
use ort::{session::Session, value::Tensor as OrtTensor};
use std::path::Path;

use crate::tracker::{box_iou, BBox};

#[derive(Debug, Clone)]
pub struct ScrfdDetection {
    pub bbox: [f32; 4],            // [x1, y1, x2, y2] dalam piksel frame asal
    pub confidence: f32,           // [0.0, 1.0]
    pub keypoints5: [[f32; 2]; 5], // [left_eye, right_eye, nose, mouth_left, mouth_right]
    pub from_roi: bool,            // true hanya jika berasal dari ROI crop pass / foto statis
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoiRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

use std::sync::OnceLock;

fn scrfd_norm_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut arr = [0.0_f32; 256];
        for (i, slot) in arr.iter_mut().enumerate() {
            *slot = (i as f32 - 127.5) / 128.0;
        }
        arr
    })
}

pub fn fill_scrfd_letterbox_input(resized: &RgbImage, sz: u32) -> Array4<f32> {
    let sz_u = sz as usize;
    let plane = sz_u * sz_u;
    let pad_val = -127.5_f32 / 128.0_f32;
    let mut input = Array4::<f32>::from_elem((1, 3, sz_u, sz_u), pad_val);
    let lut = scrfd_norm_lut();
    let copy_w = (resized.width() as usize).min(sz_u);
    let copy_h = (resized.height() as usize).min(sz_u);
    let src_stride = (resized.width() as usize) * 3;
    let src_raw = resized.as_raw();

    if let Some(dst_all) = input.as_slice_mut() {
        let (r_plane, gb_planes) = dst_all.split_at_mut(plane);
        let (g_plane, b_plane) = gb_planes.split_at_mut(plane);
        for y in 0..copy_h {
            let src_row = &src_raw[y * src_stride..y * src_stride + copy_w * 3];
            let dst_off = y * sz_u;
            let r_row = &mut r_plane[dst_off..dst_off + copy_w];
            let g_row = &mut g_plane[dst_off..dst_off + copy_w];
            let b_row = &mut b_plane[dst_off..dst_off + copy_w];
            for (x, rgb) in src_row.chunks_exact(3).enumerate() {
                r_row[x] = lut[rgb[0] as usize];
                g_row[x] = lut[rgb[1] as usize];
                b_row[x] = lut[rgb[2] as usize];
            }
        }
    }
    input
}

pub struct ScrfdDetector {
    session: Option<Session>,
    model_path: String,
    intra_threads: usize,
    ov_req: Option<InferRequest>,
    pub backend_name: &'static str,
    full_input_size: u32,
    roi_input_size: u32,
    ov_roi_supported: bool,
    roi_size_supported: bool,
    ov_warned_err: bool,
}

fn build_ort_scrfd_session(model_path: &str, intra_threads: usize) -> Result<Session> {
    Session::builder()?
        .with_intra_threads(intra_threads.max(1))?
        .with_inter_threads(1)?
        .commit_from_file(model_path)
        .with_context(|| format!("Gagal memuat model InsightFace SCRFD ONNX: {model_path}"))
}

impl ScrfdDetector {
    pub fn load(model_path: &str, intra_threads: usize) -> Result<Self> {
        let full_input_size = std::env::var("SCRFD_INPUT_SIZE")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(640)
            .clamp(320, 1280);

        let roi_input_size = std::env::var("SCRFD_ROI_INPUT_SIZE")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(320)
            .clamp(160, 640);

        let use_ov = std::env::var("SCRFD_USE_OPENVINO")
            .map(|v| v.trim() != "0" && !v.trim().eq_ignore_ascii_case("false"))
            .unwrap_or(true);

        let (ov_req, session, backend_name) = if use_ov {
            match try_load_openvino_scrfd(model_path, intra_threads) {
                Ok(req) => {
                    tracing::info!(
                        "SCRFD OpenVINO CPU runtime aktif (full={}, roi={}, lazy_fallback=ONNXRuntime)",
                        full_input_size,
                        roi_input_size
                    );
                    (Some(req), None, "openvino_cpu")
                }
                Err(e) => {
                    tracing::info!(
                        "SCRFD OpenVINO runtime tidak tersedia ({e}); menggunakan ONNXRuntime CPU fallback (full={}, roi={})",
                        full_input_size,
                        roi_input_size
                    );
                    let sess = build_ort_scrfd_session(model_path, intra_threads)?;
                    (None, Some(sess), "onnxruntime_cpu")
                }
            }
        } else {
            let sess = build_ort_scrfd_session(model_path, intra_threads)?;
            (None, Some(sess), "onnxruntime_cpu")
        };

        Ok(Self {
            session,
            model_path: model_path.to_string(),
            intra_threads: intra_threads.max(1),
            ov_req,
            backend_name,
            full_input_size,
            roi_input_size,
            ov_roi_supported: true,
            roi_size_supported: true,
            ov_warned_err: false,
        })
    }

    /// Full-frame pass SCRFD (`det_size=640`, letterbox murni tanpa stretch).
    /// Hanya dipakai untuk menemukan wajah baru saat tidak ada tracklet aktif.
    /// Hasil full-frame selalu menandai `from_roi = false` sehingga tidak boleh dipakai untuk snapshot gate.
    pub fn detect_full(&mut self, img: &RgbImage, min_conf: f32) -> Result<Vec<ScrfdDetection>> {
        if img.width() == 0 || img.height() == 0 {
            return Ok(Vec::new());
        }
        self.detect_single_with_size(img, self.full_input_size, min_conf, false)
    }

    /// Pass selektif ROI per tracklet (`±300x400 px`, `det_size=320`, fallback otomatis `640` bila model statis).
    /// Koordinat bbox dan 5 keypoint diproyeksikan kembali ke ruang frame asal dengan `from_roi = true`.
    pub fn detect_roi(
        &mut self,
        img: &RgbImage,
        roi: RoiRect,
        min_conf: f32,
    ) -> Result<Vec<ScrfdDetection>> {
        if img.width() == 0 || img.height() == 0 || roi.w < 16 || roi.h < 16 {
            return Ok(Vec::new());
        }
        let max_x = roi.x.min(img.width().saturating_sub(1));
        let max_y = roi.y.min(img.height().saturating_sub(1));
        let cw = roi.w.min(img.width().saturating_sub(max_x));
        let ch = roi.h.min(img.height().saturating_sub(max_y));
        if cw < 16 || ch < 16 {
            return Ok(Vec::new());
        }

        let cropped = image::imageops::crop_imm(img, max_x, max_y, cw, ch).to_image();
        let target_roi_sz = if self.roi_size_supported {
            self.roi_input_size
        } else {
            self.full_input_size
        };

        let mut dets = match self.detect_single_with_size(&cropped, target_roi_sz, min_conf, true) {
            Ok(d) => d,
            Err(e) if target_roi_sz != self.full_input_size => {
                tracing::warn!(
                    "SCRFD ROI det_size={} tidak didukung model ({e}); beralih permanen ke det_size={}",
                    target_roi_sz,
                    self.full_input_size
                );
                self.roi_size_supported = false;
                self.detect_single_with_size(&cropped, self.full_input_size, min_conf, true)?
            }
            Err(e) => return Err(e),
        };

        for d in &mut dets {
            d.bbox[0] += max_x as f32;
            d.bbox[1] += max_y as f32;
            d.bbox[2] += max_x as f32;
            d.bbox[3] += max_y as f32;
            for kp in &mut d.keypoints5 {
                kp[0] += max_x as f32;
                kp[1] += max_y as f32;
            }
            d.from_roi = true;
        }
        Ok(dets)
    }

    /// Kompatibilitas endpoint foto statis (`/enroll`, `/embed`, `/compare`).
    pub fn detect(&mut self, img: &RgbImage, min_conf: f32) -> Result<Vec<ScrfdDetection>> {
        if img.width() == 0 || img.height() == 0 {
            return Ok(Vec::new());
        }
        self.detect_single_with_size(img, self.full_input_size, min_conf, true)
    }

    fn detect_single_with_size(
        &mut self,
        img: &RgbImage,
        sz: u32,
        min_conf: f32,
        from_roi: bool,
    ) -> Result<Vec<ScrfdDetection>> {
        let (orig_w, orig_h) = (img.width() as f32, img.height() as f32);
        let (new_w, new_h, det_scale) = compute_letterbox_params(img.width(), img.height(), sz);

        let filter = if !from_roi && img.width() >= sz * 2 {
            FilterType::Nearest
        } else {
            FilterType::Triangle
        };
        let resized = image::imageops::resize(img, new_w, new_h, filter);
        let input = fill_scrfd_letterbox_input(&resized, sz);

        let raw_outputs = self.infer_raw(&input, sz)?;
        decode_scrfd_outputs(&raw_outputs, sz, orig_w, orig_h, det_scale, min_conf, from_roi)
    }

    fn infer_raw(&mut self, input: &Array4<f32>, sz: u32) -> Result<Vec<Vec<f32>>> {
        let allow_ov = sz == self.full_input_size || self.ov_roi_supported;
        if allow_ov {
            if let Some(req) = &mut self.ov_req {
                match infer_openvino(req, input, sz) {
                    Ok(ov_outs) if ov_outs.len() >= 6 => return Ok(ov_outs),
                    Ok(ov_outs) => {
                        if !self.ov_warned_err {
                            tracing::warn!(
                                "OpenVINO SCRFD output tensor tidak lengkap ({} < 6) pada sz={}; fallback ke ONNXRuntime.",
                                ov_outs.len(),
                                sz
                            );
                            self.ov_warned_err = true;
                        }
                    }
                    Err(e) => {
                        if sz != self.full_input_size {
                            tracing::warn!(
                                "OpenVINO SCRFD ROI sz={} gagal ({e}); menonaktifkan OpenVINO untuk ROI sz={}.",
                                sz,
                                sz
                            );
                            self.ov_roi_supported = false;
                        } else if !self.ov_warned_err {
                            tracing::warn!(
                                "OpenVINO SCRFD sz={} gagal ({e}); fallback ke ONNXRuntime CPU.",
                                sz
                            );
                            self.ov_warned_err = true;
                        }
                    }
                }
            }
        }

        if self.session.is_none() {
            self.session = Some(build_ort_scrfd_session(&self.model_path, self.intra_threads)?);
        }
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow!("ONNXRuntime SCRFD fallback session tidak tersedia"))?;
        let tensor = OrtTensor::from_array(input.clone())?;
        let outputs = session.run(ort::inputs![tensor])?;
        if outputs.len() < 6 {
            return Err(anyhow!(
                "Output tensor SCRFD tidak lengkap (didapat {} tensor)",
                outputs.len()
            ));
        }

        let mut vecs = Vec::with_capacity(outputs.len());
        for i in 0..outputs.len() {
            if let Ok((_, data)) = outputs[i].try_extract_tensor::<f32>() {
                vecs.push(data.to_vec());
            }
        }
        Ok(vecs)
    }
}

fn try_load_openvino_scrfd(onnx_path: &str, intra_threads: usize) -> Result<InferRequest> {
    let mut core = Core::new().map_err(|e| anyhow!("Core::new gagal: {e}"))?;

    let cache_dir = std::env::var("OV_CACHE_DIR").unwrap_or_else(|_| "/app/data/ov_cache".to_string());
    let _ = std::fs::create_dir_all(&cache_dir);
    let _ = core.set_property(&DeviceType::CPU, &RwPropertyKey::CacheDir, &cache_dir);
    let threads_str = intra_threads.max(1).to_string();
    let _ = core.set_property(&DeviceType::CPU, &RwPropertyKey::InferenceNumThreads, &threads_str);

    // Prioritaskan OpenVINO IR (.xml + .bin) bila sudah dikonversi, kalau belum muat ONNX langsung
    let p = Path::new(onnx_path);
    let ir_xml_alt = p.with_file_name("det_10g_openvino.xml");
    let ir_xml_same = p.with_extension("xml");

    let model = if ir_xml_alt.is_file() && ir_xml_alt.with_extension("bin").is_file() {
        core.read_model_from_file(
            &ir_xml_alt.to_string_lossy(),
            &ir_xml_alt.with_extension("bin").to_string_lossy(),
        )
        .map_err(|e| anyhow!("read_model IR gagal: {e}"))?
    } else if ir_xml_same.is_file() && ir_xml_same.with_extension("bin").is_file() {
        core.read_model_from_file(
            &ir_xml_same.to_string_lossy(),
            &ir_xml_same.with_extension("bin").to_string_lossy(),
        )
        .map_err(|e| anyhow!("read_model IR gagal: {e}"))?
    } else {
        core.read_model_from_file(onnx_path, "")
            .map_err(|e| anyhow!("read_model ONNX OpenVINO gagal: {e}"))?
    };

    let mut compiled = core
        .compile_model(&model, DeviceType::CPU)
        .map_err(|e| anyhow!("compile_model CPU gagal: {e}"))?;
    let infer_req = compiled
        .create_infer_request()
        .map_err(|e| anyhow!("create_infer_request gagal: {e}"))?;
    Ok(infer_req)
}

fn infer_openvino(req: &mut InferRequest, input: &Array4<f32>, sz: u32) -> Result<Vec<Vec<f32>>> {
    let shape = Shape::new(&[1, 3, sz as i64, sz as i64])
        .map_err(|e| anyhow!("OpenVINO Shape gagal: {e}"))?;
    let mut tensor = OvTensor::new(ElementType::F32, &shape)
        .map_err(|e| anyhow!("OpenVINO Tensor::new gagal: {e}"))?;
    let dst = tensor
        .get_data_mut::<f32>()
        .map_err(|e| anyhow!("OpenVINO get_data_mut gagal: {e}"))?;
    let src = input
        .as_slice()
        .ok_or_else(|| anyhow!("Input Array4 tidak kontigu"))?;
    if dst.len() != src.len() {
        return Err(anyhow!("Ukuran buffer OpenVINO tidak cocok"));
    }
    dst.copy_from_slice(src);

    req.set_input_tensor_by_index(0, &tensor)
        .map_err(|e| anyhow!("set_input_tensor gagal: {e}"))?;
    req.infer()
        .map_err(|e| anyhow!("OpenVINO infer gagal: {e}"))?;

    let mut outs = Vec::with_capacity(9);
    for i in 0..16 {
        match req.get_output_tensor_by_index(i) {
            Ok(t) => {
                if let Ok(slice) = t.get_data::<f32>() {
                    outs.push(slice.to_vec());
                }
            }
            Err(_) => break,
        }
    }
    Ok(outs)
}

fn decode_scrfd_outputs(
    outputs: &[Vec<f32>],
    sz: u32,
    orig_w: f32,
    orig_h: f32,
    det_scale: f32,
    min_conf: f32,
    from_roi: bool,
) -> Result<Vec<ScrfdDetection>> {
    if outputs.len() < 6 {
        return Err(anyhow!(
            "Output tensor SCRFD tidak lengkap (didapat {} tensor)",
            outputs.len()
        ));
    }

    let strides = [8_u32, 16_u32, 32_u32];
    let mut raw_dets = Vec::new();

    for stride in strides {
        let gw = (sz / stride).max(1);
        let gh = (sz / stride).max(1);
        let num_anchors = (gw * gh * 2) as usize;

        let mut score_idx: Option<usize> = None;
        let mut bbox_idx: Option<usize> = None;
        let mut kps_idx: Option<usize> = None;

        for (i, data) in outputs.iter().enumerate() {
            if data.len() == num_anchors && score_idx.is_none() {
                score_idx = Some(i);
            } else if data.len() == num_anchors * 4 && bbox_idx.is_none() {
                bbox_idx = Some(i);
            } else if data.len() == num_anchors * 10 && kps_idx.is_none() {
                kps_idx = Some(i);
            }
        }

        let (Some(si), Some(bi)) = (score_idx, bbox_idx) else {
            continue;
        };
        let score_data = &outputs[si];
        let bbox_data = &outputs[bi];
        let kps_opt = kps_idx.map(|ki| outputs[ki].as_slice());

        let already_prob = score_data
            .iter()
            .take(128)
            .all(|&v| (0.0..=1.0).contains(&v));

        let stride_f = stride as f32;
        for idx in 0..num_anchors {
            let raw_s = score_data[idx];
            let score = if already_prob {
                raw_s
            } else {
                1.0 / (1.0 + (-raw_s.clamp(-50.0, 50.0)).exp())
            };
            if score < min_conf {
                continue;
            }

            let cell = idx / 2;
            let gy = (cell / (gw as usize)) as f32;
            let gx = (cell % (gw as usize)) as f32;
            let cx = gx * stride_f;
            let cy = gy * stride_f;

            let b_base = idx * 4;
            let x1 = ((cx - bbox_data[b_base] * stride_f) / det_scale).clamp(0.0, orig_w);
            let y1 = ((cy - bbox_data[b_base + 1] * stride_f) / det_scale).clamp(0.0, orig_h);
            let x2 = ((cx + bbox_data[b_base + 2] * stride_f) / det_scale).clamp(0.0, orig_w);
            let y2 = ((cy + bbox_data[b_base + 3] * stride_f) / det_scale).clamp(0.0, orig_h);
            if x2 <= x1 + 4.0 || y2 <= y1 + 4.0 {
                continue;
            }

            let mut kps = [[0.0_f32; 2]; 5];
            if let Some(k_data) = kps_opt {
                let k_base = idx * 10;
                for k in 0..5 {
                    kps[k][0] =
                        ((cx + k_data[k_base + k * 2] * stride_f) / det_scale).clamp(0.0, orig_w);
                    kps[k][1] = ((cy + k_data[k_base + k * 2 + 1] * stride_f) / det_scale)
                        .clamp(0.0, orig_h);
                }
            } else {
                let bw = x2 - x1;
                let bh = y2 - y1;
                kps = [
                    [x1 + 0.30 * bw, y1 + 0.38 * bh],
                    [x1 + 0.70 * bw, y1 + 0.38 * bh],
                    [x1 + 0.50 * bw, y1 + 0.58 * bh],
                    [x1 + 0.35 * bw, y1 + 0.78 * bh],
                    [x1 + 0.65 * bw, y1 + 0.78 * bh],
                ];
            }

            raw_dets.push(ScrfdDetection {
                bbox: [x1, y1, x2, y2],
                confidence: score,
                keypoints5: kps,
                from_roi,
            });
        }
    }

    Ok(nms_scrfd(raw_dets, 0.40))
}

/// Menghitung ukuran letterbox tanpa stretch (skala seragam berdasarkan sisi terpanjang).
pub fn compute_letterbox_params(src_w: u32, src_h: u32, target_size: u32) -> (u32, u32, f32) {
    let sw = src_w.max(1) as f32;
    let sh = src_h.max(1) as f32;
    let sz = target_size.max(32) as f32;
    let det_scale = (sz / sw).min(sz / sh);
    let new_w = ((sw * det_scale).round() as u32).clamp(1, target_size.max(32));
    let new_h = ((sh * det_scale).round() as u32).clamp(1, target_size.max(32));
    (new_w, new_h, det_scale)
}

/// Membangun crop ROI selektif (`±half_w x ±half_h`, default `±300x400 px`) di sekitar bbox tracklet,
/// terklamping ketat di dalam batas frame `[0..frame_w, 0..frame_h]`.
pub fn compute_roi_around_bbox(
    bbox: [f32; 4],
    frame_w: u32,
    frame_h: u32,
    half_w: f32,
    half_h: f32,
) -> Option<RoiRect> {
    if frame_w < 16 || frame_h < 16 {
        return None;
    }
    let cx = 0.5 * (bbox[0] + bbox[2]);
    let cy = 0.5 * (bbox[1] + bbox[3]);
    let hw = half_w.max(((bbox[2] - bbox[0]) * 1.6).max(160.0));
    let hh = half_h.max(((bbox[3] - bbox[1]) * 1.8).max(200.0));

    let x1 = (cx - hw).floor().clamp(0.0, (frame_w.saturating_sub(16)) as f32) as u32;
    let y1 = (cy - hh).floor().clamp(0.0, (frame_h.saturating_sub(16)) as f32) as u32;
    let x2 = (cx + hw).ceil().clamp((x1 + 16) as f32, frame_w as f32) as u32;
    let y2 = (cy + hh).ceil().clamp((y1 + 16) as f32, frame_h as f32) as u32;

    Some(RoiRect {
        x: x1,
        y: y1,
        w: x2.saturating_sub(x1),
        h: y2.saturating_sub(y1),
    })
}

pub fn nms_scrfd(mut dets: Vec<ScrfdDetection>, iou_thresh: f32) -> Vec<ScrfdDetection> {
    dets.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut kept: Vec<ScrfdDetection> = Vec::new();
    for d in dets {
        let db = BBox {
            x1: d.bbox[0],
            y1: d.bbox[1],
            x2: d.bbox[2],
            y2: d.bbox[3],
        };
        let overlaps = kept.iter().any(|k| {
            box_iou(
                db,
                BBox {
                    x1: k.bbox[0],
                    y1: k.bbox[1],
                    x2: k.bbox[2],
                    y2: k.bbox[3],
                },
            ) >= iou_thresh
        });
        if !overlaps {
            kept.push(d);
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_letterbox_preserves_aspect_ratio_without_stretch() {
        let (nw, nh, scale) = compute_letterbox_params(1920, 1080, 640);
        assert_eq!(nw, 640);
        assert_eq!(nh, 360);
        assert!((scale - (640.0 / 1920.0)).abs() < 1e-5);

        let (rw, rh, rscale) = compute_letterbox_params(600, 800, 320);
        assert_eq!(rw, 240);
        assert_eq!(rh, 320);
        assert!((rscale - 0.4).abs() < 1e-5);
    }

    #[test]
    fn test_roi_crop_clamps_to_frame_boundaries() {
        // Track dekat sudut kiri-atas harus terklamping pada (0, 0)
        let roi_tl = compute_roi_around_bbox([20.0, 30.0, 140.0, 170.0], 1920, 1080, 300.0, 400.0)
            .unwrap();
        assert_eq!(roi_tl.x, 0);
        assert_eq!(roi_tl.y, 0);
        assert_eq!(roi_tl.w, 380);
        assert_eq!(roi_tl.h, 500);

        // Track di tengah frame mendapat ±300x400 penuh -> 600x800
        let roi_mid =
            compute_roi_around_bbox([900.0, 480.0, 1020.0, 620.0], 1920, 1080, 300.0, 400.0)
                .unwrap();
        assert_eq!(roi_mid, RoiRect { x: 660, y: 150, w: 600, h: 800 });

        // Track dekat sudut kanan-bawah tidak boleh melebihi 1920x1080
        let roi_br =
            compute_roi_around_bbox([1800.0, 920.0, 1910.0, 1060.0], 1920, 1080, 300.0, 400.0)
                .unwrap();
        assert!(roi_br.x + roi_br.w <= 1920);
        assert!(roi_br.y + roi_br.h <= 1080);
    }

    #[test]
    fn test_fill_scrfd_letterbox_input_matches_exact_formula() {
        let mut img = RgbImage::new(4, 2);
        img.put_pixel(0, 0, image::Rgb([0, 128, 255]));
        img.put_pixel(3, 1, image::Rgb([127, 64, 192]));
        let tensor = fill_scrfd_letterbox_input(&img, 8);
        assert!((tensor[[0, 0, 0, 0]] - (-127.5 / 128.0)).abs() < 1e-5);
        assert!((tensor[[0, 1, 0, 0]] - ((128.0 - 127.5) / 128.0)).abs() < 1e-5);
        assert!((tensor[[0, 2, 0, 0]] - ((255.0 - 127.5) / 128.0)).abs() < 1e-5);
        assert!((tensor[[0, 0, 1, 3]] - ((127.0 - 127.5) / 128.0)).abs() < 1e-5);
        // Padded region keeps exact pad value
        assert!((tensor[[0, 0, 5, 5]] - (-127.5 / 128.0)).abs() < 1e-5);
    }
}
