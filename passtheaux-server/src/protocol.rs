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
        return Err(serde::de::Error::custom(format!(
            "orderedQueueItemIds must contain at most {MAX_REORDER_ITEMS} items"
        )));
    }

    Ok(ids
        .into_iter()
        .map(|id| sanitize_text(&id, MAX_ID_CHARS))
        .filter(|id| !id.is_empty())
        .collect())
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
    #[serde(default)]
    pub player_state: Option<PlayerState>,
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
    CmdPause,
    CmdPlay,
    CmdPrevious,
    CmdSeek {
        #[serde(rename = "positionMs")]
        position_ms: u64,
    },
    CmdSetVolume {
        volume: u8,
    },
    CmdToggleMute,
    CmdSetShuffle {
        enabled: bool,
    },
    CmdSetRepeatMode {
        mode: RepeatMode,
    },
    CmdPlayNow {
        #[serde(rename = "trackId")]
        track_id: String,
        #[serde(rename = "queueItemId")]
        queue_item_id: Option<String>,
    },
    CmdQueueReorder {
        #[serde(rename = "orderedTrackIds")]
        ordered_track_ids: Vec<String>,
        #[serde(rename = "requestId")]
        request_id: String,
    },
    CmdRequestSync,
}

impl ServerMessage {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self)
            .unwrap_or_else(|_| r#"{"type":"error","message":"serialization failed"}"#.to_string())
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
    PlayerState {
        #[serde(rename = "playerState")]
        player_state: PlayerState,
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
        #[serde(default, rename = "requestId", deserialize_with = "deserialize_opt_id")]
        request_id: Option<String>,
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
    use super::{BridgeEvent, HostCommand, PlayerState, RepeatMode, MAX_REORDER_ITEMS};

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

    #[test]
    fn player_state_deserializes_and_clamps_volume() {
        let event: BridgeEvent = serde_json::from_str(
            r#"{"type":"player_state","playerState":{"volume":120,"muted":false,"shuffle":true,"repeatMode":"all"}}"#,
        )
        .expect("player state should deserialize");

        assert!(matches!(
            event,
            BridgeEvent::PlayerState {
                player_state: PlayerState {
                    volume: Some(100),
                    muted: Some(false),
                    shuffle: Some(true),
                    repeat_mode: Some(RepeatMode::All),
                }
            }
        ));
    }

    #[test]
    fn ack_deserializes_with_or_without_request_id() {
        let with_request_id: BridgeEvent = serde_json::from_str(
            r#"{"type":"ack","action":"cmd_queue_reorder","requestId":"req-1","ok":true}"#,
        )
        .expect("ack with requestId should deserialize");
        let without_request_id: BridgeEvent =
            serde_json::from_str(r#"{"type":"ack","action":"cmd_skip","ok":true}"#)
                .expect("legacy ack should deserialize");

        assert!(matches!(
            with_request_id,
            BridgeEvent::Ack {
                request_id: Some(ref id),
                ..
            } if id == "req-1"
        ));
        assert!(matches!(
            without_request_id,
            BridgeEvent::Ack {
                request_id: None,
                ..
            }
        ));
    }

    #[test]
    fn host_seek_and_volume_are_clamped() {
        let seek: HostCommand = serde_json::from_str(r#"{"type":"seek","positionMs":30000000}"#)
            .expect("seek should deserialize");
        let volume: HostCommand = serde_json::from_str(r#"{"type":"set_volume","volume":250}"#)
            .expect("volume should deserialize");

        assert!(matches!(
            seek,
            HostCommand::Seek {
                position_ms: 21_600_000
            }
        ));
        assert!(matches!(volume, HostCommand::SetVolume { volume: 100 }));
    }

    #[test]
    fn host_reorder_rejects_too_many_items() {
        let ids = vec!["x"; MAX_REORDER_ITEMS + 1];
        let raw = serde_json::json!({
            "type": "reorder_queue",
            "orderedQueueItemIds": ids
        })
        .to_string();

        assert!(serde_json::from_str::<HostCommand>(&raw).is_err());
    }

    #[test]
    fn repeat_mode_uses_lowercase_wire_names() {
        assert_eq!(
            serde_json::from_str::<RepeatMode>(r#""one""#).unwrap(),
            RepeatMode::One
        );
        assert_eq!(serde_json::to_string(&RepeatMode::Off).unwrap(), r#""off""#);
    }
}
