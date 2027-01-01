use reqwest::Url;
use serde::{Deserialize, Deserializer, Serialize};

const MAX_TRACK_ID_CHARS: usize = 64;
const MAX_ID_CHARS: usize = 64;
const MAX_METADATA_CHARS: usize = 120;
const MAX_NAME_CHARS: usize = 32;
const MAX_CLIENT_ID_CHARS: usize = 64;
const MAX_ACTION_CHARS: usize = 64;
const MAX_ERROR_CHARS: usize = 200;
const MAX_COVER_URL_LEN: usize = 512;
const MAX_DURATION_MS: u64 = 6 * 60 * 60 * 1000;

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_cover_url(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() || trimmed.len() > MAX_COVER_URL_LEN {
        return None;
    }
    let parsed = Url::parse(&trimmed).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "resources.tidal.com" || host.ends_with(".tidal.com") {
        Some(parsed.to_string())
    } else {
        None
    }
}

fn sanitize_track(track: &mut Track) {
    track.track_id = track
        .track_id
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(MAX_TRACK_ID_CHARS)
        .collect();
    track.title = sanitize_text(&track.title, MAX_METADATA_CHARS);
    if track.title.is_empty() {
        track.title = "Unknown Title".to_string();
    }
    track.artist = sanitize_text(&track.artist, MAX_METADATA_CHARS);
    if track.artist.is_empty() {
        track.artist = "Unknown Artist".to_string();
    }
    track.album = track
        .album
        .as_deref()
        .map(|s| sanitize_text(s, MAX_METADATA_CHARS))
        .filter(|s| !s.is_empty());
    track.cover_url = sanitize_cover_url(track.cover_url.take());
    track.duration_ms = track.duration_ms.min(MAX_DURATION_MS);
    track.added_by = track
        .added_by
        .as_deref()
        .map(|s| sanitize_text(s, MAX_NAME_CHARS))
        .filter(|s| !s.is_empty());
    track.queue_item_id = track
        .queue_item_id
        .as_deref()
        .map(|s| sanitize_text(s, MAX_ID_CHARS))
        .filter(|s| !s.is_empty());
}

fn deserialize_sanitized_now_playing<'de, D>(
    deserializer: D,
) -> Result<Option<NowPlaying>, D::Error>
where
    D: Deserializer<'de>,
{
    let mut opt = Option::<NowPlaying>::deserialize(deserializer)?;
    if let Some(np) = opt.as_mut() {
        sanitize_track(&mut np.track);
        np.progress_ms = if np.track.duration_ms > 0 {
            np.progress_ms.min(np.track.duration_ms)
        } else {
            np.progress_ms.min(MAX_DURATION_MS)
        };
    }
    Ok(opt)
}

fn deserialize_clamped_ms<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(u64::deserialize(deserializer)?.min(MAX_DURATION_MS))
}

fn deserialize_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(sanitize_text(&String::deserialize(deserializer)?, MAX_ID_CHARS))
}

fn deserialize_opt_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|s| sanitize_text(&s, MAX_ID_CHARS))
        .filter(|s| !s.is_empty()))
}

fn deserialize_action<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(sanitize_text(
        &String::deserialize(deserializer)?,
        MAX_ACTION_CHARS,
    ))
}

fn deserialize_opt_error<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|s| sanitize_text(&s, MAX_ERROR_CHARS))
        .filter(|s| !s.is_empty()))
}

fn deserialize_opt_name<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|s| sanitize_text(&s, MAX_NAME_CHARS))
        .filter(|s| !s.is_empty()))
}

