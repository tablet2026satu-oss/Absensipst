use std::time::Duration;

use axum::{
    extract::{Path as AxumPath, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    attendance::JakartaNowParts,
    config::now_epoch_ms,
    static_files::{
        get_static_asset_content_type, get_static_cache_control, is_non_spa_resource_path,
        resolve_favicon_path, resolve_safe_dist_file,
    },
    wa::{
        build_wa_queue_csv, clean_phone_digits, format_wa_message,
        select_next_wa_account_round_robin, WaAccountRecord, WaQueuePayload,
    },
};

use super::{
    auth::{json_error, require_auth},
    AppState,
};

const WA_ADMIN_ROLES: [&str; 2] = ["ADMIN", "BK"];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/wa/accounts", post(create_wa_account))
        .route("/api/wa/accounts/{id}/pair", post(pair_wa_account))
        .route("/api/wa/accounts/{id}/qr", get(get_wa_qr))
        .route("/api/wa/accounts/{id}/reconnect", post(reconnect_wa_account))
        .route("/api/wa/accounts/{id}/status", post(update_wa_status))
        .route("/api/wa/accounts/{id}", delete(delete_wa_account))
        .route("/api/wa/accounts/{id}/connect", post(connect_wa_account))
        .route("/api/wa/test", post(send_wa_test))
        .route("/api/wa/templates/{id}", put(update_wa_template))
        .route("/api/wa/queue/{id}/retry", post(retry_wa_queue))
        .route("/api/wa/export", get(export_wa_csv))
}

#[derive(Deserialize)]
struct CreateWaAccountReq {
    phone_number: Option<String>,
    label: Option<String>,
}

#[derive(Deserialize)]
struct UpdateWaStatusReq {
    status: Option<String>,
}

#[derive(Deserialize)]
struct SendWaTestReq {
    phone: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct UpdateWaTemplateReq {
    template_text: Option<String>,
}

#[derive(Debug, Clone)]
struct GatewayResponse {
    status: u16,
    ok: bool,
    data: Value,
    error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct DispatchOutcome {
    pub sent: bool,
    pub simulated: bool,
    pub status_code: Option<u16>,
    pub error: Option<String>,
}

async fn call_wa_gateway(
    state: &AppState,
    method: Method,
    endpoint: &str,
    body: Option<Value>,
    timeout_secs: u64,
) -> GatewayResponse {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
    else {
        return GatewayResponse {
            status: 0,
            ok: false,
            data: json!({}),
            error: Some("Gagal membuat HTTP client WA Sidecar.".to_string()),
        };
    };

    let url = format!(
        "{}{}",
        state.config.wa_gateway_url.trim_end_matches('/'),
        endpoint
    );
    let mut req = client.request(method, &url);
    if !state.config.internal_token.trim().is_empty() {
        req = req.header("x-internal-token", &state.config.internal_token);
    }
    if let Some(payload) = body {
        req = req.json(&payload);
    }

    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let http_ok = resp.status().is_success();
            let text = resp.text().await.unwrap_or_default();
            let parsed: Value = serde_json::from_str(&text)
                .unwrap_or_else(|_| json!({ "ok": false, "error": text }));
            let parsed_ok = parsed.get("ok").and_then(Value::as_bool) != Some(false);
            let err_msg = parsed
                .get("error")
                .and_then(Value::as_str)
                .map(|s| s.to_string())
                .or_else(|| {
                    if !http_ok {
                        Some(format!("WA Sidecar HTTP {status}"))
                    } else {
                        None
                    }
                });
            GatewayResponse {
                status,
                ok: http_ok && parsed_ok,
                data: parsed,
                error: err_msg,
            }
        }
        Err(err) => {
            let msg = if err.is_timeout() {
                "Timeout menghubungi layanan WA Web Sidecar (port 8003).".to_string()
            } else {
                "Layanan WA Web Sidecar (127.0.0.1:8003) belum aktif.".to_string()
            };
            GatewayResponse {
                status: 0,
                ok: false,
                data: json!({ "ok": false, "error": msg }),
                error: Some(msg),
            }
        }
    }
}

