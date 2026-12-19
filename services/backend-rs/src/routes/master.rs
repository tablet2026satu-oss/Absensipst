use std::{collections::HashMap, time::Duration};

use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    db::DbOpError,
    excel::{build_import_template_xlsx, parse_tabular_import, ParsedTabular},
    routes::{
        auth::{json_error, require_auth},
        AppState,
    },
    security::{hash_password, is_valid_email, validate_setup_password},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/bootstrap", get(get_bootstrap))
        .route("/api/users", post(create_user))
        .route("/api/users/{id}/toggle", post(toggle_user))
        .route("/api/jurusans", post(create_jurusan))
        .route("/api/jurusans/{id}", delete(delete_jurusan))
        .route("/api/kelas", post(create_kelas))
        .route("/api/kelas/{id}", delete(delete_kelas))
        .route("/api/students/autocomplete", get(autocomplete_students))
        .route("/api/students/import-template", get(download_import_template))
        .route("/api/students/import-excel", post(import_students_excel))
        .route("/api/students", post(create_student))
        .route("/api/students/{id}", put(update_student).delete(delete_student))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
}

#[derive(Deserialize)]
struct AutocompleteQuery {
    q: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportExcelReq {
    file_base64: Option<String>,
    update_existing: Option<bool>,
    mark_missing_graduated: Option<bool>,
}

fn map_db_err(err: DbOpError) -> Response {
    match err {
        DbOpError::BadRequest(msg) => json_error(StatusCode::BAD_REQUEST, msg),
        DbOpError::NotFound(msg) => json_error(StatusCode::NOT_FOUND, msg),
        DbOpError::Conflict(msg) => json_error(StatusCode::CONFLICT, msg),
        DbOpError::Internal(e) => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, format!("Kesalahan database: {e}"))
        }
    }
}

fn value_as_trimmed_string(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) => Some(s.trim().to_string()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn value_as_positive_i64(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64().filter(|&x| x > 0),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok().filter(|&x| x > 0),
        _ => None,
    }
}

pub(crate) fn spawn_face_camera_reload(state: &AppState) {
    let url = format!(
        "{}/cameras/reload",
        state.config.face_service_url.trim_end_matches('/')
    );
    let token = state.config.internal_token.clone();
    tokio::spawn(async move {
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
        else {
            return;
        };
        let _ = client
            .post(&url)
            .header("x-internal-token", token)
            .json(&json!({}))
            .send()
            .await;
    });
}

async fn get_bootstrap(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, None) {
        return resp;
    }

    let etag = format!("W/\"db-v{}\"", state.db.get_db_version());
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::trim);

    if if_none_match == Some(etag.as_str()) {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, "no-cache".to_string()),
            ],
        )
            .into_response();
    }

    match state.db.read_bootstrap_json(&state.config.data_dir) {
        Ok(payload) => (
            StatusCode::OK,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, "no-cache".to_string()),
            ],
            Json(payload),
        )
            .into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal membaca bootstrap database: {e}"),
        ),
    }
}

