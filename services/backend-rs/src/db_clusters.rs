use std::{collections::HashSet, path::Path};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::{
    attendance::blend_face_embeddings,
    clusters::{
        get_normalized_cluster_hits, l2_normalize_vector, merge_anonymous_clusters_state,
        promote_hit_in_cluster_state, reconcile_split_clusters, remove_hit_from_cluster_state,
        remove_multiple_hits_from_cluster_state, AnonymousClusterEntity, HitSnapshotItem,
        ReconcileStudentEntry, EXPECTED_ARCFACE_DIMS,
    },
    db::{
        decode_embedding_blob, encode_embedding_blob, read_student_by_id_tx, DbOpError, DbPool,
        StudentRecord,
    },
    db_attendance::load_settings_tx,
    face_ai::{trash_snapshot_if_local, CLUSTER_MAX_HITS},
};

#[derive(Debug, Clone)]
pub struct ReembedStudentCandidate {
    pub id: i64,
    pub nama: String,
    pub status: String,
    pub dims: usize,
    pub foto_ref: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ReembedClusterCandidate {
    pub id: i64,
    pub status: String,
    pub dims: usize,
    pub best_snapshot_path: String,
}

fn collect_cluster_snapshots_except(
    cluster: &AnonymousClusterEntity,
    keep_path: Option<&str>,
) -> Vec<String> {
    let mut candidates = HashSet::new();
    if !cluster.best_snapshot_path.is_empty() {
        candidates.insert(cluster.best_snapshot_path.clone());
    }
    for hs in &cluster.hit_snapshots {
        if !hs.snapshot_path.is_empty() {
            candidates.insert(hs.snapshot_path.clone());
        }
    }
    candidates
        .into_iter()
        .filter(|p| keep_path.is_none_or(|kp| kp != p))
        .collect()
}

fn read_cluster_entity_tx(
    conn: &Connection,
    cluster_id: i64,
) -> rusqlite::Result<Option<AnonymousClusterEntity>> {
    conn.query_row(
        "SELECT id, centroid, hit_count, distinct_days, first_seen, last_seen,
                best_snapshot_path, best_quality_score, best_embedding,
                hit_snapshots_json, status, named_student_id, last_camera_id
         FROM anonymous_clusters WHERE id = ?1",
        params![cluster_id],
        row_to_cluster_entity,
    )
    .optional()
}

fn read_all_clusters_tx(conn: &Connection) -> rusqlite::Result<Vec<AnonymousClusterEntity>> {
    let mut stmt = conn.prepare(
        "SELECT id, centroid, hit_count, distinct_days, first_seen, last_seen,
                best_snapshot_path, best_quality_score, best_embedding,
                hit_snapshots_json, status, named_student_id, last_camera_id
         FROM anonymous_clusters ORDER BY id ASC",
    )?;
    let rows = stmt
        .query_map([], row_to_cluster_entity)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn row_to_cluster_entity(r: &rusqlite::Row<'_>) -> rusqlite::Result<AnonymousClusterEntity> {
    let centroid_blob: Option<Vec<u8>> = r.get(1)?;
    let best_blob: Option<Vec<u8>> = r.get(8)?;
    let hits_raw: String = r.get(9)?;
    let hit_snapshots: Vec<HitSnapshotItem> = serde_json::from_str(&hits_raw).unwrap_or_default();
    Ok(AnonymousClusterEntity {
        id: r.get(0)?,
        centroid: centroid_blob
            .and_then(|b| decode_embedding_blob(&b))
            .unwrap_or_default(),
        hit_count: r.get(2)?,
        distinct_days: r.get(3)?,
        first_seen: r.get(4)?,
        last_seen: r.get(5)?,
        best_snapshot_path: r.get(6)?,
        best_quality_score: r.get(7)?,
        best_embedding: best_blob
            .and_then(|b| decode_embedding_blob(&b))
            .unwrap_or_default(),
        hit_snapshots,
        status: r.get(10)?,
        named_student_id: r.get(11)?,
        last_camera_id: r.get(12)?,
    })
}

fn write_cluster_entity_tx(
    conn: &Connection,
    cl: &AnonymousClusterEntity,
) -> rusqlite::Result<()> {
    let centroid_blob = if cl.centroid.is_empty() {
        None
    } else {
        Some(encode_embedding_blob(&cl.centroid))
    };
    let best_blob = if cl.best_embedding.is_empty() {
        None
    } else {
        Some(encode_embedding_blob(&cl.best_embedding))
    };
    let hits_json = cl.serialize_hits_json();
    conn.execute(
        "UPDATE anonymous_clusters
         SET centroid = ?1, hit_count = ?2, distinct_days = ?3, first_seen = ?4, last_seen = ?5,
             best_snapshot_path = ?6, best_quality_score = ?7, best_embedding = ?8,
             hit_snapshots_json = ?9, status = ?10, named_student_id = ?11, last_camera_id = ?12
         WHERE id = ?13",
        params![
            centroid_blob,
            cl.hit_count,
            cl.distinct_days,
            cl.first_seen,
            cl.last_seen,
            cl.best_snapshot_path,
            cl.best_quality_score,
            best_blob,
            hits_json,
            cl.status,
            cl.named_student_id,
            cl.last_camera_id,
            cl.id
        ],
    )?;
    Ok(())
}

impl DbPool {
    // =========================================================================
    // CLUSTERS ANONIM & VISITORS
    // =========================================================================

    pub fn assign_cluster_to_student(
        &self,
        data_dir: &Path,
        cluster_id: i64,
        student_id: i64,
        now_str: &str,
    ) -> Result<StudentRecord, DbOpError> {
        let (updated, trash_paths) = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;

            let Some(cluster) = read_cluster_entity_tx(&tx, cluster_id)? else {
                return Err(DbOpError::NotFound(
                    "Cluster atau siswa tidak ditemukan.".to_string(),
                ));
            };
            let Some(student) = read_student_by_id_tx(&tx, student_id)? else {
                return Err(DbOpError::NotFound(
                    "Cluster atau siswa tidak ditemukan.".to_string(),
                ));
            };

            let incoming_emb = if !cluster.best_embedding.is_empty() {
                cluster.best_embedding.as_slice()
            } else {
                cluster.centroid.as_slice()
            };
            let combined_emb = blend_face_embeddings(
                student.embedding.as_deref(),
                incoming_emb,
                student.embedding_quality_score,
                cluster.best_quality_score,
            );
            let next_q = student
                .embedding_quality_score
                .max(cluster.best_quality_score);
            let next_foto = if student.foto_ref.as_deref().is_none_or(|s| s.is_empty())
                || cluster.best_quality_score >= next_q
            {
                if cluster.best_snapshot_path.is_empty() {
                    student.foto_ref.clone()
                } else {
                    Some(cluster.best_snapshot_path.clone())
                }
            } else {
                student.foto_ref.clone()
            };

            let emb_blob = if combined_emb.is_empty() {
                None
            } else {
                Some(encode_embedding_blob(&combined_emb))
            };
            tx.execute(
                "UPDATE students
                 SET embedding = ?1, embedding_quality_score = ?2, embedding_updated_at = ?3, foto_ref = ?4
                 WHERE id = ?5",
                params![emb_blob, next_q, now_str, next_foto, student.id],
            )?;
            tx.execute(
                "DELETE FROM anonymous_clusters WHERE id = ?1",
                params![cluster_id],
            )?;

            let to_trash = collect_cluster_snapshots_except(&cluster, next_foto.as_deref());
            let refreshed = read_student_by_id_tx(&tx, student.id)?
                .ok_or_else(|| DbOpError::NotFound("Siswa tidak ditemukan.".to_string()))?;
            tx.commit()?;
            (refreshed, to_trash)
        };
        for p in trash_paths {
            trash_snapshot_if_local(data_dir, Some(&p));
        }
        self.remove_cluster_from_index(cluster_id);
        self.bump_version();
        Ok(updated)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_new_student_from_cluster(
        &self,
        data_dir: &Path,
        cluster_id: i64,
        nis: &str,
        nisn: &str,
        nama: &str,
        kelas_id: i64,
        tanggal_lahir: &str,
        wa_ortu: &str,
        now_str: &str,
    ) -> Result<StudentRecord, DbOpError> {
        let (created, trash_paths) = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;

            let Some(cluster) = read_cluster_entity_tx(&tx, cluster_id)? else {
                return Err(DbOpError::NotFound("Cluster tidak ditemukan.".to_string()));
            };
            let dup: i64 = tx.query_row(
                "SELECT COUNT(*) FROM students WHERE nis = ?1 OR nisn = ?2",
                params![nis, nisn],
                |r| r.get(0),
            )?;
            if dup > 0 {
                return Err(DbOpError::Conflict(
                    "NIS atau NISN sudah terdaftar pada siswa lain.".to_string(),
                ));
            }
            let kelas_exists: i64 = tx.query_row(
                "SELECT COUNT(*) FROM kelas WHERE id = ?1",
                params![kelas_id],
                |r| r.get(0),
            )?;
            if kelas_exists == 0 {
                return Err(DbOpError::BadRequest("Kelas tidak valid.".to_string()));
            }

            let next_id: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM students", [], |r| r.get(0))?;
            let nickname = nama
                .split_whitespace()
                .next()
                .unwrap_or(nama)
                .to_string();
            let emb_src = if !cluster.best_embedding.is_empty() {
                &cluster.best_embedding
            } else {
                &cluster.centroid
            };
            let emb_blob = if emb_src.is_empty() {
                None
            } else {
                Some(encode_embedding_blob(emb_src))
            };
            let foto_ref = if cluster.best_snapshot_path.is_empty() {
                None
            } else {
                Some(cluster.best_snapshot_path.clone())
            };
            let created_at = Utc::now().to_rfc3339();

            tx.execute(
                "INSERT INTO students (
                    id, nis, nisn, nama, nickname, kelas_id, tanggal_lahir, status,
                    embedding, embedding_quality_score, embedding_updated_at, foto_ref, wa_ortu, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'AKTIF', ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    next_id,
                    nis,
                    nisn,
                    nama,
                    nickname,
                    kelas_id,
                    tanggal_lahir,
                    emb_blob,
                    cluster.best_quality_score,
                    now_str,
                    foto_ref,
                    wa_ortu,
                    created_at
                ],
            )?;
            tx.execute(
                "DELETE FROM anonymous_clusters WHERE id = ?1",
                params![cluster_id],
            )?;
            let to_trash = collect_cluster_snapshots_except(&cluster, foto_ref.as_deref());

            let refreshed = read_student_by_id_tx(&tx, next_id)?
                .ok_or_else(|| DbOpError::NotFound("Siswa gagal dibuat.".to_string()))?;
            tx.commit()?;
            (refreshed, to_trash)
        };
        for p in trash_paths {
            trash_snapshot_if_local(data_dir, Some(&p));
        }
        self.remove_cluster_from_index(cluster_id);
        self.bump_version();
        Ok(created)
    }