async fn ensure_gateway_account(state: &AppState, acc: &WaAccountRecord) -> Option<i64> {
    if let Some(gid) = acc.gateway_account_id {
        let check = call_wa_gateway(state, Method::GET, &format!("/accounts/{gid}"), None, 3).await;
        if check.ok {
            if let Some(found_id) = check
                .data
                .get("account")
                .and_then(|a| a.get("id"))
                .and_then(Value::as_i64)
            {
                return Some(found_id);
            }
        }
        if check.status == 0 {
            return Some(gid);
        }
    }

    let label = if !acc.label.trim().is_empty() {
        acc.label.trim().to_string()
    } else if !acc.phone_number.trim().is_empty() {
        acc.phone_number.trim().to_string()
    } else {
        format!("WA Sekolah #{}", acc.id)
    };

    let created = call_wa_gateway(
        state,
        Method::POST,
        "/accounts",
        Some(json!({
            "id": acc.id,
            "label": label,
            "phone_number": if acc.phone_number.is_empty() { Value::Null } else { Value::String(acc.phone_number.clone()) },
        })),
        5,
    )
    .await;

    if created.ok {
        if let Some(gid) = created.data.get("id").and_then(Value::as_i64) {
            let _ = state.db.update_wa_account_gateway_id(acc.id, Some(gid), None);
            return Some(gid);
        }
    }

    if created.status == 0 {
        // Sidecar belum berjalan; simpan state bersih tanpa error palsu saat create
        return acc.gateway_account_id;
    }

    let err_msg = created
        .error
        .unwrap_or_else(|| "Layanan WA Web Sidecar belum aktif.".to_string());
    let _ = state
        .db
        .update_wa_account_gateway_id(acc.id, acc.gateway_account_id, Some(&err_msg));
    None
}

fn pairing_error_json(msg: impl Into<String>) -> Value {
    json!({
        "ok": false,
        "qrDataUrl": Value::Null,
        "status": "ERROR",
        "error": msg.into(),
        "phoneNumber": Value::Null,
        "updatedAt": now_epoch_ms(),
    })
}

async fn fetch_gateway_qr_state(state: &AppState, db_account_id: i64) -> Value {
    let Some(mut acc) = state.db.get_wa_account(db_account_id).ok().flatten() else {
        return pairing_error_json("Akun tidak ditemukan.");
    };

    let gid = match acc.gateway_account_id {
        Some(id) => id,
        None => match ensure_gateway_account(state, &acc).await {
            Some(id) => id,
            None => {
                return pairing_error_json(
                    acc.last_error
                        .unwrap_or_else(|| "Layanan WA Web Sidecar (127.0.0.1:8003) belum siap.".to_string()),
                );
            }
        },
    };

    let mut res = call_wa_gateway(state, Method::GET, &format!("/accounts/{gid}/qr"), None, 8).await;
    if !res.ok && res.status == 404 {
        acc.gateway_account_id = None;
        let _ = state.db.update_wa_account_gateway_id(db_account_id, None, None);
        if let Some(new_gid) = ensure_gateway_account(state, &acc).await {
            res = call_wa_gateway(
                state,
                Method::GET,
                &format!("/accounts/{new_gid}/qr"),
                None,
                8,
            )
            .await;
        }
    }

    if !res.ok {
        return pairing_error_json(
            res.error
                .unwrap_or_else(|| "Gagal mengambil status QR dari layanan WA Web Sidecar.".to_string()),
        );
    }

    let status = res
        .data
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("NEW")
        .to_string();
    let phone_number = res
        .data
        .get("phone_number")
        .and_then(Value::as_str)
        .map(str::to_string);
    let last_error = res
        .data
        .get("last_error")
        .and_then(Value::as_str)
        .map(str::to_string);
    let qr_data_url = res.data.get("qr_base64").cloned().unwrap_or(Value::Null);
    let updated_at = res
        .data
        .get("updated_at")
        .cloned()
        .unwrap_or_else(|| json!(now_epoch_ms()));

    let is_connected = status == "CONNECTED";
    let is_disconnected = status == "DISCONNECTED";
    if let Ok(Some((transitioned, latest_phone))) = state.db.sync_wa_account_pairing(
        db_account_id,
        is_connected,
        is_disconnected,
        phone_number.as_deref(),
        last_error.as_deref(),
    ) {
        if transitioned {
            state.broadcast_ws(json!({
                "event": "wa_connected",
                "account_id": db_account_id,
                "phone_number": latest_phone,
            }));
        }
    }

    json!({
        "ok": status != "ERROR",
        "qrDataUrl": qr_data_url,
        "status": status,
        "error": last_error,
        "phoneNumber": phone_number,
        "updatedAt": updated_at,
    })
}

async fn create_wa_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateWaAccountReq>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }

    let now_str = JakartaNowParts::now().date_time_str;
    let phone_in = body.phone_number.unwrap_or_default();
    let label_in = body.label.unwrap_or_default();

    let created = match state.db.create_wa_account(&phone_in, &label_in, &now_str) {
        Ok(acc) => acc,
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Gagal menambah akun WA: {e}"),
            );
        }
    };

    if created.provider == "WA_WEB" {
        let _ = ensure_gateway_account(&state, &created).await;
    }

    let latest = state
        .db
        .get_wa_account(created.id)
        .ok()
        .flatten()
        .unwrap_or(created);
    Json(json!({ "ok": true, "account": latest })).into_response()
}

