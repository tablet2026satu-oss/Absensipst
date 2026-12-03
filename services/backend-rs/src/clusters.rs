use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    attendance::blend_face_embeddings,
    face_ai::{cosine_similarity, find_best_face_match, round_embedding_for_json, CLUSTER_MAX_HITS},
};

pub const EXPECTED_ARCFACE_DIMS: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HitSnapshotItem {
    pub snapshot_path: String,
    #[serde(default)]
    pub quality_score: f64,
    #[serde(default = "default_one_f64")]
    pub similarity: f64,
    #[serde(default)]
    pub camera_id: Option<i64>,
    #[serde(default)]
    pub detected_at: String,
    #[serde(default)]
    pub embedding: Option<Vec<f32>>,
    #[serde(default)]
    pub has_embedding: Option<bool>,
}

fn default_one_f64() -> f64 {
    1.0
}

#[derive(Debug, Clone)]
pub struct AnonymousClusterEntity {
    pub id: i64,
    pub centroid: Vec<f32>,
    pub hit_count: i64,
    pub distinct_days: i64,
    pub first_seen: String,
    pub last_seen: String,
    pub best_snapshot_path: String,
    pub best_quality_score: f64,
    pub best_embedding: Vec<f32>,
    pub hit_snapshots: Vec<HitSnapshotItem>,
    pub status: String,
    pub named_student_id: Option<i64>,
    pub last_camera_id: Option<i64>,
}

impl AnonymousClusterEntity {
    pub fn to_client_json(&self) -> Value {
        let mut snaps: Vec<Value> = self
            .hit_snapshots
            .iter()
            .map(|h| {
                let has_emb = h.has_embedding.unwrap_or(false)
                    || h.embedding.as_ref().is_some_and(|v| !v.is_empty());
                json!({
                    "snapshot_path": h.snapshot_path,
                    "quality_score": h.quality_score,
                    "similarity": h.similarity,
                    "camera_id": h.camera_id,
                    "detected_at": h.detected_at,
                    "has_embedding": has_emb,
                })
            })
            .collect();
        if snaps.is_empty() && !self.best_snapshot_path.is_empty() {
            snaps.push(json!({
                "snapshot_path": self.best_snapshot_path,
                "quality_score": self.best_quality_score,
                "similarity": 1,
                "camera_id": self.last_camera_id,
                "detected_at": self.last_seen,
                "has_embedding": !self.best_embedding.is_empty(),
            }));
        }
        json!({
            "id": self.id,
            "centroid": [],
            "hit_count": self.hit_count,
            "distinct_days": self.distinct_days,
            "first_seen": self.first_seen,
            "last_seen": self.last_seen,
            "best_snapshot_path": self.best_snapshot_path,
            "best_quality_score": self.best_quality_score,
            "best_embedding": [],
            "hit_snapshots": snaps,
            "status": self.status,
            "named_student_id": self.named_student_id,
            "last_camera_id": self.last_camera_id,
        })
    }

    pub fn serialize_hits_json(&self) -> String {
        let vals: Vec<Value> = self
            .hit_snapshots
            .iter()
            .map(|h| {
                let mut m = serde_json::Map::new();
                m.insert("snapshot_path".into(), json!(h.snapshot_path));
                m.insert("quality_score".into(), json!(h.quality_score));
                m.insert("similarity".into(), json!(h.similarity));
                m.insert("camera_id".into(), json!(h.camera_id));
                m.insert("detected_at".into(), json!(h.detected_at));
                if let Some(ref emb) = h.embedding {
                    if !emb.is_empty() {
                        m.insert("embedding".into(), json!(round_embedding_for_json(emb)));
                        m.insert("has_embedding".into(), json!(true));
                    }
                } else if let Some(he) = h.has_embedding {
                    m.insert("has_embedding".into(), json!(he));
                }
                Value::Object(m)
            })
            .collect();
        serde_json::to_string(&vals).unwrap_or_else(|_| "[]".into())
    }
}

pub fn l2_normalize_vector(vec: &[f32]) -> Vec<f32> {
    if vec.is_empty() {
        return Vec::new();
    }
    let mut sum_sq = 0.0f64;
    for &v in vec {
        if !v.is_finite() {
            return Vec::new();
        }
        sum_sq += f64::from(v) * f64::from(v);
    }
    let norm = sum_sq.sqrt();
    if norm <= 1e-12 {
        return Vec::new();
    }
    vec.iter()
        .map(|&v| (((f64::from(v) / norm) * 100_000.0).round() / 100_000.0) as f32)
        .collect()
}

