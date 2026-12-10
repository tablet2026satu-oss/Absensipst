use std::{collections::HashSet, net::IpAddr};

use axum::http::{header, HeaderMap};
use chrono::TimeZone;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

pub const SAS_LMS_PROVIDER: &str = "SAS_LMS";
pub const API_KEY_TOKEN_PREFIX: &str = "sas_live_";

pub const VALID_SAS_SCOPES: [&str; 5] = [
    "attendance:read",
    "attendance:write",
    "students:read",
    "students:sync",
    "face:match",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GeneratedApiKey {
    pub raw_key: String,
    pub key_prefix: String,
    pub key_hash: String,
}

pub fn generate_api_key_material() -> GeneratedApiKey {
    let mut secret_bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut secret_bytes);
    let random_hex = hex::encode(secret_bytes);
    let raw_key = format!("{API_KEY_TOKEN_PREFIX}{random_hex}");
    let key_prefix = raw_key.chars().take(17).collect::<String>();
    let key_hash = hash_api_key(&raw_key);
    GeneratedApiKey {
        raw_key,
        key_prefix,
        key_hash,
    }
}

pub fn hash_api_key(raw_key: &str) -> String {
    let digest = Sha256::digest(raw_key.trim().as_bytes());
    hex::encode(digest)
}

pub fn normalize_sas_scopes(scopes: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in scopes {
        let trimmed = raw.trim().to_ascii_lowercase();
        if VALID_SAS_SCOPES.contains(&trimmed.as_str()) && seen.insert(trimmed.clone()) {
            out.push(trimmed);
        }
    }
    out
}

pub fn default_sas_scopes() -> Vec<String> {
    vec![
        "attendance:read".to_string(),
        "students:read".to_string(),
        "students:sync".to_string(),
        "face:match".to_string(),
    ]
}

pub fn has_required_scope(granted: &[String], required: &str) -> bool {
    if required.is_empty() {
        return true;
    }
    granted
        .iter()
        .any(|s| s == "*" || s.eq_ignore_ascii_case(required))
}

pub fn extract_api_key_from_headers(headers: &HeaderMap) -> Option<String> {
    if let Some(val) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        let t = val.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(tok) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer ")) {
            let t = tok.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

/// RFC-2104 HMAC-SHA256 hex digest untuk penandatanganan webhook keluar ke SAS LMS.
pub fn hmac_sha256_hex(secret: &str, payload: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let secret_bytes = secret.as_bytes();
    let mut key_block = [0u8; BLOCK_SIZE];
    if secret_bytes.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(secret_bytes);
        key_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        key_block[..secret_bytes.len()].copy_from_slice(secret_bytes);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(payload);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    hex::encode(outer.finalize())
}

fn is_disallowed_webhook_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_webhook_ip(IpAddr::V4(mapped));
            }
            let seg0 = v6.segments()[0];
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || is_link_local
        }
    }
}

/// Validasi URL webhook keluar SAS LMS agar aman dari URL berbahaya / SSRF metadata / loopback.
pub fn validate_sas_webhook_url(raw_url: &str) -> Result<String, String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| "URL Webhook SAS LMS tidak valid. Gunakan format https://... atau http://...".to_string())?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err("URL Webhook SAS LMS wajib menggunakan skema http:// atau https://.".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URL Webhook SAS LMS tidak boleh menyertakan username/password di dalam URL.".to_string());
    }
    let host = parsed
        .host_str()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "Host URL Webhook SAS LMS tidak boleh kosong.".to_string())?;
    let host_lower = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower == "metadata.google.internal"
        || host_lower == "metadata"
    {
        return Err("Host localhost/metadata internal tidak diizinkan sebagai target Webhook SAS LMS.".to_string());
    }
    if let Ok(ip) = host_lower.parse::<IpAddr>() {
        if is_disallowed_webhook_ip(ip) {
            return Err("Alamat IP loopback, link-local, atau metadata tidak diizinkan untuk Webhook SAS LMS.".to_string());
        }
    }
    Ok(parsed.to_string())
}

