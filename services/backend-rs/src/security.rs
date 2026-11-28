use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    sync::{Arc, Mutex},
};

use rand::RngCore;
use scrypt::{scrypt, Params};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use crate::config::now_epoch_ms;

pub const SESSION_COOKIE: &str = "absensi_sid";

fn weak_passwords() -> HashSet<&'static str> {
    HashSet::from([
        "admin",
        "admin123",
        "admin1234",
        "administrator",
        "password",
        "password123",
        "123456",
        "12345678",
        "123456789",
        "qwerty123",
        "sekolah123",
        "bk123",
        "guru123",
        "rahasia123",
    ])
}

/// Hash password kompatibel 100% dengan Node.js `crypto.scryptSync(password, saltHex, 32)`:
/// format `<32-char-hex-salt>:<64-char-hex-derived>`, parameter N=16384 (log_n=14), r=8, p=1.
pub fn hash_password(password: &str) -> Result<String, &'static str> {
    let mut salt_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt_bytes);
    let salt_hex = hex::encode(salt_bytes);

    let params = Params::new(14, 8, 1).map_err(|_| "Parameter scrypt tidak valid")?;
    let mut derived = [0u8; 32];
    scrypt(password.as_bytes(), salt_hex.as_bytes(), &params, &mut derived)
        .map_err(|_| "Gagal menghitung hash scrypt")?;

    Ok(format!("{salt_hex}:{}", hex::encode(derived)))
}

pub fn verify_password(password: &str, stored_hash: Option<&str>) -> bool {
    let Some(raw) = stored_hash else {
        return false;
    };
    let Some((salt, expected_hex)) = raw.split_once(':') else {
        return false;
    };
    let Ok(expected) = hex::decode(expected_hex.trim()) else {
        return false;
    };
    if expected.len() != 32 {
        return false;
    }
    let Ok(params) = Params::new(14, 8, 1) else {
        return false;
    };
    let mut derived = [0u8; 32];
    if scrypt(password.as_bytes(), salt.as_bytes(), &params, &mut derived).is_err() {
        return false;
    }
    derived.ct_eq(&expected).into()
}

pub fn validate_setup_password(password: &str) -> Result<(), String> {
    let trimmed = password.trim();
    if trimmed.len() < 8 {
        return Err(
            "Password minimal 8 karakter agar aman dari serangan brute-force.".to_string(),
        );
    }
    if trimmed.len() > 128 {
        return Err("Password maksimal 128 karakter.".to_string());
    }
    if weak_passwords().contains(trimmed.to_ascii_lowercase().as_str()) {
        return Err(
            "Password terlalu umum/mudah ditebak. Gunakan kombinasi huruf, angka, atau simbol."
                .to_string(),
        );
    }
    Ok(())
}

pub fn is_valid_email(email: &str) -> bool {
    let trimmed = email.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !local.is_empty() && !domain.is_empty() && domain.contains('.') && !domain.contains('@')
}

pub fn timing_safe_eq(a: &str, b: &str) -> bool {
    let ha = Sha256::digest(a.as_bytes());
    let hb = Sha256::digest(b.as_bytes());
    bool::from(ha.ct_eq(&hb)) && a.len() == b.len()
}

pub fn is_same_origin_mutation(
    method: &str,
    origin_header: Option<&str>,
    host_header: Option<&str>,
    forwarded_host_header: Option<&str>,
) -> bool {
    let m = method.to_ascii_uppercase();
    if m == "GET" || m == "HEAD" || m == "OPTIONS" {
        return true;
    }
    let Some(raw_origin) = origin_header else {
        return true;
    };
    if raw_origin == "null" {
        return false;
    }
    let Some(raw_host) = forwarded_host_header.or(host_header) else {
        return false;
    };
    let expected_host = raw_host
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if expected_host.is_empty() {
        return false;
    }
    match Url::parse(raw_origin) {
        Ok(parsed) => {
            let origin_host = match (parsed.host_str(), parsed.port()) {
                (Some(h), Some(p)) => format!("{h}:{p}").to_ascii_lowercase(),
                (Some(h), None) => h.to_ascii_lowercase(),
                _ => return false,
            };
            origin_host == expected_host
        }
        Err(_) => false,
    }
}

pub fn is_authorized_internal_request(
    remote_ip: Option<IpAddr>,
    provided_token: Option<&str>,
    has_proxy_forwarding: bool,
    expected_token: &str,
) -> bool {
    let expected = expected_token.trim();
    if !expected.is_empty() {
        if let Some(tok) = provided_token {
            if !tok.trim().is_empty() && timing_safe_eq(tok.trim(), expected) {
                return true;
            }
        }
    }
    if !has_proxy_forwarding {
        if let Some(ip) = remote_ip {
            return match ip {
                IpAddr::V4(v4) => v4.is_loopback(),
                IpAddr::V6(v6) => {
                    v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
                }
            };
        }
    }
    false
}

