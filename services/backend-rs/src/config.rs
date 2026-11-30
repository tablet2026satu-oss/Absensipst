use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use chrono::Utc;
use chrono_tz::Asia::Jakarta;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub sqlite_file: PathBuf,
    pub internal_token: String,
    pub face_service_url: String,
    pub wa_gateway_url: String,
    pub dist_dir: PathBuf,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let host = std::env::var("HOST")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "0.0.0.0".to_string());
        let port = std::env::var("RUST_BACKEND_PORT")
            .or_else(|_| std::env::var("PORT"))
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(8080);
        let data_dir = PathBuf::from(
            std::env::var("DATA_DIR")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "./data".to_string()),
        );
        let sqlite_file = data_dir.join("absensi.sqlite");
        let face_service_url = std::env::var("FACE_SERVICE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8001".to_string());
        let wa_gateway_url = std::env::var("WA_GATEWAY_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8003".to_string());
        let dist_dir = PathBuf::from(
            std::env::var("STATIC_DIST_DIR")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "./dist".to_string()),
        );
        let internal_token = load_or_create_internal_token(&data_dir);

        Self {
            host,
            port,
            data_dir,
            sqlite_file,
            internal_token,
            face_service_url,
            wa_gateway_url,
            dist_dir,
        }
    }

    pub fn for_tests(data_dir: &Path) -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 0,
            data_dir: data_dir.to_path_buf(),
            sqlite_file: data_dir.join("absensi.sqlite"),
            internal_token: "test_internal_token_secret_123456".to_string(),
            face_service_url: "http://127.0.0.1:8001".to_string(),
            wa_gateway_url: "http://127.0.0.1:8003".to_string(),
            dist_dir: data_dir.join("dist"),
        }
    }
}

pub fn load_or_create_internal_token(data_dir: &Path) -> String {
    if let Ok(tok) = std::env::var("INTERNAL_TOKEN") {
        if !tok.trim().is_empty() {
            return tok.trim().to_string();
        }
    }
    let mut candidates = Vec::new();
    if let Ok(tf) = std::env::var("INTERNAL_TOKEN_FILE") {
        if !tf.trim().is_empty() {
            candidates.push(PathBuf::from(tf.trim()));
        }
    }
    candidates.push(PathBuf::from("/app/storage/secrets/internal_token"));
    candidates.push(data_dir.join("secrets/internal_token"));

    for c in &candidates {
        if let Ok(txt) = fs::read_to_string(c) {
            let trimmed = txt.trim().to_string();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
    }

    let target = candidates
        .last()
        .cloned()
        .unwrap_or_else(|| data_dir.join("secrets/internal_token"));
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut bytes = [0u8; 48];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    let generated = hex::encode(bytes);
    let _ = fs::write(&target, format!("{generated}\n"));
    generated
}

pub fn now_wib_datetime_str() -> String {
    Utc::now()
        .with_timezone(&Jakarta)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

pub fn now_wib_date_str() -> String {
    Utc::now()
        .with_timezone(&Jakarta)
        .format("%Y-%m-%d")
        .to_string()
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
