use std::{
    path::PathBuf,
    sync::{atomic::Ordering, Arc},
    time::Instant,
};

use axum::{
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, post},
    Json, Router,
};
use serde_json::{json, Value};

use crate::{
    attendance::JakartaNowParts,
    clusters::{
        l2_normalize_vector, read_local_photo_as_data_url, should_run_nightly_reembed,
        AnonymousClusterEntity, EXPECTED_ARCFACE_DIMS,
    },
    config::now_wib_datetime_str,
    db::DbOpError,
    routes::{
        auth::{json_error, require_auth},
        face::{call_face_service_get, call_face_service_post, FaceServiceResult},
        master::spawn_face_camera_reload,
        AppState,
    },
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/clusters/{id}", delete(delete_cluster))
        .route("/api/clusters/{id}/assign", post(assign_cluster))
        .route("/api/clusters/{id}/new-student", post(new_student_from_cluster))
        .route("/api/clusters/{id}/visitor", post(visitor_from_cluster))
        .route("/api/clusters/{id}/hits/remove", post(remove_cluster_hit))
        .route("/api/clusters/{id}/hits/remove-batch", post(remove_cluster_hits_batch))
        .route("/api/clusters/{id}/hits/set-primary", post(set_cluster_primary_hit))
        .route("/api/clusters/{id}/hits/split", post(split_cluster_hit))
        .route("/api/clusters/{id}/merge", post(merge_clusters))
        .route("/api/face-reviews/approve-all", post(approve_all_face_reviews))
        .route("/api/face-reviews/{id}/approve", post(approve_face_review))
        .route("/api/face-reviews/{id}/rollback", post(rollback_face_review))
        .route("/api/system/migrate-embeddings", post(migrate_embeddings))
        .route("/api/system/reembed-now", post(reembed_now))
}

fn map_db_err(err: DbOpError) -> Response {
    match err {
        DbOpError::BadRequest(msg) => json_error(StatusCode::BAD_REQUEST, msg),
        DbOpError::NotFound(msg) => json_error(StatusCode::NOT_FOUND, msg),
        DbOpError::Conflict(msg) => json_error(StatusCode::CONFLICT, msg),
        DbOpError::Internal(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Kesalahan database: {e}"),
        ),
    }
}

