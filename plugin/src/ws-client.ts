import { isInsecureServerUrl, validateConfig, type BridgeConfig } from "./config";
import type { BridgeEvent, ServerBridgeMessage } from "./protocol";

export interface BridgeClientHandlers {
    onCommand: (message: ServerBridgeMessage) => Promise<void> | void;
    onOpen?: () => void;
    onClose?: (reason: string) => void;
}

export interface BridgeClientOptions {
    /** Allow plaintext ws:// or http:// to non-loopback hosts (e.g., trusted LAN/Tailscale). */
    allowInsecure?: boolean;
}

const HEARTBEAT_MS = 25_000;
const AUTH_TIMEOUT_MS = 15_000;
const IDLE_TIMEOUT_MS = 90_000;
const MAX_BACKOFF_MS = 15_000;
const MAX_INCOMING_MESSAGE_BYTES = 256 * 1024;
const MAX_OUTGOING_MESSAGE_BYTES = 64 * 1024;
const MAX_LOG_TEXT_CHARS = 200;
const CONTROL_CHARS_RE = /[\u0000-\u001f\u007f]/g;
const PERMANENT_CLOSE_PATTERNS = [
    "invalid bridge token",
    "origin not allowed"
];

const textEncoder = new TextEncoder();

function sanitizeLogText(raw: unknown): string {
    if (typeof raw !== "string") {
        return "";
    }
    return raw.replace(CONTROL_CHARS_RE, " ").trim().slice(0, MAX_LOG_TEXT_CHARS);
}

function isPermanentCloseReason(reason: string): boolean {
    const lower = reason.toLowerCase();
    return PERMANENT_CLOSE_PATTERNS.some((pattern) => lower.includes(pattern));
}

function exceedsUtf8Bytes(text: string, maxBytes: number): boolean {
    if (text.length > maxBytes) {
        return true;
    }
    if (text.length <= maxBytes / 3) {
        return false;
    }
    return textEncoder.encode(text).byteLength > maxBytes;
}

export function buildBridgeWsUrl(
    rawUrl: string,
    options: { allowInsecure?: boolean } = {}
): string {
    const trimmed = rawUrl.trim().replace(/\/+$/, "");
    if (!trimmed) {
        throw new Error("Server URL is empty.");
    }

    const parsed = new URL(trimmed);
    if (parsed.username || parsed.password) {
        throw new Error("Server URL must not contain embedded credentials.");
    }
    if (!parsed.hostname) {
        throw new Error("Server URL must include a valid host.");
    }

    if (parsed.protocol === "https:" || parsed.protocol === "wss:") {
        parsed.protocol = "wss:";
    } else if (parsed.protocol === "http:" || parsed.protocol === "ws:") {
        if (!options.allowInsecure && isInsecureServerUrl(trimmed)) {
            throw new Error(
                "Refusing insecure ws:// connection to a non-local host because BRIDGE_TOKEN would be sent in plaintext. Use https:// or wss://."
            );
        }
        parsed.protocol = "ws:";
    } else {
        throw new Error(`Unsupported URL scheme: ${parsed.protocol}`);
    }

    const basePath = parsed.pathname.replace(/\/+$/, "");
    parsed.pathname = basePath.endsWith("/ws") ? basePath : `${basePath}/ws`;
    parsed.search = "role=bridge";
    parsed.hash = "";

    return parsed.toString();
}

export class BridgeWsClient {
    private socket: WebSocket | null = null;
    private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    private heartbeatTimer: ReturnType<typeof setInterval> | null = null;
    private authTimer: ReturnType<typeof setTimeout> | null = null;
    private attempt = 0;
    private generation = 0;
    private disposed = false;
    private allowInsecure: boolean;

    constructor(
        private config: BridgeConfig,
        private readonly handlers: BridgeClientHandlers,
        options: BridgeClientOptions = {}
    ) {
        this.allowInsecure = Boolean(options.allowInsecure ?? config.allowInsecure);
    }

    private log(...args: unknown[]): void {
        if (this.config.debug) {
            console.log("[PassTheAux Bridge]", ...args);
        }
    }

