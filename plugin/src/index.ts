import { loadConfig, saveConfig, type BridgeConfig } from "./config";
import type { ServerBridgeMessage } from "./protocol";
import { TidalAdapter, type UnloadFn } from "./tidal-adapter";
import { BridgeWsClient } from "./ws-client";

const TRACK_ID_RE = /^[A-Za-z0-9_-]{1,64}$/;
const CONTROL_CHARS_RE = /[\u0000-\u001f\u007f]/g;
const MAX_ACK_ERROR_CHARS = 200;

export const unloads = new Set<UnloadFn>();

const adapter = new TidalAdapter();
let currentConfig: BridgeConfig = loadConfig();
let isAuthenticated = false;
let disposed = false;

function formatAckError(err: unknown): string {
    const raw = err instanceof Error ? err.message : String(err);
    const cleaned = raw.replace(CONTROL_CHARS_RE, " ").trim().slice(0, MAX_ACK_ERROR_CHARS);
    return cleaned || "Operation failed.";
}

function isValidTrackId(id: unknown): id is string {
    return typeof id === "string" && TRACK_ID_RE.test(id);
}

function runPlaybackAction(label: string, action: () => unknown): void {
    try {
        const result = action();
        if (result && typeof (result as PromiseLike<unknown>).then === "function") {
            Promise.resolve(result).catch((err) => {
                console.warn(`[PassTheAux Bridge] ${label} failed:`, formatAckError(err));
            });
        }
    } catch (err) {
        console.warn(`[PassTheAux Bridge] ${label} failed:`, formatAckError(err));
    }
}

const client = new BridgeWsClient(currentConfig, {
    onOpen: () => {
        // Wait for auth_ok before sending playback state so we don't leak metadata
        // or consume the server's pre-auth message budget.
        isAuthenticated = false;
    },
    onCommand: async (msg: ServerBridgeMessage) => {
        if (disposed) {
            return;
        }

        switch (msg.type) {
            case "auth_ok":
                isAuthenticated = true;
                client.send({ type: "now_playing", nowPlaying: adapter.getNowPlaying() });
                break;

            case "cmd_request_sync":
                client.send({ type: "now_playing", nowPlaying: adapter.getNowPlaying() });
                break;

            case "cmd_queue_add":
                if (!isValidTrackId(msg.trackId)) {
                    client.send({
                        type: "ack",
                        action: "cmd_queue_add",
                        queueItemId: msg.queueItemId,
                        ok: false,
                        error: "Invalid track ID."
                    });
                    break;
                }
                try {
                    await adapter.enqueueTrack(msg.trackId);
                    if (disposed) {
                        return;
                    }
                    client.send({
                        type: "ack",
                        action: "cmd_queue_add",
                        queueItemId: msg.queueItemId,
                        ok: true
                    });
                } catch (err) {
                    if (disposed) {
                        return;
                    }
                    client.send({
                        type: "ack",
                        action: "cmd_queue_add",
                        queueItemId: msg.queueItemId,
                        ok: false,
                        error: formatAckError(err)
                    });
                }
                break;

            case "cmd_queue_remove":
                if (!isValidTrackId(msg.trackId)) {
                    client.send({
                        type: "ack",
                        action: "cmd_queue_remove",
                        queueItemId: msg.queueItemId,
                        ok: false,
                        error: "Invalid track ID."
                    });
                    break;
                }
                try {
                    const removed = adapter.removeTrack(msg.trackId);
                    client.send({
                        type: "ack",
                        action: "cmd_queue_remove",
                        queueItemId: msg.queueItemId,
                        ok: removed,
                        error: removed ? undefined : "Track not found in upcoming Tidal queue"
                    });
                } catch (err) {
                    client.send({
                        type: "ack",
                        action: "cmd_queue_remove",
                        queueItemId: msg.queueItemId,
                        ok: false,
                        error: formatAckError(err)
                    });
                }
                break;

            case "cmd_skip":
                runPlaybackAction("skip", () => adapter.skip());
                break;

            case "cmd_pause":
                runPlaybackAction("pause", () => adapter.pause());
                break;

            case "cmd_play":
                runPlaybackAction("play", () => adapter.resume());
                break;

            case "cmd_toggle_play":
                runPlaybackAction("toggle_play", () => adapter.togglePlay());
                break;

            case "error":
            case "pong":
                break;
        }
    }
}, { allowInsecure: currentConfig.allowInsecure });

adapter.attach(unloads, {
    onNowPlaying: (nowPlaying) => {
        if (disposed || !isAuthenticated) {
            return;
        }
        client.send({ type: "now_playing", nowPlaying });
    },
    onPlaybackState: (state) => {
        if (disposed || !isAuthenticated) {
            return;
        }
        client.send({ type: "playback_state", ...state });
    }
});

unloads.add(() => {
    disposed = true;
    isAuthenticated = false;
    client.dispose();
});

client.start();

/**
 * Call from your Settings UI (or DevTools while testing):
 *     configureBridge({ serverUrl: "https://aux.yourdomain.com", bridgeToken: "..." })
 */
export function configureBridge(patch: Partial<BridgeConfig>): BridgeConfig {
    currentConfig = saveConfig(patch);
    client.updateConfig(currentConfig);
    return currentConfig;
}

export function getBridgeConfig(): BridgeConfig {
    return { ...currentConfig };
}

export { Settings } from "./Settings";