async fn create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }

    let name = value_as_trimmed_string(body.get("name")).unwrap_or_default();
    let email_raw = value_as_trimmed_string(body.get("email")).unwrap_or_default();
    let norm_email = email_raw.to_ascii_lowercase();
    let password = body
        .get("password")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let role_raw = value_as_trimmed_string(body.get("role"))
        .unwrap_or_else(|| "GURU".to_string())
        .to_ascii_uppercase();

    if name.is_empty() || norm_email.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Nama dan email wajib diisi.");
    }
    if !is_valid_email(&norm_email) {
        return json_error(StatusCode::BAD_REQUEST, "Format email user tidak valid.");
    }
    if let Err(reason) = validate_setup_password(&password) {
        return json_error(StatusCode::BAD_REQUEST, reason);
    }

    let clean_role = match role_raw.as_str() {
        "ADMIN" => "ADMIN",
        "BK" => "BK",
        "DISPLAY" => "DISPLAY",
        _ => "GURU",
    };

    let Ok(pwd_hash) = hash_password(&password) else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal memproses password user.",
        );
    };

    match state.db.create_user(&name, &norm_email, clean_role, &pwd_hash) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn toggle_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.toggle_user(id) {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn create_jurusan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }

    let kode: String = value_as_trimmed_string(body.get("kode"))
        .unwrap_or_default()
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let nama = value_as_trimmed_string(body.get("nama")).unwrap_or_default();

    if kode.is_empty() || nama.is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Kode dan Nama Jurusan wajib diisi.",
        );
    }

    match state.db.create_jurusan(&kode, &nama) {
        Ok(jurusan) => Json(json!({ "ok": true, "jurusan": jurusan })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn delete_jurusan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.delete_jurusan(id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn create_kelas(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }

    let Some(jurusan_id) = value_as_positive_i64(body.get("jurusan_id")) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Jurusan dan nama kelas wajib diisi.",
        );
    };
    let nama = value_as_trimmed_string(body.get("nama")).unwrap_or_default();
    if nama.is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Jurusan dan nama kelas wajib diisi.",
        );
    }
    let tingkat = value_as_trimmed_string(body.get("tingkat"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "X".to_string())
        .to_ascii_uppercase();
    let shift_raw = value_as_trimmed_string(body.get("shift"))
        .unwrap_or_else(|| "PAGI".to_string())
        .to_ascii_uppercase();
    let shift = match shift_raw.as_str() {
        "PAGI" | "SIANG" | "NONE" => shift_raw.as_str(),
        _ => "PAGI",
    };

    match state.db.create_kelas(jurusan_id, &tingkat, &nama, shift) {
        Ok(kelas) => Json(json!({ "ok": true, "kelas": kelas })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn delete_kelas(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN"])) {
        return resp;
    }
    match state.db.delete_kelas(id) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn autocomplete_students(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AutocompleteQuery>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, None) {
        return resp;
    }
    let q = query.q.unwrap_or_default().trim().to_lowercase();
    if q.chars().count() < 3 {
        return Json(json!([])).into_response();
    }
    match state.db.autocomplete_students(&q) {
        Ok(list) => Json(list).into_response(),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal mencari siswa: {e}"),
        ),
    }
}

async fn download_import_template(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, None) {
        return resp;
    }
    let Ok((jurusans, kelas)) = state.db.list_jurusans_and_kelas() else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal membaca referensi kelas.",
        );
    };

    let jur_map: HashMap<i64, (String, String)> = jurusans
        .into_iter()
        .map(|j| (j.id, (j.kode, j.nama)))
        .collect();
    let kelas_tuples: Vec<(String, String, i64, String)> = kelas
        .into_iter()
        .map(|k| (k.nama, k.tingkat, k.jurusan_id, k.shift))
        .collect();

    let Ok(bytes) = build_import_template_xlsx(&kelas_tuples, &jur_map) else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal membuat template Excel.",
        );
    };

    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            ),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"template_import_siswa.xlsx\"",
            ),
        ],
        bytes,
    )
        .into_response()
}

