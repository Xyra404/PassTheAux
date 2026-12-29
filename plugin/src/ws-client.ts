import type { BridgeConfig } from "./config";
import type { BridgeEvent, ServerBridgeMessage } from "./protocol";

export interface BridgeClientHandlers {
    onCommand: (message: ServerBridgeMessage) => Promise<void> | void;
    onOpen?: () => void;
    onClose?: (reason: string) => void;
}

const HEARTBEAT_MS = 25_000;
const MAX_BACKOFF_MS = 15_000;

export function buildBridgeWsUrl(rawUrl: string): string {
    const trimmed = rawUrl.trim().replace(/\/+$/, "");
    if (!trimmed) {
        throw new Error("Server URL is empty.");
    }

    const parsed = new URL(trimmed);
    if (parsed.protocol === "https:" || parsed.protocol === "wss:") {
        parsed.protocol = "wss:";
    } else if (parsed.protocol === "http:" || parsed.protocol === "ws:") {
        parsed.protocol = "ws:";
    } else {
        throw new Error(`Unsupported URL scheme: ${parsed.protocol}`);
    }

    const basePath = parsed.pathname.replace(/\/+$/, "");
    parsed.pathname = basePath.endsWith("/ws") ? basePath : `${basePath}/ws`;
    parsed.search = "role=bridge";

    return parsed.toString();
}

export class BridgeWsClient {
    private socket: WebSocket | null = null;
    private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    private heartbeatTimer: ReturnType<typeof setInterval> | null = null;
    private attempt = 0;
    private generation = 0;
    private disposed = false;

    constructor(
        private config: BridgeConfig,
        private readonly handlers: BridgeClientHandlers
    ) {}

    private log(...args: unknown[]): void {
        if (this.config.debug) {
            console.log("[PassTheAux Bridge]", ...args);
        }
    }

    public updateConfig(next: BridgeConfig): void {
        this.config = next;
        this.reconnect();
    }

    public start(): void {
        this.disposed = false;
        this.connect();
    }

    public reconnect(): void {
        if (this.disposed) return;
        this.generation += 1;
        this.clearTimers();
        this.closeSocket();
        this.attempt = 0;
        this.connect();
    }

    public dispose(): void {
        this.disposed = true;
        this.generation += 1;
        this.clearTimers();
        this.closeSocket();
    }

    public send(event: BridgeEvent): boolean {
        if (!this.socket || this.socket.readyState !== WebSocket.OPEN) {
            return false;
        }
        try {
            this.socket.send(JSON.stringify(event));
            return true;
        } catch (err) {
            console.warn("[PassTheAux Bridge] Failed to send message:", err);
            return false;
        }
    }

    private clearTimers(): void {
        if (this.reconnectTimer !== null) {
            clearTimeout(this.reconnectTimer);
            this.reconnectTimer = null;
        }
        if (this.heartbeatTimer !== null) {
            clearInterval(this.heartbeatTimer);
            this.heartbeatTimer = null;
        }
    }

    private closeSocket(): void {
        if (this.socket) {
            const ws = this.socket;
            this.socket = null;
            ws.onopen = null;
            ws.onmessage = null;
            ws.onerror = null;
            ws.onclose = null;
            try {
                ws.close(1000, "Client closing");
            } catch {
                // Ignore errors while closing an already-terminated socket.
            }
        }
    }

    private connect(): void {
        if (this.disposed) return;
        if (!this.config.serverUrl.trim()) {
            this.log("No server URL configured; waiting for settings.");
            return;
        }

        let wsUrl: string;
        try {
            wsUrl = buildBridgeWsUrl(this.config.serverUrl);
        } catch (err) {
            console.error("[PassTheAux Bridge] Invalid server URL:", err);
            return;
        }

        const gen = ++this.generation;
        this.log("Connecting to", wsUrl);

        let ws: WebSocket;
        try {
            ws = new WebSocket(wsUrl);
        } catch (err) {
            console.error("[PassTheAux Bridge] WebSocket creation failed:", err);
            this.scheduleReconnect(gen, String(err));
            return;
        }

        this.socket = ws;

        ws.onopen = () => {
            if (this.disposed || this.generation !== gen) {
                ws.close();
                return;
            }

            this.attempt = 0;
            this.log("Connected");

            if (this.config.bridgeToken) {
                this.send({ type: "auth", token: this.config.bridgeToken });
            }

            this.heartbeatTimer = setInterval(() => {
                this.send({ type: "ping" });
            }, HEARTBEAT_MS);

            this.handlers.onOpen?.();
        };

        ws.onmessage = (event) => {
            if (this.disposed || this.generation !== gen) return;
            if (typeof event.data !== "string") return;

            let msg: ServerBridgeMessage;
            try {
                msg = JSON.parse(event.data) as ServerBridgeMessage;
            } catch (err) {
                console.warn("[PassTheAux Bridge] Invalid JSON from server:", err);
                return;
            }

            if (msg.type === "pong") {
                return;
            }

            if (msg.type === "error") {
                console.warn("[PassTheAux Bridge] Server error:", msg.message);
                return;
            }

            void Promise.resolve(this.handlers.onCommand(msg)).catch((err) => {
                console.error("[PassTheAux Bridge] Command handler error:", err);
            });
        };

        ws.onerror = () => {
            // Browser/runtime WebSocket errors do not expose details; onclose triggers retry.
            this.log("Socket error encountered");
        };

        ws.onclose = (event) => {
            if (this.disposed || this.generation !== gen) return;
            this.clearTimers();
            this.socket = null;
            const reason = event.reason || `Closed (${event.code})`;
            this.handlers.onClose?.(reason);
            this.scheduleReconnect(gen, reason);
        };
    }

    private scheduleReconnect(gen: number, reason: string): void {
        if (this.disposed || this.generation !== gen) return;
        this.attempt += 1;
        const delayMs = Math.min(MAX_BACKOFF_MS, 1000 * 2 ** Math.min(this.attempt - 1, 4));
        this.log(`Disconnected (${reason}). Retrying in ${delayMs}ms (attempt #${this.attempt})`);

        this.reconnectTimer = setTimeout(() => {
            this.reconnectTimer = null;
            if (!this.disposed && this.generation === gen) {
                this.connect();
            }
        }, delayMs);
    }
}