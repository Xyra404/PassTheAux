<script lang="ts">
    import UpdateBanner from "$lib/components/UpdateBanner.svelte";
    import { getCurrentWindow } from "@tauri-apps/api/window";
    import QRCode from "qrcode";
    import { onMount } from "svelte";
    import {
        connectServer,
        disconnectServer,
        getConfig,
        getSnapshot,
        onSnapshot,
        saveConfig,
        sendHostCommand
    } from "$lib/client";
    import type { AppConfig, ClientSnapshot, HostCommand } from "$lib/types";

    const emptyConfig = (): AppConfig => ({
        serverUrl: "",
        hostToken: "",
        publicJoinBaseUrl: "",
        autoConnect: true
    });

    const emptySnapshot = (): ClientSnapshot => ({
        status: { kind: "disconnected" },
        room: {
            roomCode: null,
            joinUrl: null,
            locked: false,
            bridgeConnected: false,
            guestCount: 0,
            nowPlaying: null,
            queue: []
        },
        lastError: null
    });

    let config = $state<AppConfig>(emptyConfig());
    let draftConfig = $state<AppConfig>(emptyConfig());
    let snapshot = $state<ClientSnapshot>(emptySnapshot());
    let settingsOpen = $state(false);
    let showToken = $state(false);
    let isFullscreen = $state(false);
    let qrDataUrl = $state("");
    let displayProgressMs = $state(0);
    let uiError = $state<string | null>(null);
    let busy = $state(false);

    const isConnected = $derived(snapshot.status.kind === "connected");
    const isConnecting = $derived(
        snapshot.status.kind === "connecting" || snapshot.status.kind === "reconnecting"
    );
    const activeError = $derived(uiError ?? snapshot.lastError ?? null);
    const nowPlaying = $derived(snapshot.room.nowPlaying);

    const effectiveJoinUrl = $derived.by(() => {
        const code = snapshot.room.roomCode;
        if (!code) return "";

        const customBase = config.publicJoinBaseUrl.trim().replace(/\/+$/, "");
        if (customBase) {
            return `${customBase}/join?room=${encodeURIComponent(code)}`;
        }
        if (snapshot.room.joinUrl) {
            return snapshot.room.joinUrl;
        }
        const serverBase = config.serverUrl
            .trim()
            .replace(/\/+$/, "")
            .replace(/^wss:\/\//i, "https://")
            .replace(/^ws:\/\//i, "http://");
        return serverBase ? `${serverBase}/join?room=${encodeURIComponent(code)}` : "";
    });

    const progressPercent = $derived.by(() => {
        const dur = nowPlaying?.track.durationMs ?? 0;
        if (dur <= 0) return 0;
        return Math.max(0, Math.min(100, (displayProgressMs / dur) * 100));
    });

    const statusLabel = $derived.by(() => {
        const s = snapshot.status;
        if (s.kind === "connected") return "Server Online";
        if (s.kind === "connecting") return "Connecting…";
        if (s.kind === "reconnecting") return `Reconnecting (#${s.attempt})`;
        return "Disconnected";
    });

    $effect(() => {
        const url = effectiveJoinUrl;
        if (!url) {
            qrDataUrl = "";
            return;
        }

        let cancelled = false;
        QRCode.toDataURL(url, {
            width: 340,
            margin: 1,
            errorCorrectionLevel: "M",
            color: {
                dark: "#0b0d12",
                light: "#ffffff"
            }
        })
            .then((dataUrl) => {
                if (!cancelled) {
                    qrDataUrl = dataUrl;
                }
            })
            .catch((err) => {
                if (!cancelled) {
                    uiError = `QR generation failed: ${String(err)}`;
                }
            });

        return () => {
            cancelled = true;
        };
    });

    const playbackTrackId = $derived(nowPlaying?.track.trackId ?? null);
    const playbackIsPlaying = $derived(nowPlaying?.isPlaying ?? false);
    const playbackProgressMs = $derived(nowPlaying?.progressMs ?? 0);
    const playbackUpdatedAtMs = $derived(nowPlaying?.updatedAtMs ?? 0);
    const playbackDurationMs = $derived(nowPlaying?.track.durationMs ?? 0);

    $effect(() => {
        const trackId = playbackTrackId;
        const isPlaying = playbackIsPlaying;
        const anchorProgress = playbackProgressMs;
        const _updatedAt = playbackUpdatedAtMs;
        const duration = playbackDurationMs;

        if (!trackId) {
            displayProgressMs = 0;
            return;
        }

        // Only re-anchor when actual playback state changes, not on queue-only StateSyncs.
        const anchorLocal = Date.now();

        const update = () => {
            const elapsed = isPlaying ? Math.max(0, Date.now() - anchorLocal) : 0;
            const next = anchorProgress + elapsed;
            displayProgressMs = duration > 0 ? Math.min(duration, next) : next;
        };

        update();
        if (!isPlaying) {
            return;
        }

        const timer = setInterval(update, 250);
        return () => clearInterval(timer);
    });

    function formatMs(ms: number): string {
        const totalSeconds = Math.max(0, Math.floor(ms / 1000));
        const minutes = Math.floor(totalSeconds / 60);
        const seconds = totalSeconds % 60;
        return `${minutes}:${seconds.toString().padStart(2, "0")}`;
    }

    function openSettings() {
        draftConfig = { ...config };
        uiError = null;
        settingsOpen = true;
    }

    async function handleSaveAndConnect(event?: SubmitEvent) {
        event?.preventDefault();
        busy = true;
        uiError = null;
        try {
            const saved = await saveConfig(draftConfig);
            config = saved;
            draftConfig = { ...saved };
            settingsOpen = false;
            await connectServer();
        } catch (err) {
            uiError = String(err);
        } finally {
            busy = false;
        }
    }

    async function handleSaveOnly() {
        busy = true;
        uiError = null;
        try {
            const saved = await saveConfig(draftConfig);
            config = saved;
            draftConfig = { ...saved };
            settingsOpen = false;
        } catch (err) {
            uiError = String(err);
        } finally {
            busy = false;
        }
    }

    async function handleDisconnect() {
        busy = true;
        uiError = null;
        try {
            await disconnectServer();
            settingsOpen = false;
        } catch (err) {
            uiError = String(err);
        } finally {
            busy = false;
        }
    }

    async function dispatch(command: HostCommand) {
        uiError = null;
        try {
            await sendHostCommand(command);
        } catch (err) {
            uiError = String(err);
        }
    }

    async function toggleFullscreen() {
        try {
            const win = getCurrentWindow();
            const current = await win.isFullscreen();
            await win.setFullscreen(!current);
            isFullscreen = !current;
        } catch (err) {
            uiError = String(err);
        }
    }

    onMount(() => {
        let unlisten: (() => void) | undefined;
        let disposed = false;

        const init = async () => {
            try {
                const [cfg, snap] = await Promise.all([getConfig(), getSnapshot()]);
                if (disposed) return;
                config = cfg;
                draftConfig = { ...cfg };
                snapshot = snap;
            } catch (err) {
                if (!disposed) {
                    uiError = String(err);
                }
            }

            const fn = await onSnapshot((snap) => {
                snapshot = snap;
            });
            if (disposed) {
                fn();
            } else {
                unlisten = fn;
            }

            try {
                isFullscreen = await getCurrentWindow().isFullscreen();
            } catch {
                // Ignore if window state is unavailable
            }
        };

        void init();

        const onKeydown = (e: KeyboardEvent) => {
            if (e.key === "F11") {
                e.preventDefault();
                void toggleFullscreen();
            } else if (e.key === "Escape" && settingsOpen) {
                settingsOpen = false;
            }
        };

        window.addEventListener("keydown", onKeydown);

        return () => {
            disposed = true;
            unlisten?.();
            window.removeEventListener("keydown", onKeydown);
        };
    });
</script>

<UpdateBanner />

<div class="app-shell">
    {#if nowPlaying?.track.coverUrl}
        <div
            class="ambient-bg"
            style:background-image={`url("${nowPlaying.track.coverUrl}")`}
        ></div>
    {/if}

    <header class="topbar">
        <div class="brand-group">
            <span class="brand">PassTheAux</span>

            <span
                class={[
                    "pill",
                    {
                        ok: isConnected,
                        warn: isConnecting,
                        bad: snapshot.status.kind === "disconnected"
                    }
                ]}
            >
                <span class="dot"></span>
                {statusLabel}
            </span>

            {#if isConnected}
                <span class={["pill", { ok: snapshot.room.bridgeConnected }]}>
                    <span class="dot"></span>
                    {snapshot.room.bridgeConnected ? "Tidalfast Linked" : "Tidalfast Offline"}
                </span>
            {/if}

            {#if snapshot.room.roomCode}
                <span class="pill neutral">
                    {snapshot.room.guestCount}
                    {snapshot.room.guestCount === 1 ? "Guest" : "Guests"}
                </span>
            {/if}
        </div>

        <div class="top-actions">
            {#if isConnected && snapshot.room.roomCode}
                <button
                    class={["btn subtle", { "active-warn": snapshot.room.locked }]}
                    onclick={() => dispatch({ type: "set_locked", locked: !snapshot.room.locked })}
                >
                    {snapshot.room.locked ? "Queue Locked" : "Lock Queue"}
                </button>
                <button class="btn danger-soft" onclick={() => dispatch({ type: "end_room" })}>
                    End Room
                </button>
            {/if}

            <button class="btn subtle" onclick={toggleFullscreen} title="Toggle Fullscreen (F11)">
                {isFullscreen ? "Exit Fullscreen" : "Fullscreen"}
            </button>
            <button class="btn subtle" onclick={openSettings}>Settings</button>
        </div>
    </header>

    {#if activeError && snapshot.status.kind !== "disconnected"}
        <div class="error-banner">
            <span>{activeError}</span>
            <button class="link-btn" onclick={() => (uiError = null)}>Dismiss</button>
        </div>
    {/if}

    <main class="stage">
        {#if !isConnected && !isConnecting}
            <section class="center-card">
                <h1>Connect to Server</h1>
                <p class="subtitle">
                    Point the TV client at your PassTheAux Axum server over HTTPS/WSS.
                </p>

                <form class="form" onsubmit={handleSaveAndConnect}>
                    <label>
                        <span>Server URL</span>
                        <input
                            type="url"
                            placeholder="https://aux.yourdomain.com"
                            bind:value={draftConfig.serverUrl}
                            required
                        />
                    </label>

                    <label>
                        <span>Host Token</span>
                        <div class="token-row">
                            <input
                                type={showToken ? "text" : "password"}
                                placeholder="Paste your host secret token"
                                bind:value={draftConfig.hostToken}
                            />
                            <button
                                type="button"
                                class="btn subtle"
                                onclick={() => (showToken = !showToken)}
                            >
                                {showToken ? "Hide" : "Show"}
                            </button>
                        </div>
                    </label>

                    <label>
                        <span>Public Join Base URL (optional override)</span>
                        <input
                            type="url"
                            placeholder="Defaults to Server URL"
                            bind:value={draftConfig.publicJoinBaseUrl}
                        />
                    </label>

                    <label class="checkbox-row">
                        <input type="checkbox" bind:checked={draftConfig.autoConnect} />
                        <span>Auto-connect on launch</span>
                    </label>

                    {#if activeError}
                        <p class="inline-error">{activeError}</p>
                    {/if}

                    <button type="submit" class="btn primary wide" disabled={busy}>
                        {busy ? "Connecting…" : "Save & Connect"}
                    </button>
                </form>
            </section>
        {:else if !snapshot.room.roomCode}
            <section class="center-card lobby">
                <h1>{isConnected ? "Ready to Host" : "Connecting to Server…"}</h1>
                <p class="subtitle">
                    {#if isConnected}
                        Start a room to generate a live QR code for guests to add tracks.
                    {:else}
                        Establishing an outbound WebSocket link to {config.serverUrl || "server"}.
                    {/if}
                </p>

                <button
                    class="btn primary large"
                    disabled={!isConnected}
                    onclick={() => dispatch({ type: "start_room" })}
                >
                    Start Room
                </button>

                {#if isConnected && !snapshot.room.bridgeConnected}
                    <p class="hint">
                        Tidalfast bridge plugin is not connected yet — you can still start the room now.
                    </p>
                {/if}
            </section>
        {:else}
            <div class="tv-grid">
                <section class="now-playing">
                    <div class="cover-frame">
                        {#if nowPlaying?.track.coverUrl}
                            <img src={nowPlaying.track.coverUrl} alt={nowPlaying.track.title} />
                        {:else}
                            <div class="cover-placeholder">
                                <span>♪</span>
                            </div>
                        {/if}
                    </div>

                    <div class="track-meta">
                        {#if nowPlaying}
                            <h1 class="track-title">{nowPlaying.track.title}</h1>
                            <p class="track-artist">
                                {nowPlaying.track.artist}
                                {#if nowPlaying.track.album}
                                    <span class="sep">•</span>
                                    {nowPlaying.track.album}
                                {/if}
                            </p>
                            {#if nowPlaying.track.addedBy}
                                <span class="contributor">Added by {nowPlaying.track.addedBy}</span>
                            {/if}

                            <div class="progress-wrap">
                                <div class="progress-track">
                                    <div
                                        class="progress-fill"
                                        style:width={`${progressPercent}%`}
                                    ></div>
                                </div>
                                <div class="time-row">
                                    <span>{formatMs(displayProgressMs)}</span>
                                    <span>{formatMs(nowPlaying.track.durationMs)}</span>
                                </div>
                            </div>
                        {:else}
                            <h1 class="track-title muted">Nothing Playing</h1>
                            <p class="track-artist">
                                Scan the QR code to add the first track to the queue.
                            </p>
                        {/if}

                        <div class="transport">
                            <button class="btn subtle" onclick={() => dispatch({ type: "toggle_play" })}>
                                {nowPlaying?.isPlaying ? "Pause" : "Play"}
                            </button>
                            <button class="btn subtle" onclick={() => dispatch({ type: "skip" })}>
                                Skip
                            </button>
                        </div>
                    </div>
                </section>

                <aside class="side-panel">
                    <div class="qr-card">
                        <div class="qr-frame">
                            {#if qrDataUrl}
                                <img src={qrDataUrl} alt="Scan to join room" />
                            {/if}
                        </div>

                        <div class="qr-info">
                            <span class="qr-label">Scan to add songs</span>
                            <span class="room-code">{snapshot.room.roomCode}</span>
                            <span class="join-url">{effectiveJoinUrl}</span>
                            <button
                                class="link-btn"
                                onclick={() => dispatch({ type: "regenerate_code" })}
                            >
                                Regenerate code
                            </button>
                        </div>
                    </div>

                    <div class="queue-card">
                        <div class="queue-head">
                            <h2>Up Next ({snapshot.room.queue.length})</h2>
                            {#if snapshot.room.queue.length > 0}
                                <button
                                    class="link-btn"
                                    onclick={() => dispatch({ type: "clear_queue" })}
                                >
                                    Clear
                                </button>
                            {/if}
                        </div>

                        {#if snapshot.room.queue.length === 0}
                            <p class="queue-empty">Queue is empty — waiting for guests.</p>
                        {:else}
                            <ul class="queue-list">
                                {#each snapshot.room.queue as track, i (track.queueItemId ?? `${track.trackId}-${i}`)}
                                    <li class="queue-item">
                                        <span class="q-index">{i + 1}</span>
                                        {#if track.coverUrl}
                                            <img class="q-thumb" src={track.coverUrl} alt="" />
                                        {:else}
                                            <div class="q-thumb placeholder">♪</div>
                                        {/if}
                                        <div class="q-meta">
                                            <span class="q-title">{track.title}</span>
                                            <span class="q-sub">
                                                {track.artist}
                                                {#if track.addedBy}
                                                    · {track.addedBy}
                                                {/if}
                                            </span>
                                        </div>
                                        <span class="q-dur">{formatMs(track.durationMs)}</span>
                                        {#if track.queueItemId}
                                            <button
                                                class="q-remove"
                                                title="Remove from queue"
                                                onclick={() =>
                                                    dispatch({
                                                        type: "remove_track",
                                                        queueItemId: track.queueItemId!
                                                    })}
                                            >
                                                ×
                                            </button>
                                        {/if}
                                    </li>
                                {/each}
                            </ul>
                        {/if}
                    </div>
                </aside>
            </div>
        {/if}
    </main>

    {#if settingsOpen}
        <div
            class="modal-backdrop"
            role="presentation"
            onclick={(e) => {
                if (e.target === e.currentTarget) settingsOpen = false;
            }}
        >
            <div class="modal" role="dialog" aria-modal="true" aria-label="Settings">
                <div class="modal-head">
                    <h2>Connection Settings</h2>
                    <button class="q-remove" onclick={() => (settingsOpen = false)}>×</button>
                </div>

                <form class="form" onsubmit={handleSaveAndConnect}>
                    <label>
                        <span>Server URL</span>
                        <input
                            type="url"
                            placeholder="https://aux.yourdomain.com"
                            bind:value={draftConfig.serverUrl}
                            required
                        />
                    </label>

                    <label>
                        <span>Host Token</span>
                        <div class="token-row">
                            <input
                                type={showToken ? "text" : "password"}
                                placeholder="Host bearer token"
                                bind:value={draftConfig.hostToken}
                            />
                            <button
                                type="button"
                                class="btn subtle"
                                onclick={() => (showToken = !showToken)}
                            >
                                {showToken ? "Hide" : "Show"}
                            </button>
                        </div>
                    </label>

                    <label>
                        <span>Public Join Base URL (optional override)</span>
                        <input
                            type="url"
                            placeholder="Defaults to Server URL"
                            bind:value={draftConfig.publicJoinBaseUrl}
                        />
                    </label>

                    <label class="checkbox-row">
                        <input type="checkbox" bind:checked={draftConfig.autoConnect} />
                        <span>Auto-connect on launch</span>
                    </label>

                    <div class="modal-actions">
                        {#if isConnected || isConnecting}
                            <button
                                type="button"
                                class="btn danger-soft"
                                disabled={busy}
                                onclick={handleDisconnect}
                            >
                                Disconnect
                            </button>
                        {/if}
                        <div class="spacer"></div>
                        <button
                            type="button"
                            class="btn subtle"
                            disabled={busy}
                            onclick={handleSaveOnly}
                        >
                            Save
                        </button>
                        <button type="submit" class="btn primary" disabled={busy}>
                            Save & Reconnect
                        </button>
                    </div>
                </form>
            </div>
        </div>
    {/if}
</div>

<style>
    .app-shell {
        position: relative;
        display: flex;
        flex-direction: column;
        width: 100vw;
        height: 100vh;
        overflow: hidden;
        background: radial-gradient(circle at top right, #182032, var(--bg) 55%);
    }

    .ambient-bg {
        position: absolute;
        inset: -40px;
        background-size: cover;
        background-position: center;
        filter: blur(90px) saturate(1.4);
        opacity: 0.24;
        pointer-events: none;
        transition: background-image 0.4s ease;
    }

    .topbar {
        position: relative;
        z-index: 2;
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 16px;
        padding: 16px 28px;
        border-bottom: 1px solid var(--border);
        background: rgba(11, 13, 18, 0.55);
        backdrop-filter: blur(16px);
    }

    .brand-group,
    .top-actions {
        display: flex;
        align-items: center;
        gap: 10px;
        flex-wrap: wrap;
    }

    .brand {
        font-size: 1.08rem;
        font-weight: 700;
        letter-spacing: -0.02em;
        margin-right: 6px;
    }

    .pill {
        display: inline-flex;
        align-items: center;
        gap: 7px;
        padding: 5px 11px;
        border-radius: 999px;
        font-size: 0.8rem;
        font-weight: 500;
        background: rgba(255, 255, 255, 0.06);
        border: 1px solid var(--border);
        color: var(--muted);
    }

    .pill .dot {
        width: 7px;
        height: 7px;
        border-radius: 50%;
        background: var(--muted);
    }

    .pill.ok {
        color: #d1fae5;
    }

    .pill.ok .dot {
        background: var(--ok);
    }

    .pill.warn {
        color: #fef3c7;
    }

    .pill.warn .dot {
        background: var(--warn);
    }

    .pill.bad .dot {
        background: var(--danger);
    }

    .error-banner {
        position: relative;
        z-index: 2;
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 16px;
        margin: 12px 28px 0;
        padding: 10px 14px;
        border-radius: 10px;
        background: rgba(248, 113, 113, 0.14);
        border: 1px solid rgba(248, 113, 113, 0.35);
        color: #fecaca;
        font-size: 0.9rem;
    }

    .stage {
        position: relative;
        z-index: 1;
        flex: 1;
        min-height: 0;
        display: flex;
        padding: 28px;
    }

    .center-card {
        margin: auto;
        width: min(460px, 100%);
        padding: 32px;
        border-radius: 20px;
        background: var(--surface);
        border: 1px solid var(--border);
        backdrop-filter: blur(22px);
    }

    .center-card.lobby {
        text-align: center;
    }

    .center-card h1 {
        font-size: 1.7rem;
        font-weight: 700;
        letter-spacing: -0.02em;
    }

    .subtitle {
        margin-top: 8px;
        margin-bottom: 24px;
        color: var(--muted);
        line-height: 1.45;
    }

    .hint {
        margin-top: 16px;
        color: var(--muted);
        font-size: 0.86rem;
    }

    .form {
        display: flex;
        flex-direction: column;
        gap: 16px;
    }

    .form label {
        display: flex;
        flex-direction: column;
        gap: 6px;
        font-size: 0.86rem;
        color: var(--muted);
    }

    .form input[type="url"],
    .form input[type="text"],
    .form input[type="password"] {
        width: 100%;
        padding: 10px 12px;
        border-radius: 10px;
        border: 1px solid var(--border);
        background: rgba(11, 13, 18, 0.8);
        color: var(--text);
        outline: none;
    }

    .form input:focus {
        border-color: var(--accent);
    }

    .token-row {
        display: flex;
        gap: 8px;
    }

    .checkbox-row {
        flex-direction: row !important;
        align-items: center;
        gap: 10px !important;
        color: var(--text) !important;
        cursor: pointer;
    }

    .inline-error {
        font-size: 0.86rem;
        color: #fca5a5;
    }

    .btn {
        padding: 8px 14px;
        border-radius: 10px;
        border: 1px solid var(--border);
        background: rgba(255, 255, 255, 0.06);
        font-size: 0.88rem;
        font-weight: 500;
        transition: background 0.15s ease, border-color 0.15s ease, opacity 0.15s ease;
    }

    .btn:disabled {
        opacity: 0.45;
        cursor: not-allowed;
    }

    .btn.subtle:hover:not(:disabled) {
        background: var(--surface-hover);
    }

    .btn.primary {
        border-color: transparent;
        background: var(--accent);
        color: #06131a;
        font-weight: 700;
    }

    .btn.primary:hover:not(:disabled) {
        filter: brightness(1.08);
    }

    .btn.danger-soft {
        color: #fecaca;
        background: rgba(248, 113, 113, 0.14);
        border-color: rgba(248, 113, 113, 0.28);
    }

    .btn.danger-soft:hover:not(:disabled) {
        background: rgba(248, 113, 113, 0.24);
    }

    .btn.active-warn {
        color: #fef3c7;
        background: rgba(251, 191, 36, 0.16);
        border-color: rgba(251, 191, 36, 0.35);
    }

    .btn.wide {
        width: 100%;
        padding: 12px;
    }

    .btn.large {
        padding: 14px 32px;
        font-size: 1.05rem;
    }

    .link-btn {
        background: none;
        border: none;
        color: var(--accent);
        font-size: 0.84rem;
        font-weight: 500;
        padding: 2px 4px;
    }

    .link-btn:hover {
        text-decoration: underline;
    }

    .tv-grid {
        display: grid;
        grid-template-columns: minmax(0, 1.3fr) minmax(340px, 0.9fr);
        gap: 32px;
        width: 100%;
        min-height: 0;
    }

    .now-playing {
        display: flex;
        flex-direction: column;
        justify-content: center;
        gap: 24px;
        min-height: 0;
        padding: 8px 12px;
    }

    .cover-frame {
        width: min(44vh, 420px);
        aspect-ratio: 1;
        border-radius: 22px;
        overflow: hidden;
        background: rgba(255, 255, 255, 0.05);
        border: 1px solid var(--border);
        box-shadow: 0 28px 70px rgba(0, 0, 0, 0.55);
    }

    .cover-frame img {
        width: 100%;
        height: 100%;
        object-fit: cover;
        display: block;
    }

    .cover-placeholder {
        width: 100%;
        height: 100%;
        display: grid;
        place-items: center;
        font-size: 5rem;
        color: rgba(255, 255, 255, 0.2);
    }

    .track-meta {
        max-width: 680px;
    }

    .track-title {
        font-size: clamp(1.9rem, 3.6vw, 3.2rem);
        font-weight: 800;
        letter-spacing: -0.03em;
        line-height: 1.08;
    }

    .track-title.muted {
        color: var(--muted);
    }

    .track-artist {
        margin-top: 10px;
        font-size: clamp(1.05rem, 1.7vw, 1.45rem);
        color: var(--muted);
    }

    .sep {
        margin: 0 8px;
        opacity: 0.5;
    }

    .contributor {
        display: inline-block;
        margin-top: 14px;
        padding: 5px 12px;
        border-radius: 999px;
        font-size: 0.85rem;
        font-weight: 600;
        background: var(--accent-soft);
        color: var(--accent);
    }

    .progress-wrap {
        margin-top: 22px;
    }

    .progress-track {
        width: 100%;
        height: 6px;
        border-radius: 999px;
        background: rgba(255, 255, 255, 0.14);
        overflow: hidden;
    }

    .progress-fill {
        height: 100%;
        border-radius: 999px;
        background: var(--accent);
        transition: width 0.2s linear;
    }

    .time-row {
        display: flex;
        justify-content: space-between;
        margin-top: 8px;
        font-size: 0.86rem;
        color: var(--muted);
        font-variant-numeric: tabular-nums;
    }

    .transport {
        display: flex;
        gap: 10px;
        margin-top: 20px;
    }

    .side-panel {
        display: flex;
        flex-direction: column;
        gap: 20px;
        min-height: 0;
    }

    .qr-card,
    .queue-card {
        border-radius: 20px;
        background: var(--surface);
        border: 1px solid var(--border);
        backdrop-filter: blur(20px);
    }

    .qr-card {
        display: flex;
        align-items: center;
        gap: 20px;
        padding: 18px;
    }

    .qr-frame {
        flex-shrink: 0;
        width: 148px;
        height: 148px;
        padding: 8px;
        border-radius: 14px;
        background: #ffffff;
    }

    .qr-frame img {
        width: 100%;
        height: 100%;
        display: block;
    }

    .qr-info {
        display: flex;
        flex-direction: column;
        align-items: flex-start;
        gap: 6px;
        min-width: 0;
    }

    .qr-label {
        font-size: 0.86rem;
        color: var(--muted);
        text-transform: uppercase;
        letter-spacing: 0.08em;
        font-weight: 600;
    }

    .room-code {
        font-family: ui-monospace, "Cascadia Code", "JetBrains Mono", monospace;
        font-size: clamp(2rem, 3vw, 2.7rem);
        font-weight: 800;
        letter-spacing: 0.14em;
        line-height: 1.05;
    }

    .join-url {
        max-width: 100%;
        font-size: 0.8rem;
        color: var(--muted);
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .queue-card {
        flex: 1;
        min-height: 0;
        display: flex;
        flex-direction: column;
        padding: 18px;
    }

    .queue-head {
        display: flex;
        align-items: center;
        justify-content: space-between;
        margin-bottom: 14px;
    }

    .queue-head h2 {
        font-size: 1rem;
        font-weight: 700;
    }

    .queue-empty {
        color: var(--muted);
        font-size: 0.92rem;
        margin: auto 0;
        text-align: center;
    }

    .queue-list {
        list-style: none;
        overflow-y: auto;
        display: flex;
        flex-direction: column;
        gap: 8px;
        padding-right: 4px;
    }

    .queue-item {
        display: flex;
        align-items: center;
        gap: 12px;
        padding: 9px 10px;
        border-radius: 12px;
        background: rgba(255, 255, 255, 0.04);
        border: 1px solid rgba(255, 255, 255, 0.05);
    }

    .q-index {
        width: 20px;
        text-align: center;
        font-size: 0.84rem;
        color: var(--muted);
        font-variant-numeric: tabular-nums;
    }

    .q-thumb {
        width: 42px;
        height: 42px;
        border-radius: 8px;
        object-fit: cover;
        flex-shrink: 0;
        background: rgba(255, 255, 255, 0.07);
    }

    .q-thumb.placeholder {
        display: grid;
        place-items: center;
        color: var(--muted);
    }

    .q-meta {
        flex: 1;
        min-width: 0;
        display: flex;
        flex-direction: column;
        gap: 2px;
    }

    .q-title {
        font-size: 0.94rem;
        font-weight: 600;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .q-sub {
        font-size: 0.8rem;
        color: var(--muted);
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .q-dur {
        font-size: 0.8rem;
        color: var(--muted);
        font-variant-numeric: tabular-nums;
    }

    .q-remove {
        width: 28px;
        height: 28px;
        border-radius: 8px;
        border: none;
        background: transparent;
        color: var(--muted);
        font-size: 1.2rem;
        line-height: 1;
    }

    .q-remove:hover {
        background: rgba(255, 255, 255, 0.1);
        color: var(--text);
    }

    .modal-backdrop {
        position: fixed;
        inset: 0;
        z-index: 20;
        display: grid;
        place-items: center;
        padding: 20px;
        background: rgba(0, 0, 0, 0.65);
        backdrop-filter: blur(8px);
    }

    .modal {
        width: min(460px, 100%);
        padding: 24px;
        border-radius: 18px;
        background: var(--surface-solid);
        border: 1px solid var(--border);
    }

    .modal-head {
        display: flex;
        align-items: center;
        justify-content: space-between;
        margin-bottom: 18px;
    }

    .modal-head h2 {
        font-size: 1.15rem;
    }

    .modal-actions {
        display: flex;
        align-items: center;
        gap: 8px;
        margin-top: 6px;
    }

    .spacer {
        flex: 1;
    }

    @media (max-width: 960px) {
        .tv-grid {
            grid-template-columns: 1fr;
            overflow-y: auto;
        }

        .cover-frame {
            width: 240px;
        }
    }
</style>