use std::net::SocketAddr;

use absensi_backend_rs::{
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
    let state = AppState::new(cfg, db);
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("Gagal bind ke {addr}: {e}"));

    tracing::info!("Absensi Backend Rust (Modul 1: Core & Auth) berjalan di http://{addr}");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("Axum server error");
}