    public updateConfig(next: BridgeConfig): void {
        this.config = next;
        this.allowInsecure = Boolean(next.allowInsecure);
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
            const payload = JSON.stringify(event);
            if (exceedsUtf8Bytes(payload, MAX_OUTGOING_MESSAGE_BYTES)) {
                console.warn("[PassTheAux Bridge] Dropped oversized outgoing message.");
                return false;
            }
            this.socket.send(payload);
            return true;
        } catch (err) {
            const msg = err instanceof Error ? err.message : "unknown error";
            console.warn("[PassTheAux Bridge] Failed to send message:", sanitizeLogText(msg));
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
        if (this.authTimer !== null) {
            clearTimeout(this.authTimer);
            this.authTimer = null;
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

    private startHeartbeat(ws: WebSocket, gen: number, getLastRxAt: () => number): void {
        if (this.heartbeatTimer !== null) {
            clearInterval(this.heartbeatTimer);
        }
        this.heartbeatTimer = setInterval(() => {
            if (this.disposed || this.generation !== gen || this.socket !== ws) {
                return;
            }
            if (Date.now() - getLastRxAt() >= IDLE_TIMEOUT_MS) {
                this.log("Connection idle timeout; reconnecting");
                try {
                    ws.close(4000, "Idle timeout");
                } catch {
                    // onclose will handle retry
                }
                return;
            }
            this.send({ type: "ping" });
        }, HEARTBEAT_MS);
    }

    private connect(): void {
        if (this.disposed) return;

        const snapshot = this.config;
        if (!snapshot.serverUrl.trim()) {
            this.log("No server URL configured; waiting for settings.");
            return;
        }

        const validation = validateConfig(snapshot, { allowInsecure: this.allowInsecure });
        if (!validation.ok) {
            console.error("[PassTheAux Bridge] Invalid configuration:", validation.error);
            this.handlers.onClose?.(validation.error);
            return;
        }

        let wsUrl: string;
        try {
            wsUrl = buildBridgeWsUrl(validation.config.serverUrl, {
                allowInsecure: this.allowInsecure
            });
        } catch (err) {
            const msg = err instanceof Error ? err.message : String(err);
            console.error("[PassTheAux Bridge] Invalid server URL:", msg);
            this.handlers.onClose?.(msg);
            return;
        }

        const gen = ++this.generation;
        this.log("Connecting to", wsUrl);

        let ws: WebSocket;
        try {
            ws = new WebSocket(wsUrl);
        } catch (err) {
            const msg = err instanceof Error ? err.message : String(err);
            console.error("[PassTheAux Bridge] WebSocket creation failed:", sanitizeLogText(msg));
            this.scheduleReconnect(gen, sanitizeLogText(msg));
            return;
        }

        this.socket = ws;
        let lastRxAt = Date.now();
        let lastServerError = "";
        let authenticated = false;

        ws.onopen = () => {
            if (this.disposed || this.generation !== gen || this.socket !== ws) {
                try {
                    ws.close(1000, "Stale connection");
                } catch {
                    // Ignore close errors
                }
                return;
            }

            this.attempt = 0;
            lastRxAt = Date.now();
            lastServerError = "";
            authenticated = false;
            this.log("Connected");

            this.send({ type: "auth", token: validation.config.bridgeToken });

            this.authTimer = setTimeout(() => {
                this.authTimer = null;
                if (!authenticated && !this.disposed && this.generation === gen && this.socket === ws) {
                    this.log("Auth confirmation timed out; closing socket");
                    try {
                        ws.close(4001, "Auth timed out");
                    } catch {
                        // onclose will trigger retry
                    }
                }
            }, AUTH_TIMEOUT_MS);

            this.handlers.onOpen?.();
        };

        ws.onmessage = (event) => {
            if (this.disposed || this.generation !== gen || this.socket !== ws) return;
            if (typeof event.data !== "string") return;
            if (exceedsUtf8Bytes(event.data, MAX_INCOMING_MESSAGE_BYTES)) {
                console.warn("[PassTheAux Bridge] Ignored oversized message from server.");
                return;
            }

            lastRxAt = Date.now();

            let parsed: unknown;
            try {
                parsed = JSON.parse(event.data);
            } catch {
                console.warn("[PassTheAux Bridge] Invalid JSON from server.");
                return;
            }

            if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
                return;
            }

            const msg = parsed as ServerBridgeMessage;
            if (typeof msg.type !== "string") {
                return;
            }

            if (msg.type === "pong") {
                return;
            }

            if (msg.type === "error") {
                const safeMsg = sanitizeLogText((msg as { message?: unknown }).message);
                lastServerError = safeMsg;
                console.warn("[PassTheAux Bridge] Server error:", safeMsg || "unknown error");
                return;
            }

            if (msg.type === "auth_ok") {
                authenticated = true;
                if (this.authTimer !== null) {
                    clearTimeout(this.authTimer);
                    this.authTimer = null;
                }
                this.startHeartbeat(ws, gen, () => lastRxAt);
            }

            void Promise.resolve(this.handlers.onCommand(msg)).catch((err) => {
                const errMsg = err instanceof Error ? err.message : String(err);
                console.error("[PassTheAux Bridge] Command handler error:", sanitizeLogText(errMsg));
            });
        };

        ws.onerror = () => {
            // Browser/runtime WebSocket errors do not expose details; onclose triggers retry.
            this.log("Socket error encountered");
        };

        ws.onclose = (event) => {
            if (this.disposed || this.generation !== gen || this.socket !== ws) return;
            this.clearTimers();
            this.socket = null;

            const reason = sanitizeLogText(event.reason) || lastServerError || `Closed (${event.code})`;
            this.handlers.onClose?.(reason);

            if (isPermanentCloseReason(reason)) {
                console.error(
                    "[PassTheAux Bridge] Connection permanently rejected; update settings to reconnect:",
                    reason
                );
                return;
            }

            this.scheduleReconnect(gen, reason);
        };
    }

    private scheduleReconnect(gen: number, reason: string): void {
        if (this.disposed || this.generation !== gen) return;
        this.attempt += 1;
        const baseDelay = Math.min(MAX_BACKOFF_MS, 1000 * 2 ** Math.min(this.attempt - 1, 4));
        const jitter = Math.floor(Math.random() * 400);
        const delayMs = Math.min(MAX_BACKOFF_MS, baseDelay + jitter);
        this.log(`Disconnected (${reason}). Retrying in ${delayMs}ms (attempt #${this.attempt})`);

        this.reconnectTimer = setTimeout(() => {
            this.reconnectTimer = null;
            if (!this.disposed && this.generation === gen) {
                this.connect();
            }
        }, delayMs);
    }
}