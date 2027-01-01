use reqwest::redirect::Policy;
use reqwest::Response;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::time::Duration;
use tracing::{debug, info};

const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/Xyra404/PassTheAux/releases/latest";
const RELEASES_PAGE_URL: &str = "https://github.com/Xyra404/PassTheAux/releases/latest";
const MAX_RELEASE_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_LOG_TAG_CHARS: usize = 64;

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
}

fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = without_v.split('+').next()?;
    if without_build.contains('-') {
        return None;
    }

    let mut parts = without_build.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }

    Some((major, minor, patch))
}

fn sanitize_for_log(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

async fn read_json_limited<T: DeserializeOwned>(
    mut resp: Response,
    max_bytes: usize,
) -> Result<T, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err("release response exceeded size limit".to_string());
        }
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("response read error: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err("release response exceeded size limit".to_string());
        }
        buf.extend_from_slice(&chunk);
    }

    serde_json::from_slice(&buf).map_err(|e| format!("JSON parse error: {e}"))
}

pub fn spawn_update_check() {
    let enabled = std::env::var("CHECK_FOR_UPDATES")
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
        .unwrap_or(true);

    if !enabled {
        return;
    }

    tokio::spawn(async move {
        let current_str = env!("CARGO_PKG_VERSION");
        let Some(current) = parse_version(current_str) else {
            debug!(
                version = current_str,
                "skipping update check: unparseable local version"
            );
            return;
        };

        let client = match reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .redirect(Policy::none())
            .user_agent(format!("passtheaux-server/{current_str}"))
            .build()
        {
            Ok(c) => c,
            Err(err) => {
                debug!(error = %err, "update check client build failed");
                return;
            }
        };

        let release = match client
            .get(LATEST_RELEASE_URL)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                match read_json_limited::<GitHubRelease>(resp, MAX_RELEASE_RESPONSE_BYTES).await {
                    Ok(data) => data,
                    Err(err) => {
                        debug!(error = %err, "update check JSON read failed");
                        return;
                    }
                }
            }
            Ok(resp) => {
                debug!(status = %resp.status(), "update check returned non-success status");
                return;
            }
            Err(err) => {
                debug!(error = %err, "update check request failed");
                return;
            }
        };

        let Some(latest) = parse_version(&release.tag_name) else {
            let safe_tag = sanitize_for_log(&release.tag_name, MAX_LOG_TAG_CHARS);
            debug!(
                tag = %safe_tag,
                "skipping update check: unparseable or pre-release remote tag"
            );
            return;
        };

        let latest_display = format!("v{}.{}.{}", latest.0, latest.1, latest.2);
        if latest > current {
            info!(
                current = %format!("v{current_str}"),
                latest = %latest_display,
                url = RELEASES_PAGE_URL,
                "Update available! Docker: `docker compose pull && docker compose up -d` | Binary: {RELEASES_PAGE_URL}"
            );
        } else {
            debug!(
                current = %current_str,
                latest = %latest_display,
                "server is up to date"
            );
        }
    });
}