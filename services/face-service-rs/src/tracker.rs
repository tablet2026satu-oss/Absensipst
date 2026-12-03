use image::RgbImage;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy)]
pub struct BBox {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl BBox {
    pub fn as_array(self) -> [f32; 4] {
        [self.x1, self.y1, self.x2, self.y2]
    }
}

pub fn box_iou(a: BBox, b: BBox) -> f32 {
    let ix1 = a.x1.max(b.x1);
    let iy1 = a.y1.max(b.y1);
    let ix2 = a.x2.min(b.x2);
    let iy2 = a.y2.min(b.y2);
    let iw = (ix2 - ix1).max(0.0);
    let ih = (iy2 - iy1).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = (a.x2 - a.x1).max(0.0) * (a.y2 - a.y1).max(0.0);
    let area_b = (b.x2 - b.x1).max(0.0) * (b.y2 - b.y1).max(0.0);
    let union = area_a + area_b - inter;
    if union > 0.0 { inter / union } else { 0.0 }
}

struct TrackState {
    bbox: BBox,
    velocity: [f32; 4], // [vx1, vy1, vx2, vy2] px/detik untuk prediksi ByteTrack antar-deteksi SCRFD
    last_seen_sec: f64,
    last_scrfd_sec: f64,
    last_dispatched_student_sec: f64,
    last_dispatched_anon_sec: f64,
    needs_roi_refine: bool,
}

/// Tracker ByteTrack-lite dua-tier:
/// - Update posisi prediksi tiap frame (~1-2ms tanpa SCRFD)
/// - Asosiasi berbasis IoU + fallback jarak pusat pada frame SCRFD
/// - Cooldown terpisah untuk siswa (10-12s) dan anonim (2-3s)
pub struct IoUTracker {
    next_id: u64,
    iou_threshold: f32,
    ttl_sec: f64,
    dispatch_cooldown_sec: f64,
    tracks: HashMap<u64, TrackState>,
}

impl IoUTracker {
    pub fn new(iou_threshold: f32, ttl_sec: f64, dispatch_cooldown_sec: f64) -> Self {
        Self {
            next_id: 1,
            iou_threshold,
            ttl_sec,
            dispatch_cooldown_sec,
            tracks: HashMap::new(),
        }
    }

    /// Prediksi posisi bbox semua tracklet aktif pada timestamp `now_sec` (ringan tanpa SCRFD),
    /// sekaligus mengembalikan ID tracklet yang kedaluwarsa / keluar frame agar buffer Best-of-N bisa di-flush.
    pub fn predict_and_expire(&mut self, now_sec: f64, ttl_override: Option<f64>) -> (Vec<(u64, BBox, bool)>, Vec<u64>) {
        let ttl = ttl_override.unwrap_or(self.ttl_sec).max(0.8);
        let mut exited = Vec::new();
        self.tracks.retain(|&tid, tr| {
            if (now_sec - tr.last_seen_sec) > ttl {
                exited.push(tid);
                false
            } else {
                true
            }
        });

        let active = self
            .tracks
            .iter()
            .map(|(&tid, tr)| {
                let dt = (now_sec - tr.last_scrfd_sec).clamp(0.0, 1.5) as f32;
                let pred = BBox {
                    x1: tr.bbox.x1 + tr.velocity[0] * dt,
                    y1: tr.bbox.y1 + tr.velocity[1] * dt,
                    x2: tr.bbox.x2 + tr.velocity[2] * dt,
                    y2: tr.bbox.y2 + tr.velocity[3] * dt,
                };
                (tid, pred, tr.needs_roi_refine)
            })
            .collect();

        (active, exited)
    }

    pub fn has_active_tracks(&self) -> bool {
        !self.tracks.is_empty()
    }

    pub fn assign_tracks(&mut self, boxes: &[BBox], now_sec: f64, ttl_override: Option<f64>) -> Vec<u64> {
        let (assigned, _) = self.assign_tracks_with_exited(boxes, now_sec, ttl_override, false);
        assigned
    }

