use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{header, HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::state::ip_rate_key;

pub const ADMIN_COOKIE_NAME: &str = "pta_admin_session";
pub const ADMIN_CSRF_HEADER: &str = "x-requested-with";
pub const ADMIN_CSRF_VALUE: &str = "PassTheAux-Admin";

const MAX_ADMIN_SESSIONS: usize = 16;
const MAX_COOKIE_TOKEN_LEN: usize = 256;
const LOGIN_MAX_FAILURES: usize = 10;
const LOGIN_LOCKOUT_WINDOW: Duration = Duration::from_secs(15 * 60);
const LOGIN_FAILURE_IDLE_RESET: Duration = Duration::from_secs(15 * 60);
const MAX_FAILURE_KEYS: usize = 2048;

pub fn constant_time_hash_eq(provided: &str, expected: &str) -> bool {
    let provided_hash = Sha256::digest(provided.as_bytes());
    let expected_hash = Sha256::digest(expected.as_bytes());
    provided_hash
        .as_slice()
        .ct_eq(expected_hash.as_slice())
        .into()
}

pub fn hash_session_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn generate_session_token() -> String {
    let bytes: [u8; 32] = rand::random();
    let mut out = String::with_capacity(64);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Returns the cookie value only if it appears exactly once across all Cookie headers.
pub fn extract_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut found: Option<&'a str> = None;
    for value in headers.get_all(header::COOKIE).iter() {
        let raw = value.to_str().ok()?;
        for part in raw.split(';') {
            let trimmed = part.trim();
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            if k.trim() != name {
                continue;
            }
            if found.is_some() {
                return None;
            }
            let val = v.trim();
            if val.is_empty()
                || val.len() > MAX_COOKIE_TOKEN_LEN
                || val.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return None;
            }
            found = Some(val);
        }
    }
    found
}

pub fn build_session_cookie(token: &str, max_age_secs: u64, secure: bool) -> HeaderValue {
    let secure_attr = if secure { "; Secure" } else { "" };
    let val = format!(
        "{ADMIN_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age_secs}{secure_attr}"
    );
    HeaderValue::from_str(&val).expect("session cookie must be valid ASCII")
}

pub fn clear_session_cookie(secure: bool) -> HeaderValue {
    let secure_attr = if secure { "; Secure" } else { "" };
    let val = format!(
        "{ADMIN_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{secure_attr}"
    );
    HeaderValue::from_str(&val).expect("clear cookie must be valid ASCII")
}

#[derive(Clone, Debug)]
pub struct AdminSession {
    pub username: String,
    pub ip: IpAddr,
    pub expires_at: Instant,
}

pub struct AdminSessionStore {
    sessions: Mutex<HashMap<[u8; 32], AdminSession>>,
}

impl Default for AdminSessionStore {
    fn default() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }
}

impl AdminSessionStore {
    pub fn create(&self, username: String, ip: IpAddr, ttl: Duration) -> (String, [u8; 32]) {
        let token = generate_session_token();
        let hash = hash_session_token(&token);
        let now = Instant::now();
        let expires_at = now.checked_add(ttl).unwrap_or(now);

        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.retain(|_, s| s.expires_at > now);

        if sessions.len() >= MAX_ADMIN_SESSIONS {
            if let Some(oldest_key) = sessions
                .iter()
                .min_by_key(|(_, s)| s.expires_at)
                .map(|(k, _)| *k)
            {
                sessions.remove(&oldest_key);
            }
        }

        sessions.insert(
            hash,
            AdminSession {
                username,
                ip,
                expires_at,
            },
        );
        (token, hash)
    }

    pub fn validate(&self, token: &str) -> Option<([u8; 32], AdminSession)> {
        let hash = hash_session_token(token);
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let entry = sessions.get(&hash)?;
        if entry.expires_at <= now {
            sessions.remove(&hash);
            return None;
        }
        Some((hash, entry.clone()))
    }

    pub fn is_hash_valid(&self, hash: &[u8; 32]) -> bool {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        match sessions.get(hash) {
            Some(entry) if entry.expires_at > now => true,
            Some(_) => {
                sessions.remove(hash);
                false
            }
            None => false,
        }
    }

    pub fn revoke(&self, token: &str) -> Option<[u8; 32]> {
        let hash = hash_session_token(token);
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.remove(&hash).map(|_| hash)
    }
}

struct FailureEntry {
    failures: usize,
    locked_until: Option<Instant>,
    last_attempt: Instant,
}

pub struct LoginFailureTracker {
    entries: Mutex<HashMap<IpAddr, FailureEntry>>,
}

impl Default for LoginFailureTracker {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }
}

impl LoginFailureTracker {
    pub fn check_locked(&self, ip: IpAddr) -> Option<u64> {
        let key = ip_rate_key(ip);
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = entries.get_mut(&key)?;
        if let Some(until) = entry.locked_until {
            if until > now {
                return Some(until.saturating_duration_since(now).as_secs().max(1));
            }
            entry.locked_until = None;
            entry.failures = 0;
        }
        None
    }

    pub fn record_failure(&self, ip: IpAddr) -> Option<u64> {
        let key = ip_rate_key(ip);
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());

        if !entries.contains_key(&key) && entries.len() >= MAX_FAILURE_KEYS {
            entries.retain(|_, e| {
                e.locked_until.is_some_and(|u| u > now)
                    || now.saturating_duration_since(e.last_attempt) < LOGIN_FAILURE_IDLE_RESET
            });
            if entries.len() >= MAX_FAILURE_KEYS {
                if let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, e)| e.last_attempt)
                    .map(|(k, _)| *k)
                {
                    entries.remove(&oldest);
                }
            }
        }

        let entry = entries.entry(key).or_insert(FailureEntry {
            failures: 0,
            locked_until: None,
            last_attempt: now,
        });

        if let Some(until) = entry.locked_until {
            if until > now {
                return Some(until.saturating_duration_since(now).as_secs().max(1));
            }
            entry.locked_until = None;
            entry.failures = 0;
        } else if now.saturating_duration_since(entry.last_attempt) >= LOGIN_FAILURE_IDLE_RESET {
            entry.failures = 0;
        }

        entry.last_attempt = now;
        entry.failures += 1;

        if entry.failures >= LOGIN_MAX_FAILURES {
            entry.failures = 0;
            entry.locked_until = Some(now + LOGIN_LOCKOUT_WINDOW);
            return Some(LOGIN_LOCKOUT_WINDOW.as_secs());
        }
        None
    }

    pub fn clear(&self, ip: IpAddr) {
        let key = ip_rate_key(ip);
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.remove(&key);
    }
}