use axum::http::HeaderMap;
use brm_core::{now_ms, Config};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

pub const SESSION_COOKIE: &str = "brm_session";
const SESSION_TTL_MS: i64 = 7 * 24 * 3600 * 1000;

pub struct AuthService {
    user_hash: [u8; 32],
    pass_hash: [u8; 32],
    hmac_key: [u8; 32],
    login_attempts: Mutex<HashMap<String, (u32, i64)>>,
}

impl AuthService {
    pub fn new(cfg: &Config) -> Self {
        let user_hash = sha256_bytes(cfg.auth_user.as_bytes());
        let pass_hash = sha256_bytes(cfg.auth_password.as_bytes());
        let mut h = Sha256::new();
        h.update(b"brmplayer-session-v1:");
        h.update(&user_hash);
        h.update(b":");
        h.update(&pass_hash);
        let hmac_key: [u8; 32] = h.finalize().into();
        Self {
            user_hash,
            pass_hash,
            hmac_key,
            login_attempts: Mutex::new(HashMap::new()),
        }
    }

    pub fn verify_credentials(&self, user: &str, password: &str, ip_key: &str) -> Result<bool, &'static str> {
        let now = now_ms();
        {
            let mut map = self.login_attempts.lock().unwrap();
            let entry = map.entry(ip_key.to_string()).or_insert((0, now));
            if now - entry.1 > 60_000 {
                *entry = (0, now);
            }
            if entry.0 >= 10 {
                return Err("Demasiados intentos de inicio de sesión. Espera un minuto.");
            }
        }
        let uh = sha256_bytes(user.as_bytes());
        let ph = sha256_bytes(password.as_bytes());
        let ok = uh.ct_eq(&self.user_hash).unwrap_u8() == 1
            && ph.ct_eq(&self.pass_hash).unwrap_u8() == 1;
        if ok {
            self.login_attempts.lock().unwrap().remove(ip_key);
        } else {
            let mut map = self.login_attempts.lock().unwrap();
            let entry = map.entry(ip_key.to_string()).or_insert((0, now));
            entry.0 += 1;
        }
        Ok(ok)
    }

    pub fn create_session_token(&self) -> String {
        let exp = now_ms() + SESSION_TTL_MS;
        let payload = format!("v1.{exp}");
        let mut mac = HmacSha256::new_from_slice(&self.hmac_key).expect("hmac key");
        mac.update(payload.as_bytes());
        let sig = hex::encode(mac.finalize().into_bytes());
        format!("{payload}.{sig}")
    }

    pub fn verify_session_token(&self, token: &str) -> bool {
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() != 3 || parts[0] != "v1" {
            return false;
        }
        let Ok(exp) = parts[1].parse::<i64>() else {
            return false;
        };
        if exp < now_ms() {
            return false;
        }
        let Ok(provided_sig) = hex::decode(parts[2]) else {
            return false;
        };
        let payload = format!("{}.{}", parts[0], parts[1]);
        let mut mac = HmacSha256::new_from_slice(&self.hmac_key).expect("hmac key");
        mac.update(payload.as_bytes());
        let expected = mac.finalize().into_bytes();
        provided_sig.len() == expected.len() && provided_sig.ct_eq(&expected).unwrap_u8() == 1
    }

    pub fn is_authenticated(&self, headers: &HeaderMap) -> bool {
        let Some(cookie_hdr) = headers.get(axum::http::header::COOKIE).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        for pair in cookie_hdr.split(';') {
            let trimmed = pair.trim();
            if let Some(val) = trimmed.strip_prefix(&format!("{SESSION_COOKIE}=")) {
                if self.verify_session_token(val.trim()) {
                    return true;
                }
            }
        }
        false
    }
}

pub fn check_csrf(headers: &HeaderMap, allowed_origins: &[String]) -> bool {
    if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if site.eq_ignore_ascii_case("cross-site") {
            return false;
        }
    }
    let Some(origin) = headers.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    if allowed_origins.iter().any(|o| o.eq_ignore_ascii_case(origin)) {
        return true;
    }
    let Some(host) = headers.get(axum::http::header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let expected_http = format!("http://{host}");
    let expected_https = format!("https://{host}");
    origin.eq_ignore_ascii_case(&expected_http) || origin.eq_ignore_ascii_case(&expected_https)
}

pub fn valid_client_id(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-brdl-client")?.to_str().ok()?.trim();
    if raw.len() == 32 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(raw.to_ascii_lowercase())
    } else {
        None
    }
}

pub struct RateLimiter {
    window_ms: i64,
    limit: u32,
    buckets: Mutex<HashMap<String, (u32, i64)>>,
}

impl RateLimiter {
    pub fn new(window_ms: u64, limit: u32) -> Self {
        Self {
            window_ms: window_ms as i64,
            limit,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn allow(&self, key: &str) -> bool {
        let now = now_ms();
        let mut map = self.buckets.lock().unwrap();
        let entry = map.entry(key.to_string()).or_insert((0, now));
        if now - entry.1 >= self.window_ms {
            *entry = (1, now);
            return true;
        }
        if entry.0 >= self.limit {
            return false;
        }
        entry.0 += 1;
        true
    }
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(input);
    h.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use brm_core::config::ModeOverride;

    #[test]
    fn session_token_roundtrip_and_tamper_check() {
        let vars = vec![
            ("BRM_USER".into(), "brian".into()),
            ("BRM_PASSWORD".into(), "strongpassword123".into()),
            ("BRM_OUTPUT_DIR".into(), "/tmp/brm-o".into()),
            ("BRM_DATA_DIR".into(), "/tmp/brm-d".into()),
        ];
        let cfg = Config::from_pairs(&vars, Some(ModeOverride::Server), false).unwrap();
        let auth = AuthService::new(&cfg);
        let tok = auth.create_session_token();
        assert!(auth.verify_session_token(&tok));
        assert!(!auth.verify_session_token(&format!("{tok}x")));
    }
}