async fn import_students_excel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ImportExcelReq>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let Some(file_base64) = body.file_base64.filter(|s| !s.trim().is_empty()) else {
        return json_error(StatusCode::BAD_REQUEST, "File Excel/CSV wajib diunggah.");
    };

    let clean_b64: String = match file_base64.split_once(',') {
        Some((_, after)) => after.chars().filter(|c| !c.is_whitespace()).collect(),
        None => file_base64.chars().filter(|c| !c.is_whitespace()).collect(),
    };

    let Ok(bytes) = BASE64_STD.decode(clean_b64.as_bytes()) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Gagal membaca file Excel/CSV. Pastikan format .xlsx, .xls, atau .csv valid.",
        );
    };

    let rows = match parse_tabular_import(&bytes) {
        Ok(ParsedTabular::Ok(r)) => r,
        Ok(ParsedTabular::EmptyWorkbook) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "Workbook Excel kosong (tidak ada sheet).",
            );
        }
        Err(e) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                format!("Gagal membaca file Excel/CSV: {e}"),
            );
        }
    };

    if rows.is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "File tidak memiliki baris data siswa. Pastikan baris header (NIS/NISN, Nama, Kelas) dan minimal satu baris data terisi.",
        );
    }

    let update_existing = body.update_existing.unwrap_or(false);
    let mark_missing_graduated = body.mark_missing_graduated.unwrap_or(false);

    match state
        .db
        .import_students_batch(&rows, update_existing, mark_missing_graduated)
    {
        Ok(summary) => {
            if summary.has_changes {
                spawn_face_camera_reload(&state);
            }
            Json(json!({
                "ok": summary.ok,
                "total": summary.total,
                "imported": summary.imported,
                "updated": summary.updated,
                "skipped": summary.skipped,
                "promoted": summary.promoted,
                "retained": summary.retained,
                "transferred": summary.transferred,
                "graduated": summary.graduated,
                "createdClasses": summary.created_classes,
                "transitions": summary.transitions,
                "errors": summary.errors,
            }))
            .into_response()
        }
        Err(e) => map_db_err(e),
    }
}