pub fn compute_weighted_l2_centroid(
    items: &[(&[f32], f64)],
    expected_dims: usize,
) -> Vec<f32> {
    if expected_dims == 0 {
        return Vec::new();
    }
    let mut acc = vec![0.0f64; expected_dims];
    let mut total_w = 0.0f64;

    for &(emb, quality) in items {
        if emb.len() != expected_dims {
            continue;
        }
        let normed = l2_normalize_vector(emb);
        if normed.len() != expected_dims {
            continue;
        }
        let w = if quality.is_finite() {
            quality.max(0.1)
        } else {
            0.7
        };
        for i in 0..expected_dims {
            acc[i] += f64::from(normed[i]) * w;
        }
        total_w += w;
    }

    if total_w <= 0.0 {
        return Vec::new();
    }
    let raw: Vec<f32> = acc.into_iter().map(|v| v as f32).collect();
    l2_normalize_vector(&raw)
}

pub fn should_run_nightly_reembed(
    hour: u32,
    minute: u32,
    date_str: &str,
    last_run_date: Option<&str>,
    is_running: bool,
) -> bool {
    if is_running || hour != 0 || minute > 15 {
        return false;
    }
    last_run_date != Some(date_str)
}

pub fn get_normalized_cluster_hits(cluster: &AnonymousClusterEntity) -> Vec<HitSnapshotItem> {
    if !cluster.hit_snapshots.is_empty() {
        return cluster.hit_snapshots.clone();
    }
    if cluster.best_snapshot_path.is_empty() {
        return Vec::new();
    }
    vec![HitSnapshotItem {
        snapshot_path: cluster.best_snapshot_path.clone(),
        quality_score: cluster.best_quality_score,
        similarity: 1.0,
        camera_id: cluster.last_camera_id,
        detected_at: cluster.last_seen.clone(),
        embedding: if cluster.best_embedding.is_empty() {
            None
        } else {
            Some(cluster.best_embedding.clone())
        },
        has_embedding: Some(!cluster.best_embedding.is_empty()),
    }]
}

fn recompute_centroid_from_hits(hits: &[HitSnapshotItem], fallback: &[f32]) -> Vec<f32> {
    let with_emb: Vec<&HitSnapshotItem> = hits
        .iter()
        .filter(|h| h.embedding.as_ref().is_some_and(|e| !e.is_empty()))
        .collect();
    if with_emb.is_empty() {
        return fallback.to_vec();
    }
    let mut centroid = with_emb[0].embedding.clone().unwrap();
    let mut best_q = if with_emb[0].quality_score > 0.0 {
        with_emb[0].quality_score
    } else {
        0.7
    };
    for h in with_emb.iter().skip(1) {
        let q = if h.quality_score > 0.0 {
            h.quality_score
        } else {
            0.7
        };
        let emb = h.embedding.as_deref().unwrap_or(&[]);
        centroid = blend_face_embeddings(Some(&centroid), emb, best_q, q);
        best_q = best_q.max(q);
    }
    centroid
}

pub struct RemoveHitOutcome {
    pub found: bool,
    pub deleted_cluster: bool,
    pub removed_hit: Option<HitSnapshotItem>,
    pub should_remove_file: bool,
    pub updated_cluster: Option<AnonymousClusterEntity>,
}

