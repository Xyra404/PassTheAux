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
}

/** Messages sent from the Axum server to the bridge plugin. */
export type ServerBridgeMessage =
    | { type: "auth_ok" }
    | { type: "error"; message: string }
    | { type: "pong" }
    | { type: "cmd_queue_add"; trackId: string; queueItemId?: string }
    | { type: "cmd_skip" }
    | { type: "cmd_toggle_play" }
    | { type: "cmd_pause" }
    | { type: "cmd_play" }
    | { type: "cmd_request_sync" }
    | { type: "cmd_queue_remove"; queueItemId: string; trackId: string };

/** Messages sent from the bridge plugin to the Axum server. */
export type BridgeEvent =
    | { type: "auth"; token: string }
    | { type: "ping" }
    | { type: "now_playing"; nowPlaying: NowPlaying | null }
    | {
        type: "playback_state";
        isPlaying: boolean;
        progressMs: number;
        updatedAtMs: number;
        isSeek: boolean;
    }
    | {
        type: "ack";
        action: string;
        queueItemId?: string;
        ok: boolean;
        error?: string;
    };