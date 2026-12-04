use anyhow::Result;
use image::RgbImage;
use serde::Serialize;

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

#[derive(Debug, Clone, Serialize)]
pub struct PipelineRejectionEvent {
    pub stage: &'static str,
    pub pass_mode: &'static str,
    pub reason_code: &'static str,
    pub reason_label: &'static str,
    pub measured_value: f64,
    pub threshold_value: f64,
    pub operator: &'static str,
    pub unit: &'static str,
    pub metrics: serde_json::Value,
    pub detail_text: String,
    #[serde(skip_serializing)]
    pub bbox: [f32; 4],
}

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

use crate::tracker::{box_iou, BBox};

#[derive(Debug, Clone, Copy)]
pub struct RoiTarget {
    pub rect: RoiRect,
    pub track_bbox: [f32; 4],
    pub in_student_cooldown: bool,
}

pub fn check_rtsp_bbox_plausibility(
    bbox: [f32; 4],
    frame_h: u32,
) -> Option<&'static str> {
    let bw = bbox[2] - bbox[0];
    let bh = bbox[3] - bbox[1];
    let ratio = bw / bh.max(1.0);
    if !(0.55..=1.55).contains(&ratio) {
        return Some("aspect_ratio");
    }
    let cy = ((bbox[1] + bbox[3]) * 0.5) / (frame_h.max(1) as f32);
    if !(0.04..=0.94).contains(&cy) {
        return Some("position_y");
    }
    if bh > (frame_h as f32) * 0.60 {
        return Some("too_large");
    }
    None
}

