use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use argon2::{Argon2, PasswordHash, PasswordVerifier};
use axum::http::{header, HeaderMap};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::OwnedSemaphorePermit;

use crate::config::Config;

pub const ADMIN_SESSION_COOKIE: &str = "pta_admin_session";
const MAX_ADMIN_SESSIONS: usize = 16;
const MAX_COOKIE_HEADER_BYTES: usize = 8192;
const MAX_SESSION_TOKEN_CHARS: usize = 64;

pub struct AdminSession {
    pub username: String,
    pub created_at: Instant,
    pub expires_at: Instant,
}

pub struct AdminIdentity {
    pub username: String,
    pub session_hash: [u8; 32],
}

pub struct AdminAuth {
    username: Option<String>,
    password_hash: Option<String>,
    session_ttl: Duration,
    sessions: Mutex<HashMap<[u8; 32], AdminSession>>,
}

impl AdminAuth {
    pub fn new(
        username: Option<String>,
        password_hash: Option<String>,
        session_ttl_secs: u64,
    ) -> Self {
        Self {
            username,
            password_hash,
            session_ttl: Duration::from_secs(session_ttl_secs),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub async fn verify_credentials(
        &self,
        username: &str,
        password: &str,
        hash_permit: OwnedSemaphorePermit,
    ) -> Result<bool, String> {
        let Some(expected_username) = self.username.as_deref() else {
            return Ok(false);
        };
        let Some(encoded_hash) = self.password_hash.clone() else {
            return Ok(false);
        };

        let provided_digest = Sha256::digest(username.as_bytes());
        let expected_digest = Sha256::digest(expected_username.as_bytes());
        let username_matches: bool = provided_digest
            .as_slice()
            .ct_eq(expected_digest.as_slice())
            .into();
        let password = password.to_owned();

        let password_matches = tokio::task::spawn_blocking(move || {
            let _hash_permit = hash_permit;
            let parsed = PasswordHash::new(&encoded_hash)
                .map_err(|_| "Configured admin password hash is invalid.".to_string())?;
            Ok::<bool, String>(
                Argon2::default()
                    .verify_password(password.as_bytes(), &parsed)
                    .is_ok(),
            )
        })
        .await
        .map_err(|err| format!("Admin password verification task failed: {err}"))??;

        Ok(username_matches & password_matches)
    }

    pub fn create_session(&self, username: &str) -> (String, [u8; 32]) {
        let raw_token: [u8; 32] = rand::random();
        let session_hash: [u8; 32] = Sha256::digest(raw_token).into();
        let now = Instant::now();
        let expires_at = now.checked_add(self.session_ttl).unwrap_or(now);

        let mut sessions = self.sessions.lock().unwrap_or_else(|err| err.into_inner());
        sessions.retain(|_, session| session.expires_at > now);
        if sessions.len() >= MAX_ADMIN_SESSIONS {
            if let Some(oldest_hash) = sessions
                .iter()
                .min_by_key(|(_, session)| session.created_at)
                .map(|(hash, _)| *hash)
            {
                sessions.remove(&oldest_hash);
            }
        }
        sessions.insert(
            session_hash,
            AdminSession {
                username: username.to_string(),
                created_at: now,
                expires_at,
            },
        );

        (encode_token(&raw_token), session_hash)
    }

    pub fn validate_session(&self, token: &str) -> Option<AdminIdentity> {
        let session_hash = session_hash_from_token(token)?;
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap_or_else(|err| err.into_inner());
        let session = sessions.get(&session_hash)?;
        if session.expires_at <= now {
            sessions.remove(&session_hash);
            return None;
        }
        Some(AdminIdentity {
            username: session.username.clone(),
            session_hash,
        })
    }

    pub fn revoke_session(&self, token: &str) -> Option<[u8; 32]> {
        let session_hash = session_hash_from_token(token)?;
        let mut sessions = self.sessions.lock().unwrap_or_else(|err| err.into_inner());
        sessions.remove(&session_hash).map(|_| session_hash)
    }

    pub fn is_session_active(&self, session_hash: &[u8; 32]) -> bool {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap_or_else(|err| err.into_inner());
        if sessions
            .get(session_hash)
            .is_some_and(|session| session.expires_at > now)
        {
            return true;
        }
        sessions.remove(session_hash);
        false
    }

    pub fn drain_expired_sessions(&self) -> Vec<[u8; 32]> {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap_or_else(|err| err.into_inner());
        let expired: Vec<_> = sessions
            .iter()
            .filter_map(|(hash, session)| (session.expires_at <= now).then_some(*hash))
            .collect();
        for hash in &expired {
            sessions.remove(hash);
        }
        expired
    }
}

pub fn extract_session_cookie(headers: &HeaderMap, cookie_name: &str) -> Option<String> {
    let mut found = None;
    for header_value in headers.get_all(header::COOKIE).iter() {
        let raw = header_value.to_str().ok()?;
        if raw.len() > MAX_COOKIE_HEADER_BYTES {
            return None;
        }
        for part in raw.split(';') {
            let (name, value) = match part.trim().split_once('=') {
                Some(pair) => pair,
                None => continue,
            };
            if name.trim() != cookie_name {
                continue;
            }
            if found.is_some() {
                return None;
            }
            let value = value.trim();
            if value.len() != MAX_SESSION_TOKEN_CHARS
                || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return None;
            }
            found = Some(value.to_string());
        }
    }
    found
}

pub fn check_admin_origin(headers: &HeaderMap, config: &Config) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return false;
    };
    if origins.next().is_some() {
        return false;
    }
    origin
        .to_str()
        .is_ok_and(|value| config.is_origin_allowed(value))
}