    pub fn assign_tracks_with_exited(
        &mut self,
        boxes: &[BBox],
        now_sec: f64,
        ttl_override: Option<f64>,
        from_roi_pass: bool,
    ) -> (Vec<u64>, Vec<u64>) {
        let ttl = ttl_override.unwrap_or(self.ttl_sec).max(0.8);
        let mut exited = Vec::new();
        self.tracks.retain(|&tid, tr| {
            if (now_sec - tr.last_seen_sec) > ttl {
                exited.push(tid);
                false
            } else {
                true
            }
        });

        let mut used: Vec<u64> = Vec::new();
        let mut assigned: Vec<u64> = Vec::with_capacity(boxes.len());

        for &b in boxes {
            let b_cx = 0.5 * (b.x1 + b.x2);
            let b_cy = 0.5 * (b.y1 + b.y2);
            let b_side = (b.x2 - b.x1).max(b.y2 - b.y1).max(16.0);

            let mut best_tid: Option<u64> = None;
            let mut best_score = 0.0_f32;

            for (&tid, tr) in &self.tracks {
                if used.contains(&tid) {
                    continue;
                }
                let dt = (now_sec - tr.last_scrfd_sec).clamp(0.0, 1.5) as f32;
                let pred = BBox {
                    x1: tr.bbox.x1 + tr.velocity[0] * dt,
                    y1: tr.bbox.y1 + tr.velocity[1] * dt,
                    x2: tr.bbox.x2 + tr.velocity[2] * dt,
                    y2: tr.bbox.y2 + tr.velocity[3] * dt,
                };
                let iou = box_iou(b, pred);
                if iou >= self.iou_threshold {
                    if iou > best_score {
                        best_score = iou;
                        best_tid = Some(tid);
                    }
                } else {
                    // Fallback jarak pusat untuk pejalan cepat saat jeda SCRFD 2-3 frame
                    let p_cx = 0.5 * (pred.x1 + pred.x2);
                    let p_cy = 0.5 * (pred.y1 + pred.y2);
                    let dist = (b_cx - p_cx).hypot(b_cy - p_cy);
                    if dist <= b_side * 0.70 {
                        let prox_score = 0.24 * (1.0 - (dist / (b_side * 0.70)).min(1.0));
                        if prox_score > best_score {
                            best_score = prox_score;
                            best_tid = Some(tid);
                        }
                    }
                }
            }

            if let Some(tid) = best_tid {
                used.push(tid);
                if let Some(tr) = self.tracks.get_mut(&tid) {
                    let dt = (now_sec - tr.last_scrfd_sec).max(0.05) as f32;
                    let raw_vx1 = ((b.x1 - tr.bbox.x1) / dt).clamp(-900.0, 900.0);
                    let raw_vy1 = ((b.y1 - tr.bbox.y1) / dt).clamp(-900.0, 900.0);
                    let raw_vx2 = ((b.x2 - tr.bbox.x2) / dt).clamp(-900.0, 900.0);
                    let raw_vy2 = ((b.y2 - tr.bbox.y2) / dt).clamp(-900.0, 900.0);
                    tr.velocity = [
                        0.6 * tr.velocity[0] + 0.4 * raw_vx1,
                        0.6 * tr.velocity[1] + 0.4 * raw_vy1,
                        0.6 * tr.velocity[2] + 0.4 * raw_vx2,
                        0.6 * tr.velocity[3] + 0.4 * raw_vy2,
                    ];
                    tr.bbox = b;
                    tr.last_seen_sec = now_sec;
                    tr.last_scrfd_sec = now_sec;
                    if from_roi_pass {
                        tr.needs_roi_refine = false;
                    }
                }
                assigned.push(tid);
            } else {
                let tid = self.next_id;
                self.next_id += 1;
                self.tracks.insert(
                    tid,
                    TrackState {
                        bbox: b,
                        velocity: [0.0; 4],
                        last_seen_sec: now_sec,
                        last_scrfd_sec: now_sec,
                        last_dispatched_student_sec: -1e9,
                        last_dispatched_anon_sec: -1e9,
                        needs_roi_refine: !from_roi_pass,
                    },
                );
                used.push(tid);
                assigned.push(tid);
            }
        }
        (assigned, exited)
    }

