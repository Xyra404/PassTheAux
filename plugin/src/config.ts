export interface BridgeConfig {
    /** Base URL of your Axum server, e.g. "https://aux.yourdomain.com". */
    serverUrl: string;
    /** Shared secret token matching BRIDGE_TOKEN on the Axum server. */
    bridgeToken: string;
    /** Enables verbose console logging for debugging. */
    debug: boolean;
    /** Allow plaintext connections to non-loopback hosts on trusted networks. */
    allowInsecure: boolean;
}

export type ConfigValidationResult =
    | { ok: true; config: BridgeConfig }
    | { ok: false; error: string };

const STORAGE_KEY = "passtheaux-bridge:config";
const ALLOWED_SCHEMES = new Set(["https:", "http:", "wss:", "ws:"]);
const CONTROL_CHARS_RE = /[\u0000-\u001f\u007f]/g;
const WHITESPACE_RE = /\s/;

export const DEFAULT_CONFIG: BridgeConfig = {
    serverUrl: "",
    bridgeToken: "",
    debug: false,
    allowInsecure: false
};

function stripControlChars(value: unknown): string {
    if (typeof value !== "string") {
        return "";
    }
    return value.replace(CONTROL_CHARS_RE, "");
}

function isLoopbackHostname(hostname: string): boolean {
    const h = hostname.toLowerCase().replace(/^\[|\]$/g, "");
    if (h === "localhost" || h.endsWith(".localhost") || h === "::1") {
        return true;
    }
    if (/^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(h)) {
        return true;
    }
    return (
        h.startsWith("::ffff:127.") ||
        /^::ffff:7f[0-9a-f]{2}:[0-9a-f]{1,4}$/.test(h)
    );
}

function sanitizeServerUrl(raw: unknown): string {
    const cleaned = stripControlChars(raw).trim().replace(/\/+$/, "");
    if (!cleaned) {
        return "";
    }

    try {
        const parsed = new URL(cleaned);
        if (!ALLOWED_SCHEMES.has(parsed.protocol)) {
            console.warn(
                `[PassTheAux Bridge] Rejected unsupported server URL scheme: ${parsed.protocol}`
            );
            return "";
        }
        if (parsed.username || parsed.password) {
            console.warn(
                "[PassTheAux Bridge] Rejected server URL containing embedded credentials."
            );
            return "";
        }
        parsed.hash = "";
        return parsed.toString().replace(/\/+$/, "");
    } catch {
        // Allow partial input while typing in settings UI; reject disallowed schemes.
        const schemeMatch = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(cleaned);
        if (schemeMatch && !ALLOWED_SCHEMES.has(`${schemeMatch[1].toLowerCase()}:`)) {
            console.warn(
                `[PassTheAux Bridge] Rejected unsupported server URL scheme: ${schemeMatch[1]}:`
            );
            return "";
        }
        return cleaned;
    }
}

export function isInsecureServerUrl(serverUrl: string): boolean {
    if (!serverUrl) {
        return false;
    }
    try {
        const parsed = new URL(serverUrl);
        return (
            (parsed.protocol === "http:" || parsed.protocol === "ws:") &&
            !isLoopbackHostname(parsed.hostname)
        );
    } catch {
        return false;
    }
}

export function sanitizeConfig(raw: Partial<BridgeConfig>): BridgeConfig {
    return {
        serverUrl: sanitizeServerUrl(raw.serverUrl),
        bridgeToken: stripControlChars(raw.bridgeToken).trim(),
        debug: Boolean(raw.debug),
        allowInsecure: Boolean(raw.allowInsecure)
    };
}

export function validateConfig(
    raw: Partial<BridgeConfig>,
    options: { allowInsecure?: boolean } = {}
): ConfigValidationResult {
    const config = sanitizeConfig(raw);
    if (!config.serverUrl) {
        return { ok: false, error: "Server URL is empty or invalid." };
    }

    let parsed: URL;
    try {
        parsed = new URL(config.serverUrl);
    } catch {
        return { ok: false, error: "Server URL is not a valid URL." };
    }

    if (!ALLOWED_SCHEMES.has(parsed.protocol)) {
        return {
            ok: false,
            error: `Unsupported URL scheme '${parsed.protocol}'. Use https:// or wss://.`
        };
    }
    if (parsed.username || parsed.password) {
        return {
            ok: false,
            error: "Server URL must not contain embedded credentials."
        };
    }
    if (!parsed.hostname) {
        return { ok: false, error: "Server URL must include a valid host." };
    }
    if (
        !(options.allowInsecure ?? config.allowInsecure) &&
        (parsed.protocol === "http:" || parsed.protocol === "ws:") &&
        !isLoopbackHostname(parsed.hostname)
    ) {
        return {
            ok: false,
            error:
                "Refusing insecure http:// or ws:// connection to a non-local host because BRIDGE_TOKEN would be sent in plaintext. Use https:// or wss://."
        };
    }

    if (!config.bridgeToken) {
        return { ok: false, error: "Bridge token is empty." };
    }
    if (WHITESPACE_RE.test(config.bridgeToken)) {
        return {
            ok: false,
            error: "Bridge token must not contain whitespace or control characters."
        };
    }

    return { ok: true, config };
}

export function loadConfig(): BridgeConfig {
    try {
        if (typeof localStorage !== "undefined") {
            const raw = localStorage.getItem(STORAGE_KEY);
            if (raw) {
                const parsed: unknown = JSON.parse(raw);
                if (parsed !== null && typeof parsed === "object" && !Array.isArray(parsed)) {
                    return sanitizeConfig(parsed as Partial<BridgeConfig>);
                }
            }
        }
    } catch (err) {
        const msg = err instanceof Error ? err.message : "unknown error";
        console.warn("[PassTheAux Bridge] Failed to load config:", msg);
    }
    return { ...DEFAULT_CONFIG };
}

export function saveConfig(next: Partial<BridgeConfig>): BridgeConfig {
    const clean = sanitizeConfig({ ...loadConfig(), ...next });
    if (isInsecureServerUrl(clean.serverUrl)) {
        console.warn(
            "[PassTheAux Bridge] Server URL uses plaintext http:// or ws:// on a non-local host; BRIDGE_TOKEN is exposed in transit."
        );
    }
    try {
        if (typeof localStorage !== "undefined") {
            localStorage.setItem(STORAGE_KEY, JSON.stringify(clean));
        }
    } catch (err) {
        const msg = err instanceof Error ? err.message : "unknown error";
        console.warn("[PassTheAux Bridge] Failed to save config:", msg);
    }
    return clean;
}