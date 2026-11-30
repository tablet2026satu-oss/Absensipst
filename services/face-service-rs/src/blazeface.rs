use anyhow::{anyhow, Context, Result};
use image::{imageops::FilterType, RgbImage};
use ndarray::Array4;
use ort::{session::Session, value::Tensor};

use crate::tracker::{box_iou, BBox};

#[derive(Debug, Clone)]
pub struct BlazeFaceDetection {
    pub bbox: [f32; 4], // [x1, y1, x2, y2] dalam piksel gambar asal
    pub confidence: f32,
    pub keypoints6: [[f32; 2]; 6], // [right_eye, left_eye, nose, mouth_center, right_ear, left_ear]
}

#[derive(Debug, Clone, Copy)]
struct Anchor {
    cx: f32,
    cy: f32,
}

pub struct BlazeFaceDetector {
    session: Session,
    input_size: u32,
    anchors: Vec<Anchor>,
}

impl BlazeFaceDetector {
    pub fn load(model_path: &str, intra_threads: usize, full_range: bool) -> Result<Self> {
        let session = Session::builder()?
            .with_intra_threads(intra_threads.max(1))?
            .with_inter_threads(1)?
            .commit_from_file(model_path)
            .with_context(|| format!("Gagal memuat model MediaPipe BlazeFace ONNX: {model_path}"))?;

        let input_size = if full_range { 192 } else { 128 };
        let anchors = if full_range {
            generate_blazeface_full_range_anchors(input_size)
        } else {
            generate_blazeface_short_range_anchors(input_size)
        };

        Ok(Self {
            session,
            input_size,
            anchors,
        })
    }

    /// Deteksi wajah pada frame CCTV resolusi tinggi dengan overlapping multi-tile agar wajah jarak 2-5m tetap terdeteksi
    pub fn detect(&mut self, img: &RgbImage, min_conf: f32) -> Result<Vec<BlazeFaceDetection>> {
        let w = img.width();
        let h = img.height();
        if w == 0 || h == 0 {
            return Ok(Vec::new());
        }

        let tiles = build_detector_tiles(w, h);
        let mut all_dets = Vec::new();

        for (tx, ty, tw, th) in tiles {
            let cropped = image::imageops::crop_imm(img, tx, ty, tw, th).to_image();
            let mut tile_dets = self.detect_single(&cropped, min_conf)?;
            for d in &mut tile_dets {
                d.bbox[0] += tx as f32;
                d.bbox[1] += ty as f32;
                d.bbox[2] += tx as f32;
                d.bbox[3] += ty as f32;
                for kp in &mut d.keypoints6 {
                    kp[0] += tx as f32;
                    kp[1] += ty as f32;
                }
            }
            all_dets.extend(tile_dets);
        }

        Ok(nms_detections(all_dets, 0.35))
    }

    fn detect_single(&mut self, img: &RgbImage, min_conf: f32) -> Result<Vec<BlazeFaceDetection>> {
        let sz = self.input_size as f32;
        let (orig_w, orig_h) = (img.width() as f32, img.height() as f32);
        let scale = (sz / orig_w).min(sz / orig_h);
        let new_w = (orig_w * scale).round().max(1.0) as u32;
        let new_h = (orig_h * scale).round().max(1.0) as u32;
        let pad_x = ((self.input_size - new_w) / 2) as f32;
        let pad_y = ((self.input_size - new_h) / 2) as f32;

        let resized = image::imageops::resize(img, new_w, new_h, FilterType::CatmullRom);
        let mut input =
            Array4::<f32>::zeros((1, 3, self.input_size as usize, self.input_size as usize));
        for y in 0..new_h {
            for x in 0..new_w {
                let p = resized.get_pixel(x, y).0;
                let dx = (x as usize) + (pad_x as usize);
                let dy = (y as usize) + (pad_y as usize);
                if dx < self.input_size as usize && dy < self.input_size as usize {
                    input[[0, 0, dy, dx]] = (p[0] as f32) / 127.5 - 1.0;
                    input[[0, 1, dy, dx]] = (p[1] as f32) / 127.5 - 1.0;
                    input[[0, 2, dy, dx]] = (p[2] as f32) / 127.5 - 1.0;
                }
            }
        }

        let tensor = Tensor::from_array(input)?;
        let outputs = self.session.run(ort::inputs![tensor])?;

        // Cari tensor regressors (*, N, 16) dan scores (*, N, 1) secara dinamis
        let mut box_idx: Option<usize> = None;
        let mut score_idx: Option<usize> = None;
        for i in 0..outputs.len() {
            if let Ok((shape, _)) = outputs[i].try_extract_tensor::<f32>() {
                let last_dim = shape.last().copied().unwrap_or(0);
                if last_dim == 16 && box_idx.is_none() {
                    box_idx = Some(i);
                } else if last_dim == 1 && score_idx.is_none() {
                    score_idx = Some(i);
                }
            }
        }

        let b_idx = box_idx.unwrap_or(0);
        let s_idx = score_idx.unwrap_or_else(|| if b_idx == 0 { 1 } else { 0 });
        if b_idx >= outputs.len() || s_idx >= outputs.len() {
            return Err(anyhow!("Output tensor BlazeFace ONNX tidak lengkap"));
        }

        let (box_shape, box_data) = outputs[b_idx].try_extract_tensor::<f32>()?;
        let (_, score_data) = outputs[s_idx].try_extract_tensor::<f32>()?;

        let num_anchors = score_data.len().min(self.anchors.len());
        let stride = if let Some(&d) = box_shape.last() {
            (d as usize).max(16)
        } else {
            16
        };

        let mut raw_dets = Vec::new();
        for i in 0..num_anchors {
            let raw_logit = score_data[i].clamp(-50.0, 50.0);
            let score = 1.0 / (1.0 + (-raw_logit).exp());
            if score < min_conf {
                continue;
            }

            let base = i * stride;
            if base + 15 >= box_data.len() {
                break;
            }
            let anchor = self.anchors[i];
            let cx = box_data[base] / sz + anchor.cx;
            let cy = box_data[base + 1] / sz + anchor.cy;
            let bw = box_data[base + 2] / sz;
            let bh = box_data[base + 3] / sz;

            let map_x = |nx: f32| ((nx * sz - pad_x) / scale).clamp(0.0, orig_w);
            let map_y = |ny: f32| ((ny * sz - pad_y) / scale).clamp(0.0, orig_h);

            let x1 = map_x(cx - 0.5 * bw);
            let y1 = map_y(cy - 0.5 * bh);
            let x2 = map_x(cx + 0.5 * bw);
            let y2 = map_y(cy + 0.5 * bh);
            if x2 <= x1 + 2.0 || y2 <= y1 + 2.0 {
                continue;
            }

            let mut kps = [[0.0_f32; 2]; 6];
            for k in 0..6 {
                let kx = box_data[base + 4 + k * 2] / sz + anchor.cx;
                let ky = box_data[base + 4 + k * 2 + 1] / sz + anchor.cy;
                kps[k] = [map_x(kx), map_y(ky)];
            }

            raw_dets.push(BlazeFaceDetection {
                bbox: [x1, y1, x2, y2],
                confidence: score,
                keypoints6: kps,
            });
        }

        Ok(nms_detections(raw_dets, 0.35))
    }
}

