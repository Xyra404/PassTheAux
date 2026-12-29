use std::env;

#[derive(Debug, Clone)]
pub struct Config {
    pub bind_addr: String,
    pub public_base_url: String,
    pub host_token: String,
    pub bridge_token: String,
    pub allowed_origins: Vec<String>,
    pub tidal_client_id: Option<String>,
    pub tidal_client_secret: Option<String>,
    pub tidal_country_code: String,
    pub max_queue_len: usize,
    pub add_cooldown_secs: u64,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let bind_addr = env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8787".to_string());
        let public_base_url = env::var("PUBLIC_BASE_URL")
            .unwrap_or_else(|_| "http://localhost:8787".to_string())
            .trim_end_matches('/')
            .to_string();

        let host_token = env::var("HOST_TOKEN")
            .map(|v| v.trim().to_string())
            .unwrap_or_default();
        if host_token.is_empty() {
            return Err("HOST_TOKEN must be set and non-empty".to_string());
        }

        let bridge_token = env::var("BRIDGE_TOKEN")
            .map(|v| v.trim().to_string())
            .unwrap_or_default();
        if bridge_token.is_empty() {
            return Err("BRIDGE_TOKEN must be set and non-empty".to_string());
        }

        let allowed_origins = env::var("ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let tidal_client_id = non_empty_env("TIDAL_CLIENT_ID");
        let tidal_client_secret = non_empty_env("TIDAL_CLIENT_SECRET");
        let tidal_country_code = env::var("TIDAL_COUNTRY_CODE")
            .map(|s| s.trim().to_uppercase())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "FR".to_string());

        let max_queue_len = env::var("MAX_QUEUE_LEN")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v > 0 && v <= 500)
            .unwrap_or(50);

        let add_cooldown_secs = env::var("ADD_COOLDOWN_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(2);

        Ok(Self {
            bind_addr,
            public_base_url,
            host_token,
            bridge_token,
            allowed_origins,
            tidal_client_id,
            tidal_client_secret,
            tidal_country_code,
            max_queue_len,
            add_cooldown_secs,
        })
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}