fn val_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn val_opt_str(v: Option<&Value>) -> Option<String> {
    let s = val_str(v);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn val_i64(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn val_usize(v: Option<&Value>) -> Option<usize> {
    val_i64(v).filter(|&i| i >= 0).map(|i| i as usize)
}

fn app_root_dir() -> PathBuf {
    std::env::var("APP_ROOT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

// =========================================================================
// CLUSTERS & VISITORS
// =========================================================================

async fn assign_cluster(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let Some(student_id) = val_i64(body.get("student_id")).filter(|&sid| sid > 0) else {
        return json_error(
            StatusCode::NOT_FOUND,
            "Cluster atau siswa tidak ditemukan.",
        );
    };

    match state.db.assign_cluster_to_student(
        &state.config.data_dir,
        id,
        student_id,
        &now_wib_datetime_str(),
    ) {
        Ok(student) => {
            spawn_face_camera_reload(&state);
            Json(json!({ "ok": true, "student": student })).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn new_student_from_cluster(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let nis = val_str(body.get("nis"));
    let nisn = val_str(body.get("nisn"));
    let nama = val_str(body.get("nama"));
    let kelas_id = val_i64(body.get("kelas_id")).filter(|&k| k > 0);
    let tanggal_lahir = val_str(body.get("tanggal_lahir"));
    let wa_ortu = val_str(body.get("wa_ortu"));

    if nis.is_empty()
        || nisn.is_empty()
        || nama.is_empty()
        || kelas_id.is_none()
        || tanggal_lahir.is_empty()
    {
        return json_error(StatusCode::BAD_REQUEST, "Semua kolom wajib diisi.");
    }

    match state.db.create_new_student_from_cluster(
        &state.config.data_dir,
        id,
        &nis,
        &nisn,
        &nama,
        kelas_id.unwrap(),
        &tanggal_lahir,
        &wa_ortu,
        &now_wib_datetime_str(),
    ) {
        Ok(student) => {
            spawn_face_camera_reload(&state);
            Json(json!({ "ok": true, "student": student })).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn visitor_from_cluster(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let nama = val_opt_str(body.get("nama")).unwrap_or_else(|| "Tamu Sekolah".to_string());
    let kategori = if val_str(body.get("kategori")) == "STAF" {
        "STAF"
    } else {
        "TAMU"
    };
    let catatan = val_str(body.get("catatan"));

    match state
        .db
        .convert_cluster_to_visitor(&state.config.data_dir, id, &nama, kategori, &catatan)
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn delete_cluster(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    match state
        .db
        .delete_cluster_and_snapshots(&state.config.data_dir, id)
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn remove_cluster_hit(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let snapshot_path = val_opt_str(body.get("snapshot_path"));
    let hit_index = val_usize(body.get("hit_index"));

    match state.db.remove_cluster_hit(
        &state.config.data_dir,
        id,
        snapshot_path.as_deref(),
        hit_index,
    ) {
        Ok((true, _)) => Json(json!({ "ok": true, "deleted_cluster": true })).into_response(),
        Ok((false, Some(cluster))) => {
            Json(json!({ "ok": true, "deleted_cluster": false, "cluster": cluster }))
                .into_response()
        }
        Ok((false, None)) => Json(json!({ "ok": true, "deleted_cluster": false })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn remove_cluster_hits_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let snapshot_paths: Vec<String> = body
        .get("snapshot_paths")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    if snapshot_paths.is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Pilih minimal 1 gambar untuk dihapus.",
        );
    }

    match state
        .db
        .remove_cluster_hits_batch(&state.config.data_dir, id, &snapshot_paths)
    {
        Ok((true, removed_count, _)) => Json(json!({
            "ok": true,
            "deleted_cluster": true,
            "removed_count": removed_count,
        }))
        .into_response(),
        Ok((false, removed_count, cluster)) => Json(json!({
            "ok": true,
            "deleted_cluster": false,
            "removed_count": removed_count,
            "cluster": cluster,
        }))
        .into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn set_cluster_primary_hit(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let snapshot_path = val_opt_str(body.get("snapshot_path"));
    let hit_index = val_usize(body.get("hit_index"));

    match state
        .db
        .set_cluster_primary_hit(id, snapshot_path.as_deref(), hit_index)
    {
        Ok(cluster) => Json(json!({ "ok": true, "cluster": cluster })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn split_cluster_hit(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let snapshot_path = val_opt_str(body.get("snapshot_path"));
    let hit_index = val_usize(body.get("hit_index"));

    match state
        .db
        .split_cluster_hit(id, snapshot_path.as_deref(), hit_index)
    {
        Ok(new_cluster_id) => {
            Json(json!({ "ok": true, "new_cluster_id": new_cluster_id })).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn merge_clusters(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(source_id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    let target_id = val_i64(body.get("target_cluster_id")).unwrap_or(0);
    if source_id <= 0 || target_id <= 0 || source_id == target_id {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Pilih grup tujuan yang berbeda.",
        );
    }

    match state
        .db
        .merge_clusters(&state.config.data_dir, source_id, target_id)
    {
        Ok(()) => Json(json!({ "ok": true, "target_cluster_id": target_id })).into_response(),
        Err(e) => map_db_err(e),
    }
}

// =========================================================================
// FACE UPDATE REVIEWS
// =========================================================================

async fn approve_face_review(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    body: Option<Json<Value>>,
) -> Response {
    let auth_user = match require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let history_override = body
        .as_ref()
        .and_then(|Json(v)| val_i64(v.get("history_id")))
        .filter(|&h| h > 0);

    match state.db.approve_face_review(
        id,
        history_override,
        auth_user.id,
        &now_wib_datetime_str(),
    ) {
        Ok(student_id) => {
            state.broadcast_ws(json!({
                "event": "face_update_approved",
                "student_id": student_id,
            }));
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn rollback_face_review(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    let auth_user = match require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    match state
        .db
        .rollback_face_review(id, auth_user.id, &now_wib_datetime_str())
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn approve_all_face_reviews(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let auth_user = match require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    match state
        .db
        .approve_all_pending_face_reviews(auth_user.id, &now_wib_datetime_str())
    {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal menyetujui review: {e}"),
        ),
    }
}

// =========================================================================
// EMBEDDING MIGRATION & NIGHTLY RE-EMBED RECONCILIATION
// =========================================================================

async fn migrate_embeddings(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }

    let face_health = call_face_service_get(&state, "/health", 2).await;
    let online = face_health
        .as_ref()
        .and_then(|v| v.get("ok").and_then(Value::as_bool))
        .unwrap_or(false);
    if !online {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Engine AI Wajah Rust (MediaPipe + ArcFace 512-D) sedang offline atau masih memuat model ONNX. Pastikan service rust-face-service aktif sebelum menyinkronkan ke 512-D.",
        );
    }

    let Ok((students, clusters)) = state.db.load_migration_candidates(EXPECTED_ARCFACE_DIMS)
    else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal membaca data kandidat migrasi embedding.",
        );
    };

    let app_root = app_root_dir();
    let mut skipped_no_local_photo = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut stu_updates: Vec<(i64, Vec<f32>, f64)> = Vec::new();
    let mut cl_updates: Vec<(i64, Vec<f32>, f64)> = Vec::new();

    for st in students {
        let Some(data_url) =
            read_local_photo_as_data_url(&state.config.data_dir, &app_root, st.foto_ref.as_deref())
        else {
            skipped_no_local_photo += 1;
            continue;
        };
        match call_face_service_post(&state, "/enroll", json!({ "photoDataUrl": data_url }), 8)
            .await
        {
            FaceServiceResult::Ok(data) => {
                let emb: Vec<f32> = data["embedding"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_f64)
                            .map(|f| f as f32)
                            .collect()
                    })
                    .unwrap_or_default();
                let q = data["quality_score"].as_f64().unwrap_or(0.8);
                if emb.len() == EXPECTED_ARCFACE_DIMS {
                    stu_updates.push((st.id, emb, q));
                } else {
                    errors.push(format!(
                        "Siswa #{} ({}): wajah tidak terbaca pada foto_ref",
                        st.id, st.nama
                    ));
                }
            }
            FaceServiceResult::HttpError(_, msg) => {
                errors.push(format!("Siswa #{}: {msg}", st.id));
            }
            FaceServiceResult::Unreachable => {
                errors.push(format!("Siswa #{}: Face AI Service tidak dapat dihubungi", st.id));
            }
        }
    }

    for cl in clusters {
        let Some(data_url) = read_local_photo_as_data_url(
            &state.config.data_dir,
            &app_root,
            Some(&cl.best_snapshot_path),
        ) else {
            skipped_no_local_photo += 1;
            continue;
        };
        match call_face_service_post(&state, "/enroll", json!({ "photoDataUrl": data_url }), 8)
            .await
        {
            FaceServiceResult::Ok(data) => {
                let emb: Vec<f32> = data["embedding"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_f64)
                            .map(|f| f as f32)
                            .collect()
                    })
                    .unwrap_or_default();
                let q = data["quality_score"].as_f64().unwrap_or(0.8);
                if emb.len() == EXPECTED_ARCFACE_DIMS {
                    cl_updates.push((cl.id, emb, q));
                } else {
                    errors.push(format!("Cluster #{}: wajah tidak terbaca pada snapshot", cl.id));
                }
            }
            FaceServiceResult::HttpError(_, msg) => {
                errors.push(format!("Cluster #{}: {msg}", cl.id));
            }
            FaceServiceResult::Unreachable => {
                errors.push(format!("Cluster #{}: Face AI Service tidak dapat dihubungi", cl.id));
            }
        }
    }

    let migrated_students = stu_updates.len();
    let migrated_clusters = cl_updates.len();
    let now_str = now_wib_datetime_str();
    if let Err(e) = state
        .db
        .apply_migrated_embeddings(&stu_updates, &cl_updates, &now_str)
    {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal menyimpan hasil migrasi embedding: {e}"),
        );
    }

    if migrated_students > 0 || migrated_clusters > 0 {
        spawn_face_camera_reload(&state);
    }

    let embedding_dimensions = state
        .db
        .summarize_embedding_dimensions()
        .unwrap_or_else(|_| json!({}));

    Json(json!({
        "ok": true,
        "engine": "MEDIAPIPE_ARCFACE_RUST",
        "expected_dims": EXPECTED_ARCFACE_DIMS,
        "migrated_students": migrated_students,
        "migrated_clusters": migrated_clusters,
        "skipped_no_local_photo": skipped_no_local_photo,
        "errors": errors,
        "embedding_dimensions": embedding_dimensions,
    }))
    .into_response()
}

struct ResetRunningGuard {
    flag: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for ResetRunningGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

pub async fn run_nightly_reembed_and_merge(
    state: &AppState,
    force: bool,
) -> Result<Value, String> {
    if state
        .nightly_reembed_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(json!({ "skipped": true, "reason": "already_running" }));
    }
    let _guard = ResetRunningGuard {
        flag: state.nightly_reembed_running.clone(),
    };

    let jkt = JakartaNowParts::now();
    let (settings, students, clusters) = state
        .db
        .load_nightly_reembed_snapshot()
        .map_err(|e| format!("Gagal memuat data snapshot nightly reembed: {e}"))?;

    if !force {
        if settings["auto_reembed_enabled"].as_bool() == Some(false) {
            return Ok(json!({ "skipped": true, "reason": "disabled" }));
        }
        let mut parts = jkt.time_str.split(':');
        let hour = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(99);
        let minute = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(99);
        let last_date = settings["last_nightly_reembed_date"].as_str();
        if !should_run_nightly_reembed(hour, minute, &jkt.date_str, last_date, false) {
            return Ok(json!({ "skipped": true, "reason": "outside_window_or_done" }));
        }
    }

    let started = Instant::now();
    let face_health = call_face_service_get(state, "/health", 2).await;
    let face_online = face_health
        .as_ref()
        .and_then(|v| v.get("ok").and_then(Value::as_bool))
        .unwrap_or(false);

    let now_str = now_wib_datetime_str();
    let app_root = app_root_dir();
    let mut reembedded_students_map: Vec<(i64, Vec<f32>, f64)> = Vec::new();
    let mut reembedded_clusters_map: Vec<(i64, AnonymousClusterEntity)> = Vec::new();
    let mut reembedded_cluster_photos = 0usize;

    if face_online {
        let min_conf = (settings["threshold_confidence"].as_f64().unwrap_or(0.85) - 0.05).max(0.45);
        for st in &students {
            if st.status == "LULUS" {
                continue;
            }
            if !force && st.embedding.as_ref().is_some_and(|e| e.len() == EXPECTED_ARCFACE_DIMS) {
                continue;
            }
            let Some(data_url) =
                read_local_photo_as_data_url(&state.config.data_dir, &app_root, st.foto_ref.as_deref())
            else {
                continue;
            };
            if let FaceServiceResult::Ok(data) = call_face_service_post(
                state,
                "/embed",
                json!({ "photoDataUrl": data_url, "min_conf": min_conf }),
                8,
            )
            .await
            {
                let emb: Vec<f32> = data["embedding"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_f64)
                            .map(|f| f as f32)
                            .collect()
                    })
                    .unwrap_or_default();
                if emb.len() == EXPECTED_ARCFACE_DIMS {
                    let q = data["quality_score"].as_f64().unwrap_or(st.embedding_quality_score);
                    reembedded_students_map.push((st.id, l2_normalize_vector(&emb), q));
                }
            }
        }

        for cl in &clusters {
            if cl.status != "PENDING" && cl.status != "READY" {
                continue;
            }
            if !force && cl.best_embedding.len() == EXPECTED_ARCFACE_DIMS && cl.centroid.len() == EXPECTED_ARCFACE_DIMS {
                continue;
            }
            let mut next_cl = cl.clone();
            let mut changed = false;
            for h in &mut next_cl.hit_snapshots {
                if !force && (h.has_embedding == Some(true) || h.embedding.as_ref().is_some_and(|e| e.len() == EXPECTED_ARCFACE_DIMS)) {
                    continue;
                }
                let Some(data_url) = read_local_photo_as_data_url(
                    &state.config.data_dir,
                    &app_root,
                    Some(&h.snapshot_path),
                ) else {
                    continue;
                };
                if let FaceServiceResult::Ok(data) = call_face_service_post(
                    state,
                    "/embed",
                    json!({ "photoDataUrl": data_url, "min_conf": 0.5 }),
                    8,
                )
                .await
                {
                    let emb: Vec<f32> = data["embedding"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_f64)
                                .map(|f| f as f32)
                                .collect()
                        })
                        .unwrap_or_default();
                    if emb.len() == EXPECTED_ARCFACE_DIMS {
                        h.embedding = Some(l2_normalize_vector(&emb));
                        h.has_embedding = Some(true);
                        if let Some(q) = data["quality_score"].as_f64() {
                            h.quality_score = q;
                        }
                        reembedded_cluster_photos += 1;
                        changed = true;
                    }
                }
            }
            let need_best_embed = force || next_cl.best_embedding.len() != EXPECTED_ARCFACE_DIMS;
            if let Some(best_url) = if need_best_embed {
                read_local_photo_as_data_url(
                    &state.config.data_dir,
                    &app_root,
                    Some(&next_cl.best_snapshot_path),
                )
            } else {
                None
            } {
                if let FaceServiceResult::Ok(data) = call_face_service_post(
                    state,
                    "/embed",
                    json!({ "photoDataUrl": best_url, "min_conf": 0.5 }),
                    8,
                )
                .await
                {
                    let emb: Vec<f32> = data["embedding"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_f64)
                                .map(|f| f as f32)
                                .collect()
                        })
                        .unwrap_or_default();
                    if emb.len() == EXPECTED_ARCFACE_DIMS {
                        next_cl.best_embedding = l2_normalize_vector(&emb);
                        if let Some(q) = data["quality_score"].as_f64() {
                            next_cl.best_quality_score = next_cl.best_quality_score.max(q);
                        }
                        changed = true;
                    }
                }
            }
            if changed {
                reembedded_clusters_map.push((next_cl.id, next_cl));
            }
        }
    }

    let reembedded_students_count = reembedded_students_map.len();
    let (merged_pairs, auto_assigned) = state
        .db
        .execute_reconcile_and_commit_nightly(
            &state.config.data_dir,
            students,
            clusters,
            &reembedded_students_map,
            &reembedded_clusters_map,
            &jkt.date_str,
            &now_str,
        )
        .map_err(|e| format!("Gagal menyimpan hasil rekonsiliasi malam: {e}"))?;

    if face_online {
        spawn_face_camera_reload(state);
    }
    state.broadcast_ws(json!({
        "event": "clusters_updated",
        "source": "nightly_reembed",
    }));

    let duration_ms = started.elapsed().as_millis() as u64;
    Ok(json!({
        "skipped": false,
        "summary": {
            "date": jkt.date_str,
            "ran_at": now_str,
            "face_service_online": face_online,
            "reembedded_students": reembedded_students_count,
            "reembedded_cluster_photos": reembedded_cluster_photos,
            "merged_cluster_pairs": merged_pairs,
            "auto_assigned_students": auto_assigned,
            "duration_ms": duration_ms,
        }
    }))
}

async fn reembed_now(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    match run_nightly_reembed_and_merge(&state, true).await {
        Ok(res) => {
            let mut out = serde_json::Map::new();
            out.insert("ok".into(), json!(true));
            if let Some(obj) = res.as_object() {
                for (k, v) in obj {
                    out.insert(k.clone(), v.clone());
                }
            }
            Json(Value::Object(out)).into_response()
        }
        Err(msg) => json_error(StatusCode::INTERNAL_SERVER_ERROR, msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{header, Request},
    };
    use http_body_util::BodyExt;
    use tempfile::TempDir;
    use tower::ServiceExt;

    use crate::{config::AppConfig, db::DbPool, routes::build_router};

    fn test_app() -> (TempDir, AppConfig, DbPool, Router) {
        let tmp = TempDir::new().unwrap();
        let cfg = AppConfig::for_tests(tmp.path());
        let db = DbPool::open(&cfg.sqlite_file).unwrap();
        let state = AppState::new(cfg.clone(), db.clone());
        let router = build_router(state);
        (tmp, cfg, db, router)
    }

    async fn read_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, val)
    }

    async fn setup_roles(app: &Router) -> (String, String, String) {
        let (_, b) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/setup/initialize")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "school_name": "SMK Uji Mod5",
                                "admin_name": "Admin Mod5",
                                "admin_email": "admin@mod5.sch.id",
                                "admin_password": "Admin@Mod52026!",
                                "create_bk": true,
                                "bk_name": "Guru BK Mod5",
                                "bk_email": "bk@mod5.sch.id",
                                "bk_password": "Bk@Mod52026!"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let admin_tok = b["token"].as_str().unwrap().to_string();

        let (_, bk_login) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "email": "bk@mod5.sch.id", "password": "Bk@Mod52026!" })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let bk_tok = bk_login["token"].as_str().unwrap().to_string();

        let _ = app
            .clone()
            .oneshot(
                Request::post("/api/users")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "name": "Guru Mod5",
                            "email": "guru@mod5.sch.id",
                            "role": "GURU",
                            "password": "Guru@Mod52026!"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (_, g_login) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "email": "guru@mod5.sch.id", "password": "Guru@Mod52026!" })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let guru_tok = g_login["token"].as_str().unwrap().to_string();

        (admin_tok, bk_tok, guru_tok)
    }

    #[tokio::test]
    async fn test_module5_clusters_hits_merge_split_visitors_reviews_and_reembed() {
        let (_tmp, cfg, db, app) = test_app();
        let (admin_tok, bk_tok, guru_tok) = setup_roles(&app).await;
        let itok = cfg.internal_token.clone();

        // Buat siswa & kamera uji
        let jur = db.create_jurusan("M5CL", "Teknik Cluster Mod5").unwrap();
        let kls = db.create_kelas(jur.id, "XI", "XI M5CL 1", "PAGI").unwrap();
        let stu = db
            .create_student(
                "202655",
                "0055123456",
                "Budi Santoso",
                "Budi",
                kls.id,
                "2008-08-17",
                "AKTIF",
                "6281122334455",
            )
            .unwrap();
        let cam = db
            .create_camera(
                "Cam Mod5",
                1,
                "dummy://cam_mod5",
                "1280x720",
                5,
                true,
                None,
                None,
                None,
                "2026-11-29 07:00:00",
            )
            .unwrap();

        // Kirim 2 hit anonim untuk cluster #1 + 1 hit anonim terpisah untuk cluster #2
        let vec_a = vec![0.95f64, 0.05, 0.0, 0.0];
        let vec_a_close = vec![0.94f64, 0.06, 0.0, 0.0];
        let vec_b = vec![0.0f64, 0.0, 0.99, 0.01];

        let (st, c1_r1) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/internal/face-event")
                        .header("x-internal-token", &itok)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam.id,
                                "confidence": 0.95,
                                "quality_score": 0.86,
                                "embedding": vec_a,
                                "snapshot_rel_path": "/data/snapshots/m5_c1_hit1.jpg"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let c1_id = c1_r1["cluster_id"].as_i64().unwrap();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "UPDATE anonymous_clusters SET last_hit_at = last_hit_at - 10 WHERE id = ?1",
                rusqlite::params![c1_id],
            )
            .unwrap();
        }

        let (st, c1_r2) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/internal/face-event")
                        .header("x-internal-token", &itok)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam.id,
                                "confidence": 0.96,
                                "quality_score": 0.93,
                                "embedding": vec_a_close,
                                "snapshot_rel_path": "/data/snapshots/m5_c1_hit2.jpg"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(c1_r2["cluster_id"], c1_id);

        let (st, c2_r) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/internal/face-event")
                        .header("x-internal-token", &itok)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam.id,
                                "confidence": 0.94,
                                "quality_score": 0.89,
                                "embedding": vec_b,
                                "snapshot_rel_path": "/data/snapshots/m5_c2_hit1.jpg"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let c2_id = c2_r["cluster_id"].as_i64().unwrap();
        assert_ne!(c1_id, c2_id);

        // RBAC: GURU dilarang mengakses endpoint cluster -> 403
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/clusters/{c1_id}/hits/set-primary"))
                        .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "snapshot_path": "/data/snapshots/m5_c1_hit1.jpg" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Set primary hit di cluster 1
        let (st, pri_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/clusters/{c1_id}/hits/set-primary"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "snapshot_path": "/data/snapshots/m5_c1_hit1.jpg" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            pri_res["cluster"]["best_snapshot_path"],
            "/data/snapshots/m5_c1_hit1.jpg"
        );

        // Split hit kedua dari cluster 1 menjadi cluster baru
        let (st, split_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/clusters/{c1_id}/hits/split"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "snapshot_path": "/data/snapshots/m5_c1_hit2.jpg" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let split_cid = split_res["new_cluster_id"].as_i64().unwrap();

        // Merge cluster hasil split kembali ke cluster 1
        let (st, merge_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/clusters/{split_cid}/merge"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "target_cluster_id": c1_id }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(merge_res["target_cluster_id"], c1_id);

        // Hapus 1 hit dari cluster 1 -> tersisa 1 hit
        let (st, rem_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/clusters/{c1_id}/hits/remove"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "snapshot_path": "/data/snapshots/m5_c1_hit1.jpg" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(rem_res["deleted_cluster"], false);

        // Assign cluster 1 ke siswa Budi
        let (st, asg_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/clusters/{c1_id}/assign"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "student_id": stu.id }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(asg_res["student"]["id"], stu.id);

        // Jadikan cluster 2 sebagai visitor / tamu
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/clusters/{c2_id}/visitor"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "nama": "Kurir Sekolah", "kategori": "TAMU", "catatan": "Paket Lab" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Uji new-student dari cluster baru + delete cluster
        let (_, c3_r) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/internal/face-event")
                        .header("x-internal-token", &itok)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam.id,
                                "confidence": 0.94,
                                "quality_score": 0.91,
                                "embedding": [0.1, 0.9, 0.1, 0.1],
                                "snapshot_rel_path": "/data/snapshots/m5_c3.jpg"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let c3_id = c3_r["cluster_id"].as_i64().unwrap();

        let (st, ns_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/clusters/{c3_id}/new-student"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "nis": "202677",
                                "nisn": "0077123456",
                                "nama": "Citra Lestari",
                                "kelas_id": kls.id,
                                "tanggal_lahir": "2009-02-02",
                                "wa_ortu": "081234567899"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(ns_res["student"]["nama"], "Citra Lestari");

        // Uji Face Update Review: masukkan history + review, lalu approve & rollback
        {
            let conn = db.conn.lock().unwrap();
            let emb_blob = crate::db::encode_embedding_blob(&[0.5f32, 0.5, 0.5, 0.5]);
            conn.execute(
                "INSERT INTO face_update_history (id, student_id, version, embedding, quality_score, snapshot_path, created_at, approved_by, approved_at, is_canonical)
                 VALUES (901, ?1, 1, ?2, 0.85, '/data/snapshots/h1.jpg', '2026-11-28 07:00:00', 1, '2026-11-28 07:00:00', 1)",
                rusqlite::params![stu.id, emb_blob],
            ).unwrap();
            conn.execute(
                "INSERT INTO face_update_history (id, student_id, version, embedding, quality_score, snapshot_path, created_at, approved_by, approved_at, is_canonical)
                 VALUES (902, ?1, 2, ?2, 0.97, '/data/snapshots/h2.jpg', '2026-11-29 07:00:00', NULL, NULL, 0)",
                rusqlite::params![stu.id, emb_blob],
            ).unwrap();
            conn.execute(
                "INSERT INTO face_update_reviews (id, student_id, month, year, candidate_snapshots_json, current_quality, best_new_quality, status, reviewed_by, reviewed_at)
                 VALUES (801, ?1, 11, 2026, ?2, 0.85, 0.97, 'PENDING', NULL, NULL)",
                rusqlite::params![stu.id, json!([{ "history_id": 902, "snapshot_path": "/data/snapshots/h2.jpg", "quality_score": 0.97 }]).to_string()],
            ).unwrap();
        }

        let (st, app_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/face-reviews/801/approve")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({}).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(app_res["ok"], true);

        let (st, rb_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/face-reviews/801/rollback")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(rb_res["ok"], true);

        let (st, all_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/face-reviews/approve-all")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(all_res["ok"], true);

        // Uji hits/remove-batch + DELETE /api/clusters/{id}
        let (st, c4_h1) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/internal/face-event")
                        .header("x-internal-token", &itok)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "camera_id": cam.id,
                                "confidence": 0.94,
                                "quality_score": 0.85,
                                "embedding": [-0.8, 0.1, 0.1, 0.58],
                                "snapshot_rel_path": "/data/snapshots/m5_c4_h1.jpg"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let c4_id = c4_h1["cluster_id"].as_i64().unwrap();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "UPDATE anonymous_clusters SET last_hit_at = last_hit_at - 10 WHERE id = ?1",
                rusqlite::params![c4_id],
            )
            .unwrap();
        }
        let _ = app
            .clone()
            .oneshot(
                Request::post("/api/internal/face-event")
                    .header("x-internal-token", &itok)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "camera_id": cam.id,
                            "confidence": 0.94,
                            "quality_score": 0.88,
                            "embedding": [-0.81, 0.1, 0.1, 0.57],
                            "snapshot_rel_path": "/data/snapshots/m5_c4_h2.jpg"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        let (st, rb_batch) = read_json(
            app.clone()
                .oneshot(
                    Request::post(format!("/api/clusters/{c4_id}/hits/remove-batch"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "snapshot_paths": ["/data/snapshots/m5_c4_h1.jpg"] })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(rb_batch["removed_count"], 1);
        assert_eq!(rb_batch["deleted_cluster"], false);

        let (st, del_res) = read_json(
            app.clone()
                .oneshot(
                    Request::delete(format!("/api/clusters/{c4_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(del_res["ok"], true);

        // Uji /api/system/migrate-embeddings saat Face AI offline -> 503
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/system/migrate-embeddings")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

        // Uji /api/system/reembed-now (berjalan bersih meski face-service-rs offline -> face_service_online: false)
        let (st, re_res) = read_json(
            app.oneshot(
                Request::post("/api/system/reembed-now")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(re_res["ok"], true);
        assert_eq!(re_res["skipped"], false);
        assert_eq!(re_res["summary"]["face_service_online"], false);
    }
}
