use std::{net::SocketAddr, time::Duration};

use absensi_backend_rs::{
    attendance::JakartaNowParts,
    config::AppConfig,
    db::DbPool,
    routes::{
        build_router,
        clusters::run_nightly_reembed_and_merge,
        face::{call_face_service_get, call_face_service_post, FaceServiceResult},
        integrations::run_sas_lms_student_pull_sync,
        wa::process_wa_queue_once,
        AppState,
    },
};
use rand::Rng;
use serde_json::{json, Value};

async fn sync_face_service_runtime(state: &AppState, consecutive_failures: &mut u8) -> bool {
    let Ok((enrolled_count, active_rtsp_count)) = state.db.count_enrolled_and_active_cameras() else {
        return state.face_runtime.snapshot().python_active;
    };
    let Some(py_health) = call_face_service_get(state, "/health", 4).await else {
        *consecutive_failures = consecutive_failures.saturating_add(1);
        let was_online = state.face_runtime.snapshot().python_active;
        if !was_online || *consecutive_failures >= 2 {
            state.face_runtime.set_python_online(false, false);
            return false;
        }
        return true;
    };
    if !py_health.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        *consecutive_failures = consecutive_failures.saturating_add(1);
        let was_online = state.face_runtime.snapshot().python_active;
        if !was_online || *consecutive_failures >= 2 {
            state.face_runtime.set_python_online(false, false);
            return false;
        }
        return true;
    }
    *consecutive_failures = 0;

    state.face_runtime.set_python_online(true, true);
    let web_backend_url = py_health
        .get("web_backend_url")
        .and_then(Value::as_str)
        .map(str::to_string);
    let backend_error = py_health
        .get("backend_error")
        .and_then(Value::as_str)
        .map(str::to_string);
    state
        .face_runtime
        .set_diagnostics(web_backend_url.clone(), backend_error, Some(true));

    let local_backend_url = format!("http://127.0.0.1:{}", state.config.port);
    let url_mismatch = web_backend_url.as_deref() != Some(local_backend_url.as_str());
    let backend_unreachable = py_health.get("backend_reachable").and_then(Value::as_bool) == Some(false);
    let active_workers = py_health
        .get("active_camera_workers")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let gallery_size = py_health
        .get("gallery_size")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    if url_mismatch
        || backend_unreachable
        || (active_rtsp_count > 0 && active_workers == 0)
        || (enrolled_count > 0 && gallery_size == 0)
    {
        if let FaceServiceResult::Ok(reload_res) = call_face_service_post(
            state,
            "/cameras/reload",
            json!({ "web_backend_url": local_backend_url }),
            5,
        )
        .await
        {
            let next_url = reload_res
                .get("web_backend_url")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(web_backend_url);
            let next_err = reload_res
                .get("backend_error")
                .and_then(Value::as_str)
                .map(str::to_string);
            state
                .face_runtime
                .set_diagnostics(next_url, next_err, Some(true));
        }
    }
    true
}

fn main() {
    let cfg_boot = AppConfig::from_env();
    let log_writer = absensi_backend_rs::system::TeeRollingLogMakeWriter::new(
        &cfg_boot.data_dir,
        "backend",
        absensi_backend_rs::system::LOG_SEGMENT_ROTATE_BYTES,
    );
    tracing_subscriber::fmt()
        .with_writer(log_writer)
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "absensi_backend_rs=info".to_string()),
        )
        .init();

    let workers = std::env::var("BACKEND_TOKIO_WORKERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(4)
        .clamp(2, 8);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(16)
        .thread_keep_alive(Duration::from_secs(15))
        .thread_name("backend-rs")
        .enable_all()
        .build()
        .expect("Gagal membuat runtime Tokio backend-rs");

    rt.block_on(async_main());
}

