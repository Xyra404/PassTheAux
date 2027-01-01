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
    const reportFailure = (err: unknown) => {
        const error = formatAckError(err);
        console.warn(`[PassTheAux Bridge] ${label} failed:`, error);
        if (!disposed) {
            client.send({
                type: "ack",
                action: label,
                ok: false,
                error
            });
        }
    };
    try {
        const result = action();
        if (result && typeof (result as PromiseLike<unknown>).then === "function") {
            Promise.resolve(result).catch(reportFailure);
        }
    } catch (err) {
        reportFailure(err);
    }
}

let queueOpChain: Promise<void> = Promise.resolve();

function enqueueSerial(task: () => Promise<void>): void {
    queueOpChain = queueOpChain.then(task, task);
}

const client = new BridgeWsClient(currentConfig, {
    onOpen: () => {
        // Wait for auth_ok before sending playback state so we don't leak metadata
        // or consume the server's pre-auth message budget.
        isAuthenticated = false;
    },
    onClose: () => {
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
                client.send({ type: "player_state", playerState: adapter.getPlayerState() });
                break;

            case "cmd_request_sync":
                client.send({ type: "now_playing", nowPlaying: adapter.getNowPlaying() });
                client.send({ type: "player_state", playerState: adapter.getPlayerState() });
                break;

            case "cmd_queue_add":
                enqueueSerial(async () => {
                    if (!isValidTrackId(msg.trackId)) {
                        client.send({
                            type: "ack",
                            action: "cmd_queue_add",
                            queueItemId: msg.queueItemId,
                            ok: false,
                            error: "Invalid track ID."
                        });
                        return;
                    }
                    try {
                        await adapter.enqueueTrack(msg.trackId);
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_queue_add",
                                queueItemId: msg.queueItemId,
                                ok: true
                            });
                        }
                    } catch (err) {
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_queue_add",
                                queueItemId: msg.queueItemId,
                                ok: false,
                                error: formatAckError(err)
                            });
                        }
                    }
                });
                break;

            case "cmd_queue_remove":
                enqueueSerial(async () => {
                    if (!isValidTrackId(msg.trackId)) {
                        client.send({
                            type: "ack",
                            action: "cmd_queue_remove",
                            queueItemId: msg.queueItemId,
                            ok: false,
                            error: "Invalid track ID."
                        });
                        return;
                    }
                    try {
                        const removed = await Promise.resolve(adapter.removeTrack(msg.trackId));
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_queue_remove",
                                queueItemId: msg.queueItemId,
                                ok: removed,
                                error: removed ? undefined : "Track not found in upcoming Tidal queue"
                            });
                        }
                    } catch (err) {
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_queue_remove",
                                queueItemId: msg.queueItemId,
                                ok: false,
                                error: formatAckError(err)
                            });
                        }
                    }
                });
                break;

            case "cmd_skip":
                runPlaybackAction("cmd_skip", () => adapter.skip());
                break;

            case "cmd_pause":
                runPlaybackAction("cmd_pause", () => adapter.pause());
                break;

            case "cmd_play":
                runPlaybackAction("cmd_play", () => adapter.resume());
                break;

            case "cmd_toggle_play":
                runPlaybackAction("cmd_toggle_play", () => adapter.togglePlay());
                break;

            case "cmd_previous":
                runPlaybackAction("cmd_previous", () => adapter.previous());
                break;

            case "cmd_seek":
                if (
                    typeof msg.positionMs !== "number" ||
                    !Number.isFinite(msg.positionMs) ||
                    msg.positionMs < 0
                ) {
                    client.send({
                        type: "ack",
                        action: "cmd_seek",
                        ok: false,
                        error: "Invalid seek position."
                    });
                    break;
                }
                runPlaybackAction("cmd_seek", () => adapter.seek(msg.positionMs));
                break;

            case "cmd_set_volume":
                if (typeof msg.volume !== "number" || !Number.isFinite(msg.volume)) {
                    client.send({
                        type: "ack",
                        action: "cmd_set_volume",
                        ok: false,
                        error: "Invalid volume."
                    });
                    break;
                }
                runPlaybackAction("cmd_set_volume", () => adapter.setVolume(msg.volume));
                break;

            case "cmd_set_muted":
                if (typeof msg.muted !== "boolean") {
                    client.send({
                        type: "ack",
                        action: "cmd_set_muted",
                        ok: false,
                        error: "Invalid mute state."
                    });
                    break;
                }
                runPlaybackAction("cmd_set_muted", () => adapter.setMuted(msg.muted));
                break;

            case "cmd_toggle_mute":
                runPlaybackAction("cmd_toggle_mute", () => adapter.toggleMute());
                break;

            case "cmd_set_shuffle":
                if (typeof msg.enabled !== "boolean") {
                    client.send({
                        type: "ack",
                        action: "cmd_set_shuffle",
                        ok: false,
                        error: "Invalid shuffle state."
                    });
                    break;
                }
                runPlaybackAction("cmd_set_shuffle", () => adapter.setShuffle(msg.enabled));
                break;

            case "cmd_set_repeat":
                if (msg.mode !== "off" && msg.mode !== "all" && msg.mode !== "one") {
                    client.send({
                        type: "ack",
                        action: "cmd_set_repeat",
                        ok: false,
                        error: "Invalid repeat mode."
                    });
                    break;
                }
                runPlaybackAction("cmd_set_repeat", () => adapter.setRepeatMode(msg.mode));
                break;

            case "cmd_set_repeat_mode":
                if (msg.mode !== "off" && msg.mode !== "all" && msg.mode !== "one") {
                    client.send({
                        type: "ack",
                        action: "cmd_set_repeat_mode",
                        ok: false,
                        error: "Invalid repeat mode."
                    });
                    break;
                }
                runPlaybackAction("cmd_set_repeat_mode", () => adapter.setRepeatMode(msg.mode));
                break;

            case "cmd_play_now":
                enqueueSerial(async () => {
                    if (!isValidTrackId(msg.trackId)) {
                        client.send({
                            type: "ack",
                            action: "cmd_play_now",
                            queueItemId: msg.queueItemId,
                            ok: false,
                            error: "Invalid track ID."
                        });
                        return;
                    }
                    try {
                        const played = await Promise.resolve(adapter.playNow(msg.trackId));
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_play_now",
                                queueItemId: msg.queueItemId,
                                ok: played,
                                error: played ? undefined : "Track not found in upcoming Tidal queue."
                            });
                        }
                    } catch (err) {
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_play_now",
                                queueItemId: msg.queueItemId,
                                ok: false,
                                error: formatAckError(err)
                            });
                        }
                    }
                });
                break;

            case "cmd_play_track":
                if (!isValidTrackId(msg.trackId)) {
                    client.send({
                        type: "ack",
                        action: "cmd_play_track",
                        ok: false,
                        error: "Invalid track ID."
                    });
                    break;
                }
                enqueueSerial(async () => {
                    try {
                        await Promise.resolve(adapter.playTrack(msg.trackId));
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_play_track",
                                ok: true
                            });
                        }
                    } catch (err) {
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_play_track",
                                ok: false,
                                error: formatAckError(err)
                            });
                        }
                    }
                });
                break;

            case "cmd_queue_reorder":
                enqueueSerial(async () => {
                    if (
                        !Array.isArray(msg.orderedTrackIds) ||
                        msg.orderedTrackIds.length < 1 ||
                        msg.orderedTrackIds.length > 500 ||
                        !msg.orderedTrackIds.every(isValidTrackId)
                    ) {
                        client.send({
                            type: "ack",
                            action: "cmd_queue_reorder",
                            requestId: msg.requestId,
                            ok: false,
                            error: "Invalid queue order."
                        });
                        return;
                    }
                    try {
                        const reordered = await Promise.resolve(
                            adapter.reorderUpcoming(msg.orderedTrackIds)
                        );
                        if (reordered) {
                            console.info(
                                `[PassTheAux Bridge] Reordered ${msg.orderedTrackIds.length} upcoming Tidal queue entries.`
                            );
                        } else {
                            console.warn(
                                "[PassTheAux Bridge] Tidal queue reorder was not applied; requested tracks were not found in the upcoming queue."
                            );
                        }
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_queue_reorder",
                                requestId: msg.requestId,
                                ok: reordered,
                                error: reordered ? undefined : "No matching upcoming tracks to reorder."
                            });
                        }
                    } catch (err) {
                        if (!disposed) {
                            client.send({
                                type: "ack",
                                action: "cmd_queue_reorder",
                                requestId: msg.requestId,
                                ok: false,
                                error: formatAckError(err)
                            });
                        }
                    }
                });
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
    },
    onPlayerState: (playerState) => {
        if (disposed || !isAuthenticated) {
            return;
        }
        client.send({ type: "player_state", playerState });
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