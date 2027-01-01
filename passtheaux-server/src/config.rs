use std::collections::HashSet;
use std::env;
use std::fmt;

use argon2::PasswordHash;
use reqwest::Url;

const MIN_TOKEN_LEN: usize = 32;
const MIN_TOKEN_DISTINCT_CHARS: usize = 6;
const DEFAULT_MAX_GUESTS: usize = 100;
const MAX_ALLOWED_COOLDOWN_SECS: u64 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustedProxyHeader {
    CfConnectingIp,
    XRealIp,
    XForwardedFor,
}

#[derive(Clone)]
pub struct Config {
    pub bind_addr: String,
    pub public_base_url: String,
    pub host_token: String,
    pub bridge_token: String,
    pub allowed_origins: Vec<String>,
    pub trust_proxy: bool,
    pub trusted_proxy_header: Option<TrustedProxyHeader>,
    pub trusted_proxy_hops: usize,
    pub max_guests: usize,
    pub tidal_client_id: Option<String>,
    pub tidal_client_secret: Option<String>,
    pub tidal_country_code: String,
    pub max_queue_len: usize,
    pub add_cooldown_secs: u64,
    pub admin_username: Option<String>,
    pub admin_password_hash: Option<String>,
    pub admin_session_ttl_secs: u64,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("bind_addr", &self.bind_addr)
            .field("public_base_url", &self.public_base_url)
            .field("host_token", &"<redacted>")
            .field("bridge_token", &"<redacted>")
            .field("allowed_origins", &self.allowed_origins)
            .field("trust_proxy", &self.trust_proxy)
            .field("trusted_proxy_header", &self.trusted_proxy_header)
            .field("trusted_proxy_hops", &self.trusted_proxy_hops)
            .field("max_guests", &self.max_guests)
            .field("tidal_client_id", &self.tidal_client_id)
            .field(
                "tidal_client_secret",
                &self.tidal_client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("tidal_country_code", &self.tidal_country_code)
            .field("max_queue_len", &self.max_queue_len)
            .field("add_cooldown_secs", &self.add_cooldown_secs)
            .field("admin_username", &self.admin_username)
            .field(
                "admin_password_hash",
                &self.admin_password_hash.as_ref().map(|_| "<redacted>"),
            )
            .field("admin_session_ttl_secs", &self.admin_session_ttl_secs)
            .finish()
    }
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let bind_addr = env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8787".to_string());
        let public_base_url = env::var("PUBLIC_BASE_URL")
            .unwrap_or_else(|_| "http://localhost:8787".to_string())
            .trim()
            .trim_end_matches('/')
            .to_string();
        validate_public_base_url(&public_base_url)?;

        let allow_weak_tokens = parse_bool_env("ALLOW_WEAK_TOKENS", false)?;

        let host_token = env::var("HOST_TOKEN")
            .map(|v| v.trim().to_string())
            .unwrap_or_default();
        validate_token("HOST_TOKEN", &host_token, allow_weak_tokens)?;

        let bridge_token = env::var("BRIDGE_TOKEN")
            .map(|v| v.trim().to_string())
            .unwrap_or_default();
        validate_token("BRIDGE_TOKEN", &bridge_token, allow_weak_tokens)?;

        if host_token == bridge_token {
            return Err("HOST_TOKEN and BRIDGE_TOKEN must be distinct".to_string());
        }

