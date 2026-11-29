use std::{net::SocketAddr, time::Duration};

use absensi_backend_rs::{
    attendance::JakartaNowParts,
    config::AppConfig,
    db::DbPool,
    routes::{build_router, AppState},
};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "absensi_backend_rs=info".to_string()),
        )
        .init();

    let cfg = AppConfig::from_env();
    let db = DbPool::open(&cfg.sqlite_file)
        .expect("Gagal menginisialisasi database SQLite absensi.sqlite");
    let addr = format!("{}:{}", cfg.host, cfg.port);
    let state = AppState::new(cfg, db.clone());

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
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::error!("[Scheduler] Error pada daily tick: {err}");
                }
            }
        }
    });

    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("Gagal bind ke {addr}: {e}"));

    tracing::info!("Absensi Backend Rust (Modul 3: Jadwal, Kehadiran & Scheduler) berjalan di http://{addr}");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("Axum server error");
}
