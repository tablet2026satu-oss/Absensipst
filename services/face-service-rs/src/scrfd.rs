use anyhow::{anyhow, Context, Result};
use image::{imageops::FilterType, RgbImage};
use ndarray::Array4;
use ort::{session::Session, value::Tensor};

use crate::tracker::{box_iou, BBox};

#[derive(Debug, Clone)]
pub struct ScrfdDetection {
    pub bbox: [f32; 4],           // [x1, y1, x2, y2] dalam piksel frame asal
    pub confidence: f32,          // [0.0, 1.0]
    pub keypoints5: [[f32; 2]; 5], // [left_eye, right_eye, nose, mouth_left, mouth_right]
}

pub struct ScrfdDetector {
    session: Session,
    input_size: u32,
}

impl ScrfdDetector {
    pub fn load(model_path: &str, intra_threads: usize) -> Result<Self> {
        let session = Session::builder()?
            .with_intra_threads(intra_threads.max(1))?
            .with_inter_threads(1)?
            .commit_from_file(model_path)
            .with_context(|| format!("Gagal memuat model InsightFace SCRFD ONNX: {model_path}"))?;
        let input_size = std::env::var("SCRFD_INPUT_SIZE")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(640)
            .clamp(320, 1280);
        Ok(Self {
            session,
            input_size,
        })
    }

    /// Deteksi wajah berpresisi tinggi dengan SCRFD (`det_10g.onnx`, 640x640 RGB, stride 8/16/32)
    /// Menggunakan full-frame + 2 tile horizontal overlapping pada frame lebar (>= 1280px)
    pub fn detect(&mut self, img: &RgbImage, min_conf: f32) -> Result<Vec<ScrfdDetection>> {
        let w = img.width();
        let h = img.height();
        if w == 0 || h == 0 {
            return Ok(Vec::new());
        }

        let tiles = build_scrfd_tiles(w, h);
        let mut all_dets = Vec::new();

        for (tx, ty, tw, th) in tiles {
            let tile_dets = if tx == 0 && ty == 0 && tw == w && th == h {
                self.detect_single(img, min_conf)?
            } else {
                let cropped = image::imageops::crop_imm(img, tx, ty, tw, th).to_image();
                let mut dets = self.detect_single(&cropped, min_conf)?;
                for d in &mut dets {
                    d.bbox[0] += tx as f32;
                    d.bbox[1] += ty as f32;
                    d.bbox[2] += tx as f32;
                    d.bbox[3] += ty as f32;
                    for kp in &mut d.keypoints5 {
                        kp[0] += tx as f32;
                        kp[1] += ty as f32;
                    }
                }
                dets
            };
            all_dets.extend(tile_dets);
        }

        Ok(nms_scrfd(all_dets, 0.40))
    }