        let mut allowed_origins = Vec::new();
        for entry in env::var("ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            if entry == "*" {
                return Err("ALLOWED_ORIGINS must not contain wildcard '*'".to_string());
            }
            let normalized = parse_origin(entry)
                .map_err(|e| format!("Invalid entry in ALLOWED_ORIGINS ('{entry}'): {e}"))?;
            if !allowed_origins.contains(&normalized) {
                allowed_origins.push(normalized);
            }
        }

        let trust_proxy = parse_bool_env("TRUST_PROXY", false)?;
        let trusted_proxy_header = match non_empty_env("TRUST_PROXY_HEADER")
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None | Some("none") => None,
            Some("cf-connecting-ip") => Some(TrustedProxyHeader::CfConnectingIp),
            Some("x-real-ip") => Some(TrustedProxyHeader::XRealIp),
            Some("x-forwarded-for") => Some(TrustedProxyHeader::XForwardedFor),
            Some(_) => {
                return Err(
                    "TRUST_PROXY_HEADER must be cf-connecting-ip, x-real-ip, x-forwarded-for, or none"
                        .to_string(),
                );
            }
        };
        if trust_proxy && trusted_proxy_header.is_none() {
            return Err(
                "TRUST_PROXY=true requires TRUST_PROXY_HEADER to select a trusted ingress header"
                    .to_string(),
            );
        }
        let trusted_proxy_hops = if trusted_proxy_header == Some(TrustedProxyHeader::XForwardedFor)
        {
            let raw = non_empty_env("TRUST_PROXY_HOPS").ok_or_else(|| {
                "TRUST_PROXY_HEADER=x-forwarded-for requires TRUST_PROXY_HOPS".to_string()
            })?;
            let hops = raw
                .parse::<usize>()
                .map_err(|_| "TRUST_PROXY_HOPS must be a positive integer".to_string())?;
            if hops == 0 {
                return Err("TRUST_PROXY_HOPS must be a positive integer".to_string());
            }
            hops
        } else {
            0
        };

        let max_guests = parse_bounded_usize_env("MAX_GUESTS", DEFAULT_MAX_GUESTS, 1, 1000)?;

        let tidal_client_id = non_empty_env("TIDAL_CLIENT_ID");
        let tidal_client_secret = non_empty_env("TIDAL_CLIENT_SECRET");
        let tidal_country_code = match non_empty_env("TIDAL_COUNTRY_CODE") {
            Some(country)
                if country.len() == 2 && country.bytes().all(|byte| byte.is_ascii_alphabetic()) =>
            {
                country.to_ascii_uppercase()
            }
            Some(_) => {
                return Err("TIDAL_COUNTRY_CODE must contain exactly two ASCII letters".to_string());
            }
            None => "FR".to_string(),
        };

        let max_queue_len = parse_bounded_usize_env("MAX_QUEUE_LEN", 50, 1, 500)?;

        let add_cooldown_secs =
            parse_bounded_u64_env("ADD_COOLDOWN_SECS", 2, 0, MAX_ALLOWED_COOLDOWN_SECS)?;

        let admin_username = non_empty_env("ADMIN_USERNAME");
        let admin_password_hash = non_empty_env("ADMIN_PASSWORD_HASH");
        match (&admin_username, &admin_password_hash) {
            (None, None) => {}
            (Some(username), Some(password_hash)) => {
                if username.chars().count() > 64
                    || username
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(
                        "ADMIN_USERNAME must be at most 64 characters and contain no whitespace or control characters"
                            .to_string(),
                    );
                }
                let parsed = PasswordHash::new(password_hash).map_err(|_| {
                    "ADMIN_PASSWORD_HASH must be a valid Argon2id PHC hash".to_string()
                })?;
                if parsed.algorithm.as_str() != "argon2id"
                    || parsed.version != Some(19)
                    || parsed.hash.is_none()
                    || !Self::has_secure_argon2_params(&parsed.params.to_string())
                {
                    return Err(
                        "ADMIN_PASSWORD_HASH must use Argon2id v=19 with m>=19456, t>=2, and p>=1"
                            .to_string(),
                    );
                }
            }
            _ => {
                return Err(
                    "ADMIN_USERNAME and ADMIN_PASSWORD_HASH must both be set or both be empty"
                        .to_string(),
                );
            }
        }
        let admin_session_ttl_secs =
            parse_bounded_u64_env("ADMIN_SESSION_TTL_SECS", 86_400, 300, 604_800)?;

        Ok(Self {
            bind_addr,
            public_base_url,
            host_token,
            bridge_token,
            allowed_origins,
            trust_proxy,
            trusted_proxy_header,
            trusted_proxy_hops,
            max_guests,
            tidal_client_id,
            tidal_client_secret,
            tidal_country_code,
            max_queue_len,
            add_cooldown_secs,
            admin_username,
            admin_password_hash,
            admin_session_ttl_secs,
        })
    }

    pub fn admin_enabled(&self) -> bool {
        self.admin_username.is_some() && self.admin_password_hash.is_some()
    }

    pub fn public_origin(&self) -> Option<String> {
        let url = Url::parse(&self.public_base_url).ok()?;
        let origin = url.origin();
        origin.is_tuple().then(|| origin.ascii_serialization())
    }

    fn has_secure_argon2_params(params: &str) -> bool {
        let mut memory = None;
        let mut iterations = None;
        let mut parallelism = None;
        for pair in params.split(',') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            match key {
                "m" => memory = value.parse::<u32>().ok(),
                "t" => iterations = value.parse::<u32>().ok(),
                "p" => parallelism = value.parse::<u32>().ok(),
                _ => {}
            }
        }
        memory.is_some_and(|v| v >= 19_456)
            && iterations.is_some_and(|v| v >= 2)
            && parallelism.is_some_and(|v| v >= 1)
    }

    pub fn is_origin_allowed(&self, raw_origin: &str) -> bool {
        let Ok(normalized) = parse_origin(raw_origin.trim()) else {
            return false;
        };
        if self.public_origin().as_deref() == Some(normalized.as_str()) {
            return true;
        }
        self.allowed_origins
            .iter()
            .any(|allowed| allowed == &normalized)
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_bool_env(name: &str, default: bool) -> Result<bool, String> {
    let Some(raw) = non_empty_env(name) else {
        return Ok(default);
    };
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(format!(
            "{name} must be a boolean value (true/false or 1/0)"
        )),
    }
}

