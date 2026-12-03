use anyhow::Result;
use image::RgbImage;

use crate::align::align_face_112;
use crate::arcface::ArcFaceEmbedder;
use crate::blazeface::BlazeFaceDetector;
use crate::landmarker::{compute_ioi_px, MediaPipeLandmarker};
use crate::quality::{
    compute_face_brightness_stats, compute_quality_score, estimate_pose_angles_and_frontal,
    evaluate_snapshot_gate, is_face_too_dark_or_flat, laplacian_variance, QualityConfig,
    SnapshotGateInput,
};
use crate::scrfd::{nms_scrfd, RoiRect, ScrfdDetector};

#[derive(Debug, Clone)]
pub struct AnalyzedFace {
    pub bbox: [f32; 4],
    pub confidence: f32,
    pub face_size_px: f32,
    pub face_h_px: f32,
    pub ioi_px: f32,
    pub from_roi: bool,
    pub lap_var: f32,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub roll_deg: f32,
    pub sharpness_norm: f32,
    pub frontal_score: f32,
    pub quality_score: f32,
    pub snapshot_gate_ok: bool,
    pub embedding: Vec<f32>, // 512-D L2-normalized (kosong bila hanya deteksi discovery full-frame)
}

#[derive(Debug, Default)]
pub struct GateDropStats {
    pub total_raw: u64,
    pub dropped_confidence: u64,
    pub dropped_landmark: u64,
    pub dropped_size: u64,
    pub dropped_blur: u64,
    pub dropped_dark: u64,
    pub dropped_pose: u64,
    pub passed_embedding: u64,
}

enum DetectorBackend {
    Scrfd(ScrfdDetector),
    BlazeFace(BlazeFaceDetector),
}

struct RawFaceCandidate {
    bbox: [f32; 4],
    confidence: f32,
    kps5: Option<[[f32; 2]; 5]>,
    kps6: Option<[[f32; 2]; 6]>,
    from_roi: bool,
}

pub struct FacePipeline {
    detector: DetectorBackend,
    pub detector_name: &'static str,
    pub detector_runtime: &'static str,
    pub landmarker: MediaPipeLandmarker,
    pub arcface: ArcFaceEmbedder,
}

impl FacePipeline {
    pub fn load(
        scrfd_path: Option<&str>,
        blazeface_path: &str,
        lmk_path: &str,
        arc_path: &str,
        intra_threads: usize,
        full_range_detector: bool,
    ) -> Result<Self> {
        let (detector, detector_name, detector_runtime) = if let Some(sp) = scrfd_path {
            if std::path::Path::new(sp).is_file() {
                tracing::info!("Memuat detektor utama InsightFace SCRFD: {sp}");
                let det = ScrfdDetector::load(sp, intra_threads)?;
                let rt = det.backend_name;
                (DetectorBackend::Scrfd(det), "scrfd_det_10g", rt)
            } else {
                tracing::warn!(
                    "SCRFD '{sp}' tidak ditemukan; memakai BlazeFace fallback: {blazeface_path}"
                );
                (
                    DetectorBackend::BlazeFace(BlazeFaceDetector::load(
                        blazeface_path,
                        intra_threads,
                        full_range_detector,
                    )?),
                    "mediapipe_blazeface",
                    "onnxruntime_cpu",
                )
            }
        } else {
            (
                DetectorBackend::BlazeFace(BlazeFaceDetector::load(
                    blazeface_path,
                    intra_threads,
                    full_range_detector,
                )?),
                "mediapipe_blazeface",
                "onnxruntime_cpu",
            )
        };

        let landmarker = MediaPipeLandmarker::load_optional(lmk_path, intra_threads)?;
        let arcface = ArcFaceEmbedder::load(arc_path, intra_threads)?;
        Ok(Self {
            detector,
            detector_name,
            detector_runtime,
            landmarker,
            arcface,
        })
    }

    /// Analisis foto statis (`/enroll`, `/embed`, `/compare`).
    pub fn analyze_image(
        &mut self,
        img: &RgbImage,
        cfg: &QualityConfig,
        stats: &mut GateDropStats,
    ) -> Result<(Vec<AnalyzedFace>, Option<&'static str>)> {
        let raw_thresh = (cfg.min_confidence * 0.85).max(0.38);
        let raw_dets: Vec<RawFaceCandidate> = match &mut self.detector {
            DetectorBackend::Scrfd(det) => det
                .detect(img, raw_thresh)?
                .into_iter()
                .map(|d| RawFaceCandidate {
                    bbox: d.bbox,
                    confidence: d.confidence,
                    kps5: Some(d.keypoints5),
                    kps6: None,
                    from_roi: true,
                })
                .collect(),
            DetectorBackend::BlazeFace(det) => det
                .detect(img, raw_thresh)?
                .into_iter()
                .map(|d| RawFaceCandidate {
                    bbox: d.bbox,
                    confidence: d.confidence,
                    kps5: None,
                    kps6: Some(d.keypoints6),
                    from_roi: true,
                })
                .collect(),
        };

        self.evaluate_candidates(img, raw_dets, cfg, stats, true)
    }