async fn pair_wa_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }
    let Some(acc) = state.db.get_wa_account(id).ok().flatten() else {
        return Json(pairing_error_json("Akun tidak ditemukan.")).into_response();
    };
    let Some(gid) = ensure_gateway_account(&state, &acc).await else {
        return Json(pairing_error_json(
            acc.last_error
                .unwrap_or_else(|| "Layanan WA Web Sidecar (127.0.0.1:8003) belum aktif.".to_string()),
        ))
        .into_response();
    };

    let _ = call_wa_gateway(&state, Method::POST, &format!("/accounts/{gid}/pair"), None, 10).await;
    let qr_state = fetch_gateway_qr_state(&state, id).await;
    if qr_state.get("status").and_then(Value::as_str) == Some("DISCONNECTED") {
        let _ = call_wa_gateway(
            &state,
            Method::POST,
            &format!("/accounts/{gid}/reconnect"),
            None,
            10,
        )
        .await;
        return Json(fetch_gateway_qr_state(&state, id).await).into_response();
    }
    Json(qr_state).into_response()
}

async fn get_wa_qr(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }
    Json(fetch_gateway_qr_state(&state, id).await).into_response()
}

async fn reconnect_wa_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }
    let Some(acc) = state.db.get_wa_account(id).ok().flatten() else {
        return Json(pairing_error_json("Akun tidak ditemukan.")).into_response();
    };
    let Some(gid) = ensure_gateway_account(&state, &acc).await else {
        return Json(pairing_error_json(
            "Layanan WA Web Sidecar (127.0.0.1:8003) belum terhubung.",
        ))
        .into_response();
    };
    let _ = call_wa_gateway(
        &state,
        Method::POST,
        &format!("/accounts/{gid}/reconnect"),
        None,
        10,
    )
    .await;
    Json(fetch_gateway_qr_state(&state, id).await).into_response()
}

async fn update_wa_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<UpdateWaStatusReq>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }

    let next_status = body
        .status
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    if !matches!(
        next_status.as_str(),
        "ACTIVE" | "WARMUP" | "PAUSED" | "BANNED"
    ) {
        return json_error(StatusCode::BAD_REQUEST, "Status akun tidak valid.");
    }

    let updated = match state.db.update_wa_account_status(id, &next_status) {
        Ok(Some(acc)) => acc,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "Akun tidak ditemukan."),
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Gagal mengubah status akun WA: {e}"),
            );
        }
    };

    if let Some(gid) = updated.gateway_account_id {
        let action = if next_status == "PAUSED" || next_status == "BANNED" {
            "pause"
        } else {
            "resume"
        };
        let _ = call_wa_gateway(
            &state,
            Method::POST,
            &format!("/accounts/{gid}/{action}"),
            None,
            4,
        )
        .await;
    }

    Json(json!({ "ok": true, "account": updated })).into_response()
}

async fn delete_wa_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }

    let removed = match state.db.delete_wa_account(id) {
        Ok(Some(acc)) => acc,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "Akun tidak ditemukan."),
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Gagal menghapus akun WA: {e}"),
            );
        }
    };

    if let Some(gid) = removed.gateway_account_id {
        let _ = call_wa_gateway(&state, Method::DELETE, &format!("/accounts/{gid}"), None, 4).await;
    }

    Json(json!({ "ok": true, "deleted_id": id })).into_response()
}

async fn connect_wa_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }

    match state.db.mark_wa_account_connected(id) {
        Ok(Some(acc)) => Json(json!({ "ok": true, "account": acc })).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "Akun tidak ditemukan."),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal menandai akun tersambung: {e}"),
        ),
    }
}