fn generate_blazeface_short_range_anchors(input_size: u32) -> Vec<Anchor> {
    let mut anchors = Vec::with_capacity(896);
    let specs = [(8_u32, 2_usize), (16_u32, 6_usize)];
    for (stride, count) in specs {
        let grid = input_size / stride;
        for y in 0..grid {
            for x in 0..grid {
                let cx = (x as f32 + 0.5) / (grid as f32);
                let cy = (y as f32 + 0.5) / (grid as f32);
                for _ in 0..count {
                    anchors.push(Anchor { cx, cy });
                }
            }
        }
    }
    anchors
}

fn generate_blazeface_full_range_anchors(input_size: u32) -> Vec<Anchor> {
    let mut anchors = Vec::with_capacity(2304);
    let grid = input_size / 4;
    for y in 0..grid {
        for x in 0..grid {
            let cx = (x as f32 + 0.5) / (grid as f32);
            let cy = (y as f32 + 0.5) / (grid as f32);
            anchors.push(Anchor { cx, cy });
        }
    }
    anchors
}

pub fn build_detector_tiles(w: u32, h: u32) -> Vec<(u32, u32, u32, u32)> {
    if w <= 768 && h <= 768 {
        return vec![(0, 0, w, h)];
    }

    let mut tiles = vec![(0, 0, w, h)];

    if w >= 1280 || h >= 900 {
        // Overlapping 3x2 grid (~27% horizontal overlap, ~24% vertical overlap)
        let tw = ((w as f32) * 0.45).round().max(320.0).min(w as f32) as u32;
        let th = ((h as f32) * 0.62).round().max(240.0).min(h as f32) as u32;
        let xs = if tw < w {
            let mid = (w - tw) / 2;
            vec![0, mid, w - tw]
        } else {
            vec![0]
        };
        let ys = if th < h { vec![0, h - th] } else { vec![0] };
        for &y in &ys {
            for &x in &xs {
                let candidate = (x, y, tw, th);
                if !tiles.contains(&candidate) {
                    tiles.push(candidate);
                }
            }
        }
        return tiles;
    }

    // HD / intermediate width (769..1279): overlapping 2x2 grid
    let tw = ((w as f32) * 0.58).round().max(320.0).min(w as f32) as u32;
    let th = ((h as f32) * 0.62).round().max(240.0).min(h as f32) as u32;
    let xs = if tw < w { vec![0, w - tw] } else { vec![0] };
    let ys = if th < h { vec![0, h - th] } else { vec![0] };
    for &y in &ys {
        for &x in &xs {
            let candidate = (x, y, tw, th);
            if !tiles.contains(&candidate) {
                tiles.push(candidate);
            }
        }
    }
    tiles
}

fn nms_detections(mut dets: Vec<BlazeFaceDetection>, iou_thresh: f32) -> Vec<BlazeFaceDetection> {
    dets.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut kept: Vec<BlazeFaceDetection> = Vec::new();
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
    fn test_build_detector_tiles_covers_fullhd_with_3x2_overlap() {
        let tiles = build_detector_tiles(1920, 1080);
        assert_eq!(tiles.len(), 7); // 1 full-frame + 6 (3x2) overlapping tiles
        assert_eq!(tiles[0], (0, 0, 1920, 1080));
        // Ensure right & bottom edges are fully covered
        assert!(tiles.iter().any(|&(x, y, tw, th)| x + tw == 1920 && y + th == 1080));
        // Ensure small width uses 1 tile
        assert_eq!(build_detector_tiles(640, 480), vec![(0, 0, 640, 480)]);
    }
}