    /// Pipeline RTSP dua-mode:
    /// - Mode ROI (`!active_rois.is_empty() && !run_full_scan`): jalankan SCRFD det_size=320 pada tiap ROI tracklet,
    ///   ekstrak FaceMesh IOI, ArcFace 512-D, dan evaluasi Snapshot Gate (`from_roi = true`).
    /// - Mode Discovery (`active_rois.is_empty() || run_full_scan`): jalankan full-frame SCRFD det_size=640
    ///   HANYA untuk menemukan wajah baru (`from_roi = false`, tanpa ArcFace/snapshot).
    pub fn analyze_rtsp_pass(
        &mut self,
        img: &RgbImage,
        cfg: &QualityConfig,
        active_rois: &[RoiRect],
        run_full_scan: bool,
        stats: &mut GateDropStats,
    ) -> Result<(Vec<AnalyzedFace>, Option<&'static str>, bool)> {
        let raw_thresh = (cfg.min_confidence * 0.85).max(0.38);
        let use_roi_pass = !active_rois.is_empty() && !run_full_scan;

        let raw_dets: Vec<RawFaceCandidate> = match &mut self.detector {
            DetectorBackend::Scrfd(det) => {
                if use_roi_pass {
                    let mut merged = Vec::new();
                    for &roi in active_rois.iter().take(6) {
                        if let Ok(dets) = det.detect_roi(img, roi, raw_thresh) {
                            merged.extend(dets);
                        }
                    }
                    nms_scrfd(merged, 0.40)
                        .into_iter()
                        .map(|d| RawFaceCandidate {
                            bbox: d.bbox,
                            confidence: d.confidence,
                            kps5: Some(d.keypoints5),
                            kps6: None,
                            from_roi: true,
                        })
                        .collect()
                } else {
                    det.detect_full(img, raw_thresh)?
                        .into_iter()
                        .map(|d| RawFaceCandidate {
                            bbox: d.bbox,
                            confidence: d.confidence,
                            kps5: Some(d.keypoints5),
                            kps6: None,
                            from_roi: false,
                        })
                        .collect()
                }
            }
            DetectorBackend::BlazeFace(det) => det
                .detect(img, raw_thresh)?
                .into_iter()
                .map(|d| RawFaceCandidate {
                    bbox: d.bbox,
                    confidence: d.confidence,
                    kps5: None,
                    kps6: Some(d.keypoints6),
                    from_roi: use_roi_pass,
                })
                .collect(),
        };

        if !use_roi_pass {
            // Full-frame discovery HANYA mengembalikan kandidat bbox untuk menginisialisasi tracklet baru;
            // TIDAK BOLEH dipakai untuk mengukur face_h/IOI gate snapshot maupun menghasilkan embedding.
            let mut discovered = Vec::new();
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
                let aspect = if bh > 1.0 { bw / bh } else { 0.0 };
                // Tracking tier memakai min_face_size (95 px) dengan toleransi ringan pada full-frame discovery
                let track_min = (cfg.min_face_size * 0.85).max(60.0);
                if face_size < track_min
                    || (cfg.max_face_size > 0.0 && face_size > cfg.max_face_size * 1.15)
                    || !(0.45..=1.60).contains(&aspect)
                {
                    stats.dropped_size += 1;
                    last_reject = Some("face_size_out_of_range");
                    continue;
                }
                discovered.push(AnalyzedFace {
                    bbox: det.bbox,
                    confidence: det.confidence,
                    face_size_px: face_size,
                    face_h_px: bh,
                    ioi_px: 0.0,
                    from_roi: false,
                    lap_var: 0.0,
                    yaw_deg: 0.0,
                    pitch_deg: 0.0,
                    roll_deg: 0.0,
                    sharpness_norm: 0.0,
                    frontal_score: 0.0,
                    quality_score: 0.0,
                    snapshot_gate_ok: false,
                    embedding: Vec::new(),
                });
            }
            return Ok((discovered, last_reject, false));
        }