pub(crate) async fn dispatch_wa_message(
    state: &AppState,
    account: Option<&WaAccountRecord>,
    provider_raw: &str,
    api_key: &str,
    phone_number_id: &str,
    phone: &str,
    text: &str,
    is_production_mode: bool,
) -> DispatchOutcome {
    let clean_phone = clean_phone_digits(phone);
    if clean_phone.is_empty() {
        return DispatchOutcome {
            sent: false,
            simulated: false,
            status_code: Some(422),
            error: Some("Nomor tujuan tidak valid".to_string()),
        };
    }

    let provider = crate::wa::normalize_wa_provider(provider_raw);

    if provider == "META_CLOUD" && !api_key.trim().is_empty() && !phone_number_id.trim().is_empty() {
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
        else {
            return DispatchOutcome {
                sent: false,
                simulated: false,
                status_code: Some(500),
                error: Some("Gagal membuat HTTP client Meta API".to_string()),
            };
        };
        let url = format!("https://graph.facebook.com/v20.0/{phone_number_id}/messages");
        let res = client
            .post(&url)
            .bearer_auth(api_key)
            .json(&json!({
                "messaging_product": "whatsapp",
                "to": clean_phone,
                "type": "text",
                "text": { "body": text },
            }))
            .send()
            .await;
        return match res {
            Ok(r) if r.status().is_success() => DispatchOutcome {
                sent: true,
                simulated: false,
                status_code: Some(r.status().as_u16()),
                error: None,
            },
            Ok(r) => {
                let code = r.status().as_u16();
                DispatchOutcome {
                    sent: false,
                    simulated: false,
                    status_code: Some(code),
                    error: Some(format!("Meta API HTTP {code}")),
                }
            }
            Err(e) => DispatchOutcome {
                sent: false,
                simulated: false,
                status_code: Some(502),
                error: Some(format!("Meta API error: {e}")),
            },
        };
    }

    if provider == "FONNTE" && !api_key.trim().is_empty() {
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
        else {
            return DispatchOutcome {
                sent: false,
                simulated: false,
                status_code: Some(500),
                error: Some("Gagal membuat HTTP client Fonnte".to_string()),
            };
        };
        let res = client
            .post("https://api.fonnte.com/send")
            .header("Authorization", api_key)
            .json(&json!({ "target": clean_phone, "message": text }))
            .send()
            .await;
        return match res {
            Ok(r) if r.status().is_success() => DispatchOutcome {
                sent: true,
                simulated: false,
                status_code: Some(r.status().as_u16()),
                error: None,
            },
            Ok(r) => {
                let code = r.status().as_u16();
                DispatchOutcome {
                    sent: false,
                    simulated: false,
                    status_code: Some(code),
                    error: Some(format!("Fonnte HTTP {code}")),
                }
            }
            Err(e) => DispatchOutcome {
                sent: false,
                simulated: false,
                status_code: Some(502),
                error: Some(format!("Fonnte error: {e}")),
            },
        };
    }

    if provider == "WABLAS" && !api_key.trim().is_empty() {
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
        else {
            return DispatchOutcome {
                sent: false,
                simulated: false,
                status_code: Some(500),
                error: Some("Gagal membuat HTTP client WABLAS".to_string()),
            };
        };
        let res = client
            .post("https://pati.wablas.com/api/send-message")
            .header("Authorization", api_key)
            .json(&json!({ "phone": clean_phone, "message": text }))
            .send()
            .await;
        return match res {
            Ok(r) if r.status().is_success() => DispatchOutcome {
                sent: true,
                simulated: false,
                status_code: Some(r.status().as_u16()),
                error: None,
            },
            Ok(r) => {
                let code = r.status().as_u16();
                DispatchOutcome {
                    sent: false,
                    simulated: false,
                    status_code: Some(code),
                    error: Some(format!("WABLAS HTTP {code}")),
                }
            }
            Err(e) => DispatchOutcome {
                sent: false,
                simulated: false,
                status_code: Some(502),
                error: Some(format!("WABLAS error: {e}")),
            },
        };
    }

    if provider == "WA_WEB" {
        if let Some(acc) = account.filter(|a| a.qr_connected) {
            let gid = match acc.gateway_account_id {
                Some(id) => Some(id),
                None => ensure_gateway_account(state, acc).await,
            };
            if let Some(target_gid) = gid {
                let send_res = call_wa_gateway(
                    state,
                    Method::POST,
                    "/send",
                    Some(json!({
                        "account_id": target_gid,
                        "to": clean_phone,
                        "message": text,
                    })),
                    45,
                )
                .await;
                if send_res.ok {
                    return DispatchOutcome {
                        sent: true,
                        simulated: false,
                        status_code: Some(send_res.status),
                        error: None,
                    };
                }
                if send_res.status > 0 {
                    return DispatchOutcome {
                        sent: false,
                        simulated: false,
                        status_code: Some(send_res.status),
                        error: Some(
                            send_res
                                .error
                                .unwrap_or_else(|| format!("WA Gateway HTTP {}", send_res.status)),
                        ),
                    };
                }
            }
            if is_production_mode {
                return DispatchOutcome {
                    sent: false,
                    simulated: false,
                    status_code: Some(503),
                    error: Some("Layanan WA Web Sidecar tidak merespons.".to_string()),
                };
            }
        }
    }

    if is_production_mode {
        return DispatchOutcome {
            sent: false,
            simulated: false,
            status_code: None,
            error: Some(
                "Gateway WA belum tersambung (scan QR WhatsApp Web atau isi API key di menu WhatsApp Gateway)."
                    .to_string(),
            ),
        };
    }

    DispatchOutcome {
        sent: true,
        simulated: true,
        status_code: None,
        error: None,
    }
}

