use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub added_by: Option<String>,
    #[serde(default)]
    pub queue_item_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlaying {
    pub track: Track,
    #[serde(default)]
    pub progress_ms: u64,
    #[serde(default)]
    pub is_playing: bool,
    #[serde(default)]
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomState {
    #[serde(default)]
    pub room_code: Option<String>,
    #[serde(default)]
    pub join_url: Option<String>,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub bridge_connected: bool,
    #[serde(default)]
    pub guest_count: u32,
    #[serde(default)]
    pub now_playing: Option<NowPlaying>,
    #[serde(default)]
    pub queue: Vec<Track>,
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
        #[serde(rename = "queueItemId")]
        queue_item_id: String,
    },
    ClearQueue,
    Skip,
    TogglePlay,
    RequestSync,
}

/// Messages received from the Axum server over the host WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    StateSync { state: RoomState },
    Error { message: String },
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