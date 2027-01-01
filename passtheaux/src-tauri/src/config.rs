use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};
use url::Url;

const MAX_CONFIG_BYTES: u64 = 64 * 1024;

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
            server_url: sanitize_field(&self.server_url)
                .trim_end_matches('/')
                .to_string(),
            host_token: sanitize_field(&self.host_token),
            public_join_base_url: sanitize_field(&self.public_join_base_url)
                .trim_end_matches('/')
                .to_string(),
            auto_connect: self.auto_connect,
        }
    }
}

fn sanitize_field(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn validate_optional_url(raw: &str, allowed_schemes: &[&str], label: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Ok(());
    }
    let parsed = Url::parse(raw).map_err(|e| format!("Invalid {label}: {e}"))?;
    if !allowed_schemes.contains(&parsed.scheme()) {
        return Err(format!(
            "Unsupported scheme '{}' for {label}.",
            parsed.scheme()
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!("{label} must not contain embedded credentials."));
    }
    if parsed.fragment().is_some() {
        return Err(format!("{label} must not contain a URL fragment."));
    }
    if parsed.host().is_none() {
        return Err(format!("{label} must include a valid host."));
    }
    Ok(())
}

#[cfg(unix)]
fn tighten_dir_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(unix)]
fn tighten_file_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

pub fn config_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("Failed to resolve config directory: {e}"))?;
    Ok(dir.join("settings.json"))
}

pub fn load(path: &Path) -> AppConfig {
    let Ok(meta) = fs::metadata(path) else {
        return AppConfig::default();
    };
    if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        return AppConfig::default();
    }

    #[cfg(unix)]
    tighten_file_mode(path);

    let Ok(raw) = fs::read_to_string(path) else {
        return AppConfig::default();
    };
    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    serde_json::from_str::<AppConfig>(clean).unwrap_or_default()
}

pub fn save(path: &Path, config: &AppConfig) -> Result<(), String> {
    let clean = config.sanitized();
    validate_optional_url(
        &clean.server_url,
        &["https", "wss", "http", "ws"],
        "server URL",
    )?;
    validate_optional_url(
        &clean.public_join_base_url,
        &["https", "http"],
        "public join base URL",
    )?;

    let parent = path
        .parent()
        .ok_or_else(|| "Failed to resolve parent directory for settings.json".to_string())?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        if !parent.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|e| format!("Failed to create config directory: {e}"))?;
        }
        tighten_dir_mode(parent);
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create config directory: {e}"))?;
    }

    let json = serde_json::to_string_pretty(&clean)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.json");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = parent.join(format!(".{file_name}.tmp-{}-{nonce}", std::process::id()));

    let mut open_opts = OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o600);
    }

    let mut file = open_opts
        .open(&tmp_path)
        .map_err(|e| format!("Failed to create temporary config file: {e}"))?;

    let write_res = (|| -> Result<(), String> {
        file.write_all(json.as_bytes())
            .map_err(|e| format!("Failed to write settings.json: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Failed to flush settings.json: {e}"))?;
        Ok(())
    })();

    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    #[cfg(unix)]
    tighten_file_mode(&tmp_path);

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to replace settings.json: {e}"));
    }

    #[cfg(unix)]
    tighten_file_mode(path);

    Ok(())
}