import { loadConfig, saveConfig, type BridgeConfig } from "./config";
import type { ServerBridgeMessage } from "./protocol";
import { TidalAdapter, type UnloadFn } from "./tidal-adapter";
import { BridgeWsClient } from "./ws-client";

export const unloads = new Set<UnloadFn>();

const adapter = new TidalAdapter();
let currentConfig: BridgeConfig = loadConfig();

const client = new BridgeWsClient(currentConfig, {
    onOpen: () => {
        client.send({ type: "now_playing", nowPlaying: adapter.getNowPlaying() });
    },
    onCommand: async (msg: ServerBridgeMessage) => {
        switch (msg.type) {
            case "auth_ok":
                client.send({ type: "now_playing", nowPlaying: adapter.getNowPlaying() });
                break;

            case "cmd_request_sync":
                client.send({ type: "now_playing", nowPlaying: adapter.getNowPlaying() });
                break;

            case "cmd_queue_add":
                try {
                    await adapter.enqueueTrack(msg.trackId);
                    client.send({
                        type: "ack",
                        action: "cmd_queue_add",
                        queueItemId: msg.queueItemId,
                        ok: true
                    });
                } catch (err) {
                    client.send({
                        type: "ack",
                        action: "cmd_queue_add",
                        queueItemId: msg.queueItemId,
                        ok: false,
                        error: String(err)
                    });
                }
                break;

                case "cmd_queue_remove":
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
                        error: String(err)
                    });
                }
                break;

            case "cmd_skip":
                adapter.skip();
                break;

            case "cmd_pause":
                adapter.pause();
                break;

            case "cmd_play":
                adapter.resume();
                break;

            case "cmd_toggle_play":
                adapter.togglePlay();
                break;

            case "error":
            case "pong":
                break;
        }
    }
});

adapter.attach(unloads, {
    onNowPlaying: (nowPlaying) => {
        client.send({ type: "now_playing", nowPlaying });
    },
    onPlaybackState: (state) => {
        client.send({ type: "playback_state", ...state });
    }
});

unloads.add(() => {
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