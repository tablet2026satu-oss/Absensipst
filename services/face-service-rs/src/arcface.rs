use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use anyhow::{Context, Result};
use image::RgbImage;
use ndarray::Array4;
use ort::{session::Session, value::Tensor};
use parking_lot::RwLock;
use usearch::{Index, IndexOptions, MetricKind, ScalarKind};

pub struct ArcFaceEmbedder {
    session: Session,
}

impl ArcFaceEmbedder {
    pub fn load(model_path: &str, intra_threads: usize) -> Result<Self> {
        let session = Session::builder()?
            .with_intra_threads(intra_threads.max(1))?
            .with_inter_threads(1)?
            .commit_from_file(model_path)
            .with_context(|| format!("Gagal memuat model ArcFace ONNX: {model_path}"))?;
        Ok(Self { session })
    }

    /// Ekstraksi embedding ArcFace 512-D L2-normalized dari wajah 112x112 RGB ter-align
    /// Sesuai spec resmi InsightFace w600k_r50.onnx: mean=127.5, std=127.5 (range [-1, 1])
    pub fn embed_112(&mut self, aligned: &RgbImage) -> Result<Vec<f32>> {
        let mut input = Array4::<f32>::zeros((1, 3, 112, 112));
        for (x, y, p) in aligned.enumerate_pixels() {
            input[[0, 0, y as usize, x as usize]] = (p[0] as f32 - 127.5) / 127.5;
            input[[0, 1, y as usize, x as usize]] = (p[1] as f32 - 127.5) / 127.5;
            input[[0, 2, y as usize, x as usize]] = (p[2] as f32 - 127.5) / 127.5;
        }

        let tensor = Tensor::from_array(input)?;
        let outputs = self.session.run(ort::inputs![tensor])?;
        let (_, data) = outputs[0].try_extract_tensor::<f32>()?;

        let mut vec: Vec<f32> = data.iter().copied().take(512).collect();
        l2_normalize(&mut vec);
        Ok(vec)
    }
}

pub fn l2_normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm <= 1e-12 {
        return;
    }
    for x in v.iter_mut() {
        *x /= norm;
    }
}

#[inline]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0_f32;
    let mut na = 0.0_f32;
    let mut nb = 0.0_f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 1e-12 {
        0.0
    } else {
        dot / denom
    }
}

#[derive(Debug, Clone)]
pub struct GalleryEntry {
    pub id: i64,
    pub embedding: Vec<f32>,
}

#[derive(Debug, Clone)]
pub struct MatchOutcome {
    pub best_id: Option<i64>,
    pub best_similarity: f32,
    pub second_similarity: f32,
    pub margin: f32,
    pub reject_reason: Option<&'static str>,
}

/// 1:N matcher dengan pengecekan ambang batas + margin top1 vs top2
pub fn match_1_to_n(
    query: &[f32],
    gallery: &[GalleryEntry],
    threshold: f32,
    min_margin: f32,
) -> MatchOutcome {
    if gallery.is_empty() || query.is_empty() {
        return MatchOutcome {
            best_id: None,
            best_similarity: 0.0,
            second_similarity: 0.0,
            margin: 0.0,
            reject_reason: Some("no_match"),
        };
    }

    let mut top1_id: Option<i64> = None;
    let mut top1_sim = -1.0_f32;
    let mut top2_sim = -1.0_f32;

    for item in gallery {
        if item.embedding.len() != query.len() {
            continue;
        }
        let sim = cosine_similarity(query, &item.embedding);
        if sim > top1_sim {
            top2_sim = top1_sim;
            top1_sim = sim;
            top1_id = Some(item.id);
        } else if sim > top2_sim {
            top2_sim = sim;
        }
    }

    if top1_id.is_none() {
        return MatchOutcome {
            best_id: None,
            best_similarity: 0.0,
            second_similarity: 0.0,
            margin: 0.0,
            reject_reason: Some("dim_mismatch"),
        };
    }

    let second = if top2_sim > -1.0 { top2_sim } else { 0.0 };
    let margin = (top1_sim - second).max(0.0);

    if top1_sim < threshold {
        return MatchOutcome {
            best_id: None,
            best_similarity: top1_sim.max(0.0),
            second_similarity: second.max(0.0),
            margin,
            reject_reason: Some("below_threshold"),
        };
    }

    if gallery.len() > 1 && top2_sim > 0.0 && margin < min_margin {
        return MatchOutcome {
            best_id: None,
            best_similarity: top1_sim.max(0.0),
            second_similarity: second.max(0.0),
            margin,
            reject_reason: Some("ambiguous_margin"),
        };
    }

    MatchOutcome {
        best_id: top1_id,
        best_similarity: top1_sim,
        second_similarity: second.max(0.0),
        margin,
        reject_reason: None,
    }
}