pub fn remove_hit_from_cluster_state(
    cluster: &AnonymousClusterEntity,
    snapshot_path: Option<&str>,
    hit_index: Option<usize>,
) -> RemoveHitOutcome {
    let hits = get_normalized_cluster_hits(cluster);
    let mut target_idx: Option<usize> = None;
    if let Some(sp) = snapshot_path.filter(|s| !s.is_empty()) {
        target_idx = hits.iter().position(|h| h.snapshot_path == sp);
    }
    if target_idx.is_none() {
        if let Some(idx) = hit_index {
            if idx < hits.len() {
                target_idx = Some(idx);
            }
        }
    }
    let Some(t_idx) = target_idx else {
        return RemoveHitOutcome {
            found: false,
            deleted_cluster: false,
            removed_hit: None,
            should_remove_file: false,
            updated_cluster: None,
        };
    };

    let removed_hit = hits[t_idx].clone();
    let remaining: Vec<HitSnapshotItem> = hits
        .into_iter()
        .enumerate()
        .filter_map(|(i, h)| if i == t_idx { None } else { Some(h) })
        .collect();

    if remaining.is_empty() {
        let remove_file = !removed_hit.snapshot_path.is_empty();
        return RemoveHitOutcome {
            found: true,
            deleted_cluster: true,
            removed_hit: Some(removed_hit),
            should_remove_file: remove_file,
            updated_cluster: None,
        };
    }

    let mut best_hit = &remaining[0];
    for h in remaining.iter().skip(1) {
        if h.quality_score > best_hit.quality_score {
            best_hit = h;
        }
    }
    let next_hit_count = (remaining.len() as i64).min((cluster.hit_count - 1).max(0));
    let distinct_day_set: HashSet<&str> = remaining
        .iter()
        .filter_map(|h| h.detected_at.get(..10))
        .filter(|s| !s.is_empty())
        .collect();
    let next_distinct_days = cluster
        .distinct_days
        .min((distinct_day_set.len() as i64).max(1))
        .max(1);
    let mut sorted_dates: Vec<&str> = remaining
        .iter()
        .map(|h| h.detected_at.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    sorted_dates.sort();
    let next_first_seen = sorted_dates
        .first()
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| cluster.first_seen.clone());
    let next_last_seen = sorted_dates
        .last()
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| cluster.last_seen.clone());

    let next_best_embedding = match best_hit.embedding.as_ref().filter(|e| !e.is_empty()) {
        Some(e) => e.clone(),
        None if removed_hit.snapshot_path == cluster.best_snapshot_path => cluster.centroid.clone(),
        None => cluster.best_embedding.clone(),
    };
    let fallback_cent = if next_best_embedding.is_empty() {
        &cluster.centroid
    } else {
        &next_best_embedding
    };
    let next_centroid = recompute_centroid_from_hits(&remaining, fallback_cent);
    let next_status = if cluster.status == "READY" || cluster.status == "PENDING" {
        "PENDING".to_string()
    } else {
        cluster.status.clone()
    };

    let still_referenced = remaining
        .iter()
        .any(|h| h.snapshot_path == removed_hit.snapshot_path);
    let should_remove_file = !removed_hit.snapshot_path.is_empty() && !still_referenced;
    let last_camera_id = remaining[0].camera_id.or(cluster.last_camera_id);

    RemoveHitOutcome {
        found: true,
        deleted_cluster: false,
        removed_hit: Some(removed_hit),
        should_remove_file,
        updated_cluster: Some(AnonymousClusterEntity {
            id: cluster.id,
            centroid: next_centroid,
            hit_count: next_hit_count,
            distinct_days: next_distinct_days,
            first_seen: next_first_seen,
            last_seen: next_last_seen,
            best_snapshot_path: best_hit.snapshot_path.clone(),
            best_quality_score: best_hit.quality_score,
            best_embedding: next_best_embedding,
            hit_snapshots: remaining,
            status: next_status,
            named_student_id: cluster.named_student_id,
            last_camera_id,
        }),
    }
}

pub struct RemoveMultipleHitsOutcome {
    pub removed_count: usize,
    pub removed_file_paths: Vec<String>,
    pub deleted_cluster: bool,
    pub updated_cluster: Option<AnonymousClusterEntity>,
}

pub fn remove_multiple_hits_from_cluster_state(
    cluster: &AnonymousClusterEntity,
    snapshot_paths: &[String],
) -> RemoveMultipleHitsOutcome {
    let mut seen_targets = HashSet::new();
    let targets: Vec<&str> = snapshot_paths
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty() && seen_targets.insert(*s))
        .collect();
    if targets.is_empty() {
        return RemoveMultipleHitsOutcome {
            removed_count: 0,
            removed_file_paths: Vec::new(),
            deleted_cluster: false,
            updated_cluster: Some(cluster.clone()),
        };
    }

    let mut working = Some(cluster.clone());
    let mut removed_count = 0usize;
    let mut candidate_files = HashSet::new();
    let mut deleted_cluster = false;

    for sp in targets {
        let Some(curr) = working.take() else {
            break;
        };
        let res = remove_hit_from_cluster_state(&curr, Some(sp), None);
        if !res.found {
            working = Some(curr);
            continue;
        }
        removed_count += 1;
        if res.should_remove_file {
            if let Some(ref rh) = res.removed_hit {
                if !rh.snapshot_path.is_empty() {
                    candidate_files.insert(rh.snapshot_path.clone());
                }
            }
        }
        if res.deleted_cluster || res.updated_cluster.is_none() {
            working = None;
            deleted_cluster = true;
            break;
        }
        working = res.updated_cluster;
    }

    let still_used: HashSet<String> = working
        .as_ref()
        .map(|w| {
            get_normalized_cluster_hits(w)
                .into_iter()
                .map(|h| h.snapshot_path)
                .collect()
        })
        .unwrap_or_default();

    let removed_file_paths: Vec<String> = candidate_files
        .into_iter()
        .filter(|p| !still_used.contains(p))
        .collect();

    RemoveMultipleHitsOutcome {
        removed_count,
        removed_file_paths,
        deleted_cluster,
        updated_cluster: working,
    }
}

