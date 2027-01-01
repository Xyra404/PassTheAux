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
    seekRevision?: number;
}

export type RepeatMode = "off" | "all" | "one";

export interface PlayerState {
    volume: number | null;
    muted: boolean | null;
    shuffle: boolean | null;
    repeatMode: RepeatMode | null;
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
    | { type: "cmd_previous" }
    | { type: "cmd_seek"; positionMs: number }
    | { type: "cmd_set_volume"; volume: number }
    | { type: "cmd_set_muted"; muted: boolean }
    | { type: "cmd_toggle_mute" }
    | { type: "cmd_set_shuffle"; enabled: boolean }
    | { type: "cmd_set_repeat"; mode: RepeatMode }
    | { type: "cmd_set_repeat_mode"; mode: RepeatMode }
    | { type: "cmd_play_track"; trackId: string }
    | { type: "cmd_play_now"; trackId: string; queueItemId?: string }
    | { type: "cmd_queue_reorder"; orderedTrackIds: string[]; requestId?: string }
    | { type: "cmd_request_sync" }
    | { type: "cmd_queue_remove"; queueItemId: string; trackId: string };

/** Messages sent from the bridge plugin to the Axum server. */
export type BridgeEvent =
    | { type: "auth"; token: string }
    | { type: "ping" }
    | { type: "now_playing"; nowPlaying: NowPlaying | null }
    | { type: "player_state"; playerState: PlayerState }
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
        requestId?: string;
        ok: boolean;
        error?: string;
    };