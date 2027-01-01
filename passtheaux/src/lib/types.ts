export interface AppConfig {
    serverUrl: string;
    hostToken: string;
    publicJoinBaseUrl: string;
    autoConnect: boolean;
}

export interface Track {
    trackId: string;
    title: string;
    artist: string;
    album?: string | null;
    coverUrl?: string | null;
    durationMs: number;
    addedBy?: string | null;
    queueItemId?: string | null;
}

export interface NowPlaying {
    track: Track;
    progressMs: number;
    isPlaying: boolean;
    updatedAtMs: number;
    seekRevision: number;
}

export type RepeatMode = "off" | "all" | "one";

export interface PlayerState {
    volume: number | null;
    muted: boolean | null;
    shuffle: boolean | null;
    repeatMode: RepeatMode | null;
}

export interface RoomState {
    roomCode: string | null;
    joinUrl: string | null;
    locked: boolean;
    bridgeConnected: boolean;
    guestCount: number;
    nowPlaying: NowPlaying | null;
    queue: Track[];
    playerState: PlayerState | null;
}

export type ConnectionStatus =
    | { kind: "disconnected" }
    | { kind: "connecting" }
    | { kind: "connected" }
    | { kind: "reconnecting"; attempt: number; error: string };

export interface ClientSnapshot {
    status: ConnectionStatus;
    room: RoomState;
    lastError?: string | null;
}

export type HostCommand =
    | { type: "start_room" }
    | { type: "end_room" }
    | { type: "regenerate_code" }
    | { type: "set_locked"; locked: boolean }
    | { type: "remove_track"; queueItemId: string }
    | { type: "clear_queue" }
    | { type: "skip" }
    | { type: "pause" }
    | { type: "play" }
    | { type: "toggle_play" }
    | { type: "previous" }
    | { type: "seek"; positionMs: number }
    | { type: "set_volume"; volume: number }
    | { type: "toggle_mute" }
    | { type: "set_shuffle"; enabled: boolean }
    | { type: "set_repeat_mode"; mode: RepeatMode }
    | { type: "play_now"; queueItemId: string }
    | { type: "reorder_queue"; orderedQueueItemIds: string[] }
    | { type: "request_sync" };