use serde::Deserialize;
use std::time::Duration;
use tracing::{debug, info};

const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/Xyra404/PassTheAux/releases/latest";
const RELEASES_PAGE_URL: &str = "https://github.com/Xyra404/PassTheAux/releases/latest";

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
}

fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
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
            debug!(version = current_str, "skipping update check: unparseable local version");
            return;
        };

        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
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
            Ok(resp) if resp.status().is_success() => match resp.json::<GitHubRelease>().await {
                Ok(data) => data,
                Err(err) => {
                    debug!(error = %err, "update check JSON parse failed");
                    return;
                }
            },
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
            debug!(tag = %release.tag_name, "skipping update check: unparseable remote tag");
            return;
        };

        if latest > current {
            info!(
                current = %format!("v{current_str}"),
                latest = %release.tag_name,
                url = RELEASES_PAGE_URL,
                "Update available! Docker: `docker compose pull && docker compose up -d` | Binary: {RELEASES_PAGE_URL}"
            );
        } else {
            debug!(current = %current_str, latest = %release.tag_name, "server is up to date");
        }
    });
}