async fn run_round_robin_dispatch(
    state: &AppState,
    phone: &str,
    text: &str,
) -> (Option<WaAccountRecord>, DispatchOutcome) {
    let now_str = JakartaNowParts::now().date_time_str;
    let _ = state.db.reset_wa_quotas_if_due(&now_str);

    let (provider, api_key, phone_number_id, production_mode) = state
        .db
        .get_wa_dispatch_settings()
        .unwrap_or_else(|_| ("WA_WEB".to_string(), String::new(), String::new(), false));
    let accounts = state.db.list_wa_accounts().unwrap_or_default();

    let cursor = *state.wa_round_robin_cursor.lock().unwrap();
    let (selected, ordered, _) =
        select_next_wa_account_round_robin(&accounts, cursor, provider == "WA_WEB");

    if ordered.is_empty() {
        let outcome = dispatch_wa_message(
            state,
            None,
            &provider,
            &api_key,
            &phone_number_id,
            phone,
            text,
            production_mode,
        )
        .await;
        return (selected.cloned(), outcome);
    }

    let mut used: Option<WaAccountRecord> = ordered.first().map(|a| (*a).clone());
    let mut final_outcome = DispatchOutcome {
        sent: false,
        simulated: false,
        status_code: None,
        error: Some("Tidak ada akun WA aktif yang tersedia.".to_string()),
    };

    for candidate in ordered {
        used = Some(candidate.clone());
        *state.wa_round_robin_cursor.lock().unwrap() = Some(candidate.id);
        let attempt = dispatch_wa_message(
            state,
            Some(candidate),
            &provider,
            &api_key,
            &phone_number_id,
            phone,
            text,
            production_mode,
        )
        .await;
        final_outcome = attempt.clone();
        if attempt.sent {
            break;
        }
        if matches!(attempt.status_code, Some(503 | 409)) {
            let err_txt = attempt
                .error
                .as_deref()
                .unwrap_or("Sesi terputus");
            let _ = state
                .db
                .record_wa_account_send_outcome(candidate.id, false, true, Some(err_txt));
        }
        if attempt.status_code == Some(422) {
            break;
        }
    }

    (used, final_outcome)
}

fn pick_random_active_template(state: &AppState) -> Option<String> {
    let active = state.db.list_active_wa_templates().ok()?;
    if active.is_empty() {
        return None;
    }
    let idx = rand::thread_rng().gen_range(0..active.len());
    Some(active[idx].template_text.clone())
}

async fn send_wa_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SendWaTestReq>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }

    let phone = body.phone.unwrap_or_default().trim().to_string();
    let message = body.message.unwrap_or_default().trim().to_string();
    if phone.is_empty() || message.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Nomor tujuan dan pesan wajib diisi.");
    }

    let jkt = JakartaNowParts::now();
    let formatted = match pick_random_active_template(&state) {
        Some(tpl) => format_wa_message(
            &tpl,
            &WaQueuePayload {
                nama: "Raka Pratama (Tes)".to_string(),
                kelas: "XI RPL 1".to_string(),
                tanggal: jkt.date_str.clone(),
                jam_masuk: "06:55:00".to_string(),
                jam_keluar: "15:10:00".to_string(),
                status: "HADIR".to_string(),
            },
        ),
        None => message,
    };

    let (used_acc, outcome) = run_round_robin_dispatch(&state, &phone, &formatted).await;
    if outcome.sent && !outcome.simulated {
        if let Some(acc) = used_acc.as_ref() {
            let _ = state
                .db
                .record_wa_account_send_outcome(acc.id, true, false, None);
        }
    }

    let _ = state.db.insert_manual_test_queue(
        &phone,
        outcome.sent,
        &jkt.date_time_str,
        &jkt.date_str,
        outcome.error.as_deref(),
    );

    let sender_phone = used_acc.as_ref().map(|a| a.phone_number.clone());
    let preview_suffix = if let Some(err) = outcome.error.as_deref() {
        format!(" ({err})")
    } else if outcome.simulated {
        " (Simulasi preview · scan QR WhatsApp Web atau isi API Key untuk kirim live)".to_string()
    } else if let Some(sp) = sender_phone.as_deref() {
        format!(" (Terkirim Live via {sp})")
    } else {
        " (Terkirim Live)".to_string()
    };

    Json(json!({
        "ok": outcome.sent,
        "simulated": outcome.simulated,
        "sender_account": sender_phone,
        "error": outcome.error,
        "preview": format!("{formatted}{preview_suffix}"),
    }))
    .into_response()
}

