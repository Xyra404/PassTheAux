use serde::{Deserialize, Deserializer, Serialize};
use url::Url;

const MAX_ROOM_CODE_LEN: usize = 16;
const MAX_TRACK_ID_CHARS: usize = 64;
const MAX_ID_CHARS: usize = 64;
const MAX_METADATA_CHARS: usize = 120;
const MAX_NAME_CHARS: usize = 32;
const MAX_ERROR_CHARS: usize = 200;
const MAX_URL_LEN: usize = 512;
const MAX_DURATION_MS: u64 = 6 * 60 * 60 * 1000;
const MAX_QUEUE_ITEMS: usize = 500;
const MAX_REORDER_ITEMS: usize = 500;

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_track_id(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(MAX_TRACK_ID_CHARS)
        .collect()
}

fn sanitize_cover_url(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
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

fn sanitize_join_url(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return None;
    }
    let parsed = Url::parse(&trimmed).ok()?;
    if !matches!(parsed.scheme(), "https" | "http")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host().is_none()
    {
        return None;
    }
    Some(parsed.to_string())
}

fn sanitize_room_code(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty()
        || trimmed.len() > MAX_ROOM_CODE_LEN
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(trimmed.to_ascii_uppercase())
}

fn deserialize_track_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(sanitize_track_id(&String::deserialize(deserializer)?))
}

fn deserialize_title<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let cleaned = sanitize_text(&String::deserialize(deserializer)?, MAX_METADATA_CHARS);
    Ok(if cleaned.is_empty() {
        "Unknown Title".to_string()
    } else {
        cleaned
    })
}

fn deserialize_artist<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let cleaned = sanitize_text(&String::deserialize(deserializer)?, MAX_METADATA_CHARS);
    Ok(if cleaned.is_empty() {
        "Unknown Artist".to_string()
    } else {
        cleaned
    })
}

fn deserialize_opt_metadata<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|s| sanitize_text(&s, MAX_METADATA_CHARS))
        .filter(|s| !s.is_empty()))
}

fn deserialize_opt_cover_url<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(sanitize_cover_url(Option::<String>::deserialize(
        deserializer,
    )?))
}

fn deserialize_opt_join_url<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(sanitize_join_url(Option::<String>::deserialize(
        deserializer,
    )?))
}

fn deserialize_opt_room_code<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(sanitize_room_code(Option::<String>::deserialize(
        deserializer,
    )?))
}

fn deserialize_opt_name<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|s| sanitize_text(&s, MAX_NAME_CHARS))
        .filter(|s| !s.is_empty()))
}

fn deserialize_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(sanitize_text(
        &String::deserialize(deserializer)?,
        MAX_ID_CHARS,
    ))
}

fn deserialize_opt_id<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|s| sanitize_text(&s, MAX_ID_CHARS))
        .filter(|s| !s.is_empty()))
}

fn deserialize_error<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(sanitize_text(
        &String::deserialize(deserializer)?,
        MAX_ERROR_CHARS,
    ))
}

fn deserialize_clamped_ms<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(u64::deserialize(deserializer)?.min(MAX_DURATION_MS))
}

fn deserialize_volume<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(u8::deserialize(deserializer)?.min(100))
}

fn deserialize_opt_volume<'de, D>(deserializer: D) -> Result<Option<u8>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<u8>::deserialize(deserializer)?.map(|volume| volume.min(100)))
}

fn deserialize_reorder_ids<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let ids = Vec::<String>::deserialize(deserializer)?;
    if ids.len() > MAX_REORDER_ITEMS {
        return Err(serde::de::Error::custom("orderedQueueItemIds is too large"));
    }
    Ok(ids
        .into_iter()
        .map(|id| sanitize_text(&id, MAX_ID_CHARS))
        .filter(|id| !id.is_empty())
        .collect())
}

fn deserialize_opt_now_playing<'de, D>(deserializer: D) -> Result<Option<NowPlaying>, D::Error>
where
    D: Deserializer<'de>,
{
    let mut opt = Option::<NowPlaying>::deserialize(deserializer)?;
    if let Some(np) = opt.as_mut() {
        np.progress_ms = if np.track.duration_ms > 0 {
            np.progress_ms.min(np.track.duration_ms)
        } else {
            np.progress_ms.min(MAX_DURATION_MS)
        };
    }
    Ok(opt)
}

fn deserialize_queue<'de, D>(deserializer: D) -> Result<Vec<Track>, D::Error>
where
    D: Deserializer<'de>,
{
    let mut queue = Vec::<Track>::deserialize(deserializer)?;
    if queue.len() > MAX_QUEUE_ITEMS {
        queue.truncate(MAX_QUEUE_ITEMS);
    }
    Ok(queue)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    #[serde(deserialize_with = "deserialize_track_id")]
    pub track_id: String,
    #[serde(deserialize_with = "deserialize_title")]
    pub title: String,
    #[serde(deserialize_with = "deserialize_artist")]
    pub artist: String,
    #[serde(default, deserialize_with = "deserialize_opt_metadata")]
    pub album: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_cover_url")]
    pub cover_url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_clamped_ms")]
    pub duration_ms: u64,
    #[serde(default, deserialize_with = "deserialize_opt_name")]
    pub added_by: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_id")]
    pub queue_item_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlaying {
    pub track: Track,
    #[serde(default, deserialize_with = "deserialize_clamped_ms")]
    pub progress_ms: u64,
    #[serde(default)]
    pub is_playing: bool,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub seek_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
    Off,
    All,
    One,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerState {
    #[serde(default, deserialize_with = "deserialize_opt_volume")]
    pub volume: Option<u8>,
    #[serde(default)]
    pub muted: Option<bool>,
    #[serde(default)]
    pub shuffle: Option<bool>,
    #[serde(default)]
    pub repeat_mode: Option<RepeatMode>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomState {
    #[serde(default, deserialize_with = "deserialize_opt_room_code")]
    pub room_code: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_join_url")]
    pub join_url: Option<String>,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub bridge_connected: bool,
    #[serde(default)]
    pub guest_count: u32,
    #[serde(default, deserialize_with = "deserialize_opt_now_playing")]
    pub now_playing: Option<NowPlaying>,
    #[serde(default, deserialize_with = "deserialize_queue")]
    pub queue: Vec<Track>,
    #[serde(default)]
    pub player_state: Option<PlayerState>,
}

/// Messages sent from the Tauri TV host client to the Axum server.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    Pause,
    Play,
    TogglePlay,
    Previous,
    Seek {
        #[serde(rename = "positionMs", deserialize_with = "deserialize_clamped_ms")]
        position_ms: u64,
    },
    SetVolume {
        #[serde(deserialize_with = "deserialize_volume")]
        volume: u8,
    },
    ToggleMute,
    SetShuffle {
        enabled: bool,
    },
    SetRepeatMode {
        mode: RepeatMode,
    },
    PlayNow {
        #[serde(rename = "queueItemId", deserialize_with = "deserialize_id")]
        queue_item_id: String,
    },
    ReorderQueue {
        #[serde(
            rename = "orderedQueueItemIds",
            deserialize_with = "deserialize_reorder_ids"
        )]
        ordered_queue_item_ids: Vec<String>,
    },
    RequestSync,
}

/// Messages received from the Axum server over the host WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    StateSync {
        state: RoomState,
    },
    Error {
        #[serde(deserialize_with = "deserialize_error")]
        message: String,
    },
    Pong,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConnectionStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Reconnecting {
        attempt: u32,
        error: String,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientSnapshot {
    pub status: ConnectionStatus,
    pub room: RoomState,
    #[serde(default)]
    pub last_error: Option<String>,
}