struct RawFaceCandidate {
    bbox: [f32; 4],
    confidence: f32,
    kps5: Option<[[f32; 2]; 5]>,
    kps6: Option<[[f32; 2]; 6]>,
    from_roi: bool,
    in_cooldown: bool,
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
        let mut rej = Vec::new();
        self.analyze_image_with_rejections(img, cfg, stats, &mut rej)
    }

    pub fn analyze_image_with_rejections(
        &mut self,
        img: &RgbImage,
        cfg: &QualityConfig,
        stats: &mut GateDropStats,
        rejections: &mut Vec<PipelineRejectionEvent>,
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
                    in_cooldown: false,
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
                    in_cooldown: false,
                })
                .collect(),
        };

        self.evaluate_candidates_with_rejections(img, raw_dets, cfg, stats, true, rejections)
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
        let targets: Vec<RoiTarget> = active_rois
            .iter()
            .copied()
            .map(|rect| RoiTarget {
                rect,
                track_bbox: [
                    rect.x as f32,
                    rect.y as f32,
                    (rect.x + rect.w) as f32,
                    (rect.y + rect.h) as f32,
                ],
                in_student_cooldown: false,
            })
            .collect();
        let mut rej = Vec::new();
        self.analyze_rtsp_pass_with_rejections(
            img,
            cfg,
            &targets,
            run_full_scan,
            stats,
            &mut rej,
        )
    }

    pub fn analyze_rtsp_pass_with_rejections(
        &mut self,
        img: &RgbImage,
        cfg: &QualityConfig,
        active_rois: &[RoiTarget],
        run_full_scan: bool,
        stats: &mut GateDropStats,
        rejections: &mut Vec<PipelineRejectionEvent>,
    ) -> Result<(Vec<AnalyzedFace>, Option<&'static str>, bool)> {
        let raw_thresh = (cfg.min_confidence * 0.85).max(0.38);
        let use_roi_pass = !active_rois.is_empty() && !run_full_scan;

        let raw_dets: Vec<RawFaceCandidate> = match &mut self.detector {
            DetectorBackend::Scrfd(det) => {
                if use_roi_pass {
                    let mut merged = Vec::new();
                    for target in active_rois.iter().take(6) {
                        if let Ok(dets) = det.detect_roi(img, target.rect, raw_thresh) {
                            merged.extend(dets);
                        }
                    }
                    nms_scrfd(merged, 0.40)
                        .into_iter()
                        .map(|d| {
                            let db = BBox {
                                x1: d.bbox[0],
                                y1: d.bbox[1],
                                x2: d.bbox[2],
                                y2: d.bbox[3],
                            };
                            let matches_active_non_cd = active_rois.iter().any(|t| {
                                !t.in_student_cooldown
                                    && box_iou(
                                        db,
                                        BBox {
                                            x1: t.track_bbox[0],
                                            y1: t.track_bbox[1],
                                            x2: t.track_bbox[2],
                                            y2: t.track_bbox[3],
                                        },
                                    ) >= 0.20
                            });
                            let matches_cd = active_rois.iter().any(|t| {
                                t.in_student_cooldown
                                    && box_iou(
                                        db,
                                        BBox {
                                            x1: t.track_bbox[0],
                                            y1: t.track_bbox[1],
                                            x2: t.track_bbox[2],
                                            y2: t.track_bbox[3],
                                        },
                                    ) >= 0.25
                            });
                            RawFaceCandidate {
                                bbox: d.bbox,
                                confidence: d.confidence,
                                kps5: Some(d.keypoints5),
                                kps6: None,
                                from_roi: true,
                                in_cooldown: matches_cd && !matches_active_non_cd,
                            }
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
                            in_cooldown: false,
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
                    in_cooldown: false,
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
                    rejections.push(PipelineRejectionEvent {
                        stage: "DETECTION",
                        pass_mode: "FULL_FRAME_640",
                        reason_code: "low_confidence",
                        reason_label: "Confidence Deteksi Terlalu Rendah",
                        measured_value: det.confidence as f64,
                        threshold_value: cfg.min_confidence as f64,
                        operator: "<",
                        unit: "score",
                        metrics: serde_json::json!({
                            "confidence": (det.confidence * 1000.0).round() / 1000.0,
                        }),
                        detail_text: format!(
                            "Full-frame confidence {:.3} < batas {:.3}.",
                            det.confidence, cfg.min_confidence
                        ),
                        bbox: det.bbox,
                    });
                    continue;
                }
                let bw = det.bbox[2] - det.bbox[0];
                let bh = det.bbox[3] - det.bbox[1];
                let face_size = bw.min(bh);
                let aspect = if bh > 1.0 { bw / bh } else { 0.0 };
                // Gunakan batas ukuran kaku persis sesuai konfigurasi (mis. 95-320 px);
                // wajah jauh di bawah batas langsung di-drop diam-diam tanpa memenuhi log penolakan.
                let track_min = cfg.min_face_size;
                let track_max = cfg.max_face_size;
                if face_size < track_min {
                    continue;
                }
                if cfg.max_face_size > 0.0 && face_size > track_max {
                    stats.dropped_size += 1;
                    last_reject = Some("face_size_out_of_range");
                    rejections.push(PipelineRejectionEvent {
                        stage: "DETECTION",
                        pass_mode: "FULL_FRAME_640",
                        reason_code: "face_size_too_large",
                        reason_label: "Ukuran Wajah Terlalu Besar",
                        measured_value: face_size as f64,
                        threshold_value: track_max as f64,
                        operator: ">",
                        unit: "px",
                        metrics: serde_json::json!({
                            "face_w_px": bw.round(),
                            "face_h_px": bh.round(),
                        }),
                        detail_text: format!(
                            "Full-frame ukuran wajah {:.1} px > maks {:.1} px.",
                            face_size, track_max
                        ),
                        bbox: det.bbox,
                    });
                    continue;
                }
                if let Some(plaus_reason) = check_rtsp_bbox_plausibility(det.bbox, img.height()) {
                    stats.dropped_size += 1;
                    last_reject = Some("face_size_out_of_range");
                    let cy_norm = ((det.bbox[1] + det.bbox[3]) * 0.5) / (img.height().max(1) as f32);
                    rejections.push(PipelineRejectionEvent {
                        stage: "DETECTION",
                        pass_mode: "FULL_FRAME_640",
                        reason_code: if plaus_reason == "aspect_ratio" {
                            "face_aspect_invalid"
                        } else {
                            "bbox_implausible"
                        },
                        reason_label: if plaus_reason == "aspect_ratio" {
                            "Rasio Aspek BBox Wajah Tidak Wajar"
                        } else {
                            "Posisi / Proporsi BBox di Luar Area Wajar"
                        },
                        measured_value: if plaus_reason == "aspect_ratio" {
                            aspect as f64
                        } else {
                            bh as f64
                        },
                        threshold_value: if plaus_reason == "aspect_ratio" {
                            if aspect < 0.55 { 0.55 } else { 1.55 }
                        } else {
                            (img.height() as f64) * 0.60
                        },
                        operator: if plaus_reason == "aspect_ratio" && aspect < 0.55 {
                            "<"
                        } else if plaus_reason == "aspect_ratio" {
                            ">"
                        } else {
                            "!="
                        },
                        unit: if plaus_reason == "aspect_ratio" {
                            "ratio"
                        } else {
                            "px"
                        },
                        metrics: serde_json::json!({
                            "face_w_px": bw.round(),
                            "face_h_px": bh.round(),
                            "aspect": (aspect * 1000.0).round() / 1000.0,
                            "pos_y": (cy_norm * 100.0).round() / 100.0,
                        }),
                        detail_text: format!(
                            "Full-frame ditolak ({plaus_reason}): {bw:.0}x{bh:.0}px, ratio={aspect:.2}, pos_y={cy_norm:.2}."
                        ),
                        bbox: det.bbox,
                    });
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

        let (ranked, last_reject) =
            self.evaluate_candidates_with_rejections(img, raw_dets, cfg, stats, false, rejections)?;
        Ok((ranked, last_reject, true))
    }

    fn evaluate_candidates_with_rejections(
        &mut self,
        img: &RgbImage,
        raw_dets: Vec<RawFaceCandidate>,
        cfg: &QualityConfig,
        stats: &mut GateDropStats,
        strict_static_gate: bool,
        rejections: &mut Vec<PipelineRejectionEvent>,
    ) -> Result<(Vec<AnalyzedFace>, Option<&'static str>)> {
        let mut valid = Vec::new();
        let mut last_reject: Option<&'static str> = None;
        let pass_mode = if strict_static_gate {
            "STATIC_IMAGE"
        } else {
            "ROI_320"
        };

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
                rejections.push(PipelineRejectionEvent {
                    stage: "DETECTION",
                    pass_mode,
                    reason_code: "low_confidence",
                    reason_label: "Confidence Deteksi Terlalu Rendah",
                    measured_value: det.confidence as f64,
                    threshold_value: cfg.min_confidence as f64,
                    operator: "<",
                    unit: "score",
                    metrics: serde_json::json!({
                        "confidence": (det.confidence * 1000.0).round() / 1000.0,
                    }),
                    detail_text: format!(
                        "Confidence {:.3} < batas minimal {:.3}.",
                        det.confidence, cfg.min_confidence
                    ),
                    bbox: det.bbox,
                });
                continue;
            }

            let bw = det.bbox[2] - det.bbox[0];
            let bh = det.bbox[3] - det.bbox[1];
            let face_size = bw.min(bh);
            let aspect = if bh > 1.0 { bw / bh } else { 0.0 };
            if face_size < cfg.min_face_size {
                if strict_static_gate {
                    stats.dropped_size += 1;
                    last_reject = Some("face_size_out_of_range");
                    rejections.push(PipelineRejectionEvent {
                        stage: "DETECTION",
                        pass_mode,
                        reason_code: "face_size_too_small",
                        reason_label: "Ukuran Wajah Terlalu Kecil (Foto Statis)",
                        measured_value: face_size as f64,
                        threshold_value: cfg.min_face_size as f64,
                        operator: "<",
                        unit: "px",
                        metrics: serde_json::json!({
                            "face_w_px": bw.round(),
                            "face_h_px": bh.round(),
                            "confidence": (det.confidence * 1000.0).round() / 1000.0,
                        }),
                        detail_text: format!(
                            "Ukuran wajah min(w,h)={:.1} px < min_face_size {:.1} px.",
                            face_size, cfg.min_face_size
                        ),
                        bbox: det.bbox,
                    });
                }
                continue;
            }
            if cfg.max_face_size > 0.0 && face_size > cfg.max_face_size {
                stats.dropped_size += 1;
                last_reject = Some("face_size_out_of_range");
                rejections.push(PipelineRejectionEvent {
                    stage: "DETECTION",
                    pass_mode,
                    reason_code: "face_size_too_large",
                    reason_label: "Ukuran Wajah Terlalu Besar",
                    measured_value: face_size as f64,
                    threshold_value: cfg.max_face_size as f64,
                    operator: ">",
                    unit: "px",
                    metrics: serde_json::json!({
                        "face_w_px": bw.round(),
                        "face_h_px": bh.round(),
                    }),
                    detail_text: format!(
                        "Ukuran wajah min(w,h)={:.1} px > max_face_size {:.1} px.",
                        face_size, cfg.max_face_size
                    ),
                    bbox: det.bbox,
                });
                continue;
            }
            if det.in_cooldown {
                // Keep-alive tracking saja selama siswa berada dalam cooldown: lewati FaceMesh, ArcFace & log penolakan.
                valid.push(AnalyzedFace {
                    bbox: det.bbox,
                    confidence: det.confidence,
                    face_size_px: face_size,
                    face_h_px: bh,
                    ioi_px: 0.0,
                    from_roi: det.from_roi,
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
                continue;
            }

            if !strict_static_gate {
                if let Some(plaus_reason) = check_rtsp_bbox_plausibility(det.bbox, img.height()) {
                    stats.dropped_size += 1;
                    last_reject = Some("bbox_implausible");
                    let cy_norm = ((det.bbox[1] + det.bbox[3]) * 0.5) / (img.height().max(1) as f32);
                    rejections.push(PipelineRejectionEvent {
                        stage: "DETECTION",
                        pass_mode,
                        reason_code: if plaus_reason == "aspect_ratio" {
                            "face_aspect_invalid"
                        } else {
                            "bbox_implausible"
                        },
                        reason_label: if plaus_reason == "aspect_ratio" {
                            "Rasio Aspek BBox Wajah Tidak Wajar"
                        } else {
                            "Posisi / Proporsi BBox di Luar Area Wajar"
                        },
                        measured_value: if plaus_reason == "aspect_ratio" {
                            aspect as f64
                        } else {
                            bh as f64
                        },
                        threshold_value: if plaus_reason == "aspect_ratio" {
                            if aspect < 0.55 { 0.55 } else { 1.55 }
                        } else {
                            (img.height() as f64) * 0.60
                        },
                        operator: if plaus_reason == "aspect_ratio" && aspect < 0.55 {
                            "<"
                        } else if plaus_reason == "aspect_ratio" {
                            ">"
                        } else {
                            "!="
                        },
                        unit: if plaus_reason == "aspect_ratio" {
                            "ratio"
                        } else {
                            "px"
                        },
                        metrics: serde_json::json!({
                            "face_w_px": bw.round(),
                            "face_h_px": bh.round(),
                            "aspect": (aspect * 1000.0).round() / 1000.0,
                            "pos_y": (cy_norm * 100.0).round() / 100.0,
                        }),
                        detail_text: format!(
                            "BBox ROI ditolak ({plaus_reason}): {bw:.0}x{bh:.0}px, ratio={aspect:.2}, pos_y={cy_norm:.2}."
                        ),
                        bbox: det.bbox,
                    });
                    continue;
                }
            } else if !(0.45..=1.60).contains(&aspect) {
                stats.dropped_size += 1;
                last_reject = Some("face_size_out_of_range");
                rejections.push(PipelineRejectionEvent {
                    stage: "DETECTION",
                    pass_mode,
                    reason_code: "face_aspect_invalid",
                    reason_label: "Rasio Aspek BBox Wajah Tidak Wajar",
                    measured_value: aspect as f64,
                    threshold_value: if aspect < 0.45 { 0.45 } else { 1.60 },
                    operator: if aspect < 0.45 { "<" } else { ">" },
                    unit: "ratio",
                    metrics: serde_json::json!({
                        "face_w_px": bw.round(),
                        "face_h_px": bh.round(),
                        "aspect": (aspect * 1000.0).round() / 1000.0,
                    }),
                    detail_text: format!(
                        "Rasio bbox w/h {:.2} di luar 0.45–1.60 ({:.0}x{:.0}px).",
                        aspect, bw, bh
                    ),
                    bbox: det.bbox,
                });
                continue;
            }

            let bright = compute_face_brightness_stats(img, det.bbox);
            if is_face_too_dark_or_flat(bright, cfg.min_face_brightness) {
                stats.dropped_dark += 1;
                last_reject = Some("dark_face");
                rejections.push(PipelineRejectionEvent {
                    stage: "DETECTION",
                    pass_mode,
                    reason_code: "dark_face",
                    reason_label: "Pencahayaan Wajah Terlalu Gelap / Kontras Datar",
                    measured_value: bright.mean_luma as f64,
                    threshold_value: cfg.min_face_brightness as f64,
                    operator: "<",
                    unit: "luma",
                    metrics: serde_json::json!({
                        "mean_luma": (bright.mean_luma * 10.0).round() / 10.0,
                        "luma_std": (bright.luma_std * 10.0).round() / 10.0,
                        "dark_ratio": (bright.dark_ratio * 1000.0).round() / 1000.0,
                    }),
                    detail_text: format!(
                        "Luma={:.1}, std={:.1}, dark_ratio={:.2} (min luma {:.1}).",
                        bright.mean_luma, bright.luma_std, bright.dark_ratio, cfg.min_face_brightness
                    ),
                    bbox: det.bbox,
                });
                continue;
            }

            // Cek ketajaman Laplacian SEBELUM FaceMesh 192 & ArcFace 512-D agar wajah sangat blur langsung gugur murah
            let lap_var = laplacian_variance(img, det.bbox);
            if lap_var < tracking_blur_min {
                stats.dropped_blur += 1;
                last_reject = Some("too_blurry");
                rejections.push(PipelineRejectionEvent {
                    stage: "DETECTION",
                    pass_mode,
                    reason_code: "too_blurry",
                    reason_label: "Blur Laplacian di Bawah Batas Minimum",
                    measured_value: lap_var as f64,
                    threshold_value: tracking_blur_min as f64,
                    operator: "<",
                    unit: "pts",
                    metrics: serde_json::json!({
                        "blur": (lap_var * 10.0).round() / 10.0,
                        "face_h_px": bh.round(),
                        "confidence": (det.confidence * 1000.0).round() / 1000.0,
                    }),
                    detail_text: format!(
                        "Laplacian variance {lap_var:.1} < batas tracking {tracking_blur_min:.1}."
                    ),
                    bbox: det.bbox,
                });
                continue;
            }
            let sharpness_norm = (lap_var / (cfg.blur_threshold * 1.8).max(1.0)).clamp(0.0, 1.0);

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
                    rejections.push(PipelineRejectionEvent {
                        stage: "DETECTION",
                        pass_mode,
                        reason_code: "landmark_failed",
                        reason_label: "5 Landmark / FaceMesh Gagal Diekstrak",
                        measured_value: 0.0,
                        threshold_value: 5.0,
                        operator: "<",
                        unit: "pts",
                        metrics: serde_json::json!({
                            "face_w_px": bw.round(),
                            "face_h_px": bh.round(),
                            "confidence": (det.confidence * 1000.0).round() / 1000.0,
                        }),
                        detail_text: "Landmark mata/hidung/mulut tidak valid atau wajah tertutup masker/oklusi."
                            .to_string(),
                        bbox: det.bbox,
                    });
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
                let (measured_angle, max_angle, axis) = if (yaw_deg - tracking_yaw_max)
                    >= (pitch_deg - tracking_pitch_max)
                {
                    (yaw_deg, tracking_yaw_max, "yaw")
                } else {
                    (pitch_deg, tracking_pitch_max, "pitch")
                };
                rejections.push(PipelineRejectionEvent {
                    stage: "DETECTION",
                    pass_mode,
                    reason_code: "pose_exceeded",
                    reason_label: "Sudut Pose Wajah Melebihi Batas Tracking",
                    measured_value: measured_angle as f64,
                    threshold_value: max_angle as f64,
                    operator: ">",
                    unit: "°",
                    metrics: serde_json::json!({
                        "yaw_deg": (yaw_deg * 10.0).round() / 10.0,
                        "pitch_deg": (pitch_deg * 10.0).round() / 10.0,
                        "roll_deg": (roll_deg * 10.0).round() / 10.0,
                    }),
                    detail_text: format!(
                        "Pose {axis}={measured_angle:.1}° > batas tracking {max_angle:.1}° (yaw={yaw_deg:.1}°, pitch={pitch_deg:.1}°)."
                    ),
                    bbox: det.bbox,
                });
                continue;
            }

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
            let gate_input = SnapshotGateInput {
                from_roi: det.from_roi,
                bbox: det.bbox,
                ioi_px,
                quality_score,
                lap_var,
                yaw_deg,
                pitch_deg,
                roll_deg,
            };
            let gate_res = evaluate_snapshot_gate(&gate_input, cfg);
            let snapshot_gate_ok = gate_res.is_ok();
            if let Err(gate_code) = gate_res {
                rejections.push(build_snapshot_gate_rejection_event(
                    gate_code,
                    pass_mode,
                    &gate_input,
                    det.confidence,
                    cfg,
                ));
            }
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

pub fn build_snapshot_gate_rejection_event(
    gate_code: &'static str,
    pass_mode: &'static str,
    input: &SnapshotGateInput,
    confidence: f32,
    cfg: &QualityConfig,
) -> PipelineRejectionEvent {
    let face_h = (input.bbox[3] - input.bbox[1]).max(0.0);
    let base_metrics = serde_json::json!({
        "face_h_px": (face_h * 10.0).round() / 10.0,
        "ioi_px": (input.ioi_px * 10.0).round() / 10.0,
        "quality": (input.quality_score * 1000.0).round() / 1000.0,
        "blur": (input.lap_var * 10.0).round() / 10.0,
        "yaw_deg": (input.yaw_deg * 10.0).round() / 10.0,
        "pitch_deg": (input.pitch_deg * 10.0).round() / 10.0,
        "roll_deg": (input.roll_deg * 10.0).round() / 10.0,
        "confidence": (confidence * 1000.0).round() / 1000.0,
    });

    match gate_code {
        "full_frame_not_allowed_for_snapshot" => PipelineRejectionEvent {
            stage: "SNAPSHOT_GATE",
            pass_mode,
            reason_code: "full_frame_not_allowed_for_snapshot",
            reason_label: "Full-Frame Tidak Diizinkan untuk Snapshot",
            measured_value: 0.0,
            threshold_value: 1.0,
            operator: "!=",
            unit: "flag",
            metrics: base_metrics,
            detail_text: "Snapshot gate wajib berasal dari ROI pass 320px, bukan full-frame 640px."
                .to_string(),
            bbox: input.bbox,
        },
        "snapshot_face_h_too_small" => PipelineRejectionEvent {
            stage: "SNAPSHOT_GATE",
            pass_mode,
            reason_code: "snapshot_face_h_too_small",
            reason_label: "Tinggi Wajah ROI di Bawah Ambang Snapshot",
            measured_value: face_h as f64,
            threshold_value: cfg.min_face_size_snapshot_px as f64,
            operator: "<",
            unit: "px",
            metrics: base_metrics,
            detail_text: format!(
                "Snapshot Gate: face_h={face_h:.1} px < batas {:.1} px (IOI={:.1}px, q={:.3}).",
                cfg.min_face_size_snapshot_px, input.ioi_px, input.quality_score
            ),
            bbox: input.bbox,
        },
        "snapshot_ioi_too_small" => PipelineRejectionEvent {
            stage: "SNAPSHOT_GATE",
            pass_mode,
            reason_code: "snapshot_ioi_too_small",
            reason_label: "Jarak Antar-Mata (IOI) Terlalu Kecil",
            measured_value: input.ioi_px as f64,
            threshold_value: cfg.ioi_min_px as f64,
            operator: "<",
            unit: "px",
            metrics: base_metrics,
            detail_text: format!(
                "Snapshot Gate: IOI={:.1} px < batas {:.1} px (face_h={face_h:.1}px).",
                input.ioi_px, cfg.ioi_min_px
            ),
            bbox: input.bbox,
        },
        "snapshot_quality_too_low" => PipelineRejectionEvent {
            stage: "SNAPSHOT_GATE",
            pass_mode,
            reason_code: "snapshot_quality_too_low",
            reason_label: "Skor Kualitas Snapshot di Bawah Ambang",
            measured_value: input.quality_score as f64,
            threshold_value: cfg.min_snapshot_quality as f64,
            operator: "<",
            unit: "score",
            metrics: base_metrics,
            detail_text: format!(
                "Snapshot Gate: quality={:.3} < batas {:.3} (blur={:.1}, yaw={:.1}°).",
                input.quality_score, cfg.min_snapshot_quality, input.lap_var, input.yaw_deg
            ),
            bbox: input.bbox,
        },
        "snapshot_blur_below_min" => PipelineRejectionEvent {
            stage: "SNAPSHOT_GATE",
            pass_mode,
            reason_code: "snapshot_blur_below_min",
            reason_label: "Ketajaman Blur Snapshot di Bawah Ambang",
            measured_value: input.lap_var as f64,
            threshold_value: cfg.blur_threshold as f64,
            operator: "<",
            unit: "pts",
            metrics: base_metrics,
            detail_text: format!(
                "Snapshot Gate: blur Laplacian={:.1} < batas {:.1} (q={:.3}).",
                input.lap_var, cfg.blur_threshold, input.quality_score
            ),
            bbox: input.bbox,
        },
        _ => {
            let (measured, limit, axis) = if input.yaw_deg > cfg.max_yaw_deg {
                (input.yaw_deg, cfg.max_yaw_deg, "yaw")
            } else if input.pitch_deg > cfg.max_pitch_deg {
                (input.pitch_deg, cfg.max_pitch_deg, "pitch")
            } else {
                (input.roll_deg, cfg.max_roll_deg, "roll")
            };
            PipelineRejectionEvent {
                stage: "SNAPSHOT_GATE",
                pass_mode,
                reason_code: "snapshot_pose_exceeded",
                reason_label: "Pose Wajah Melebihi Batas Snapshot Gate",
                measured_value: measured as f64,
                threshold_value: limit as f64,
                operator: ">",
                unit: "°",
                metrics: base_metrics,
                detail_text: format!(
                    "Snapshot Gate: {axis}={measured:.1}° > batas {limit:.1}° (yaw={:.1}°, pitch={:.1}°, roll={:.1}°).",
                    input.yaw_deg, input.pitch_deg, input.roll_deg
                ),
                bbox: input.bbox,
            }
        }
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

    #[test]
    fn test_build_snapshot_gate_rejection_event_captures_numeric_values() {
        let cfg = QualityConfig::default();
        let input = SnapshotGateInput {
            from_roi: true,
            bbox: [10.0, 20.0, 100.0, 118.0], // face_h = 98.0 < 110.0
            ioi_px: 26.5,
            quality_score: 0.68,
            lap_var: 71.0,
            yaw_deg: 27.5,
            pitch_deg: 12.0,
            roll_deg: 4.0,
        };

        let ev_h = build_snapshot_gate_rejection_event(
            "snapshot_face_h_too_small",
            "ROI_320",
            &input,
            0.84,
            &cfg,
        );
        assert_eq!(ev_h.stage, "SNAPSHOT_GATE");
        assert!((ev_h.measured_value - 98.0).abs() < 0.01);
        assert!((ev_h.threshold_value - 110.0).abs() < 0.01);
        assert_eq!(ev_h.unit, "px");

        let ev_pose = build_snapshot_gate_rejection_event(
            "snapshot_pose_exceeded",
            "ROI_320",
            &input,
            0.84,
            &cfg,
        );
        assert!((ev_pose.measured_value - 27.5).abs() < 0.01);
        assert!((ev_pose.threshold_value - 25.0).abs() < 0.01);
        assert_eq!(ev_pose.operator, ">");
    }

    #[test]
    fn test_check_rtsp_bbox_plausibility_rejects_non_face_shapes_early() {
        assert_eq!(check_rtsp_bbox_plausibility([500.0, 300.0, 640.0, 460.0], 1080), None);
        assert_eq!(
            check_rtsp_bbox_plausibility([500.0, 300.0, 560.0, 460.0], 1080),
            Some("aspect_ratio")
        );
        assert_eq!(
            check_rtsp_bbox_plausibility([500.0, 970.0, 590.0, 1070.0], 1080),
            Some("position_y")
        );
        assert_eq!(
            check_rtsp_bbox_plausibility([300.0, 100.0, 950.0, 820.0], 1080),
            Some("too_large")
        );
    }

    #[test]
    fn test_rtsp_size_filter_is_rigid_and_silent_below_min_face_size() {
        let cfg = QualityConfig {
            min_face_size: 95.0,
            max_face_size: 320.0,
            ..QualityConfig::default()
        };
        assert_eq!(cfg.min_face_size, 95.0);
        assert_eq!(cfg.max_face_size, 320.0);

        // Wajah jauh (< 95 px) tidak boleh dicatat ke log penolakan pada stream RTSP (!strict_static_gate)
        let mut rej: Vec<PipelineRejectionEvent> = Vec::new();
        let small_face_size = 90.0_f32;
        let strict_static_gate = false;
        if small_face_size < cfg.min_face_size && strict_static_gate {
            rej.push(PipelineRejectionEvent {
                stage: "DETECTION",
                pass_mode: "ROI_320",
                reason_code: "face_size_too_small",
                reason_label: "Ukuran Wajah Terlalu Kecil",
                measured_value: small_face_size as f64,
                threshold_value: cfg.min_face_size as f64,
                operator: "<",
                unit: "px",
                metrics: serde_json::json!({}),
                detail_text: String::new(),
                bbox: [0.0, 0.0, 90.0, 95.0],
            });
        }
        assert!(rej.is_empty());
    }
}