async fn async_main() {

    let cfg = AppConfig::from_env();
    let db = DbPool::open(&cfg.sqlite_file)
        .expect("Gagal menginisialisasi database SQLite absensi.sqlite");
    let addr = format!("{}:{}", cfg.host, cfg.port);
    let state = AppState::new(cfg, db.clone());

    let sched_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            let now = JakartaNowParts::now();
            match db.run_daily_schedule_and_wa_tick(false, &now) {
                Ok(res) if res.queued > 0 || res.marked_alpa > 0 || res.marked_no_checkout > 0 => {
                    tracing::info!(
                        "[Scheduler] Auto-tick WIB: alpa={}, tidak_keluar={}, wa_antre={}",
                        res.marked_alpa,
                        res.marked_no_checkout,
                        res.queued
                    );
                    sched_state.broadcast_ws(json!({
                        "event": "attendance_updated",
                        "source": "scheduler",
                    }));
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::error!("[Scheduler] Error pada daily tick: {err}");
                }
            }
        }
    });

    let face_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut consecutive_failures: u8 = 0;
        loop {
            let online = sync_face_service_runtime(&face_state, &mut consecutive_failures).await;
            let delay_secs = if online { 10 } else { 2 };
            tokio::time::sleep(Duration::from_secs(delay_secs)).await;
        }
    });

    let reembed_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(12)).await;
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            match run_nightly_reembed_and_merge(&reembed_state, false).await {
                Ok(res) if res.get("skipped").and_then(Value::as_bool) == Some(false) => {
                    let summary = res
                        .get("summary")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    tracing::info!("[NightlyReembed] Rekonsiliasi selesai: {summary}");
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::error!("[NightlyReembed] Error: {err}");
                }
            }
        }
    });

    let maint_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        // Cek cepat kuota log 1 GB & mode timpah otomatis setiap 5 menit; cleanup penuh & auto-backup setiap 6 jam.
        let mut tick_count: u64 = 0;
        let mut interval = tokio::time::interval(Duration::from_secs(300));
        loop {
            interval.tick().await;
            let run_full_cleanup = tick_count % 72 == 0;
            tick_count = tick_count.wrapping_add(1);

            if run_full_cleanup {
                if let Err(err) = maint_state.db.run_storage_cleanup(
                    &maint_state.config.data_dir,
                    &maint_state.config.sqlite_file,
                    false,
                ) {
                    tracing::error!("[Maintenance] Error cleanup storage: {err}");
                }
                let (auto_backup, retention) = maint_state.db.get_backup_settings();
                if auto_backup {
                    let latest = maint_state
                        .db
                        .list_backups(&maint_state.config.data_dir)
                        .into_iter()
                        .next();
                    let needs_backup = match latest {
                        None => true,
                        Some(b) => chrono::DateTime::parse_from_rfc3339(&b.created_at)
                            .map(|dt| (chrono::Utc::now() - dt.with_timezone(&chrono::Utc)).num_hours() >= 20)
                            .unwrap_or(true),
                    };
                    if needs_backup {
                        match maint_state
                            .db
                            .run_compact_backup(&maint_state.config.data_dir, retention)
                        {
                            Ok(bk) => {
                                let bk_name = bk.filename;
                                let bk_bytes = bk.bytes;
                                tracing::info!(
                                    "[Backup] Auto-backup harian tersimpan: {bk_name} ({bk_bytes} bytes)"
                                );
                            }
                            Err(err) => {
                                tracing::error!("[Backup] Error auto-backup harian: {err}");
                            }
                        }
                    }
                }
            } else if let Err(err) = maint_state.db.enforce_log_quota(
                &maint_state.config.data_dir,
                &maint_state.config.sqlite_file,
                false,
            ) {
                tracing::error!("[Maintenance] Error enforce kuota log 1 GB: {err}");
            }
        }
    });

    let wa_state = state.clone();
    tokio::spawn(async move {
        loop {
            let jitter_ms: u64 = 60_000 + rand::thread_rng().gen_range(0..60_000);
            tokio::time::sleep(Duration::from_millis(jitter_ms)).await;
            let _ = process_wa_queue_once(&wa_state).await;
        }
    });

    let sas_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            match run_sas_lms_student_pull_sync(&sas_state, false).await {
                Ok(res) if res.get("did_run").and_then(Value::as_bool) == Some(true) => {
                    tracing::info!(
                        "[SAS-LMS AutoSync] Sinkronisasi otomatis siswa selesai: total={}, cocok={}, baru={}",
                        res["total"],
                        res["matched"],
                        res["created"]
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!("[SAS-LMS AutoSync] Gagal: {err}");
                }
            }
        }
    });

    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("Gagal bind ke {addr}: {e}"));

    tracing::info!(
        "Absensi Backend Rust (Modul 8 FINAL: WhatsApp Gateway Round-Robin, Baileys Sidecar & Static/SPA Complete) berjalan di http://{addr}"
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("Axum server error");
}
