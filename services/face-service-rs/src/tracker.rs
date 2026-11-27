use std::collections::HashMap;

#[derive(Debug, Clone, Copy)]
pub struct BBox {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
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
    last_seen_sec: f64,
    last_dispatched_sec: f64,
}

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

    pub fn assign_tracks(&mut self, boxes: &[BBox], now_sec: f64, ttl_override: Option<f64>) -> Vec<u64> {
        let ttl = ttl_override.unwrap_or(self.ttl_sec).max(0.5);
        self.tracks.retain(|_, tr| (now_sec - tr.last_seen_sec) <= ttl);

        let mut used: Vec<u64> = Vec::new();
        let mut assigned: Vec<u64> = Vec::with_capacity(boxes.len());

        for &b in boxes {
            let mut best_tid: Option<u64> = None;
            let mut best_iou = self.iou_threshold;

            for (&tid, tr) in &self.tracks {
                if used.contains(&tid) {
                    continue;
                }
                let iou = box_iou(b, tr.bbox);
                if iou >= best_iou {
                    best_iou = iou;
                    best_tid = Some(tid);
                }
            }

            if let Some(tid) = best_tid {
                used.push(tid);
                if let Some(tr) = self.tracks.get_mut(&tid) {
                    tr.bbox = b;
                    tr.last_seen_sec = now_sec;
                }
                assigned.push(tid);
            } else {
                let tid = self.next_id;
                self.next_id += 1;
                self.tracks.insert(
                    tid,
                    TrackState {
                        bbox: b,
                        last_seen_sec: now_sec,
                        last_dispatched_sec: -1e9,
                    },
                );
                used.push(tid);
                assigned.push(tid);
            }
        }
        assigned
    }

    pub fn can_dispatch(&self, tid: u64, now_sec: f64) -> bool {
        self.tracks
            .get(&tid)
            .map(|tr| (now_sec - tr.last_dispatched_sec) >= self.dispatch_cooldown_sec)
            .unwrap_or(true)
    }

    pub fn mark_dispatched(&mut self, tid: u64, now_sec: f64) {
        if let Some(tr) = self.tracks.get_mut(&tid) {
            tr.last_dispatched_sec = now_sec;
        }
    }
}

#[derive(Debug, Clone)]
struct VoteEntry {
    ts: f64,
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
        let win = window_sec.max(1.0);
        self.buffer.retain(|_, list| {
            list.retain(|e| (now_sec - e.ts) <= win);
            !list.is_empty()
        });
    }

    pub fn record_and_evaluate(
        &mut self,
        track_id: u64,
        student_id: i64,
        similarity: f32,
        now_sec: f64,
        vote_threshold: f32,
        window_sec: f64,
        min_votes: usize,
    ) -> (bool, usize) {
        let win = window_sec.max(1.0);
        let list = self.buffer.entry(track_id).or_default();
        list.retain(|e| (now_sec - e.ts) <= win);

        if similarity < vote_threshold {
            return (false, 0);
        }

        list.push(VoteEntry {
            ts: now_sec,
            student_id,
        });
        let count = list.iter().filter(|e| e.student_id == student_id).count();
        if count >= min_votes {
            self.buffer.remove(&track_id);
            (true, count)
        } else {
            (false, count)
        }
    }
}