async fn create_student(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let nis = value_as_trimmed_string(body.get("nis")).unwrap_or_default();
    let nisn = value_as_trimmed_string(body.get("nisn")).unwrap_or_default();
    let nama = value_as_trimmed_string(body.get("nama")).unwrap_or_default();
    let kelas_id = value_as_positive_i64(body.get("kelas_id"));
    let tanggal_lahir = value_as_trimmed_string(body.get("tanggal_lahir")).unwrap_or_default();

    if nis.is_empty()
        || nisn.is_empty()
        || nama.is_empty()
        || kelas_id.is_none()
        || tanggal_lahir.is_empty()
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "NIS, NISN, nama, kelas, dan tanggal lahir wajib diisi.",
        );
    }

    let nickname = value_as_trimmed_string(body.get("nickname"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| nama.split(' ').next().unwrap_or(&nama).to_string());
    let status = value_as_trimmed_string(body.get("status"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "AKTIF".to_string());
    let wa_ortu = value_as_trimmed_string(body.get("wa_ortu")).unwrap_or_default();

    match state.db.create_student(
        &nis,
        &nisn,
        &nama,
        &nickname,
        kelas_id.unwrap(),
        &tanggal_lahir,
        &status,
        &wa_ortu,
    ) {
        Ok(student) => Json(json!({ "ok": true, "student": student })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn update_student(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }

    let nama = body
        .get("nama")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let nickname = body
        .get("nickname")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let kelas_id = value_as_positive_i64(body.get("kelas_id"));
    let tanggal_lahir = body
        .get("tanggal_lahir")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let status = body
        .get("status")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let wa_ortu = body
        .get("wa_ortu")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    match state
        .db
        .update_student(id, nama, nickname, kelas_id, tanggal_lahir, status, wa_ortu)
    {
        Ok(student) => Json(json!({ "ok": true, "student": student })).into_response(),
        Err(e) => map_db_err(e),
    }
}

async fn delete_student(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&["ADMIN", "BK"])) {
        return resp;
    }
    match state.db.delete_student(id) {
        Ok(()) => {
            spawn_face_camera_reload(&state);
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => map_db_err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tempfile::TempDir;
    use tower::ServiceExt;

    use crate::{config::AppConfig, db::DbPool, routes::build_router};

    fn test_app() -> (TempDir, Router) {
        let tmp = TempDir::new().unwrap();
        let cfg = AppConfig::for_tests(tmp.path());
        let db = DbPool::open(&cfg.sqlite_file).unwrap();
        let state = AppState::new(cfg, db);
        (tmp, build_router(state))
    }

    async fn read_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, val)
    }

    async fn setup_and_login_admin(app: &Router) -> String {
        let resp = app
            .clone()
            .oneshot(
                Request::post("/api/setup/initialize")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "school_name": "SMK Negeri 1 Uji",
                            "admin_name": "Admin Uji",
                            "admin_email": "admin@uji.sch.id",
                            "admin_password": "Admin@Uji2026!"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let (st, body) = read_json(resp).await;
        assert_eq!(st, StatusCode::OK);
        body["token"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn test_module2_rbac_users_jurusans_kelas_students_bootstrap_and_excel() {
        let (_tmp, app) = test_app();

        // 0. Tanpa login harus 401
        let (st, _) = read_json(
            app.clone()
                .oneshot(Request::get("/api/bootstrap").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        let admin_tok = setup_and_login_admin(&app).await;

        // 1. Buat user BK dan GURU
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/users")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "name": "Guru BK 1",
                                "email": "bk@uji.sch.id",
                                "role": "BK",
                                "password": "Bk@Uji2026!"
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

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/users")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "name": "Wali Kelas",
                                "email": "guru@uji.sch.id",
                                "role": "GURU",
                                "password": "Guru@Uji2026!"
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

        // Duplikat email ditolak (409)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/users")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "name": "Dup",
                                "email": "bk@uji.sch.id",
                                "role": "BK",
                                "password": "Bk@Uji2026!"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);

        // Login BK & GURU
        let (_, bk_login) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "email": "bk@uji.sch.id", "password": "Bk@Uji2026!" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let bk_tok = bk_login["token"].as_str().unwrap().to_string();

        let (_, guru_login) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "email": "guru@uji.sch.id", "password": "Guru@Uji2026!" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        let guru_tok = guru_login["token"].as_str().unwrap().to_string();

        // 2. RBAC: BK tidak boleh buat jurusan (403); GURU tidak boleh buat siswa (403)
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/jurusans")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "kode": "TKR", "nama": "Teknik Kendaraan Ringan" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/students")
                        .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "nis": "9001", "nisn": "00999001", "nama": "Ditolak",
                                "kelas_id": 1, "tanggal_lahir": "2009-01-01"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // 3. Admin buat jurusan TKR & kelas X TKR 1
        let (st, jur_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/jurusans")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "kode": "tkr!", "nama": "Teknik Kendaraan Ringan" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(jur_res["jurusan"]["kode"], "TKR");
        let tkr_id = jur_res["jurusan"]["id"].as_i64().unwrap();

        let (st, kelas_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/kelas")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "jurusan_id": tkr_id, "tingkat": "x", "nama": "X TKR 1", "shift": "PAGI" })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let kelas_tkr_id = kelas_res["kelas"]["id"].as_i64().unwrap();

        // 4. BK membuat, mengubah, dan mencari siswa via autocomplete
        let (st, st_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/students")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "nis": "2401001",
                                "nisn": "0098877001",
                                "nama": "Raka Pratama",
                                "kelas_id": kelas_tkr_id,
                                "tanggal_lahir": "2009-02-14",
                                "wa_ortu": "6281234567890"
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
        let student_id = st_res["student"]["id"].as_i64().unwrap();
        assert_eq!(st_res["student"]["nickname"], "Raka");

        // Hapus kelas / jurusan yg masih punya siswa -> 409 Conflict
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::delete(format!("/api/kelas/{kelas_tkr_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::delete(format!("/api/jurusans/{tkr_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);

        // Update siswa
        let (st, upd_res) = read_json(
            app.clone()
                .oneshot(
                    Request::put(format!("/api/students/{student_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "nickname": "Raka P", "status": "AKTIF" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(upd_res["student"]["nickname"], "Raka P");

        // Autocomplete
        let (st, ac_res) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/students/autocomplete?q=raka")
                        .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(ac_res.as_array().unwrap().len(), 1);
        assert_eq!(ac_res[0]["kelas"], "X TKR 1");

        // 5. Download template XLSX & re-upload lewat import-excel!
        let tpl_resp = app
            .clone()
            .oneshot(
                Request::get("/api/students/import-template")
                    .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(tpl_resp.status(), StatusCode::OK);
        let tpl_bytes = tpl_resp.into_body().collect().await.unwrap().to_bytes();
        let tpl_b64 = format!(
            "data:application/vnd.openxmlformats-officedocument.spreadsheetml.sheet;base64,{}",
            BASE64_STD.encode(&tpl_bytes)
        );

        let (st, imp_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/students/import-excel")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "fileBase64": tpl_b64,
                                "updateExisting": false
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
        assert_eq!(imp_res["imported"], 2);
        assert_eq!(imp_res["skipped"], 0);

        // Import ulang CSV dengan kenaikan kelas untuk 2401001 (X TKR 1 -> XI TKR 1)
        let csv_payload = "NIS,NISN,Nama,Kelas,Tanggal_Lahir,WA_Ortu\n2401001,0098877001,Raka Pratama,XI TKR 1,14/02/2009,081999888777\n";
        let csv_b64 = BASE64_STD.encode(csv_payload.as_bytes());
        let (st, promo_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/students/import-excel")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "fileBase64": csv_b64,
                                "updateExisting": true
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
        assert_eq!(promo_res["updated"], 1);
        assert_eq!(promo_res["promoted"], 1);
        assert_eq!(promo_res["transitions"][0]["transition"], "NAIK_KELAS");

        // Import CSV bergaya Dapodik dengan judul di atas header, NISN saja (tanpa NIS), tanggal lahir kosong & bulan Indonesia
        let dapodik_csv = "DAFTAR PESERTA DIDIK\n\nNIPD;NISN;Nama Peserta Didik;Rombel Saat Ini;Tanggal Lahir;No HP Ortu\n;0097766554;Dewi Lestari;X TKR 2;;081277788899\n24099;;Andi Wijaya;X TKR 2;14 Mei 2009;081355544433\n";
        let dapodik_b64 = BASE64_STD.encode(dapodik_csv.as_bytes());
        let (st, dap_res) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/students/import-excel")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "fileBase64": dapodik_b64,
                                "updateExisting": true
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
        assert_eq!(dap_res["imported"], 2);
        assert_eq!(dap_res["skipped"], 0);

        // 6. Bootstrap + ETag / 304
        let boot_resp = app
            .clone()
            .oneshot(
                Request::get("/api/bootstrap")
                    .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(boot_resp.status(), StatusCode::OK);
        let etag = boot_resp
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let boot_bytes = boot_resp.into_body().collect().await.unwrap().to_bytes();
        let boot_json: Value = serde_json::from_slice(&boot_bytes).unwrap();
        assert_eq!(boot_json["students"].as_array().unwrap().len(), 3);
        assert_eq!(boot_json["users"].as_array().unwrap().len(), 3);
        assert!(boot_json["users"][0].get("password_hash").is_none());

        let not_mod = app
            .clone()
            .oneshot(
                Request::get("/api/bootstrap")
                    .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                    .header(header::IF_NONE_MATCH, etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

        // 7. Toggle user BK -> nonaktif -> /api/auth/me jadi unauthenticated
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::post("/api/users/2/toggle")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, me_bk) = read_json(
            app.clone()
                .oneshot(
                    Request::get("/api/auth/me")
                        .header(header::AUTHORIZATION, format!("Bearer {bk_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(me_bk["authenticated"], false);

        // 8. Hapus siswa lalu hapus kelas
        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::delete(format!("/api/students/{student_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, _) = read_json(
            app.clone()
                .oneshot(
                    Request::delete(format!("/api/kelas/{kelas_tkr_id}"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
}
