export interface BridgeConfig {
    /** Base URL of your Axum server, e.g. "https://aux.yourdomain.com". */
    serverUrl: string;
    /** Shared secret token matching BRIDGE_TOKEN on the Axum server. */
    bridgeToken: string;
    /** Enables verbose console logging for debugging. */
    debug: boolean;
}

const STORAGE_KEY = "passtheaux-bridge:config";

export const DEFAULT_CONFIG: BridgeConfig = {
    serverUrl: "",
    bridgeToken: "",
    debug: false
};

export function sanitizeConfig(raw: Partial<BridgeConfig>): BridgeConfig {
    return {
        serverUrl: (raw.serverUrl ?? "").trim().replace(/\/+$/, ""),
        bridgeToken: (raw.bridgeToken ?? "").trim(),
        debug: Boolean(raw.debug)
    };
}

export function loadConfig(): BridgeConfig {
    try {
        if (typeof localStorage !== "undefined") {
            const raw = localStorage.getItem(STORAGE_KEY);
            if (raw) {
                return sanitizeConfig(JSON.parse(raw) as Partial<BridgeConfig>);
            }
        }
    } catch (err) {
        console.warn("[PassTheAux Bridge] Failed to load config:", err);
    }
    return { ...DEFAULT_CONFIG };
}

export function saveConfig(next: Partial<BridgeConfig>): BridgeConfig {
    const clean = sanitizeConfig({ ...loadConfig(), ...next });
    try {
        if (typeof localStorage !== "undefined") {
            localStorage.setItem(STORAGE_KEY, JSON.stringify(clean));
        }
    } catch (err) {
        console.warn("[PassTheAux Bridge] Failed to save config:", err);
    }
    return clean;
}