pub fn normalize_identity_text(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

pub fn normalize_code_digits(raw: &str) -> String {
    raw.trim().chars().filter(|c| !c.is_whitespace()).collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct MatchCandidateScore {
    pub method: &'static str,
    pub confidence: f64,
}

/// Menentukan skor kecocokan deterministik antara record SAS LMS dan record siswa lokal.
pub fn score_student_match(
    existing_mapped_id: Option<i64>,
    candidate_student_id: i64,
    sas_nisn: &str,
    local_nisn: &str,
    sas_nis: &str,
    local_nis: &str,
    sas_nama: &str,
    local_nama: &str,
    sas_kelas: &str,
    local_kelas: &str,
    sas_dob: Option<&str>,
    local_dob: &str,
) -> Option<MatchCandidateScore> {
    if existing_mapped_id == Some(candidate_student_id) {
        return Some(MatchCandidateScore {
            method: "EXTERNAL_ID",
            confidence: 1.0,
        });
    }

    let s_nisn = normalize_code_digits(sas_nisn);
    let l_nisn = normalize_code_digits(local_nisn);
    if !s_nisn.is_empty() && !l_nisn.is_empty() && s_nisn == l_nisn {
        return Some(MatchCandidateScore {
            method: "NISN_EXACT",
            confidence: 0.99,
        });
    }

    let s_nis = normalize_code_digits(sas_nis);
    let l_nis = normalize_code_digits(local_nis);
    if !s_nis.is_empty() && !l_nis.is_empty() && s_nis == l_nis {
        return Some(MatchCandidateScore {
            method: "NIS_EXACT",
            confidence: 0.96,
        });
    }

    let s_nama = normalize_identity_text(sas_nama);
    let l_nama = normalize_identity_text(local_nama);
    if !s_nama.is_empty() && s_nama == l_nama {
        let s_kelas = normalize_identity_text(sas_kelas);
        let l_kelas = normalize_identity_text(local_kelas);
        let dob_match = sas_dob.is_some_and(|d| !d.is_empty() && d == local_dob);
        if !s_kelas.is_empty() && s_kelas == l_kelas {
            return Some(MatchCandidateScore {
                method: if dob_match {
                    "NAME_CLASS_DOB"
                } else {
                    "NAME_CLASS_EXACT"
                },
                confidence: if dob_match { 0.95 } else { 0.88 },
            });
        }
        if dob_match {
            return Some(MatchCandidateScore {
                method: "NAME_DOB_EXACT",
                confidence: 0.90,
            });
        }
    }

    None
}

pub fn normalize_pull_auth_type(raw: &str) -> &'static str {
    match raw.trim().to_ascii_uppercase().as_str() {
        "BEARER" | "AUTHORIZATION_BEARER" => "BEARER",
        "X_API_KEY" | "X-API-KEY" | "API_KEY" => "X_API_KEY",
        _ => "NONE",
    }
}

pub fn extract_sas_students_array_from_json(val: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    if let Some(arr) = val.as_array() {
        return Some(arr);
    }
    for key in ["students", "items", "rows", "results", "data"] {
        if let Some(inner) = val.get(key) {
            if let Some(arr) = inner.as_array() {
                return Some(arr);
            }
            if key == "data" {
                for nested in ["students", "items", "rows", "results"] {
                    if let Some(arr) = inner.get(nested).and_then(|v| v.as_array()) {
                        return Some(arr);
                    }
                }
            }
        }
    }
    None
}

pub fn is_auto_sync_due(
    last_sync_wib: Option<&str>,
    interval_minutes: i64,
    now_utc: chrono::DateTime<chrono::Utc>,
) -> bool {
    let Some(raw) = last_sync_wib.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let Ok(naive) = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S") else {
        return true;
    };
    let Some(dt_wib) = chrono_tz::Asia::Jakarta.from_local_datetime(&naive).single() else {
        return true;
    };
    let elapsed_secs = (now_utc - dt_wib.with_timezone(&chrono::Utc)).num_seconds();
    let required_secs = interval_minutes.clamp(15, 1440) * 60;
    elapsed_secs >= required_secs
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn test_api_key_generation_and_hash_are_unique_and_prefixed() {
        let a = generate_api_key_material();
        let b = generate_api_key_material();
        assert!(a.raw_key.starts_with(API_KEY_TOKEN_PREFIX));
        assert_eq!(a.raw_key.len(), API_KEY_TOKEN_PREFIX.len() + 48);
        assert_ne!(a.raw_key, b.raw_key);
        assert_ne!(a.key_hash, b.key_hash);
        assert_eq!(a.key_hash, hash_api_key(&a.raw_key));
        assert_eq!(a.key_prefix, &a.raw_key[..17]);
    }

    #[test]
    fn test_hmac_sha256_matches_rfc2104_vector() {
        // Test vector RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let sig = hmac_sha256_hex("Jefe", b"what do ya want for nothing?");
        assert_eq!(
            sig,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn test_validate_sas_webhook_url_blocks_loopback_and_metadata() {
        assert!(validate_sas_webhook_url("").unwrap().is_empty());
        assert!(validate_sas_webhook_url("https://sas-lms.smkn1.sch.id/api/webhook").is_ok());
        assert!(validate_sas_webhook_url("http://192.168.1.50:8080/hooks/absensi").is_ok());
        assert!(validate_sas_webhook_url("http://127.0.0.1:8001/health").is_err());
        assert!(validate_sas_webhook_url("http://localhost:3000/hook").is_err());
        assert!(validate_sas_webhook_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_sas_webhook_url("javascript:alert(1)").is_err());
        assert!(validate_sas_webhook_url("https://user:pass@sas-lms.sch.id/hook").is_err());
    }

    #[test]
    fn test_scope_normalization_and_matching() {
        let scopes = normalize_sas_scopes(&[
            "ATTENDANCE:READ".into(),
            "students:sync".into(),
            "invalid:scope".into(),
            "attendance:read".into(),
        ]);
        assert_eq!(scopes, vec!["attendance:read", "students:sync"]);
        assert!(has_required_scope(&scopes, "attendance:read"));
        assert!(!has_required_scope(&scopes, "face:match"));
    }

    #[test]
    fn test_student_match_precedence() {
        let m1 = score_student_match(
            Some(10),
            10,
            "",
            "001",
            "",
            "101",
            "Budi",
            "Budi Santoso",
            "X TKJ 1",
            "X TKJ 1",
            None,
            "2009-01-01",
        )
        .unwrap();
        assert_eq!(m1.method, "EXTERNAL_ID");

        let m2 = score_student_match(
            None,
            10,
            "00991122",
            "00991122",
            "999",
            "101",
            "Budi Santoso",
            "Budi",
            "X TKJ 1",
            "XI TKJ 1",
            None,
            "2009-01-01",
        )
        .unwrap();
        assert_eq!(m2.method, "NISN_EXACT");
        assert!(m2.confidence > 0.98);
    }

    #[test]
    fn test_extract_students_array_and_auto_sync_due() {
        let wrapped = serde_json::json!({
            "ok": true,
            "data": { "students": [{ "nisn": "001" }] }
        });
        assert_eq!(
            extract_sas_students_array_from_json(&wrapped).map(|v| v.len()),
            Some(1)
        );

        let now = chrono::Utc.with_ymd_and_hms(2026, 12, 9, 2, 0, 0).unwrap(); // 09:00 WIB
        assert!(is_auto_sync_due(None, 60, now));
        assert!(!is_auto_sync_due(Some("2026-12-09 08:30:00"), 60, now));
        assert!(is_auto_sync_due(Some("2026-12-09 07:55:00"), 60, now));
    }
}