    pub fn can_dispatch(&self, tid: u64, now_sec: f64) -> bool {
        self.tracks
            .get(&tid)
            .map(|tr| (now_sec - tr.last_dispatched_student_sec) >= self.dispatch_cooldown_sec)
            .unwrap_or(true)
    }

    pub fn can_dispatch_kind(
        &self,
        tid: u64,
        now_sec: f64,
        is_student: bool,
        student_cooldown_sec: f64,
        anon_cooldown_sec: f64,
    ) -> bool {
        self.tracks
            .get(&tid)
            .map(|tr| {
                if is_student {
                    (now_sec - tr.last_dispatched_student_sec) >= student_cooldown_sec
                } else {
                    (now_sec - tr.last_dispatched_anon_sec) >= anon_cooldown_sec
                }
            })
            .unwrap_or(true)
    }

    pub fn is_in_student_cooldown(
        &self,
        tid: u64,
        now_sec: f64,
        student_cooldown_sec: f64,
    ) -> bool {
        self.tracks
            .get(&tid)
            .map(|tr| (now_sec - tr.last_dispatched_student_sec) < student_cooldown_sec)
            .unwrap_or(false)
    }

    pub fn mark_dispatched_kind(&mut self, tid: u64, now_sec: f64, is_student: bool) {
        if let Some(tr) = self.tracks.get_mut(&tid) {
            if is_student {
                tr.last_dispatched_student_sec = now_sec;
            } else {
                tr.last_dispatched_anon_sec = now_sec;
            }
        }
    }
}

#[derive(Debug, Clone)]
struct VoteEntry {
    ts: f64,
    frame_id: u64,
    student_id: i64,
}

pub struct TrackVoteBuffer {
    buffer: HashMap<u64, Vec<VoteEntry>>,
}

impl TrackVoteBuffer {
    pub fn new() -> Self {
        Self {
            buffer: HashMap::new(),
        }
    }

    pub fn clear_expired(&mut self, now_sec: f64, window_sec: f64) {
        let win = window_sec.max(0.5);
        self.buffer.retain(|_, list| {
            list.retain(|e| (now_sec - e.ts) <= win);
            !list.is_empty()
        });
    }

    pub fn remove_track(&mut self, track_id: u64) {
        self.buffer.remove(&track_id);
    }

    pub fn peek_unconfirmed_vote(&self, track_id: u64) -> Option<(i64, usize)> {
        let list = self.buffer.get(&track_id)?;
        let last = list.last()?;
        let count = list.iter().filter(|e| e.student_id == last.student_id).count();
        Some((last.student_id, count))
    }