    fn detect_single(&mut self, img: &RgbImage, min_conf: f32) -> Result<Vec<ScrfdDetection>> {
        let sz = self.input_size;
        let (orig_w, orig_h) = (img.width() as f32, img.height() as f32);
        let det_scale = (sz as f32 / orig_w).min(sz as f32 / orig_h);
        let new_w = ((orig_w * det_scale).round() as u32).clamp(1, sz);
        let new_h = ((orig_h * det_scale).round() as u32).clamp(1, sz);

        let resized = image::imageops::resize(img, new_w, new_h, FilterType::Triangle);

        // InsightFace SCRFD `det_10g`: kanvas 640x640 RGB nol-terisi, ditempel di kiri-atas (0, 0),
        // dinormalisasi (pixel - 127.5) / 128.0 (area kosong = -127.5 / 128.0)
        let pad_val = -127.5_f32 / 128.0_f32;
        let mut input = Array4::<f32>::from_elem((1, 3, sz as usize, sz as usize), pad_val);
        for y in 0..new_h {
            for x in 0..new_w {
                let p = resized.get_pixel(x, y).0;
                input[[0, 0, y as usize, x as usize]] = (p[0] as f32 - 127.5) / 128.0;
                input[[0, 1, y as usize, x as usize]] = (p[1] as f32 - 127.5) / 128.0;
                input[[0, 2, y as usize, x as usize]] = (p[2] as f32 - 127.5) / 128.0;
            }
        }

        let tensor = Tensor::from_array(input)?;
        let outputs = self.session.run(ort::inputs![tensor])?;

        if outputs.len() < 6 {
            return Err(anyhow!(
                "Output tensor SCRFD tidak lengkap (didapat {} tensor)",
                outputs.len()
            ));
        }

        // Cocokkan tensor score, bbox, dan kps per stride [8, 16, 32] berdasarkan jumlah anchor (12800, 3200, 800)
        let strides = [8_u32, 16_u32, 32_u32];
        let mut raw_dets = Vec::new();

        for stride in strides {
            let gw = sz / stride;
            let gh = sz / stride;
            let num_anchors = (gw * gh * 2) as usize;

            let mut score_idx: Option<usize> = None;
            let mut bbox_idx: Option<usize> = None;
            let mut kps_idx: Option<usize> = None;

            for i in 0..outputs.len() {
                if let Ok((_, data)) = outputs[i].try_extract_tensor::<f32>() {
                    if data.len() == num_anchors && score_idx.is_none() {
                        score_idx = Some(i);
                    } else if data.len() == num_anchors * 4 && bbox_idx.is_none() {
                        bbox_idx = Some(i);
                    } else if data.len() == num_anchors * 10 && kps_idx.is_none() {
                        kps_idx = Some(i);
                    }
                }
            }

            let (Some(si), Some(bi)) = (score_idx, bbox_idx) else {
                continue;
            };
            let (_, score_data) = outputs[si].try_extract_tensor::<f32>()?;
            let (_, bbox_data) = outputs[bi].try_extract_tensor::<f32>()?;
            let kps_opt = kps_idx.and_then(|ki| outputs[ki].try_extract_tensor::<f32>().ok());

            // InsightFace `det_10g` sudah mengaktifkan Sigmoid di dalam graph ONNX.
            // Cek defensif: jika ada logit di luar [0, 1], aplikasikan sigmoid.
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
                if let Some((_, k_data)) = &kps_opt {
                    let k_base = idx * 10;
                    for k in 0..5 {
                        kps[k][0] = ((cx + k_data[k_base + k * 2] * stride_f) / det_scale)
                            .clamp(0.0, orig_w);
                        kps[k][1] = ((cy + k_data[k_base + k * 2 + 1] * stride_f) / det_scale)
                            .clamp(0.0, orig_h);
                    }
                } else {
                    // Fallback proporsional hanya jika varian model tanpa kps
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
                });
            }
        }

        Ok(nms_scrfd(raw_dets, 0.40))
    }
}

pub fn build_scrfd_tiles(w: u32, h: u32) -> Vec<(u32, u32, u32, u32)> {
    if w < 1280 {
        return vec![(0, 0, w, h)];
    }
    let tile_w = ((w as f32) * 0.58).round().max(640.0).min(w as f32) as u32;
    if tile_w >= w {
        return vec![(0, 0, w, h)];
    }
    vec![(0, 0, w, h), (0, 0, tile_w, h), (w - tile_w, 0, tile_w, h)]
}

fn nms_scrfd(mut dets: Vec<ScrfdDetection>, iou_thresh: f32) -> Vec<ScrfdDetection> {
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
    fn test_scrfd_tiles_cover_fullhd_and_small_frames() {
        assert_eq!(build_scrfd_tiles(640, 480), vec![(0, 0, 640, 480)]);
        let hd = build_scrfd_tiles(1920, 1080);
        assert_eq!(hd.len(), 3);
        assert_eq!(hd[0], (0, 0, 1920, 1080));
        assert_eq!(hd[1].0, 0);
        assert_eq!(hd[2].0 + hd[2].2, 1920);
    }
}
