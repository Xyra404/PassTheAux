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

export interface RoomState {
    roomCode: string | null;
    joinUrl: string | null;
    locked: boolean;
    bridgeConnected: boolean;
    guestCount: number;
    nowPlaying: NowPlaying | null;
    queue: Track[];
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
    | { type: "toggle_play" }
    | { type: "request_sync" };