fn deserialize_opt_client_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|s| sanitize_text(&s, MAX_CLIENT_ID_CHARS))
        .filter(|s| !s.is_empty()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub cover_url: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    pub added_by: Option<String>,
    pub queue_item_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlaying {
    pub track: Track,
    #[serde(default)]
    pub progress_ms: u64,
    pub is_playing: bool,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub seek_revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomState {
    pub room_code: Option<String>,
    pub join_url: Option<String>,
    pub locked: bool,
    pub bridge_connected: bool,
    pub guest_count: u32,
    pub now_playing: Option<NowPlaying>,
    pub queue: Vec<Track>,
}

/// Server -> Host / Bridge / Guest WebSocket messages
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    StateSync {
        state: RoomState,
    },
    Error {
        message: String,
    },
    Pong,
    AuthOk,
    CmdQueueAdd {
        #[serde(rename = "trackId")]
        track_id: String,
        #[serde(rename = "queueItemId")]
        queue_item_id: String,
    },
    CmdQueueRemove {
        #[serde(rename = "trackId")]
        track_id: String,
        #[serde(rename = "queueItemId")]
        queue_item_id: String,
    },
    CmdSkip,
    CmdTogglePlay,
    #[allow(dead_code)]
    CmdPause,
    #[allow(dead_code)]
    CmdPlay,
    CmdRequestSync,
}

impl ServerMessage {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            r#"{"type":"error","message":"serialization failed"}"#.to_string()
        })
    }
}

/// Host (Tauri) -> Server WebSocket messages
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostCommand {
    StartRoom,
    EndRoom,
    RegenerateCode,
    SetLocked {
        locked: bool,
    },
    RemoveTrack {
        #[serde(rename = "queueItemId", deserialize_with = "deserialize_id")]
        queue_item_id: String,
    },
    ClearQueue,
    Skip,
    TogglePlay,
    RequestSync,
    Ping,
}

/// Bridge (TidaLuna plugin) -> Server WebSocket messages
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeEvent {
    Auth {
        token: String,
    },
    Ping,
    NowPlaying {
        #[serde(
            default,
            rename = "nowPlaying",
            deserialize_with = "deserialize_sanitized_now_playing"
        )]
        now_playing: Option<NowPlaying>,
    },
    PlaybackState {
        #[serde(rename = "isPlaying")]
        is_playing: bool,
        #[serde(rename = "progressMs", deserialize_with = "deserialize_clamped_ms")]
        progress_ms: u64,
        #[serde(default, rename = "updatedAtMs")]
        updated_at_ms: u64,
        #[serde(default, rename = "isSeek")]
        is_seek: bool,
    },
    Ack {
        #[serde(deserialize_with = "deserialize_action")]
        action: String,
        #[serde(
            default,
            rename = "queueItemId",
            deserialize_with = "deserialize_opt_id"
        )]
        queue_item_id: Option<String>,
        ok: bool,
        #[serde(default, deserialize_with = "deserialize_opt_error")]
        error: Option<String>,
    },
}

/// Guest (mobile web UI) -> Server WebSocket messages
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuestMessage {
    Join {
        #[serde(default, deserialize_with = "deserialize_opt_name")]
        name: Option<String>,
        #[serde(
            default,
            rename = "clientId",
            deserialize_with = "deserialize_opt_client_id"
        )]
        client_id: Option<String>,
    },
    Ping,
    RequestSync,
}

#[cfg(test)]
mod tests {
    use super::BridgeEvent;

    #[test]
    fn playback_state_defaults_seek_marker_for_older_bridges() {
        let event: BridgeEvent = serde_json::from_str(
            r#"{"type":"playback_state","isPlaying":true,"progressMs":42000,"updatedAtMs":1700000000000}"#,
        )
        .expect("legacy playback state should deserialize");

        assert!(matches!(
            event,
            BridgeEvent::PlaybackState { is_seek: false, .. }
        ));
    }

    #[test]
    fn playback_state_preserves_seek_marker() {
        let event: BridgeEvent = serde_json::from_str(
            r#"{"type":"playback_state","isPlaying":true,"progressMs":12000,"updatedAtMs":1700000000000,"isSeek":true}"#,
        )
        .expect("playback state should deserialize");

        assert!(matches!(
            event,
            BridgeEvent::PlaybackState { is_seek: true, .. }
        ));
    }
}