    pub fn convert_cluster_to_visitor(
        &self,
        data_dir: &Path,
        cluster_id: i64,
        nama: &str,
        kategori: &str,
        catatan: &str,
    ) -> Result<(), DbOpError> {
        let trash_paths = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;

            let Some(cluster) = read_cluster_entity_tx(&tx, cluster_id)? else {
                return Err(DbOpError::NotFound("Cluster tidak ditemukan.".to_string()));
            };
            let next_vid: i64 =
                tx.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM visitors", [], |r| r.get(0))?;
            tx.execute(
                "INSERT INTO visitors (id, nama, kategori, snapshot_path, catatan, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    next_vid,
                    nama,
                    kategori,
                    cluster.best_snapshot_path,
                    catatan,
                    Utc::now().to_rfc3339()
                ],
            )?;
            tx.execute(
                "DELETE FROM anonymous_clusters WHERE id = ?1",
                params![cluster_id],
            )?;
            let to_trash = collect_cluster_snapshots_except(
                &cluster,
                Some(cluster.best_snapshot_path.as_str()),
            );
            tx.commit()?;
            to_trash
        };
        for p in trash_paths {
            trash_snapshot_if_local(data_dir, Some(&p));
        }
        self.remove_cluster_from_index(cluster_id);
        self.bump_version();
        Ok(())
    }

    pub fn delete_cluster_and_snapshots(
        &self,
        data_dir: &Path,
        cluster_id: i64,
    ) -> Result<(), DbOpError> {
        let trash_paths = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let Some(cluster) = read_cluster_entity_tx(&tx, cluster_id)? else {
                return Err(DbOpError::NotFound("Cluster tidak ditemukan.".to_string()));
            };
            let to_trash = collect_cluster_snapshots_except(&cluster, None);
            tx.execute(
                "DELETE FROM anonymous_clusters WHERE id = ?1",
                params![cluster_id],
            )?;
            tx.commit()?;
            to_trash
        };
        for p in trash_paths {
            trash_snapshot_if_local(data_dir, Some(&p));
        }
        self.remove_cluster_from_index(cluster_id);
        self.bump_version();
        Ok(())
    }

    pub fn remove_cluster_hit(
        &self,
        data_dir: &Path,
        cluster_id: i64,
        snapshot_path: Option<&str>,
        hit_index: Option<usize>,
    ) -> Result<(bool, Option<Value>), DbOpError> {
        let result = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let Some(cluster) = read_cluster_entity_tx(&tx, cluster_id)? else {
                return Err(DbOpError::NotFound("Cluster tidak ditemukan.".to_string()));
            };

            let outcome = remove_hit_from_cluster_state(&cluster, snapshot_path, hit_index);
            if !outcome.found {
                return Err(DbOpError::NotFound(
                    "Foto hit tidak ditemukan di cluster ini.".to_string(),
                ));
            }
            let trash_path = if outcome.should_remove_file {
                outcome.removed_hit.as_ref().map(|h| h.snapshot_path.clone())
            } else {
                None
            };

            let out = if outcome.deleted_cluster || outcome.updated_cluster.is_none() {
                tx.execute(
                    "DELETE FROM anonymous_clusters WHERE id = ?1",
                    params![cluster_id],
                )?;
                (true, None, None, trash_path)
            } else {
                let updated = outcome.updated_cluster.unwrap();
                write_cluster_entity_tx(&tx, &updated)?;
                let json_out = updated.to_client_json();
                (false, Some(json_out), Some(updated.centroid), trash_path)
            };
            tx.commit()?;
            out
        };
        if let Some(ref tp) = result.3 {
            trash_snapshot_if_local(data_dir, Some(tp));
        }
        if result.0 {
            self.remove_cluster_from_index(cluster_id);
        } else if let Some(ref centroid) = result.2 {
            self.upsert_cluster_in_index(cluster_id, centroid);
        }
        self.bump_version();
        Ok((result.0, result.1))
    }

    pub fn remove_cluster_hits_batch(
        &self,
        data_dir: &Path,
        cluster_id: i64,
        snapshot_paths: &[String],
    ) -> Result<(bool, usize, Option<Value>), DbOpError> {
        let result = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let Some(cluster) = read_cluster_entity_tx(&tx, cluster_id)? else {
                return Err(DbOpError::NotFound("Cluster tidak ditemukan.".to_string()));
            };

            let outcome = remove_multiple_hits_from_cluster_state(&cluster, snapshot_paths);
            if outcome.removed_count == 0 {
                return Err(DbOpError::NotFound(
                    "Gambar yang dipilih tidak ditemukan pada cluster ini.".to_string(),
                ));
            }
            let trash_paths = outcome.removed_file_paths.clone();

            let out = if outcome.deleted_cluster || outcome.updated_cluster.is_none() {
                tx.execute(
                    "DELETE FROM anonymous_clusters WHERE id = ?1",
                    params![cluster_id],
                )?;
                (true, outcome.removed_count, None, None, trash_paths)
            } else {
                let updated = outcome.updated_cluster.unwrap();
                write_cluster_entity_tx(&tx, &updated)?;
                let json_out = updated.to_client_json();
                (
                    false,
                    outcome.removed_count,
                    Some(json_out),
                    Some(updated.centroid),
                    trash_paths,
                )
            };
            tx.commit()?;
            out
        };
        for fp in &result.4 {
            trash_snapshot_if_local(data_dir, Some(fp));
        }
        if result.0 {
            self.remove_cluster_from_index(cluster_id);
        } else if let Some(ref centroid) = result.3 {
            self.upsert_cluster_in_index(cluster_id, centroid);
        }
        self.bump_version();
        Ok((result.0, result.1, result.2))
    }

    pub fn set_cluster_primary_hit(
        &self,
        cluster_id: i64,
        snapshot_path: Option<&str>,
        hit_index: Option<usize>,
    ) -> Result<Value, DbOpError> {
        let (out, centroid) = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let Some(cluster) = read_cluster_entity_tx(&tx, cluster_id)? else {
                return Err(DbOpError::NotFound("Cluster tidak ditemukan.".to_string()));
            };
            let Some(updated) = promote_hit_in_cluster_state(&cluster, snapshot_path, hit_index)
            else {
                return Err(DbOpError::NotFound(
                    "Foto hit tidak ditemukan di cluster ini.".to_string(),
                ));
            };
            write_cluster_entity_tx(&tx, &updated)?;
            tx.commit()?;
            (updated.to_client_json(), updated.centroid)
        };
        self.upsert_cluster_in_index(cluster_id, &centroid);
        self.bump_version();
        Ok(out)
    }

    pub fn split_cluster_hit(
        &self,
        cluster_id: i64,
        snapshot_path: Option<&str>,
        hit_index: Option<usize>,
    ) -> Result<i64, DbOpError> {
        let (new_id, src_centroid, new_centroid) = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let Some(cluster) = read_cluster_entity_tx(&tx, cluster_id)? else {
                return Err(DbOpError::NotFound("Cluster tidak ditemukan.".to_string()));
            };
            let hits = get_normalized_cluster_hits(&cluster);
            if hits.len() <= 1 {
                return Err(DbOpError::BadRequest(
                    "Cluster hanya memiliki 1 foto. Gunakan hapus jika ingin membuangnya."
                        .to_string(),
                ));
            }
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
            let Some(t_idx) = target_idx else {
                return Err(DbOpError::NotFound(
                    "Foto hit tidak ditemukan di cluster ini.".to_string(),
                ));
            };
            let target_hit = hits[t_idx].clone();
            let Some(hit_emb) = target_hit.embedding.clone().filter(|e| !e.is_empty()) else {
                return Err(DbOpError::BadRequest(
                    "Foto lama ini belum menyimpan vektor embedding terpisah. Gunakan tombol \"Buang dari Grup\" untuk menghapusnya."
                        .to_string(),
                ));
            };

            let removed = remove_hit_from_cluster_state(
                &cluster,
                Some(&target_hit.snapshot_path),
                Some(t_idx),
            );
            let Some(updated_src) = removed.updated_cluster.filter(|_| !removed.deleted_cluster)
            else {
                return Err(DbOpError::BadRequest(
                    "Gagal memisahkan foto dari grup.".to_string(),
                ));
            };
            write_cluster_entity_tx(&tx, &updated_src)?;

            let new_cluster_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) + 1 FROM anonymous_clusters",
                [],
                |r| r.get(0),
            )?;
            let det_at = if target_hit.detected_at.is_empty() {
                cluster.last_seen.clone()
            } else {
                target_hit.detected_at.clone()
            };
            let q = if target_hit.quality_score > 0.0 {
                target_hit.quality_score
            } else {
                0.75
            };
            let cam_id = target_hit.camera_id.or(cluster.last_camera_id);
            let new_cluster = AnonymousClusterEntity {
                id: new_cluster_id,
                centroid: hit_emb.clone(),
                hit_count: 1,
                distinct_days: 1,
                first_seen: det_at.clone(),
                last_seen: det_at.clone(),
                best_snapshot_path: target_hit.snapshot_path.clone(),
                best_quality_score: q,
                best_embedding: hit_emb.clone(),
                hit_snapshots: vec![HitSnapshotItem {
                    snapshot_path: target_hit.snapshot_path,
                    quality_score: q,
                    similarity: 1.0,
                    camera_id: cam_id,
                    detected_at: det_at,
                    embedding: Some(hit_emb),
                    has_embedding: Some(true),
                }],
                status: "PENDING".to_string(),
                named_student_id: None,
                last_camera_id: cam_id,
            };
            let emb_blob = encode_embedding_blob(&new_cluster.centroid);
            let hits_json = new_cluster.serialize_hits_json();
            tx.execute(
                "INSERT INTO anonymous_clusters (
                    id, centroid, hit_count, distinct_days, first_seen, last_seen,
                    best_snapshot_path, best_quality_score, best_embedding,
                    hit_snapshots_json, status, named_student_id, last_camera_id
                 ) VALUES (?1, ?2, 1, 1, ?3, ?4, ?5, ?6, ?7, ?8, 'PENDING', NULL, ?9)",
                params![
                    new_cluster.id,
                    emb_blob,
                    new_cluster.first_seen,
                    new_cluster.last_seen,
                    new_cluster.best_snapshot_path,
                    new_cluster.best_quality_score,
                    emb_blob,
                    hits_json,
                    new_cluster.last_camera_id
                ],
            )?;
            tx.commit()?;
            (new_cluster_id, updated_src.centroid, new_cluster.centroid)
        };
        self.upsert_cluster_in_index(cluster_id, &src_centroid);
        self.upsert_cluster_in_index(new_id, &new_centroid);
        self.bump_version();
        Ok(new_id)
    }

    pub fn merge_clusters(
        &self,
        data_dir: &Path,
        source_id: i64,
        target_id: i64,
    ) -> Result<(), DbOpError> {
        let (merged_centroid, trash_paths) = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let Some(source) = read_cluster_entity_tx(&tx, source_id)? else {
                return Err(DbOpError::NotFound(
                    "Cluster sumber atau tujuan tidak ditemukan.".to_string(),
                ));
            };
            let Some(target) = read_cluster_entity_tx(&tx, target_id)? else {
                return Err(DbOpError::NotFound(
                    "Cluster sumber atau tujuan tidak ditemukan.".to_string(),
                ));
            };
            let settings = load_settings_tx(&tx)?;
            let ready_hits = settings["cluster_ready_hits"].as_i64().unwrap_or(5);
            let ready_days = settings["cluster_ready_days"].as_i64().unwrap_or(2);

            let (merged, removed_paths) = merge_anonymous_clusters_state(
                &source,
                &target,
                ready_hits,
                ready_days,
                CLUSTER_MAX_HITS,
            );
            write_cluster_entity_tx(&tx, &merged)?;
            tx.execute(
                "DELETE FROM anonymous_clusters WHERE id = ?1",
                params![source_id],
            )?;
            tx.commit()?;
            (merged.centroid, removed_paths)
        };
        for fp in trash_paths {
            trash_snapshot_if_local(data_dir, Some(&fp));
        }
        self.upsert_cluster_in_index(target_id, &merged_centroid);
        self.remove_cluster_from_index(source_id);
        self.bump_version();
        Ok(())
    }

    // =========================================================================
    // FACE UPDATE REVIEWS
    // =========================================================================

    pub fn approve_face_review(
        &self,
        review_id: i64,
        history_id_override: Option<i64>,
        reviewer_id: i64,
        now_str: &str,
    ) -> Result<i64, DbOpError> {
        let student_id = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let rev: Option<(i64, String)> = tx
                .query_row(
                    "SELECT student_id, candidate_snapshots_json FROM face_update_reviews WHERE id = ?1",
                    params![review_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((student_id, cands_raw)) = rev else {
                return Err(DbOpError::NotFound("Review tidak ditemukan.".to_string()));
            };

            let cands: Vec<Value> = serde_json::from_str(&cands_raw).unwrap_or_default();
            let hid = history_id_override.or_else(|| {
                cands
                    .first()
                    .and_then(|c| c.get("history_id").and_then(Value::as_i64))
            });

            if let Some(target_hid) = hid {
                approve_history_in_tx(&tx, student_id, target_hid, reviewer_id, now_str)?;
            }
            tx.execute(
                "UPDATE face_update_reviews SET status = 'APPROVED', reviewed_by = ?1, reviewed_at = ?2 WHERE id = ?3",
                params![reviewer_id, now_str, review_id],
            )?;
            tx.commit()?;
            student_id
        };
        self.bump_version();
        Ok(student_id)
    }

    pub fn rollback_face_review(
        &self,
        review_id: i64,
        reviewer_id: i64,
        now_str: &str,
    ) -> Result<(), DbOpError> {
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let student_id: Option<i64> = tx
                .query_row(
                    "SELECT student_id FROM face_update_reviews WHERE id = ?1",
                    params![review_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(student_id) = student_id else {
                return Err(DbOpError::NotFound("Review tidak ditemukan.".to_string()));
            };

            let canonical: Option<(Vec<u8>, f64)> = tx
                .query_row(
                    "SELECT embedding, quality_score FROM face_update_history
                     WHERE student_id = ?1 AND is_canonical = 1
                     ORDER BY id DESC LIMIT 1",
                    params![student_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;

            if let Some((emb_blob, q_score)) = canonical {
                tx.execute(
                    "UPDATE students SET embedding = ?1, embedding_quality_score = ?2, embedding_updated_at = ?3 WHERE id = ?4",
                    params![emb_blob, q_score, now_str, student_id],
                )?;
            }
            tx.execute(
                "UPDATE face_update_reviews SET status = 'ROLLED_BACK', reviewed_by = ?1, reviewed_at = ?2 WHERE id = ?3",
                params![reviewer_id, now_str, review_id],
            )?;
            tx.commit()?;
        }
        self.bump_version();
        Ok(())
    }

    pub fn approve_all_pending_face_reviews(
        &self,
        reviewer_id: i64,
        now_str: &str,
    ) -> anyhow::Result<usize> {
        let count = {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            let pending: Vec<(i64, i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, student_id, candidate_snapshots_json
                     FROM face_update_reviews WHERE status = 'PENDING' ORDER BY id ASC",
                )?;
                let collected = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                collected
            };
            let n = pending.len();
            for (rev_id, student_id, cands_raw) in pending {
                let cands: Vec<Value> = serde_json::from_str(&cands_raw).unwrap_or_default();
                if let Some(hid) = cands
                    .first()
                    .and_then(|c| c.get("history_id").and_then(Value::as_i64))
                {
                    approve_history_in_tx(&tx, student_id, hid, reviewer_id, now_str)?;
                }
                tx.execute(
                    "UPDATE face_update_reviews SET status = 'APPROVED', reviewed_by = ?1, reviewed_at = ?2 WHERE id = ?3",
                    params![reviewer_id, now_str, rev_id],
                )?;
            }
            tx.commit()?;
            n
        };
        if count > 0 {
            self.bump_version();
        }
        Ok(count)
    }

    // =========================================================================
    // EMBEDDING MIGRATION & NIGHTLY RE-EMBED RECONCILIATION
    // =========================================================================

    pub fn load_migration_candidates(
        &self,
        expected_dims: usize,
    ) -> anyhow::Result<(Vec<ReembedStudentCandidate>, Vec<ReembedClusterCandidate>)> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let students: Vec<ReembedStudentCandidate> = {
            let mut stmt = conn.prepare(
                "SELECT id, nama, status, embedding, foto_ref FROM students
                 WHERE status != 'LULUS' ORDER BY id ASC",
            )?;
            let collected = stmt
                .query_map([], |r| {
                    let blob: Option<Vec<u8>> = r.get(3)?;
                    let dims = blob.as_ref().map(|b| b.len() / 4).unwrap_or(0);
                    Ok(ReembedStudentCandidate {
                        id: r.get(0)?,
                        nama: r.get(1)?,
                        status: r.get(2)?,
                        dims,
                        foto_ref: r.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
                .into_iter()
                .filter(|s| s.dims != expected_dims)
                .collect()
        };

        let clusters: Vec<ReembedClusterCandidate> = {
            let mut stmt = conn.prepare(
                "SELECT id, status, centroid, best_snapshot_path FROM anonymous_clusters
                 WHERE status IN ('PENDING', 'READY') ORDER BY id ASC",
            )?;
            let collected = stmt
                .query_map([], |r| {
                    let blob: Option<Vec<u8>> = r.get(2)?;
                    let dims = blob.as_ref().map(|b| b.len() / 4).unwrap_or(0);
                    Ok(ReembedClusterCandidate {
                        id: r.get(0)?,
                        status: r.get(1)?,
                        dims,
                        best_snapshot_path: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
                .into_iter()
                .filter(|c| c.dims != expected_dims)
                .collect()
        };

        Ok((students, clusters))
    }

    pub fn apply_migrated_embeddings(
        &self,
        student_updates: &[(i64, Vec<f32>, f64)],
        cluster_updates: &[(i64, Vec<f32>, f64)],
        now_str: &str,
    ) -> anyhow::Result<()> {
        if student_updates.is_empty() && cluster_updates.is_empty() {
            return Ok(());
        }
        {
            let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let tx = conn.transaction()?;
            for (sid, emb, q) in student_updates {
                let prev_q: f64 = tx
                    .query_row(
                        "SELECT embedding_quality_score FROM students WHERE id = ?1",
                        params![sid],
                        |r| r.get(0),
                    )
                    .unwrap_or(0.0);
                let next_q = prev_q.max(*q);
                let blob = encode_embedding_blob(emb);
                tx.execute(
                    "UPDATE students SET embedding = ?1, embedding_quality_score = ?2, embedding_updated_at = ?3 WHERE id = ?4",
                    params![blob, next_q, now_str, sid],
                )?;
            }
            for (cid, emb, q) in cluster_updates {
                let prev_q: f64 = tx
                    .query_row(
                        "SELECT best_quality_score FROM anonymous_clusters WHERE id = ?1",
                        params![cid],
                        |r| r.get(0),
                    )
                    .unwrap_or(0.0);
                let next_q = prev_q.max(*q);
                let blob = encode_embedding_blob(emb);
                tx.execute(
                    "UPDATE anonymous_clusters SET centroid = ?1, best_embedding = ?1, best_quality_score = ?2 WHERE id = ?3",
                    params![blob, next_q, cid],
                )?;
            }
            tx.commit()?;
        }
        for (cid, emb, _) in cluster_updates {
            self.upsert_cluster_in_index(*cid, emb);
        }
        self.bump_version();
        Ok(())
    }

    pub fn load_nightly_reembed_snapshot(
        &self,
    ) -> anyhow::Result<(Value, Vec<ReconcileStudentEntry>, Vec<AnonymousClusterEntity>)> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let settings = load_settings_tx(&conn)?;
        let students: Vec<ReconcileStudentEntry> = {
            let mut stmt = conn.prepare(
                "SELECT id, status, embedding, embedding_quality_score, embedding_updated_at, foto_ref
                 FROM students ORDER BY id ASC",
            )?;
            let collected = stmt
                .query_map([], |r| {
                    let blob: Option<Vec<u8>> = r.get(2)?;
                    Ok(ReconcileStudentEntry {
                        id: r.get(0)?,
                        status: r.get(1)?,
                        embedding: blob.and_then(|b| decode_embedding_blob(&b)),
                        embedding_quality_score: r.get(3)?,
                        embedding_updated_at: r.get(4)?,
                        foto_ref: r.get(5)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
        };
        let clusters = read_all_clusters_tx(&conn)?;
        Ok((settings, students, clusters))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute_reconcile_and_commit_nightly(
        &self,
        data_dir: &Path,
        mut students: Vec<ReconcileStudentEntry>,
        mut clusters: Vec<AnonymousClusterEntity>,
        reembedded_students_map: &[(i64, Vec<f32>, f64)],
        reembedded_clusters_map: &[(i64, AnonymousClusterEntity)],
        date_str: &str,
        now_str: &str,
    ) -> anyhow::Result<(usize, usize)> {
        for (sid, emb, q) in reembedded_students_map {
            if let Some(st) = students.iter_mut().find(|s| s.id == *sid) {
                st.embedding = Some(l2_normalize_vector(emb));
                st.embedding_quality_score = st.embedding_quality_score.max(*q);
                st.embedding_updated_at = Some(now_str.to_string());
            }
        }
        for (cid, updated_cl) in reembedded_clusters_map {
            if let Some(cl) = clusters.iter_mut().find(|c| c.id == *cid) {
                *cl = updated_cl.clone();
            }
        }

        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        let settings = load_settings_tx(&tx)?;
        let thresh_c = settings["threshold_clustering"].as_f64().unwrap_or(0.60);
        let thresh_r = settings["threshold_recognition"].as_f64().unwrap_or(0.60);
        let margin_min = settings["match_margin_min"].as_f64().unwrap_or(0.09);
        let ready_hits = settings["cluster_ready_hits"].as_i64().unwrap_or(5);
        let ready_days = settings["cluster_ready_days"].as_i64().unwrap_or(2);

        let rec = reconcile_split_clusters(
            &clusters,
            &students,
            thresh_c,
            thresh_r,
            margin_min,
            ready_hits,
            ready_days,
            EXPECTED_ARCFACE_DIMS,
            true,
            now_str,
        );

        for st in &rec.updated_students {
            if let Some(ref emb) = st.embedding {
                let blob = encode_embedding_blob(emb);
                tx.execute(
                    "UPDATE students SET embedding = ?1, embedding_quality_score = ?2, embedding_updated_at = COALESCE(?3, embedding_updated_at) WHERE id = ?4",
                    params![blob, st.embedding_quality_score, st.embedding_updated_at, st.id],
                )?;
            }
        }

        for cl in &rec.surviving_clusters {
            write_cluster_entity_tx(&tx, cl)?;
        }
        for del_id in rec
            .merged_out_cluster_ids
            .iter()
            .chain(rec.auto_assigned_cluster_ids.iter())
        {
            tx.execute("DELETE FROM anonymous_clusters WHERE id = ?1", params![del_id])?;
        }

        if rec.merged_cluster_pairs > 0 || rec.auto_assigned_to_students > 0 {
            let nid: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) + 1 FROM notifications",
                [],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO notifications (id, user_id, role_target, type, title, message, is_read, created_at)
                 VALUES (?1, NULL, 'BK', 'NIGHTLY_REEMBED', ?2, ?3, 0, ?4)",
                params![
                    nid,
                    "Rekonsiliasi Wajah Otomatis (00:00 WIB)",
                    format!(
                        "Re-embedding selesai: {} klaster wajah sama digabung, {} klaster ditautkan ke siswa.",
                        rec.merged_cluster_pairs, rec.auto_assigned_to_students
                    ),
                    now_str
                ],
            )?;
        }

        let summary_val = json!({
            "date": date_str,
            "ran_at": now_str,
            "reembedded_students": reembedded_students_map.len(),
            "reembedded_clusters": reembedded_clusters_map.len(),
            "merged_cluster_pairs": rec.merged_cluster_pairs,
            "auto_assigned_students": rec.auto_assigned_to_students,
        });
        let mut next_settings = settings.clone();
        if let Some(obj) = next_settings.as_object_mut() {
            obj.insert("last_nightly_reembed_date".into(), json!(date_str));
            obj.insert("last_nightly_reembed_summary".into(), summary_val);
        }
        tx.execute(
            "INSERT INTO settings (key, value_json) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![serde_json::to_string(&next_settings)?],
        )?;

        tx.commit()?;
        drop(conn);
        for p in &rec.removed_snapshot_paths {
            trash_snapshot_if_local(data_dir, Some(p));
        }
        self.invalidate_cluster_index();
        self.bump_version();
        Ok((rec.merged_cluster_pairs, rec.auto_assigned_to_students))
    }
}

fn approve_history_in_tx(
    conn: &Connection,
    student_id: i64,
    history_id: i64,
    reviewer_id: i64,
    now_str: &str,
) -> rusqlite::Result<()> {
    let hist: Option<(Vec<u8>, f64)> = conn
        .query_row(
            "SELECT embedding, quality_score FROM face_update_history WHERE id = ?1",
            params![history_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    if let Some((emb_blob, q_score)) = hist {
        conn.execute(
            "UPDATE face_update_history SET is_canonical = 0 WHERE student_id = ?1",
            params![student_id],
        )?;
        conn.execute(
            "UPDATE face_update_history SET is_canonical = 1, approved_by = ?1, approved_at = ?2 WHERE id = ?3",
            params![reviewer_id, now_str, history_id],
        )?;
        conn.execute(
            "UPDATE students SET embedding = ?1, embedding_quality_score = ?2, embedding_updated_at = ?3 WHERE id = ?4",
            params![emb_blob, q_score, now_str, student_id],
        )?;
    }
    Ok(())
}