pub fn promote_hit_in_cluster_state(
    cluster: &AnonymousClusterEntity,
    snapshot_path: Option<&str>,
    hit_index: Option<usize>,
) -> Option<AnonymousClusterEntity> {
    let hits = get_normalized_cluster_hits(cluster);
    let mut target_idx = snapshot_path
        .filter(|s| !s.is_empty())
        .and_then(|sp| hits.iter().position(|h| h.snapshot_path == sp));
    if target_idx.is_none() {
        if let Some(idx) = hit_index {
            if idx < hits.len() {
                target_idx = Some(idx);
            }
        }
    }
    let chosen = &hits[target_idx?];
    let mut updated = cluster.clone();
    updated.best_snapshot_path = chosen.snapshot_path.clone();
    updated.best_quality_score = chosen.quality_score;
    if let Some(ref emb) = chosen.embedding {
        if !emb.is_empty() {
            updated.best_embedding = emb.clone();
        }
    }
    updated.hit_snapshots = hits;
    Some(updated)
}

pub fn merge_anonymous_clusters_state(
    source: &AnonymousClusterEntity,
    target: &AnonymousClusterEntity,
    ready_hits: i64,
    ready_days: i64,
    max_hits: usize,
) -> (AnonymousClusterEntity, Vec<String>) {
    let target_hits = get_normalized_cluster_hits(target);
    let source_hits = get_normalized_cluster_hits(source);

    let mut merged_by_path: HashMap<String, HitSnapshotItem> = HashMap::new();
    for h in target_hits.into_iter().chain(source_hits.into_iter()) {
        if h.snapshot_path.is_empty() {
            continue;
        }
        match merged_by_path.get_mut(&h.snapshot_path) {
            Some(prev) => {
                if h.quality_score > prev.quality_score {
                    *prev = h;
                }
            }
            None => {
                merged_by_path.insert(h.snapshot_path.clone(), h);
            }
        }
    }

    let mut ordered: Vec<HitSnapshotItem> = merged_by_path.into_values().collect();
    ordered.sort_by(|a, b| b.detected_at.cmp(&a.detected_at));

    let keep_n = max_hits.max(1);
    let kept: Vec<HitSnapshotItem> = ordered.iter().take(keep_n).cloned().collect();
    let mut kept_paths: HashSet<String> = kept.iter().map(|h| h.snapshot_path.clone()).collect();

    let best_from = if target.best_quality_score >= source.best_quality_score {
        target
    } else {
        source
    };
    let best_snap = kept
        .iter()
        .find(|h| h.snapshot_path == best_from.best_snapshot_path)
        .map(|h| h.snapshot_path.clone())
        .or_else(|| kept.first().map(|h| h.snapshot_path.clone()))
        .unwrap_or_else(|| best_from.best_snapshot_path.clone());
    if !best_snap.is_empty() {
        kept_paths.insert(best_snap.clone());
    }

    let removed_paths: Vec<String> = ordered
        .into_iter()
        .skip(keep_n)
        .map(|h| h.snapshot_path)
        .filter(|p| !p.is_empty() && !kept_paths.contains(p))
        .collect();

    let distinct_days_set: HashSet<&str> = kept
        .iter()
        .filter_map(|h| h.detected_at.get(..10))
        .filter(|s| !s.is_empty())
        .collect();
    let next_hit_count = target.hit_count + source.hit_count;
    let next_distinct_days = target
        .distinct_days
        .max(source.distinct_days)
        .max((distinct_days_set.len() as i64).max(1));

    let next_centroid = if !target.centroid.is_empty()
        && source.centroid.len() == target.centroid.len()
    {
        blend_face_embeddings(
            Some(&target.centroid),
            &source.centroid,
            target.best_quality_score,
            source.best_quality_score,
        )
    } else if !target.centroid.is_empty() {
        target.centroid.clone()
    } else {
        source.centroid.clone()
    };

    let next_status = if !best_snap.is_empty()
        && next_hit_count >= ready_hits.max(1)
        && next_distinct_days >= ready_days.max(1)
    {
        "READY".to_string()
    } else {
        "PENDING".to_string()
    };

    let mut first_candidates = [target.first_seen.as_str(), source.first_seen.as_str()];
    first_candidates.sort();
    let first_seen = first_candidates
        .iter()
        .find(|s| !s.is_empty())
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| target.first_seen.clone());

    let mut last_candidates = [target.last_seen.as_str(), source.last_seen.as_str()];
    last_candidates.sort();
    let last_seen = last_candidates
        .iter()
        .rfind(|s| !s.is_empty())
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| target.last_seen.clone());

    let best_embedding = if !best_from.best_embedding.is_empty() {
        best_from.best_embedding.clone()
    } else {
        target.best_embedding.clone()
    };

    let merged = AnonymousClusterEntity {
        id: target.id,
        centroid: next_centroid,
        hit_count: next_hit_count,
        distinct_days: next_distinct_days,
        first_seen,
        last_seen,
        best_snapshot_path: best_snap,
        best_quality_score: target.best_quality_score.max(source.best_quality_score),
        best_embedding,
        hit_snapshots: kept,
        status: next_status,
        named_student_id: target.named_student_id,
        last_camera_id: target.last_camera_id,
    };
    (merged, removed_paths)
}

