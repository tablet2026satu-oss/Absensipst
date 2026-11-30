use anyhow::{Context, Result};
use image::RgbImage;
use ndarray::Array4;
use ort::{session::Session, value::Tensor};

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
}