pub struct GalleryIndex {
    index: Arc<RwLock<Index>>,
    key_to_student: Arc<RwLock<HashMap<u64, i64>>>,
    next_key: AtomicU64,
}

impl GalleryIndex {
    pub fn new() -> Result<Self> {
        let mut opts = IndexOptions::default();
        opts.dimensions = 512;
        opts.metric = MetricKind::Cos;
        opts.quantization = ScalarKind::F32;
        opts.connectivity = 32;
        opts.expansion_add = 200;
        opts.expansion_search = 128;

        let index = Index::new(&opts).map_err(|e| anyhow::anyhow!("USearch init error: {e}"))?;
        index
            .reserve(20_000)
            .map_err(|e| anyhow::anyhow!("USearch reserve error: {e}"))?;

        Ok(Self {
            index: Arc::new(RwLock::new(index)),
            key_to_student: Arc::new(RwLock::new(HashMap::new())),
            next_key: AtomicU64::new(1),
        })
    }

    pub fn rebuild(&self, gallery: Vec<GalleryEntry>) -> Result<()> {
        let index = self.index.write();
        let mut map = self.key_to_student.write();
        index
            .reset()
            .map_err(|e| anyhow::anyhow!("USearch reset error: {e}"))?;
        index
            .reserve(gallery.len().max(20_000))
            .map_err(|e| anyhow::anyhow!("USearch reserve error: {e}"))?;
        map.clear();
        self.next_key.store(1, Ordering::Relaxed);

        for entry in gallery {
            if entry.embedding.len() != 512 {
                continue;
            }
            let key = self.next_key.fetch_add(1, Ordering::Relaxed);
            index
                .add(key, &entry.embedding)
                .map_err(|e| anyhow::anyhow!("USearch add error: {e}"))?;
            map.insert(key, entry.id);
        }

        let _ = index.save("data/gallery.usearch");
        Ok(())
    }

    pub fn search(&self, query: &[f32], top_k: usize) -> Vec<(i64, f32)> {
        if query.len() != 512 || top_k == 0 {
            return Vec::new();
        }
        let index = self.index.read();
        if index.size() == 0 {
            return Vec::new();
        }
        let map = self.key_to_student.read();
        match index.search(query, top_k) {
            Ok(matches) => matches
                .keys
                .iter()
                .zip(matches.distances.iter())
                .filter_map(|(&key, &distance)| {
                    map.get(&key)
                        .map(|&student_id| (student_id, (1.0 - distance).clamp(-1.0, 1.0)))
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.index.read().size()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_l2_normalize_and_match_margin() {
        let mut q = vec![0.0_f32; 512];
        q[0] = 3.0;
        q[1] = 4.0;
        l2_normalize(&mut q);
        let norm: f32 = q.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);

        let mut e1 = vec![0.0_f32; 512];
        e1[0] = 0.6;
        e1[1] = 0.8;
        let mut e2 = vec![0.0_f32; 512];
        e2[2] = 1.0;

        let res = match_1_to_n(
            &q,
            &[
                GalleryEntry { id: 1, embedding: e1 },
                GalleryEntry { id: 2, embedding: e2 },
            ],
            0.70,
            0.08,
        );
        assert_eq!(res.best_id, Some(1));
        assert!(res.best_similarity > 0.99);
        assert_eq!(res.reject_reason, None);
    }

    #[test]
    fn test_gallery_index_hnsw_100_faces() {
        let idx = GalleryIndex::new().expect("init GalleryIndex");
        let mut entries = Vec::with_capacity(100);
        for i in 0..100 {
            let mut emb = vec![0.0_f32; 512];
            emb[i % 512] = 1.0;
            emb[(i * 7 + 13) % 512] += 0.35;
            l2_normalize(&mut emb);
            entries.push(GalleryEntry {
                id: (i + 1) as i64,
                embedding: emb,
            });
        }
        let query = entries[42].embedding.clone();
        idx.rebuild(entries).expect("rebuild HNSW");

        let t0 = std::time::Instant::now();
        let hits = idx.search(&query, 5);
        let elapsed = t0.elapsed();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].0, 43);
        assert!(hits[0].1 > 0.99);
        assert!(elapsed.as_millis() < 50);
    }
}