pub fn recompute_cluster_vectors(
    cluster: &AnonymousClusterEntity,
    expected_dims: usize,
) -> AnonymousClusterEntity {
    let hits = &cluster.hit_snapshots;
    let mut weighted_refs: Vec<(&[f32], f64)> = Vec::new();
    for h in hits {
        if let Some(ref emb) = h.embedding {
            if emb.len() == expected_dims {
                weighted_refs.push((emb.as_slice(), if h.quality_score > 0.0 { h.quality_score } else { 0.75 }));
            }
        }
    }
    if weighted_refs.is_empty() && cluster.best_embedding.len() == expected_dims {
        weighted_refs.push((
            cluster.best_embedding.as_slice(),
            if cluster.best_quality_score > 0.0 { cluster.best_quality_score } else { 0.75 },
        ));
    }
    if weighted_refs.is_empty() && cluster.centroid.len() == expected_dims {
        weighted_refs.push((
            cluster.centroid.as_slice(),
            if cluster.best_quality_score > 0.0 { cluster.best_quality_score } else { 0.75 },
        ));
    }

    let next_centroid = compute_weighted_l2_centroid(&weighted_refs, expected_dims);
    let mut best_snap = cluster.best_snapshot_path.clone();
    let mut best_q = cluster.best_quality_score;
    let mut best_emb = cluster.best_embedding.clone();

    if !hits.is_empty() {
        let mut top = &hits[0];
        for h in hits.iter().skip(1) {
            if h.quality_score > top.quality_score {
                top = h;
            }
        }
        if !top.snapshot_path.is_empty() && top.quality_score >= best_q {
            best_snap = top.snapshot_path.clone();
            best_q = top.quality_score;
            if let Some(ref emb) = top.embedding {
                if emb.len() == expected_dims {
                    best_emb = l2_normalize_vector(emb);
                }
            }
        }
    }

    let final_centroid = if next_centroid.len() == expected_dims {
        next_centroid.clone()
    } else {
        cluster.centroid.clone()
    };
    let final_best_emb = if best_emb.len() == expected_dims {
        l2_normalize_vector(&best_emb)
    } else if next_centroid.len() == expected_dims {
        next_centroid
    } else {
        cluster.best_embedding.clone()
    };

    AnonymousClusterEntity {
        id: cluster.id,
        centroid: final_centroid,
        hit_count: cluster.hit_count,
        distinct_days: cluster.distinct_days,
        first_seen: cluster.first_seen.clone(),
        last_seen: cluster.last_seen.clone(),
        best_snapshot_path: best_snap,
        best_quality_score: best_q,
        best_embedding: final_best_emb,
        hit_snapshots: hits.clone(),
        status: cluster.status.clone(),
        named_student_id: cluster.named_student_id,
        last_camera_id: cluster.last_camera_id,
    }
}