        let (ranked, last_reject) = self.evaluate_candidates(img, raw_dets, cfg, stats, false)?;
        Ok((ranked, last_reject, true))
    }

    fn evaluate_candidates(
        &mut self,
        img: &RgbImage,
        raw_dets: Vec<RawFaceCandidate>,
        cfg: &QualityConfig,
        stats: &mut GateDropStats,
        strict_static_gate: bool,
    ) -> Result<(Vec<AnalyzedFace>, Option<&'static str>)> {
        let mut valid = Vec::new();
        let mut last_reject: Option<&'static str> = None;

        // Tier tracking lebih longgar untuk voting kontinyu pada kamera analog TVI;
        // Snapshot Gate ketat (blur>=85, face_h>=110, IOI>=30, q>=0.75, yaw<=25, pitch<=20, roll<=15)
        // dievaluasi secara eksplisit untuk menentukan `snapshot_gate_ok`.
        let tracking_blur_min = if strict_static_gate {
            cfg.blur_threshold.min(35.0)
        } else {
            cfg.blur_threshold.min(28.0)
        };
        let tracking_yaw_max = if strict_static_gate {
            cfg.max_yaw_deg.max(35.0)
        } else {
            cfg.max_yaw_deg.max(38.0)
        };
        let tracking_pitch_max = if strict_static_gate {
            cfg.max_pitch_deg.max(30.0)
        } else {
            cfg.max_pitch_deg.max(32.0)
        };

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
            let aspect = if bh > 1.0 { bw / bh } else { 0.0 };
            if face_size < cfg.min_face_size
                || (cfg.max_face_size > 0.0 && face_size > cfg.max_face_size)
                || !(0.45..=1.60).contains(&aspect)
            {
                stats.dropped_size += 1;
                last_reject = Some("face_size_out_of_range");
                continue;
            }

            let bright = compute_face_brightness_stats(img, det.bbox);
            if is_face_too_dark_or_flat(bright, cfg.min_face_brightness) {
                stats.dropped_dark += 1;
                last_reject = Some("dark_face");
                continue;
            }

            let lm_out = match self.landmarker.extract_5_landmarks_with_ioi(
                img,
                det.bbox,
                det.kps5.as_ref(),
                det.kps6.as_ref(),
            ) {
                Ok(out) => out,
                Err(_) => {
                    stats.dropped_landmark += 1;
                    last_reject = Some("landmark_failed");
                    continue;
                }
            };
            let lm5 = lm_out.lm5;
            let ioi_px = lm_out.ioi_px.max(compute_ioi_px(&lm5));

            let (yaw_deg, pitch_deg, roll_deg, frontal_score) =
                estimate_pose_angles_and_frontal(&lm5);
            if yaw_deg > tracking_yaw_max || pitch_deg > tracking_pitch_max {
                stats.dropped_pose += 1;
                last_reject = Some("pose_exceeded");
                continue;
            }

            let lap_var = laplacian_variance(img, det.bbox);
            if lap_var < tracking_blur_min {
                stats.dropped_blur += 1;
                last_reject = Some("too_blurry");
                continue;
            }
            let sharpness_norm = (lap_var / (cfg.blur_threshold * 1.8).max(1.0)).clamp(0.0, 1.0);

            let aligned = align_face_112(img, &lm5);
            let embedding = self.arcface.embed_112(&aligned)?;
            if embedding.len() != 512 {
                continue;
            }

            let quality_score = compute_quality_score(
                det.confidence,
                bh.max(face_size),
                sharpness_norm,
                frontal_score,
                cfg,
            );
            let snapshot_gate_ok = evaluate_snapshot_gate(
                &SnapshotGateInput {
                    from_roi: det.from_roi,
                    bbox: det.bbox,
                    ioi_px,
                    quality_score,
                    lap_var,
                    yaw_deg,
                    pitch_deg,
                    roll_deg,
                },
                cfg,
            )
            .is_ok();
            stats.passed_embedding += 1;

            valid.push(AnalyzedFace {
                bbox: det.bbox,
                confidence: det.confidence,
                face_size_px: face_size,
                face_h_px: bh,
                ioi_px,
                from_roi: det.from_roi,
                lap_var,
                yaw_deg,
                pitch_deg,
                roll_deg,
                sharpness_norm,
                frontal_score,
                quality_score,
                snapshot_gate_ok,
                embedding,
            });
        }

        let ranked = rank_largest_and_best_faces(valid, 0.0);
        Ok((ranked, last_reject))
    }
}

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
            let area =
                ((f.bbox[2] - f.bbox[0]).max(0.0) * (f.bbox[3] - f.bbox[1]).max(0.0)) / max_area;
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
            face_h_px: size * 1.1,
            ioi_px: 38.0,
            from_roi: true,
            lap_var: 110.0,
            yaw_deg: 5.0,
            pitch_deg: 4.0,
            roll_deg: 2.0,
            sharpness_norm: 0.9,
            frontal_score: 0.95,
            quality_score: q,
            snapshot_gate_ok: true,
            embedding: vec![0.0; 512],
        }
    }

    #[test]
    fn test_rank_largest_and_best_prioritizes_foreground_and_filters_background() {
        let faces = vec![
            mock_face(140.0, 0.95),
            mock_face(360.0, 0.91),
            mock_face(340.0, 0.72),
        ];
        let ranked = rank_largest_and_best_faces(faces, 0.55);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].face_size_px, 360.0);
        assert_eq!(ranked[1].face_size_px, 340.0);
    }
}