pub fn build_session_cookie_header(
    cookie_name: &str,
    token: &str,
    max_age_sec: i64,
    is_https: bool,
) -> String {
    if is_https {
        format!(
            "{cookie_name}={token}; HttpOnly; Secure; SameSite=None; Partitioned; Path=/; Max-Age={max_age_sec}"
        )
    } else {
        format!(
            "{cookie_name}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age_sec}"
        )
    }
}

#[derive(Debug, Clone)]
pub struct RateLimitOutcome {
    pub allowed: bool,
    pub retry_after_sec: u64,
}

#[derive(Clone)]
pub struct RateLimiter {
    max_attempts: u32,
    window_ms: i64,
    entries: Arc<Mutex<HashMap<String, (u32, i64)>>>,
}

impl RateLimiter {
    pub fn new(max_attempts: u32, window_ms: i64) -> Self {
        Self {
            max_attempts,
            window_ms,
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn check_and_consume(&self, key: &str) -> RateLimitOutcome {
        self.check_and_consume_at(key, now_epoch_ms())
    }

    pub fn check_and_consume_at(&self, key: &str, now_ms: i64) -> RateLimitOutcome {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= 500 {
            map.retain(|_, (_, reset_at)| *reset_at > now_ms);
        }

        match map.get_mut(key) {
            Some((count, reset_at)) if *reset_at > now_ms => {
                if *count >= self.max_attempts {
                    let retry = ((*reset_at - now_ms + 999) / 1000).max(1) as u64;
                    RateLimitOutcome {
                        allowed: false,
                        retry_after_sec: retry,
                    }
                } else {
                    *count += 1;
                    let retry = ((*reset_at - now_ms + 999) / 1000).max(1) as u64;
                    RateLimitOutcome {
                        allowed: true,
                        retry_after_sec: retry,
                    }
                }
            }
            _ => {
                map.insert(key.to_string(), (1, now_ms + self.window_ms));
                RateLimitOutcome {
                    allowed: true,
                    retry_after_sec: ((self.window_ms + 999) / 1000).max(1) as u64,
                }
            }
        }
    }

    pub fn reset(&self, key: &str) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_node_scrypt_vector_compatibility() {
        // Dihasilkan langsung via Node.js: crypto.scryptSync('SekolahSMK2026!', '0123456789abcdef0123456789abcdef', 32)
        let node_hash = "0123456789abcdef0123456789abcdef:e1518bc1db7a0c82622e2a2b8a21eb924b4f818d88feb491ce0441d0230bfe03";
        assert!(verify_password("SekolahSMK2026!", Some(node_hash)));
        assert!(!verify_password("SalahPassword", Some(node_hash)));
        assert!(!verify_password("SekolahSMK2026!", Some("invalid")));
    }

    #[test]
    fn test_hash_and_verify_roundtrip() {
        let hashed = hash_password("SMK_Aman_2026!").unwrap();
        assert!(hashed.contains(':'));
        assert!(verify_password("SMK_Aman_2026!", Some(&hashed)));
        assert!(!verify_password("smk_aman_2026!", Some(&hashed)));
    }

    #[test]
    fn test_password_strength_validation() {
        assert!(validate_setup_password("1234567").is_err());
        assert!(validate_setup_password("admin123").is_err());
        assert!(validate_setup_password("Admin@SMK2026").is_ok());
    }

    #[test]
    fn test_same_origin_mutation_check() {
        assert!(is_same_origin_mutation("GET", Some("https://evil.com"), Some("absensi.sch.id"), None));
        assert!(is_same_origin_mutation("POST", None, Some("absensi.sch.id"), None));
        assert!(is_same_origin_mutation(
            "POST",
            Some("https://absensi.sch.id"),
            Some("127.0.0.1:3000"),
            Some("absensi.sch.id")
        ));
        assert!(!is_same_origin_mutation(
            "POST",
            Some("https://evil.com"),
            Some("absensi.sch.id"),
            None
        ));
    }

    #[test]
    fn test_rate_limiter_enforces_limit_and_reset() {
        let rl = RateLimiter::new(2, 60_000);
        assert!(rl.check_and_consume_at("1.2.3.4", 1000).allowed);
        assert!(rl.check_and_consume_at("1.2.3.4", 2000).allowed);
        let third = rl.check_and_consume_at("1.2.3.4", 3000);
        assert!(!third.allowed);
        rl.reset("1.2.3.4");
        assert!(rl.check_and_consume_at("1.2.3.4", 4000).allowed);
    }
}