fn parse_bounded_usize_env(
    name: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, String> {
    let Some(raw) = non_empty_env(name) else {
        return Ok(default);
    };
    let value = raw
        .parse::<usize>()
        .map_err(|_| format!("{name} must be an integer between {min} and {max}"))?;
    if !(min..=max).contains(&value) {
        return Err(format!("{name} must be between {min} and {max}"));
    }
    Ok(value)
}

fn parse_bounded_u64_env(name: &str, default: u64, min: u64, max: u64) -> Result<u64, String> {
    let Some(raw) = non_empty_env(name) else {
        return Ok(default);
    };
    let value = raw
        .parse::<u64>()
        .map_err(|_| format!("{name} must be an integer between {min} and {max}"))?;
    if !(min..=max).contains(&value) {
        return Err(format!("{name} must be between {min} and {max}"));
    }
    Ok(value)
}

fn validate_token(name: &str, value: &str, allow_weak: bool) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{name} must be set and non-empty"));
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "{name} must not contain whitespace or control characters"
        ));
    }
    if !allow_weak {
        if value.chars().count() < MIN_TOKEN_LEN {
            return Err(format!(
                "{name} must be at least {MIN_TOKEN_LEN} characters (set ALLOW_WEAK_TOKENS=1 only for local dev)"
            ));
        }
        if is_placeholder_token(value) {
            return Err(format!("{name} appears to be a default placeholder value"));
        }
        let distinct: HashSet<char> = value.chars().collect();
        if distinct.len() < MIN_TOKEN_DISTINCT_CHARS {
            return Err(format!("{name} has too little character diversity"));
        }
    }
    Ok(())
}

fn is_placeholder_token(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "changeme"
            | "change-me"
            | "change_me"
            | "replace-me"
            | "replace_me"
            | "secret"
            | "token"
            | "password"
            | "example"
            | "placeholder"
            | "todo"
    ) || lower.starts_with("change-me-")
        || lower.starts_with("change_me_")
        || lower.starts_with("replace-me-")
        || lower.starts_with("replace_me_")
        || lower.starts_with("your-")
        || lower.starts_with("your_")
}

fn validate_public_base_url(raw: &str) -> Result<(), String> {
    let url = Url::parse(raw).map_err(|e| format!("PUBLIC_BASE_URL is not a valid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("PUBLIC_BASE_URL must use http:// or https://".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("PUBLIC_BASE_URL must not contain embedded credentials".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("PUBLIC_BASE_URL must not contain a query string or fragment".to_string());
    }
    if !url.origin().is_tuple() {
        return Err("PUBLIC_BASE_URL must include a valid host".to_string());
    }
    Ok(())
}

fn parse_origin(raw: &str) -> Result<String, String> {
    let url = Url::parse(raw).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("scheme must be http or https".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not contain credentials".to_string());
    }
    if (!url.path().is_empty() && url.path() != "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("must contain only scheme, host, and optional port".to_string());
    }
    let origin = url.origin();
    if !origin.is_tuple() {
        return Err("must include a valid host".to_string());
    }
    Ok(origin.ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn argon2id_policy_rejects_weak_cost_parameters() {
        assert!(Config::has_secure_argon2_params("m=19456,t=2,p=1"));
        assert!(!Config::has_secure_argon2_params("m=19455,t=2,p=1"));
        assert!(!Config::has_secure_argon2_params("m=19456,t=1,p=1"));
        assert!(!Config::has_secure_argon2_params("m=19456,t=2,p=0"));
    }
}
