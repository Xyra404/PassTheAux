use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub cover_url: Option<String>,
    pub duration_ms: u64,
    pub added_by: Option<String>,
    pub queue_item_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlaying {
    pub track: Track,
    pub progress_ms: u64,
    pub is_playing: bool,
    pub updated_at_ms: u64,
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
        #[serde(rename = "queueItemId")]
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
        #[serde(rename = "nowPlaying")]
        now_playing: Option<NowPlaying>,
    },
    PlaybackState {
        #[serde(rename = "isPlaying")]
        is_playing: bool,
        #[serde(rename = "progressMs")]
        progress_ms: u64,
        #[serde(rename = "updatedAtMs")]
        updated_at_ms: u64,
    },
    Ack {
        action: String,
        #[serde(rename = "queueItemId")]
        queue_item_id: Option<String>,
        ok: bool,
        error: Option<String>,
    },
}

/// Guest (mobile web UI) -> Server WebSocket messages
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuestMessage {
    Join {
        name: Option<String>,
        #[serde(rename = "clientId")]
        client_id: Option<String>,
    },
    Ping,
    RequestSync,
}