async fn update_wa_template(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<UpdateWaTemplateReq>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }
    let text = match body.template_text {
        Some(t) => t,
        None => return Json(json!({ "ok": true })).into_response(),
    };
    match state.db.update_wa_template(id, &text) {
        Ok(true) => Json(json!({ "ok": true })).into_response(),
        Ok(false) => json_error(StatusCode::NOT_FOUND, "Template tidak ditemukan."),
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal memperbarui template WA: {e}"),
        ),
    }
}

async fn retry_wa_queue(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<i64>,
) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }
    if let Err(e) = state.db.retry_wa_queue_item(id) {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal menjadwalkan ulang antrean WA: {e}"),
        );
    }
    Json(json!({ "ok": true })).into_response()
}

async fn export_wa_csv(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_auth(&state, &headers, Some(&WA_ADMIN_ROLES)) {
        return resp;
    }
    let rows = match state.db.list_wa_queue_for_export() {
        Ok(r) => r,
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Gagal mengekspor antrean WA: {e}"),
            );
        }
    };
    let csv = build_wa_queue_csv(&rows);
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"wa_queue_log.csv\""),
            ),
        ],
        csv,
    )
        .into_response()
}

pub async fn process_wa_queue_once(state: &AppState) -> Option<(i64, String)> {
    let now_wib = JakartaNowParts::now().date_time_str;
    let _ = state.db.reset_wa_quotas_if_due(&now_wib);

    let pending = state.db.get_next_pending_wa_queue().ok().flatten()?;
    let msg = match pick_random_active_template(state) {
        Some(tpl) => format_wa_message(&tpl, &pending.payload),
        None => format!(
            "Info Absensi {}: {}",
            pending.payload.nama, pending.payload.status
        ),
    };

    let (used_acc, outcome) = run_round_robin_dispatch(state, &pending.phone, &msg).await;
    let next_status = state
        .db
        .finish_wa_queue_job(pending.id, outcome.sent, &now_wib, outcome.error.as_deref())
        .ok()?;

    if outcome.sent {
        if let Some(acc) = used_acc.as_ref() {
            let _ = state
                .db
                .record_wa_account_send_outcome(acc.id, true, false, None);
        }
        tracing::info!(
            "[WA] Antrean #{} ({}) SENT via Acc #{:?} (sim={}, timeWIB={})",
            pending.id,
            pending.phone,
            used_acc.as_ref().map(|a| a.id),
            outcome.simulated,
            now_wib
        );
    } else {
        tracing::warn!(
            "[WA] Antrean #{} gagal ({}): {}",
            pending.id,
            next_status,
            outcome.error.as_deref().unwrap_or("Gagal mengirim")
        );
    }

    state.broadcast_ws(json!({
        "event": "wa_queue_updated",
        "queue_id": pending.id,
        "status": next_status,
    }));

    Some((pending.id, next_status))
}

pub(crate) async fn get_wa_gateway_health(state: &AppState) -> Value {
    let (auto_dispatch, provider, connected_accounts, pending_queue) = state
        .db
        .get_wa_health_stats()
        .unwrap_or((true, "WA_WEB".to_string(), 0, 0));
    let cursor = *state.wa_round_robin_cursor.lock().unwrap();
    let gw = call_wa_gateway(state, Method::GET, "/health", None, 2).await;

    let service_online = gw.ok;
    let active_browsers = gw
        .data
        .get("active_browsers")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let max_chrome = gw
        .data
        .get("max_chrome")
        .and_then(Value::as_u64)
        .unwrap_or(3);

    json!({
        "auto_dispatch": auto_dispatch,
        "provider": provider,
        "connected_accounts": connected_accounts,
        "service_online": service_online,
        "active_browsers": active_browsers,
        "max_chrome": max_chrome,
        "round_robin_cursor": cursor,
        "pending_queue": pending_queue,
    })
}

pub async fn serve_favicon(State(state): State<AppState>) -> Response {
    let Some(path) = resolve_favicon_path(&state.config.dist_dir) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return StatusCode::NO_CONTENT.into_response();
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/x-icon")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400"),
            ),
        ],
        bytes,
    )
        .into_response()
}