#[derive(Debug, Clone)]
pub struct ReconcileStudentEntry {
    pub id: i64,
    pub status: String,
    pub embedding: Option<Vec<f32>>,
    pub embedding_quality_score: f64,
    pub embedding_updated_at: Option<String>,
    pub foto_ref: Option<String>,
}

pub struct ReconcileClustersResult {
    pub surviving_clusters: Vec<AnonymousClusterEntity>,
    pub merged_out_cluster_ids: Vec<i64>,
    pub updated_students: Vec<ReconcileStudentEntry>,
    pub auto_assigned_cluster_ids: Vec<i64>,
    pub merged_cluster_pairs: usize,
    pub auto_assigned_to_students: usize,
    pub removed_snapshot_paths: Vec<String>,
}

pub fn reconcile_split_clusters(
    clusters: &[AnonymousClusterEntity],
    students: &[ReconcileStudentEntry],
    threshold_clustering: f64,
    threshold_recognition: f64,
    match_margin_min: f64,
    ready_hits: i64,
    ready_days: i64,
    expected_dims: usize,
    auto_assign_strong_student_matches: bool,
    now_str: &str,
) -> ReconcileClustersResult {
    let merge_threshold = (threshold_clustering - 0.05).clamp(0.54, 0.80);
    let student_assign_threshold = (threshold_recognition + 0.04).clamp(0.62, 0.85);
    let margin_min = match_margin_min.max(0.06);

    let mut removed_paths: Vec<String> = Vec::new();
    let mut updated_students = students.to_vec();
    let recomputed: Vec<AnonymousClusterEntity> = clusters
        .iter()
        .map(|c| recompute_cluster_vectors(c, expected_dims))
        .collect();

    let mut active_clusters: Vec<AnonymousClusterEntity> = recomputed
        .iter()
        .filter(|c| c.status == "PENDING" || c.status == "READY")
        .cloned()
        .collect();
    active_clusters.sort_by(|a, b| {
        b.hit_count
            .cmp(&a.hit_count)
            .then_with(|| {
                b.best_quality_score
                    .partial_cmp(&a.best_quality_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    let inactive_clusters: Vec<AnonymousClusterEntity> = recomputed
        .into_iter()
        .filter(|c| c.status != "PENDING" && c.status != "READY")
        .collect();

    let mut merged_out_ids = HashSet::new();
    let mut merged_cluster_pairs = 0usize;

    for i in 0..active_clusters.len() {
        let tid = active_clusters[i].id;
        if merged_out_ids.contains(&tid) {
            continue;
        }
        for j in (i + 1)..active_clusters.len() {
            let sid = active_clusters[j].id;
            if merged_out_ids.contains(&sid) {
                continue;
            }
            let target_vec: &[f32] = if active_clusters[i].centroid.len() == expected_dims {
                &active_clusters[i].centroid
            } else {
                &active_clusters[i].best_embedding
            };
            let source_vec: &[f32] = if active_clusters[j].centroid.len() == expected_dims {
                &active_clusters[j].centroid
            } else {
                &active_clusters[j].best_embedding
            };
            if target_vec.len() != expected_dims || source_vec.len() != expected_dims {
                continue;
            }

            let centroid_sim = cosine_similarity(target_vec, source_vec);
            let best_sim = if active_clusters[i].best_embedding.len() == expected_dims
                && active_clusters[j].best_embedding.len() == expected_dims
            {
                cosine_similarity(
                    &active_clusters[i].best_embedding,
                    &active_clusters[j].best_embedding,
                )
            } else {
                centroid_sim
            };

            if centroid_sim >= merge_threshold || best_sim >= merge_threshold + 0.03 {
                let (merged, dropped) = merge_anonymous_clusters_state(
                    &active_clusters[j],
                    &active_clusters[i],
                    ready_hits,
                    ready_days,
                    CLUSTER_MAX_HITS,
                );
                active_clusters[i] = recompute_cluster_vectors(&merged, expected_dims);
                removed_paths.extend(dropped);
                merged_out_ids.insert(sid);
                merged_cluster_pairs += 1;
            }
        }
    }

    let mut surviving_active: Vec<AnonymousClusterEntity> = active_clusters
        .into_iter()
        .filter(|c| !merged_out_ids.contains(&c.id))
        .collect();

    let mut auto_assigned_cluster_ids = Vec::new();
    if auto_assign_strong_student_matches {
        let entries: Vec<(i64, Vec<f32>)> = updated_students
            .iter()
            .filter_map(|s| {
                if s.status == "LULUS" {
                    return None;
                }
                let emb = s.embedding.as_ref()?;
                if emb.len() == expected_dims {
                    Some((s.id, emb.clone()))
                } else {
                    None
                }
            })
            .collect();

        if !entries.is_empty() {
            let mut still_active = Vec::new();
            for cl in surviving_active {
                let q_vec = if cl.centroid.len() == expected_dims {
                    &cl.centroid
                } else {
                    &cl.best_embedding
                };
                if q_vec.len() != expected_dims || cl.best_quality_score < 0.70 {
                    still_active.push(cl);
                    continue;
                }
                let m = find_best_face_match(&entries, q_vec, student_assign_threshold, margin_min);
                if let Some(best_id) = m.best_id {
                    if m.best_similarity >= student_assign_threshold {
                        if let Some(st) = updated_students.iter_mut().find(|s| s.id == best_id) {
                            let blended = blend_face_embeddings(
                                st.embedding.as_deref(),
                                q_vec,
                                if st.embedding_quality_score > 0.0 {
                                    st.embedding_quality_score
                                } else {
                                    0.85
                                },
                                cl.best_quality_score,
                            );
                            st.embedding = Some(blended);
                            st.embedding_updated_at = Some(now_str.to_string());
                            if !cl.best_snapshot_path.is_empty()
                                && st.foto_ref.as_deref() != Some(cl.best_snapshot_path.as_str())
                            {
                                removed_paths.push(cl.best_snapshot_path.clone());
                            }
                            for hs in &cl.hit_snapshots {
                                if !hs.snapshot_path.is_empty()
                                    && st.foto_ref.as_deref() != Some(hs.snapshot_path.as_str())
                                {
                                    removed_paths.push(hs.snapshot_path.clone());
                                }
                            }
                            auto_assigned_cluster_ids.push(cl.id);
                            continue;
                        }
                    }
                }
                still_active.push(cl);
            }
            surviving_active = still_active;
        }
    }

    let auto_assigned_to_students = auto_assigned_cluster_ids.len();
    surviving_active.extend(inactive_clusters);
    let mut unique_removed = HashSet::new();
    let dedup_removed: Vec<String> = removed_paths
        .into_iter()
        .filter(|p| unique_removed.insert(p.clone()))
        .collect();

    ReconcileClustersResult {
        surviving_clusters: surviving_active,
        merged_out_cluster_ids: merged_out_ids.into_iter().collect(),
        updated_students,
        auto_assigned_cluster_ids,
        merged_cluster_pairs,
        auto_assigned_to_students,
        removed_snapshot_paths: dedup_removed,
    }
}

pub fn read_local_photo_as_data_url(
    data_dir: &Path,
    app_root: &Path,
    rel_or_data: Option<&str>,
) -> Option<String> {
    let raw = rel_or_data?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("data:image/") {
        return Some(raw.to_string());
    }
    let disk_path: PathBuf = if let Some(sub) = raw.strip_prefix("/data/") {
        if sub.contains("..") {
            return None;
        }
        data_dir.join(sub)
    } else if raw.starts_with("/src/") || raw.starts_with("src/") {
        let clean = raw.trim_start_matches('/');
        if clean.contains("..") {
            return None;
        }
        app_root.join(clean)
    } else {
        return None;
    };

    if !disk_path.is_file() {
        return None;
    }
    let bytes = fs::read(&disk_path).ok()?;
    let ext = disk_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("jpg")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    Some(format!("data:{mime};base64,{}", BASE64_STD.encode(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_unit(idx: usize) -> Vec<f32> {
        let mut v = vec![0.0f32; 4];
        v[idx] = 1.0;
        v
    }

    fn mk_cluster(id: i64, vec: Vec<f32>, hits: i64, q: f64) -> AnonymousClusterEntity {
        AnonymousClusterEntity {
            id,
            centroid: vec.clone(),
            hit_count: hits,
            distinct_days: 1,
            first_seen: "2026-11-28 07:00:00".into(),
            last_seen: "2026-11-28 07:05:00".into(),
            best_snapshot_path: format!("/data/snapshots/c{id}_1.jpg"),
            best_quality_score: q,
            best_embedding: vec.clone(),
            hit_snapshots: vec![
                HitSnapshotItem {
                    snapshot_path: format!("/data/snapshots/c{id}_1.jpg"),
                    quality_score: q,
                    similarity: 1.0,
                    camera_id: Some(1),
                    detected_at: "2026-11-28 07:05:00".into(),
                    embedding: Some(vec.clone()),
                    has_embedding: Some(true),
                },
                HitSnapshotItem {
                    snapshot_path: format!("/data/snapshots/c{id}_2.jpg"),
                    quality_score: q - 0.05,
                    similarity: 0.96,
                    camera_id: Some(1),
                    detected_at: "2026-11-28 07:02:00".into(),
                    embedding: Some(vec),
                    has_embedding: Some(true),
                },
            ],
            status: "PENDING".into(),
            named_student_id: None,
            last_camera_id: Some(1),
        }
    }

    #[test]
    fn test_nightly_window_and_remove_promote_hits() {
        assert!(should_run_nightly_reembed(0, 5, "2026-11-29", Some("2026-11-28"), false));
        assert!(!should_run_nightly_reembed(0, 5, "2026-11-29", Some("2026-11-29"), false));
        assert!(!should_run_nightly_reembed(8, 0, "2026-11-29", None, false));

        let c = mk_cluster(1, mk_unit(0), 2, 0.90);
        let promoted = promote_hit_in_cluster_state(&c, Some("/data/snapshots/c1_2.jpg"), None).unwrap();
        assert_eq!(promoted.best_snapshot_path, "/data/snapshots/c1_2.jpg");

        let removed = remove_hit_from_cluster_state(&c, Some("/data/snapshots/c1_1.jpg"), None);
        assert!(removed.found);
        assert!(!removed.deleted_cluster);
        assert!(removed.should_remove_file);
        assert_eq!(removed.updated_cluster.unwrap().best_snapshot_path, "/data/snapshots/c1_2.jpg");
    }

    #[test]
    fn test_reconcile_merges_similar_clusters_and_auto_assigns_student() {
        let mut c1 = mk_cluster(1, vec![0.99, 0.05, 0.0, 0.0], 3, 0.88);
        let c2 = mk_cluster(2, vec![0.98, 0.08, 0.0, 0.0], 2, 0.85);
        let c3 = mk_cluster(3, vec![0.0, 0.0, 1.0, 0.0], 2, 0.89);
        c1.status = "READY".into();

        let students = vec![ReconcileStudentEntry {
            id: 42,
            status: "AKTIF".into(),
            embedding: Some(vec![0.0, 0.0, 0.99, 0.02]),
            embedding_quality_score: 0.91,
            embedding_updated_at: None,
            foto_ref: Some("/data/snapshots/stu42.jpg".into()),
        }];

        let res = reconcile_split_clusters(
            &[c1, c2, c3],
            &students,
            0.70,
            0.70,
            0.08,
            5,
            1,
            4,
            true,
            "2026-11-29 00:01:00",
        );

        assert_eq!(res.merged_cluster_pairs, 1);
        assert_eq!(res.auto_assigned_to_students, 1);
        assert_eq!(res.auto_assigned_cluster_ids, vec![3]);
        assert_eq!(res.surviving_clusters.len(), 1);
        assert_eq!(res.surviving_clusters[0].id, 1);
        assert_eq!(res.surviving_clusters[0].hit_count, 5);
        assert_eq!(res.surviving_clusters[0].status, "READY");
    }

    #[test]
    fn test_reconcile_respects_v4_060_threshold_without_overtight_floor() {
        let mut stu_vec = vec![0.0_f32; 512];
        stu_vec[0] = 1.0;
        let mut cluster_vec = vec![0.0_f32; 512];
        // Cosine ~ 0.66: passes v4 (0.60 + 0.04 = 0.64), would have been blocked by legacy 0.72 floor
        cluster_vec[0] = 0.66;
        cluster_vec[1] = (1.0_f32 - 0.66_f32 * 0.66_f32).sqrt();

        let c = mk_cluster(10, cluster_vec, 4, 0.84);
        let students = vec![ReconcileStudentEntry {
            id: 7,
            status: "AKTIF".into(),
            embedding: Some(stu_vec),
            embedding_quality_score: 0.90,
            embedding_updated_at: None,
            foto_ref: Some("/data/snapshots/stu7.jpg".into()),
        }];

        let res = reconcile_split_clusters(
            &[c],
            &students,
            0.60,
            0.60,
            0.09,
            5,
            2,
            512,
            true,
            "2026-12-01 00:02:00",
        );

        assert_eq!(res.auto_assigned_to_students, 1);
        assert_eq!(res.auto_assigned_cluster_ids, vec![10]);
        assert!(res.surviving_clusters.is_empty());
    }
}
