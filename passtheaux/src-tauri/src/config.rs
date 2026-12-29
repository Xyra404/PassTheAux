use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub host_token: String,
    #[serde(default)]
    pub public_join_base_url: String,
    #[serde(default)]
    pub auto_connect: bool,
}

impl AppConfig {
    pub fn sanitized(&self) -> Self {
        Self {
            server_url: self.server_url.trim().trim_end_matches('/').to_string(),
            host_token: self.host_token.trim().to_string(),
            public_join_base_url: self
                .public_join_base_url
                .trim()
                .trim_end_matches('/')
                .to_string(),
            auto_connect: self.auto_connect,
        }
    }
}

pub fn config_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("Failed to resolve config directory: {e}"))?;
    Ok(dir.join("settings.json"))
}

pub fn load(path: &Path) -> AppConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return AppConfig::default();
    };
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str::<AppConfig>(clean).unwrap_or_default()
}

pub fn save(path: &Path, config: &AppConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create config directory: {e}"))?;
    }
    let json = serde_json::to_string_pretty(config)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    fs::write(path, json).map_err(|e| format!("Failed to write settings.json: {e}"))
}