pub async fn spa_static_fallback(State(state): State<AppState>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().clone();

    if path.starts_with("/api/") {
        return json_error(StatusCode::NOT_FOUND, "Endpoint API tidak ditemukan.");
    }

    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::NOT_FOUND,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            "Halaman atau endpoint tidak ditemukan.",
        )
            .into_response();
    }

    if let Some(asset_path) = resolve_safe_dist_file(&state.config.dist_dir, &path) {
        if let Ok(bytes) = tokio::fs::read(&asset_path).await {
            let content_type = get_static_asset_content_type(&asset_path)
                .unwrap_or("application/octet-stream");
            let cache_control = get_static_cache_control(&path);
            let body = if method == Method::HEAD {
                Vec::new()
            } else {
                bytes
            };
            return (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
                    (
                        header::CACHE_CONTROL,
                        HeaderValue::from_static(cache_control),
                    ),
                    (
                        header::X_CONTENT_TYPE_OPTIONS,
                        HeaderValue::from_static("nosniff"),
                    ),
                ],
                body,
            )
                .into_response();
        }
    }

    if is_non_spa_resource_path(&path) {
        return (
            StatusCode::NOT_FOUND,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            "Asset atau endpoint tidak ditemukan.",
        )
            .into_response();
    }

    let dist_index = state.config.dist_dir.join("index.html");
    let Ok(html_bytes) = tokio::fs::read(&dist_index).await else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            )],
            "<!doctype html><html lang=\"id\"><body style=\"font-family:sans-serif;padding:2rem\"><h1>Build Produksi Belum Tersedia</h1><p>Folder <code>dist/</code> belum dibuat. Jalankan <code>npm run build</code> lalu mulai ulang server.</p></body></html>",
        )
            .into_response();
    };

    let body = if method == Method::HEAD {
        Vec::new()
    } else {
        html_bytes
    };
    let mut resp = (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-cache, no-store, must-revalidate"),
            ),
        ],
        body,
    )
        .into_response();
    if path == "/hadir" || path.starts_with("/hadir/") {
        resp.headers_mut().insert(
            "x-robots-tag",
            HeaderValue::from_static("noindex, nofollow"),
        );
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use http_body_util::BodyExt;
    use tempfile::TempDir;
    use tower::ServiceExt;

    use crate::{
        config::AppConfig,
        db::DbPool,
        routes::build_router,
        security::hash_password,
    };

    fn setup_state() -> (TempDir, AppState, String, String) {
        let tmp = TempDir::new().unwrap();
        let mut cfg = AppConfig::for_tests(tmp.path());
        cfg.wa_gateway_url = "http://127.0.0.1:1".to_string();
        let db = DbPool::open(&cfg.sqlite_file).unwrap();
        let hash = hash_password("Admin@SMK2026!").unwrap();
        let admin = db
            .initialize_setup(
                "SMK Percut",
                "Admin",
                "admin@smk.sch.id",
                &hash,
                Some(("Guru BK", "bk@smk.sch.id", &hash)),
            )
            .unwrap();
        let (admin_tok, _) = db.create_auth_session(admin.id).unwrap();

        let guru_tok = db
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO users (id, name, email, role, is_active, password_hash)
                     VALUES (99, 'Guru Biasa', 'guru@smk.sch.id', 'GURU', 1, ?1)",
                    rusqlite::params![hash],
                )?;
                Ok(())
            })
            .map(|_| db.create_auth_session(99).unwrap().0)
            .unwrap();

        let state = AppState::new(cfg, db);
        (tmp, state, admin_tok, guru_tok)
    }

    async fn json_of(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, val)
    }

    #[tokio::test]
    async fn test_module8_wa_rbac_crud_test_export_and_worker() {
        let (_tmp, state, admin_tok, guru_tok) = setup_state();
        let app = build_router(state.clone());

        // 1. GURU dilarang mengakses endpoint WA
        let (st, _) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::post("/api/wa/accounts")
                        .header(header::AUTHORIZATION, format!("Bearer {guru_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "phone_number": "081234567890" }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // 2. ADMIN membuat akun WA -> sukses meski sidecar offline
        let (st, created) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::post("/api/wa/accounts")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "phone_number": "081299887766", "label": "WA Utama" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let acc_id = created["account"]["id"].as_i64().unwrap();
        assert_eq!(created["account"]["status"], "WARMUP");

        // 3. Connect & ubah status ke ACTIVE, tolak status invalid (400)
        let (st, _) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::post(format!("/api/wa/accounts/{acc_id}/connect"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, _) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::post(format!("/api/wa/accounts/{acc_id}/status"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "status": "INVALID" }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, st_body) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::post(format!("/api/wa/accounts/{acc_id}/status"))
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "status": "ACTIVE" }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(st_body["account"]["status"], "ACTIVE");

        // 4a. Pada production_mode = true (default setelah setup), sidecar offline harus ditolak aman (ok = false)
        let (st, prod_test) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::post("/api/wa/test")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "phone": "081200001111", "message": "Halo" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(prod_test["ok"], false);
        assert_eq!(prod_test["simulated"], false);
        assert!(prod_test["error"].as_str().is_some());

        // 4b. Mode non-produksi -> fallback simulasi preview + simpan ke wa_queue
        state
            .db
            .update_app_settings(json!({ "production_mode": false }))
            .unwrap();
        let (st, test_body) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::post("/api/wa/test")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "phone": "081200001111", "message": "Halo" }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(test_body["ok"], true);
        assert_eq!(test_body["simulated"], true);

        // 5. Update template #1 & retry + export CSV
        let (st, _) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::put("/api/wa/templates/1")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(json!({ "template_text": "Tes {nama} [{status}]" }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let export_resp = app
            .clone()
            .oneshot(
                HttpRequest::get("/api/wa/export")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(export_resp.status(), StatusCode::OK);
        let csv_text = String::from_utf8(
            export_resp
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(csv_text.contains("ID,Tujuan,Siswa,Status,Retry,Terkirim,Error"));
        assert!(csv_text.contains("081200001111"));

        // 6. Retry item #1 & jalankan worker antrean 1 kali -> SENT via simulasi
        let (st, _) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::post("/api/wa/queue/1/retry")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let worker_res = process_wa_queue_once(&state).await;
        assert_eq!(worker_res, Some((1, "SENT".to_string())));

        // 7. Delete akun WA
        let (st, del_body) = json_of(
            app.oneshot(
                HttpRequest::delete(format!("/api/wa/accounts/{acc_id}"))
                    .header(header::AUTHORIZATION, format!("Bearer {admin_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(del_body["deleted_id"], acc_id);
    }

    #[tokio::test]
    async fn test_module8_static_spa_and_health() {
        let (_tmp, state, _admin_tok, _guru_tok) = setup_state();
        let app = build_router(state.clone());

        // 1. Ketika dist/index.html belum ada -> SPA route mengembalikan 503 HTML
        let resp_missing = app
            .clone()
            .oneshot(HttpRequest::get("/dashboard").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp_missing.status(), StatusCode::SERVICE_UNAVAILABLE);

        // 2. Buat dist/ beserta assets & favicon
        let dist = state.config.dist_dir.clone();
        std::fs::create_dir_all(dist.join("assets")).unwrap();
        std::fs::write(dist.join("index.html"), b"<html><body>Absensi</body></html>").unwrap();
        std::fs::write(dist.join("assets/main-xyz.js"), b"console.log('ok');").unwrap();
        std::fs::write(dist.join("favicon.ico"), b"ICO").unwrap();

        // /assets/main-xyz.js -> 200 JS + immutable cache
        let asset_resp = app
            .clone()
            .oneshot(
                HttpRequest::get("/assets/main-xyz.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(asset_resp.status(), StatusCode::OK);
        assert_eq!(
            asset_resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );

        // /assets/missing.js -> 404 (bukan index.html!)
        let missing_asset = app
            .clone()
            .oneshot(
                HttpRequest::get("/assets/missing.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_asset.status(), StatusCode::NOT_FOUND);

        // /api/does-not-exist -> 404 JSON
        let (st, api_404) = json_of(
            app.clone()
                .oneshot(
                    HttpRequest::get("/api/does-not-exist")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert!(api_404.get("error").is_some());

        // /hadir -> SPA index.html + X-Robots-Tag: noindex, nofollow
        let hadir_resp = app
            .clone()
            .oneshot(HttpRequest::get("/hadir").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(hadir_resp.status(), StatusCode::OK);
        assert_eq!(
            hadir_resp.headers().get("x-robots-tag").unwrap(),
            "noindex, nofollow"
        );

        // /favicon.ico -> 200 image/x-icon
        let fav_resp = app
            .clone()
            .oneshot(HttpRequest::get("/favicon.ico").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(fav_resp.status(), StatusCode::OK);
        assert_eq!(
            fav_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/x-icon"
        );

        // /api/health -> includes module_8_wa_static_complete + wa_gateway + piper_offline
        let (st, health) = json_of(
            app.oneshot(HttpRequest::get("/api/health").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(health["module"], "module_8_wa_static_complete");
        assert!(health["wa_gateway"].is_object());
        assert!(health["piper_offline"].is_boolean());
    }
}
