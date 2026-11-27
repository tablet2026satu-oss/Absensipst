use anyhow::Result;
use image::RgbImage;

use crate::align::align_face_112;
use crate::arcface::ArcFaceEmbedder;
use crate::blazeface::BlazeFaceDetector;
use crate::landmarker::MediaPipeLandmarker;
use crate::quality::{
    compute_quality_score, estimate_pose_and_frontal, laplacian_variance, QualityConfig,
};

#[derive(Debug, Clone)]
pub struct AnalyzedFace {
    pub bbox: [f32; 4],
    pub confidence: f32,
    pub face_size_px: f32,
    pub sharpness_norm: f32,
    pub frontal_score: f32,
    pub quality_score: f32,
    pub embedding: Vec<f32>, // 512-D L2-normalized
}

#[derive(Debug, Default)]
pub struct GateDropStats {
    pub total_raw: u64,
    pub dropped_confidence: u64,
    pub dropped_landmark: u64,
    pub dropped_size: u64,
    pub dropped_blur: u64,
    pub dropped_pose: u64,
    pub passed_embedding: u64,
}

pub struct FacePipeline {
    pub detector: BlazeFaceDetector,
    pub landmarker: MediaPipeLandmarker,
    pub arcface: ArcFaceEmbedder,
}

impl FacePipeline {
    pub fn load(
        det_path: &str,
        lmk_path: &str,
        arc_path: &str,
        intra_threads: usize,
        full_range_detector: bool,
    ) -> Result<Self> {
        let detector = BlazeFaceDetector::load(det_path, intra_threads, full_range_detector)?;
        let landmarker = MediaPipeLandmarker::load_optional(lmk_path, intra_threads)?;
        let arcface = ArcFaceEmbedder::load(arc_path, intra_threads)?;
        Ok(Self {
            detector,
            landmarker,
            arcface,
        })
    }

    pub fn analyze_image(
        &mut self,
        img: &RgbImage,
        cfg: &QualityConfig,
        stats: &mut GateDropStats,
    ) -> Result<(Vec<AnalyzedFace>, Option<&'static str>)> {
        let raw_dets = self.detector.detect(img, (cfg.min_confidence * 0.75).max(0.35))?;
        let mut valid = Vec::new();
        let mut last_reject: Option<&'static str> = None;

        for det in raw_dets {
            stats.total_raw += 1;
            if det.confidence < cfg.min_confidence {
                stats.dropped_confidence += 1;
                last_reject = Some("low_confidence");
                continue;
            }

            let bw = det.bbox[2] - det.bbox[0];
            let bh = det.bbox[3] - det.bbox[1];
            let face_size = bw.min(bh);
            if face_size < cfg.min_face_size
                || (cfg.max_face_size > 0.0 && face_size > cfg.max_face_size)
            {
                stats.dropped_size += 1;
                last_reject = Some("face_size_out_of_range");
                continue;
            }

            let lm5 = match self
                .landmarker
                .extract_5_landmarks(img, det.bbox, &det.keypoints6)
            {
                Ok(lm) => lm,
                Err(_) => {
                    stats.dropped_landmark += 1;
                    last_reject = Some("landmark_failed");
                    continue;
                }
            };

            let (yaw_deg, pitch_deg, frontal_score) = estimate_pose_and_frontal(&lm5);
            if yaw_deg > cfg.max_yaw_deg || pitch_deg > cfg.max_pitch_deg {
                stats.dropped_pose += 1;
                last_reject = Some("pose_exceeded");
                continue;
            }

            let lap_var = laplacian_variance(img, det.bbox);
            if lap_var < cfg.blur_threshold {
                stats.dropped_blur += 1;
                last_reject = Some("too_blurry");
                continue;
            }
            let sharpness_norm = (lap_var / (cfg.blur_threshold * 2.0).max(1.0)).clamp(0.0, 1.0);

            let aligned = align_face_112(img, &lm5);
            let embedding = self.arcface.embed_112(&aligned)?;
            if embedding.len() != 512 {
                continue;
            }

            let quality_score =
                compute_quality_score(det.confidence, face_size, sharpness_norm, frontal_score, cfg);
            stats.passed_embedding += 1;

            valid.push(AnalyzedFace {
                bbox: det.bbox,
                confidence: det.confidence,
                face_size_px: face_size,
                sharpness_norm,
                frontal_score,
                quality_score,
                embedding,
            });
        }

        let ranked = rank_largest_and_best_faces(valid, 0.0);
        Ok((ranked, last_reject))
    }
}

/// Urutkan wajah dari yang terbesar & terbaik kualitasnya (area 60% + quality_score 40%).
/// Jika `min_relative_size_ratio > 0.0`, wajah kecil di latar belakang (< rasio * wajah terbesar) disaring.
pub fn rank_largest_and_best_faces(
    faces: Vec<AnalyzedFace>,
    min_relative_size_ratio: f32,
) -> Vec<AnalyzedFace> {
    if faces.len() <= 1 {
        return faces;
    }

    let mut max_area = 1.0_f32;
    let mut max_size = 1.0_f32;
    for f in &faces {
        let bw = (f.bbox[2] - f.bbox[0]).max(0.0);
        let bh = (f.bbox[3] - f.bbox[1]).max(0.0);
        max_area = max_area.max(bw * bh);
        max_size = max_size.max(f.face_size_px);
    }

    let size_floor = max_size * min_relative_size_ratio.clamp(0.0, 0.95);
    let mut pool: Vec<AnalyzedFace> = if min_relative_size_ratio > 0.0 {
        faces
            .iter()
            .filter(|f| f.face_size_px >= size_floor)
            .cloned()
            .collect()
    } else {
        faces.clone()
    };
    if pool.is_empty() {
        pool = faces;
    }

    pool.sort_by(|a, b| {
        let score = |f: &AnalyzedFace| {
            let area = ((f.bbox[2] - f.bbox[0]).max(0.0) * (f.bbox[3] - f.bbox[1]).max(0.0)) / max_area;
            0.60 * area + 0.40 * f.quality_score.clamp(0.0, 1.0)
        };
        score(b)
            .partial_cmp(&score(a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    pool
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_face(size: f32, q: f32) -> AnalyzedFace {
        AnalyzedFace {
            bbox: [0.0, 0.0, size, size * 1.1],
            confidence: 0.95,
            face_size_px: size,
            sharpness_norm: 0.9,
            frontal_score: 0.95,
            quality_score: q,
            embedding: vec![0.0; 512],
        }
    }

    #[test]
    fn test_rank_largest_and_best_prioritizes_foreground_and_filters_background() {
        let faces = vec![
            mock_face(140.0, 0.95), // latar belakang kecil
            mock_face(360.0, 0.91), // terbesar & tajam
            mock_face(340.0, 0.72), // besar tapi lebih rendah kualitas
        ];
        let ranked = rank_largest_and_best_faces(faces, 0.55);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].face_size_px, 360.0);
        assert_eq!(ranked[1].face_size_px, 340.0);
    }
}