pub fn check_csrf_header(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all("x-requested-with").iter();
    let Some(value) = values.next() else {
        return false;
    };
    values.next().is_none()
        && value
            .to_str()
            .is_ok_and(|value| value == "PassTheAux-Admin")
}

pub fn session_hash_from_token(token: &str) -> Option<[u8; 32]> {
    if token.len() != MAX_SESSION_TOKEN_CHARS {
        return None;
    }
    let mut raw = [0u8; 32];
    for (index, pair) in token.as_bytes().chunks_exact(2).enumerate() {
        let high = (pair[0] as char).to_digit(16)? as u8;
        let low = (pair[1] as char).to_digit(16)? as u8;
        raw[index] = (high << 4) | low;
    }
    Some(Sha256::digest(raw).into())
}

fn encode_token(raw_token: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut token = String::with_capacity(MAX_SESSION_TOKEN_CHARS);
    for byte in raw_token {
        token.push(HEX[(byte >> 4) as usize] as char);
        token.push(HEX[(byte & 0x0f) as usize] as char);
    }
    token
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use argon2::password_hash::{PasswordHasher, SaltString};
    use argon2::Argon2;
    use axum::http::{HeaderMap, HeaderValue};
    use tokio::sync::Semaphore;

    use super::{extract_session_cookie, AdminAuth, ADMIN_SESSION_COOKIE};

    #[test]
    fn generated_session_token_is_hex_and_revocable() {
        let auth = AdminAuth::new(Some("admin".into()), Some("unused".into()), 300);
        let (token, hash) = auth.create_session("admin");
        assert_eq!(token.len(), 64);
        assert!(token
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));

        let identity = auth.validate_session(&token).unwrap();
        assert_eq!(identity.username, "admin");
        assert_eq!(identity.session_hash, hash);
        assert!(auth.is_session_active(&hash));
        assert_eq!(auth.revoke_session(&token), Some(hash));
        assert!(auth.validate_session(&token).is_none());
    }

    #[test]
    fn duplicate_session_cookies_are_rejected() {
        let mut headers = HeaderMap::new();
        headers.append(
            "cookie",
            HeaderValue::from_static("other=value; pta_admin_session=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        );
        assert_eq!(
            extract_session_cookie(&headers, ADMIN_SESSION_COOKIE),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())
        );

        headers.append(
            "cookie",
            HeaderValue::from_static("pta_admin_session=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        );
        assert!(extract_session_cookie(&headers, ADMIN_SESSION_COOKIE).is_none());
    }

    #[test]
    fn expired_sessions_are_removed_on_validation_and_drain() {
        let auth = AdminAuth::new(Some("admin".into()), Some("unused".into()), 300);
        let (token, hash) = auth.create_session("admin");
        {
            let mut sessions = auth.sessions.lock().unwrap();
            sessions.get_mut(&hash).unwrap().expires_at =
                std::time::Instant::now() - std::time::Duration::from_secs(1);
        }
        assert!(auth.validate_session(&token).is_none());
        assert!(auth.drain_expired_sessions().is_empty());

        let (second_token, second_hash) = auth.create_session("admin");
        {
            let mut sessions = auth.sessions.lock().unwrap();
            sessions.get_mut(&second_hash).unwrap().expires_at =
                std::time::Instant::now() - std::time::Duration::from_secs(1);
        }
        assert_eq!(auth.drain_expired_sessions(), vec![second_hash]);
        assert!(auth.validate_session(&second_token).is_none());
    }

    #[tokio::test]
    async fn credential_verification_checks_password_even_for_wrong_username() {
        let salt = SaltString::encode_b64(b"test salt").unwrap();
        let password_hash = Argon2::default()
            .hash_password(b"correct-password", &salt)
            .unwrap()
            .to_string();
        let auth = AdminAuth::new(Some("admin".into()), Some(password_hash), 300);
        let slots = Arc::new(Semaphore::new(1));

        assert!(auth
            .verify_credentials(
                "admin",
                "correct-password",
                slots.clone().try_acquire_owned().unwrap(),
            )
            .await
            .unwrap());
        assert!(!auth
            .verify_credentials(
                "wrong-user",
                "correct-password",
                slots.clone().try_acquire_owned().unwrap(),
            )
            .await
            .unwrap());
        assert!(!auth
            .verify_credentials(
                "admin",
                "wrong-password",
                slots.try_acquire_owned().unwrap(),
            )
            .await
            .unwrap());
    }
}
