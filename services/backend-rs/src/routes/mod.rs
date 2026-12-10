pub mod attendance;
pub mod auth;
pub mod clusters;
pub mod face;
pub mod integrations;
pub mod master;
pub mod portal;
pub mod system;
pub mod wa;

use std::{
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::Instant,
};

use axum::{
    extract::{Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::Value;
use tokio::sync::broadcast;

use crate::{
    config::AppConfig,
    db::DbPool,
    db_attendance::HadirRosterPayload,
    face_ai::FaceRuntimeState,
    portal::WsCooldownTracker,
    security::{is_same_origin_mutation, RateLimiter, SESSION_COOKIE},
};

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub db: DbPool,
    pub start_instant: Instant,
    pub login_limiter: RateLimiter,
    pub setup_limiter: RateLimiter,
    pub sas_api_limiter: RateLimiter,
    pub hadir_cache: Arc<Mutex<Option<(String, u64, i64, HadirRosterPayload)>>>,
    pub face_runtime: FaceRuntimeState,
    pub nightly_reembed_running: Arc<AtomicBool>,
    pub sas_auto_sync_running: Arc<AtomicBool>,
    pub ws_tx: broadcast::Sender<Value>,
    pub panggil_cooldown: WsCooldownTracker,
    pub wa_round_robin_cursor: Arc<Mutex<Option<i64>>>,
}

impl AppState {
    pub fn new(config: AppConfig, db: DbPool) -> Self {
        let (ws_tx, _) = broadcast::channel(512);
        Self {
            config,
            db,
            start_instant: Instant::now(),
            login_limiter: RateLimiter::new(10, 15 * 60_000),
            setup_limiter: RateLimiter::new(8, 15 * 60_000),
            sas_api_limiter: RateLimiter::new(120, 60_000),
            hadir_cache: Arc::new(Mutex::new(None)),
            face_runtime: FaceRuntimeState::new(),
            nightly_reembed_running: Arc::new(AtomicBool::new(false)),
            sas_auto_sync_running: Arc::new(AtomicBool::new(false)),
            ws_tx,
            panggil_cooldown: WsCooldownTracker::new(),
            wa_round_robin_cursor: Arc::new(Mutex::new(None)),
        }
    }

    pub fn broadcast_ws(&self, payload: Value) {
        let _ = self.ws_tx.send(payload);
    }
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/favicon.ico", get(wa::serve_favicon))
        .merge(auth::router())
        .merge(master::router())
        .merge(attendance::router())
        .merge(face::router())
        .merge(clusters::router())
        .merge(portal::router())
        .merge(system::router())
        .merge(integrations::router())
        .merge(wa::router())
        .fallback(wa::spa_static_fallback)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers_and_csrf,
        ))
        .with_state(state)
}

async fn security_headers_and_csrf(
    State(_state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().as_str().to_string();
    let has_session_cookie = req
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.contains(&format!("{SESSION_COOKIE}=")));

    if path.starts_with("/api/") && has_session_cookie {
        let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
        let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok());
        let fwd_host = req
            .headers()
            .get("x-forwarded-host")
            .and_then(|v| v.to_str().ok());

        if !is_same_origin_mutation(&method, origin, host, fwd_host) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Origin permintaan tidak valid." })),
            )
                .into_response();
        }
    }

    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    if let Ok(val) = HeaderValue::from_str("camera=(), microphone=(), geolocation=()") {
        headers.insert("permissions-policy", val);
    }
    res
}