    /// Catat suara pengenalan untuk tracklet; min_votes (default 2) HARUS berasal dari `frame_id` berbeda
    /// di dalam jendela waktu `window_sec` (default 2.5 detik).
    pub fn record_and_evaluate(
        &mut self,
        track_id: u64,
        frame_id: u64,
        student_id: i64,
        similarity: f32,
        now_sec: f64,
        vote_threshold: f32,
        window_sec: f64,
        min_votes: usize,
    ) -> (bool, usize) {
        let win = window_sec.max(0.5);
        let list = self.buffer.entry(track_id).or_default();
        list.retain(|e| (now_sec - e.ts) <= win);

        if similarity < vote_threshold {
            return (false, 0);
        }

        // Wajib dari frame berbeda agar 1 frame tidak pernah dihitung ganda
        if !list
            .iter()
            .any(|e| e.frame_id == frame_id && e.student_id == student_id)
        {
            list.push(VoteEntry {
                ts: now_sec,
                frame_id,
                student_id,
            });
        }
        let count = list.iter().filter(|e| e.student_id == student_id).count();
        if count >= min_votes {
            self.buffer.remove(&track_id);
            (true, count)
        } else {
            (false, count)
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrackCandidate {
    pub frame_id: u64,
    pub ts_sec: f64,
    pub bbox: [f32; 4],
    pub from_roi: bool,
    pub face_h_px: f32,
    pub ioi_px: f32,
    pub confidence: f32,
    pub quality_score: f32,
    pub lap_var: f32,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub roll_deg: f32,
    pub embedding: Vec<f32>,
    pub snapshot_gate_ok: bool,
    pub portrait_crop: Option<RgbImage>,
}

#[derive(Debug, Default)]
struct TrackBestState {
    candidates: Vec<TrackCandidate>,
    pending_student: Option<(i64, f32)>,
}

/// Buffer memori Best-of-N (8..=12 kandidat terbaik per tracklet).
/// Hanya menulis JPEG dan mengirim snapshot setelah vote lolos ATAU tracklet keluar frame.
pub struct BestOfNBuffer {
    max_per_track: usize,
    tracks: HashMap<u64, TrackBestState>,
}

impl BestOfNBuffer {
    pub fn new(max_per_track: usize) -> Self {
        Self {
            max_per_track: max_per_track.clamp(8, 12),
            tracks: HashMap::new(),
        }
    }

    pub fn push(&mut self, track_id: u64, candidate: TrackCandidate) {
        let st = self.tracks.entry(track_id).or_default();
        st.candidates.push(candidate);
        st.candidates.sort_by(|a, b| {
            // Prioritaskan kandidat yang lolos Snapshot Gate, lalu skor kualitas tertinggi
            b.snapshot_gate_ok
                .cmp(&a.snapshot_gate_ok)
                .then_with(|| {
                    b.quality_score
                        .partial_cmp(&a.quality_score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        if st.candidates.len() > self.max_per_track {
            st.candidates.truncate(self.max_per_track);
        }
    }

    pub fn set_pending_student(&mut self, track_id: u64, student_id: i64, similarity: f32) {
        let st = self.tracks.entry(track_id).or_default();
        st.pending_student = Some((student_id, similarity));
    }

    pub fn pending_student(&self, track_id: u64) -> Option<(i64, f32)> {
        self.tracks.get(&track_id).and_then(|s| s.pending_student)
    }

    pub fn has_snapshot_candidate(&self, track_id: u64) -> bool {
        self.tracks
            .get(&track_id)
            .map(|s| s.candidates.iter().any(|c| c.snapshot_gate_ok))
            .unwrap_or(false)
    }

    pub fn roi_sample_count(&self, track_id: u64) -> usize {
        self.tracks
            .get(&track_id)
            .map(|s| s.candidates.iter().filter(|c| c.from_roi).count())
            .unwrap_or(0)
    }

    /// Mengambil kandidat skor tertinggi yang lolos Snapshot Gate (dan menghapus buffer tracklet).
    pub fn take_best_snapshot_candidate(&mut self, track_id: u64) -> Option<TrackCandidate> {
        let st = self.tracks.get_mut(&track_id)?;
        let pos = st.candidates.iter().position(|c| c.snapshot_gate_ok)?;
        let best = st.candidates.remove(pos);
        st.candidates.clear();
        st.pending_student = None;
        Some(best)
    }

    /// Mengambil kandidat terbaik (termasuk fallback non-snapshot untuk mencatat absensi tanpa foto) saat track keluar.
    pub fn drain_on_exit(&mut self, track_id: u64) -> (Option<TrackCandidate>, Option<(i64, f32)>) {
        let Some(mut st) = self.tracks.remove(&track_id) else {
            return (None, None);
        };
        let best = if !st.candidates.is_empty() {
            Some(st.candidates.remove(0))
        } else {
            None
        };
        (best, st.pending_student)
    }

    pub fn clear_track(&mut self, track_id: u64) {
        self.tracks.remove(&track_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_cand(frame_id: u64, q: f32, gate_ok: bool) -> TrackCandidate {
        TrackCandidate {
            frame_id,
            ts_sec: frame_id as f64 * 0.2,
            bbox: [100.0, 100.0, 200.0, 225.0],
            from_roi: true,
            face_h_px: 125.0,
            ioi_px: 36.0,
            confidence: 0.85,
            quality_score: q,
            lap_var: 110.0,
            yaw_deg: 8.0,
            pitch_deg: 6.0,
            roll_deg: 3.0,
            embedding: vec![0.0; 512],
            snapshot_gate_ok: gate_ok,
            portrait_crop: None,
        }
    }

    #[test]
    fn test_vote_buffer_requires_distinct_frames_and_respects_2_5s_window() {
        let mut vb = TrackVoteBuffer::new();
        // Frame sama (#1) tidak boleh dihitung 2 vote
        assert_eq!(vb.record_and_evaluate(1, 10, 42, 0.70, 1.0, 0.55, 2.5, 2), (false, 1));
        assert_eq!(vb.record_and_evaluate(1, 10, 42, 0.71, 1.2, 0.55, 2.5, 2), (false, 1));
        // Frame berbeda (#11) di dalam 2.5s -> lolos!
        assert_eq!(vb.record_and_evaluate(1, 11, 42, 0.68, 2.1, 0.55, 2.5, 2), (true, 2));

        // Vote pertama yang sudah > 2.5s harus kedaluwarsa
        assert_eq!(vb.record_and_evaluate(2, 20, 77, 0.70, 1.0, 0.55, 2.5, 2), (false, 1));
        assert_eq!(vb.record_and_evaluate(2, 21, 77, 0.70, 4.0, 0.55, 2.5, 2), (false, 1));
    }

    #[test]
    fn test_best_of_n_caps_at_12_and_picks_highest_passing_gate() {
        let mut buf = BestOfNBuffer::new(10);
        for i in 0..15 {
            let q = 0.70 + (i as f32) * 0.015;
            // Kandidat skor sangat tinggi 0.92 tapi gagal snapshot gate
            let ok = i < 14;
            buf.push(5, dummy_cand(i as u64, q, ok));
        }
        let best = buf.take_best_snapshot_candidate(5).unwrap();
        assert!(best.snapshot_gate_ok);
        assert!((best.quality_score - (0.70 + 13.0 * 0.015)).abs() < 1e-4);
    }

    #[test]
    fn test_bytetrack_velocity_prediction_and_split_cooldowns() {
        let mut tr = IoUTracker::new(0.25, 2.5, 11.0);
        let (ids, _) = tr.assign_tracks_with_exited(
            &[BBox { x1: 100.0, y1: 100.0, x2: 200.0, y2: 220.0 }],
            1.0,
            Some(2.5),
            false,
        );
        assert_eq!(ids, vec![1]);
        let (ids2, _) = tr.assign_tracks_with_exited(
            &[BBox { x1: 120.0, y1: 100.0, x2: 220.0, y2: 220.0 }],
            1.5,
            Some(2.5),
            true,
        );
        assert_eq!(ids2, vec![1]);
        let (pred, _) = tr.predict_and_expire(2.0, Some(2.5));
        assert_eq!(pred.len(), 1);
        assert!(pred[0].1.x1 > 120.0, "velocity prediction should advance x1");
        assert!(!pred[0].2, "ROI pass clears needs_roi_refine");

        tr.mark_dispatched_kind(1, 2.0, false);
        assert!(!tr.can_dispatch_kind(1, 3.0, false, 11.0, 2.5));
        assert!(tr.can_dispatch_kind(1, 4.6, false, 11.0, 2.5));
        assert!(tr.can_dispatch_kind(1, 3.0, true, 11.0, 2.5));

        assert!(!tr.is_in_student_cooldown(1, 3.0, 11.0));
        tr.mark_dispatched_kind(1, 3.0, true);
        assert!(tr.is_in_student_cooldown(1, 8.0, 11.0));
        assert!(!tr.is_in_student_cooldown(1, 14.5, 11.0));

        // Short decoupled track TTL (1.0s) expires exited tracks promptly
        let (active_after, exited_after) = tr.predict_and_expire(3.0, Some(1.0));
        assert!(active_after.is_empty());
        assert_eq!(exited_after, vec![1]);
    }
}
