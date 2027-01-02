<script lang="ts">
    import Icons from "$lib/components/Icons.svelte";
    import LyricsPanel from "$lib/components/LyricsPanel.svelte";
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

    const LYRICS_PREF_KEY = "passtheaux.showLyrics";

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
            queue: [],
            playerState: null
        },
        lastError: null
    });

    let config = $state<AppConfig>(emptyConfig());
    let draftConfig = $state<AppConfig>(emptyConfig());
    let snapshot = $state<ClientSnapshot>(emptySnapshot());
    let settingsOpen = $state(false);
    let qrModalOpen = $state(false);
    let qrDialogEl = $state<HTMLDialogElement | null>(null);
    let showLyrics = $state(true);
    let showToken = $state(false);
    let isFullscreen = $state(false);
    let qrDataUrl = $state("");
    let displayProgressMs = $state(0);
    let isSeeking = $state(false);
    let seekPreviewMs = $state(0);
    let uiError = $state<string | null>(null);
    let busy = $state(false);
    let draggedQueueItemId = $state<string | null>(null);
    let queueDropTargetId = $state<string | null>(null);
    let queueDropAfter = $state(false);
    let queuePointerDrag: {
        queueItemId: string;
        pointerId: number;
        startX: number;
        startY: number;
        active: boolean;
    } | null = null;

    const isConnected = $derived(snapshot.status.kind === "connected");
    const isConnecting = $derived(
        snapshot.status.kind === "connecting" || snapshot.status.kind === "reconnecting"
    );
    const activeError = $derived(uiError ?? snapshot.lastError ?? null);
    const nowPlaying = $derived(snapshot.room.nowPlaying);
    const inRoom = $derived(Boolean((isConnected || isConnecting) && snapshot.room.roomCode));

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
        const rawServer = config.serverUrl.trim();
        if (!rawServer) return "";
        try {
            const parsed = new URL(rawServer);
            const protocol =
                parsed.protocol === "wss:"
                    ? "https:"
                    : parsed.protocol === "ws:"
                      ? "http:"
                      : parsed.protocol;
            return `${protocol}//${parsed.host}/join?room=${encodeURIComponent(code)}`;
        } catch {
            const serverBase = rawServer
                .replace(/\/ws(\?.*)?$/i, "")
                .replace(/\/+$/, "")
                .replace(/^wss:\/\//i, "https://")
                .replace(/^ws:\/\//i, "http://");
            return `${serverBase}/join?room=${encodeURIComponent(code)}`;
        }
    });

    const displayJoinUrl = $derived(effectiveJoinUrl.replace(/^https?:\/\//i, ""));

    const statusLabel = $derived.by(() => {
        const s = snapshot.status;
        if (s.kind === "connected") return "Server Online";
        if (s.kind === "connecting") return "Connecting…";
        if (s.kind === "reconnecting") return `Reconnecting (#${s.attempt})`;
        return "Disconnected";
    });

    const ambientBgValue = $derived(
        nowPlaying?.track.coverUrl ? `url(${JSON.stringify(nowPlaying.track.coverUrl)})` : ""
    );

    $effect(() => {
        const dialog = qrDialogEl;
        if (!dialog) return;
        if (qrModalOpen && !dialog.open) {
            dialog.showModal();
        } else if (!qrModalOpen && dialog.open) {
            dialog.close();
        }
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
                    qrDataUrl = "";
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
    const playbackSeekRevision = $derived(nowPlaying?.seekRevision ?? 0);
    const activeProgressMs = $derived(isSeeking ? seekPreviewMs : displayProgressMs);
    const progressPercent = $derived.by(() => {
        const dur = playbackDurationMs;
        if (dur <= 0) return 0;
        return Math.max(0, Math.min(100, (activeProgressMs / dur) * 100));
    });

    $effect(() => {
        const trackId = playbackTrackId;
        const isPlaying = playbackIsPlaying;
        const anchorProgress = playbackProgressMs;
        const updatedAtMs = playbackUpdatedAtMs;
        const duration = playbackDurationMs;
        void playbackSeekRevision;

        if (!trackId) {
            displayProgressMs = 0;
            return;
        }

        // Only re-anchor when actual playback state changes, not on queue-only StateSyncs.
        const now = Date.now();
        const isValidEpochMs =
            Number.isFinite(updatedAtMs) &&
            updatedAtMs > 1_000_000_000_000 &&
            updatedAtMs <= now + 60_000;
        const anchorLocal = isValidEpochMs ? Math.min(updatedAtMs, now) : now;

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

    function toggleLyrics() {
        showLyrics = !showLyrics;
        try {
            localStorage.setItem(LYRICS_PREF_KEY, String(showLyrics));
        } catch {
            // Ignore storage errors
        }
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

    function sendQueueOrder(reordered: ClientSnapshot["room"]["queue"]) {
        const orderedQueueItemIds = reordered
            .map((track) => track.queueItemId)
            .filter((id): id is string => Boolean(id));
        if (
            orderedQueueItemIds.length === reordered.length &&
            orderedQueueItemIds.some((id, index) => id !== snapshot.room.queue[index]?.queueItemId)
        ) {
            void dispatch({ type: "reorder_queue", orderedQueueItemIds });
        }
    }

    function beginQueuePointerDrag(event: PointerEvent, queueItemId: string | null | undefined) {
        if (!queueItemId || !event.isPrimary || event.button !== 0) {
            event.preventDefault();
            return;
        }
        queuePointerDrag = {
            queueItemId,
            pointerId: event.pointerId,
            startX: event.clientX,
            startY: event.clientY,
            active: false
        };
        queueDropTargetId = null;
        (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
        event.preventDefault();
    }

    function updateQueuePointerTarget(clientX: number, clientY: number) {
        const target = document.elementFromPoint(clientX, clientY)?.closest(
            "[data-queue-item-id]"
        ) as HTMLElement | null;
        const targetQueueItemId = target?.dataset.queueItemId;
        if (!targetQueueItemId || targetQueueItemId === queuePointerDrag?.queueItemId) {
            queueDropTargetId = null;
            return;
        }
        const rect = target.getBoundingClientRect();
        queueDropTargetId = targetQueueItemId;
        queueDropAfter = clientY > rect.top + rect.height / 2;
    }

    function moveQueuePointer(event: PointerEvent) {
        const drag = queuePointerDrag;
        if (!drag || drag.pointerId !== event.pointerId) return;

        if (!drag.active) {
            const distance = Math.hypot(event.clientX - drag.startX, event.clientY - drag.startY);
            if (distance < 5) return;
            drag.active = true;
            draggedQueueItemId = drag.queueItemId;
        }

        event.preventDefault();
        updateQueuePointerTarget(event.clientX, event.clientY);
    }

    function finishQueuePointerDrag(event: PointerEvent, shouldReorder: boolean) {
        const drag = queuePointerDrag;
        if (!drag || drag.pointerId !== event.pointerId) return;

        if (shouldReorder && drag.active) {
            updateQueuePointerTarget(event.clientX, event.clientY);
            const targetQueueItemId = queueDropTargetId;
            const reordered = [...snapshot.room.queue];
            const sourceIndex = reordered.findIndex((track) => track.queueItemId === drag.queueItemId);
            const targetIndex = reordered.findIndex((track) => track.queueItemId === targetQueueItemId);
            if (sourceIndex >= 0 && targetIndex >= 0) {
                const [moved] = reordered.splice(sourceIndex, 1);
                let insertionIndex = reordered.findIndex(
                    (track) => track.queueItemId === targetQueueItemId
                );
                if (queueDropAfter) insertionIndex += 1;
                reordered.splice(insertionIndex, 0, moved);
                sendQueueOrder(reordered);
            }
        }

        queuePointerDrag = null;
        draggedQueueItemId = null;
        queueDropTargetId = null;
        queueDropAfter = false;
    }

    function handleSeekInput(event: Event) {
        const positionMs = Number((event.currentTarget as HTMLInputElement).value);
        if (Number.isFinite(positionMs)) {
            isSeeking = true;
            seekPreviewMs = positionMs;
        }
    }

    function seekTo(event: Event) {
        const positionMs = Number((event.currentTarget as HTMLInputElement).value);
        isSeeking = false;
        if (Number.isFinite(positionMs)) {
            displayProgressMs = positionMs;
            void dispatch({ type: "seek", positionMs });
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
        try {
            const stored = localStorage.getItem(LYRICS_PREF_KEY);
            if (stored === "false") {
                showLyrics = false;
            }
        } catch {
            // Ignore storage errors
        }

        let unlisten: (() => void) | undefined;
        let disposed = false;
        const onPointerMove = (event: PointerEvent) => moveQueuePointer(event);
        const onPointerUp = (event: PointerEvent) => finishQueuePointerDrag(event, true);
        const onPointerCancel = (event: PointerEvent) => finishQueuePointerDrag(event, false);
        window.addEventListener("pointermove", onPointerMove, { passive: false });
        window.addEventListener("pointerup", onPointerUp);
        window.addEventListener("pointercancel", onPointerCancel);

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
            } else if (e.key === "Escape") {
                if (settingsOpen) {
                    settingsOpen = false;
                }
            }
        };

        window.addEventListener("keydown", onKeydown);

        return () => {
            disposed = true;
            unlisten?.();
            window.removeEventListener("keydown", onKeydown);
            window.removeEventListener("pointermove", onPointerMove);
            window.removeEventListener("pointerup", onPointerUp);
            window.removeEventListener("pointercancel", onPointerCancel);
        };
    });
</script>

<UpdateBanner />

<div class="app-shell">
    {#if ambientBgValue}
        <div class="ambient-bg" style:background-image={ambientBgValue}></div>
    {/if}
    <div class="ambient-scrim"></div>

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
                    {snapshot.room.bridgeConnected ? "Tidaluna Plugin Linked" : "Tidaluna Plugin Offline"}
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
            {#if inRoom}
                <button
                    type="button"
                    class={["nav-pill", { active: showLyrics }]}
                    onclick={toggleLyrics}
                    title="Toggle synced lyrics"
                >
                    <Icons name="lyrics" size={14} />
                    <span>Lyrics</span>
                </button>

                <button
                    type="button"
                    class={["nav-pill", { "warn-active": snapshot.room.locked }]}
                    onclick={() => dispatch({ type: "set_locked", locked: !snapshot.room.locked })}
                    title={snapshot.room.locked ? "Unlock Queue" : "Lock Queue"}
                >
                    <Icons name={snapshot.room.locked ? "lock" : "unlock"} size={14} />
                    <span>{snapshot.room.locked ? "Locked" : "Lock Queue"}</span>
                </button>

                <button
                    type="button"
                    class="nav-pill danger"
                    onclick={() => dispatch({ type: "end_room" })}
                    title="End Room"
                >
                    <Icons name="power" size={14} />
                    <span>End Room</span>
                </button>
            {/if}

            <button
                type="button"
                class="icon-btn"
                onclick={toggleFullscreen}
                title={isFullscreen ? "Exit Fullscreen (F11)" : "Fullscreen (F11)"}
                aria-label={isFullscreen ? "Exit Fullscreen" : "Fullscreen"}
            >
                <Icons name={isFullscreen ? "compress" : "expand"} size={17} />
            </button>
            <button
                type="button"
                class="icon-btn"
                onclick={openSettings}
                title="Settings"
                aria-label="Settings"
            >
                <Icons name="settings" size={17} />
            </button>
        </div>
    </header>

    {#if activeError && snapshot.status.kind !== "disconnected"}
        <div class="error-banner">
            <span>{activeError}</span>
            <button type="button" class="link-btn" onclick={() => (uiError = null)}>Dismiss</button>
        </div>
    {/if}

    <main class={["stage", { "in-room": inRoom }]}>
        {#if !isConnected && !isConnecting}
            <section class="center-card">
                <h1>Connect to Server</h1>
                <p class="subtitle">
                    Point the TV client at your PassTheAux Axum server over HTTPS/WSS.
                </p>

                <form class="form" onsubmit={handleSaveAndConnect}>
                    <label>
                        <span>Server WebSocket URL (wss://)</span>
                        <input
                            type="url"
                            placeholder="wss://aux.yourdomain.com/ws?role=host"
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
                            placeholder="https://aux.yourdomain.com"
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
                    type="button"
                    class="btn primary large"
                    disabled={!isConnected}
                    onclick={() => dispatch({ type: "start_room" })}
                >
                    Start Room
                </button>

                {#if isConnected && !snapshot.room.bridgeConnected}
                    <p class="hint">
                        The Tidaluna bridge plugin is not connected yet — you can still start the room now.
                    </p>
                {/if}
            </section>
        {:else}
            <div class="room-grid">
                <section class={["main-stage", { "lyrics-on": showLyrics, "lyrics-off": !showLyrics }]}>
                    <div class="cover-column">
                        <div class="cover-frame">
                            {#if nowPlaying?.track.coverUrl}
                                <img src={nowPlaying.track.coverUrl} alt={nowPlaying.track.title} />
                            {:else}
                                <div class="cover-placeholder">
                                    <Icons name="music" size={showLyrics ? 52 : 76} />
                                </div>
                            {/if}
                        </div>

                        {#if showLyrics && nowPlaying?.track.addedBy}
                            <span class="contributor">Added by {nowPlaying.track.addedBy}</span>
                        {/if}

                        {#if !showLyrics}
                            <div class="hero-meta">
                                {#if nowPlaying}
                                    <h1 class="hero-title">{nowPlaying.track.title}</h1>
                                    <p class="hero-artist">
                                        {nowPlaying.track.artist}
                                        {#if nowPlaying.track.album}
                                            <span class="sep">•</span>
                                            {nowPlaying.track.album}
                                        {/if}
                                    </p>
                                    {#if nowPlaying.track.addedBy}
                                        <span class="contributor">Added by {nowPlaying.track.addedBy}</span>
                                    {/if}
                                {:else}
                                    <h1 class="hero-title muted">Nothing Playing</h1>
                                    <p class="hero-artist">
                                        Scan the QR code in the corner to add the first track.
                                    </p>
                                {/if}
                            </div>
                        {/if}
                    </div>

                    {#if showLyrics}
                        <div class="lyrics-column">
                            <LyricsPanel
                                track={nowPlaying?.track ?? null}
                                progressMs={displayProgressMs}
                                seekRevision={nowPlaying?.seekRevision ?? 0}
                            />
                        </div>
                    {/if}
                </section>

                <aside class="side-panel">
                    <div class="queue-card">
                        <div class="queue-head">
                            <h2>Play queue</h2>
                            {#if snapshot.room.queue.length > 0}
                                <button
                                    type="button"
                                    class="link-btn"
                                    onclick={() => dispatch({ type: "clear_queue" })}
                                >
                                    Clear
                                </button>
                            {/if}
                        </div>

                        {#if nowPlaying}
                            <div class="queue-section-label">Now playing</div>
                            <div class="queue-item is-current">
                                {#if nowPlaying.track.coverUrl}
                                    <img class="q-thumb" src={nowPlaying.track.coverUrl} alt="" />
                                {:else}
                                    <div class="q-thumb placeholder">
                                        <Icons name="music" size={16} />
                                    </div>
                                {/if}
                                <div class="q-meta">
                                    <span class="q-title">{nowPlaying.track.title}</span>
                                    <span class="q-sub">
                                        {nowPlaying.track.artist}
                                        {#if nowPlaying.track.addedBy}
                                            · {nowPlaying.track.addedBy}
                                        {/if}
                                    </span>
                                </div>
                                <span class="q-dur">{formatMs(nowPlaying.track.durationMs)}</span>
                            </div>
                        {/if}

                        <div class="queue-section-label next-label">
                            Next up ({snapshot.room.queue.length})
                        </div>

                        {#if snapshot.room.queue.length === 0}
                            <p class="queue-empty">Queue is empty — waiting for guests.</p>
                        {:else}
                            <ul class="queue-list">
                                {#each snapshot.room.queue as track, i (track.queueItemId ?? `${track.trackId}-${i}`)}
                                    <li
                                        data-queue-item-id={track.queueItemId ?? ""}
                                        class={{
                                            "queue-item": true,
                                            "is-dragging": draggedQueueItemId === track.queueItemId,
                                            "drop-before": queueDropTargetId === track.queueItemId && !queueDropAfter,
                                            "drop-after": queueDropTargetId === track.queueItemId && queueDropAfter
                                        }}
                                    >
                                        {#if track.coverUrl}
                                            <img class="q-thumb" src={track.coverUrl} alt="" draggable="false" />
                                        {:else}
                                            <div class="q-thumb placeholder">
                                                <Icons name="music" size={16} />
                                            </div>
                                        {/if}
                                        <button
                                            type="button"
                                            class="q-drag-handle"
                                            aria-label={`Drag ${track.title} to reorder`}
                                            title="Drag to reorder"
                                            onpointerdown={(event) => beginQueuePointerDrag(event, track.queueItemId)}
                                        >⠿</button>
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
                                                type="button"
                                                class="q-action"
                                                title="Play this track now"
                                                aria-label={`Play ${track.title} now`}
                                                disabled={!snapshot.room.bridgeConnected}
                                                onclick={() =>
                                                    dispatch({
                                                        type: "play_now",
                                                        queueItemId: track.queueItemId!
                                                    })}
                                            >
                                                Play
                                            </button>
                                            <button
                                                type="button"
                                                class="q-remove"
                                                title="Remove from queue"
                                                aria-label={`Remove ${track.title}`}
                                                onclick={() =>
                                                    dispatch({
                                                        type: "remove_track",
                                                        queueItemId: track.queueItemId!
                                                    })}
                                            >
                                                <Icons name="close" size={14} />
                                            </button>
                                        {/if}
                                    </li>
                                {/each}
                            </ul>
                        {/if}
                    </div>

                    <div class="qr-card">
                        <button
                            type="button"
                            class="qr-frame"
                            onclick={() => (qrModalOpen = true)}
                            title="Click to enlarge QR code"
                            aria-label="Enlarge room QR code"
                        >
                            {#if qrDataUrl}
                                <img src={qrDataUrl} alt="Scan to join room" />
                            {:else}
                                <div class="qr-placeholder">
                                    <Icons name="qr" size={28} />
                                </div>
                            {/if}
                        </button>

                        <div class="qr-info">
                            <span class="qr-label">Scan to add songs</span>
                            <span class="room-code">{snapshot.room.roomCode}</span>
                            <span class="join-url" title={effectiveJoinUrl}>{displayJoinUrl}</span>
                            <button
                                type="button"
                                class="qr-regen"
                                onclick={() => dispatch({ type: "regenerate_code" })}
                            >
                                <Icons name="refresh" size={12} />
                                <span>Regenerate code</span>
                            </button>
                        </div>
                    </div>
                </aside>
            </div>
        {/if}
    </main>

    {#if inRoom}
        <footer class="player-bar">
            <div class="player-left">
                {#if nowPlaying}
                    <div class="p-meta">
                        <span class="p-title">{nowPlaying.track.title}</span>
                        <span class="p-artist">
                            {nowPlaying.track.artist}
                            {#if nowPlaying.track.album}
                                <span class="sep">·</span>
                                {nowPlaying.track.album}
                            {/if}
                        </span>
                    </div>
                {:else}
                    <div class="p-meta">
                        <span class="p-title muted">Nothing playing</span>
                        <span class="p-artist">Add a track via QR code</span>
                    </div>
                {/if}
            </div>

            <div class="player-center">
                <div class="transport">
                    <button
                        type="button"
                        class="ctrl-skip ctrl-previous"
                        onclick={() => dispatch({ type: "previous" })}
                        aria-label="Previous track"
                        title="Previous"
                    >
                        <Icons name="skip" size={18} />
                    </button>
                    <button
                        type="button"
                        class="ctrl-play"
                        onclick={() => dispatch({ type: nowPlaying?.isPlaying ? "pause" : "play" })}
                        aria-label={nowPlaying?.isPlaying ? "Pause" : "Play"}
                        title={nowPlaying?.isPlaying ? "Pause" : "Play"}
                    >
                        <Icons name={nowPlaying?.isPlaying ? "pause" : "play"} size={18} />
                    </button>
                    <button
                        type="button"
                        class="ctrl-skip"
                        onclick={() => dispatch({ type: "skip" })}
                        aria-label="Skip track"
                        title="Skip"
                    >
                        <Icons name="skip" size={18} />
                    </button>
                </div>

                <div class="progress-row">
                    <span class="time-text">{formatMs(activeProgressMs)}</span>
                    <input
                        class="progress-track"
                        type="range"
                        min="0"
                        max={Math.max(1, playbackDurationMs)}
                        value={Math.min(activeProgressMs, playbackDurationMs || activeProgressMs)}
                        style:--progress={`${progressPercent}%`}
                        disabled={!nowPlaying || !snapshot.room.bridgeConnected}
                        aria-label="Seek playback"
                        oninput={handleSeekInput}
                        onchange={seekTo}
                    />
                    <span class="time-text">
                        {formatMs(nowPlaying?.track.durationMs ?? 0)}
                    </span>
                </div>
            </div>

            <div class="player-right">
                <button
                    type="button"
                    class={["player-toggle", { active: snapshot.room.playerState?.shuffle }]}
                    disabled={!snapshot.room.bridgeConnected}
                    title="Toggle shuffle"
                    aria-label="Toggle shuffle"
                    onclick={() =>
                        dispatch({
                            type: "set_shuffle",
                            enabled: !(snapshot.room.playerState?.shuffle ?? false)
                        })}
                >
                    Shuffle
                </button>
                <button
                    type="button"
                    class="player-toggle"
                    disabled={!snapshot.room.bridgeConnected}
                    title="Toggle mute"
                    aria-label="Toggle mute"
                    onclick={() => dispatch({ type: "toggle_mute" })}
                >
                    {snapshot.room.playerState?.muted ? "Unmute" : "Mute"}
                </button>
                <label class="volume-control">
                    <span>Vol</span>
                    <input
                        type="range"
                        min="0"
                        max="100"
                        value={snapshot.room.playerState?.volume ?? 50}
                        disabled={!snapshot.room.bridgeConnected}
                        aria-label="Volume"
                        onchange={(event) =>
                            dispatch({
                                type: "set_volume",
                                volume: Number((event.currentTarget as HTMLInputElement).value)
                            })}
                    />
                </label>
                <select
                    class="repeat-control"
                    value={snapshot.room.playerState?.repeatMode ?? "off"}
                    disabled={!snapshot.room.bridgeConnected}
                    aria-label="Repeat mode"
                    onchange={(event) => {
                        const mode = (event.currentTarget as HTMLSelectElement).value;
                        if (mode === "off" || mode === "all" || mode === "one") {
                            dispatch({ type: "set_repeat_mode", mode });
                        }
                    }}
                >
                    <option value="off">Repeat off</option>
                    <option value="all">Repeat all</option>
                    <option value="one">Repeat one</option>
                </select>
            </div>
        </footer>
    {/if}

    {#if qrModalOpen && snapshot.room.roomCode}
        <dialog
            bind:this={qrDialogEl}
            class="modal-backdrop"
            aria-label="Join Room QR Code"
            onclose={() => (qrModalOpen = false)}
            onclick={(e) => {
                if (e.target === e.currentTarget) qrDialogEl?.close();
            }}
        >
            <div class="modal qr-modal">
                <div class="modal-head">
                    <h2>Join Room</h2>
                    <button
                        type="button"
                        class="q-remove"
                        aria-label="Close"
                        onclick={() => qrDialogEl?.close()}
                    >
                        <Icons name="close" size={18} />
                    </button>
                </div>

                <div class="qr-modal-body">
                    <div class="qr-modal-frame">
                        {#if qrDataUrl}
                            <img src={qrDataUrl} alt="Scan to join room" />
                        {/if}
                    </div>
                    <span class="qr-modal-code">{snapshot.room.roomCode}</span>
                    <span class="qr-modal-url">{displayJoinUrl}</span>
                </div>
            </div>
        </dialog>
    {/if}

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
                    <button
                        type="button"
                        class="q-remove"
                        aria-label="Close"
                        onclick={() => (settingsOpen = false)}
                    >
                        <Icons name="close" size={18} />
                    </button>
                </div>

                <form class="form" onsubmit={handleSaveAndConnect}>
                    <label>
                        <span>Server URL</span>
                        <input
                            type="url"
                            placeholder="wss://aux.yourdomain.com/ws?role=host"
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
                            placeholder="https://aux.yourdomain.com"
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
        background: radial-gradient(circle at 20% 20%, #1d222c, var(--bg) 62%);
    }

    .ambient-bg {
        position: absolute;
        inset: -70px;
        background-size: cover;
        background-position: center;
        filter: blur(95px) saturate(1.25) brightness(0.42);
        pointer-events: none;
        transform: scale(1.08);
        transition: background-image 0.45s ease;
    }

    .ambient-scrim {
        position: absolute;
        inset: 0;
        background: linear-gradient(
            180deg,
            rgba(8, 10, 14, 0.28) 0%,
            rgba(8, 10, 14, 0.14) 45%,
            rgba(8, 10, 14, 0.56) 100%
        );
        pointer-events: none;
    }

    .topbar {
        position: relative;
        z-index: 3;
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 14px;
        height: 58px;
        padding: 0 24px;
        flex-shrink: 0;
    }

    .brand-group,
    .top-actions {
        display: flex;
        align-items: center;
        gap: 8px;
        flex-wrap: nowrap;
        min-width: 0;
    }

    .brand {
        font-size: 1.02rem;
        font-weight: 700;
        letter-spacing: -0.02em;
        margin-right: 4px;
        white-space: nowrap;
    }

    .pill {
        display: inline-flex;
        align-items: center;
        gap: 6px;
        padding: 4px 10px;
        border-radius: 999px;
        font-size: 0.76rem;
        font-weight: 500;
        background: rgba(12, 14, 18, 0.46);
        border: 1px solid rgba(255, 255, 255, 0.1);
        backdrop-filter: blur(12px);
        color: var(--muted);
        white-space: nowrap;
    }

    .pill .dot {
        width: 6px;
        height: 6px;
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

    .nav-pill {
        display: inline-flex;
        align-items: center;
        gap: 6px;
        padding: 6px 13px;
        border-radius: 999px;
        border: 1px solid rgba(255, 255, 255, 0.12);
        background: rgba(12, 14, 18, 0.42);
        backdrop-filter: blur(12px);
        color: rgba(255, 255, 255, 0.86);
        font-size: 0.8rem;
        font-weight: 600;
        white-space: nowrap;
        transition: background 0.15s ease, color 0.15s ease, border-color 0.15s ease;
    }

    .nav-pill:hover {
        background: rgba(255, 255, 255, 0.14);
        color: #ffffff;
    }

    .nav-pill.active {
        background: #f5f6f8;
        color: #0e1015;
        border-color: #f5f6f8;
    }

    .nav-pill.warn-active {
        background: rgba(251, 191, 36, 0.22);
        color: #fef3c7;
        border-color: rgba(251, 191, 36, 0.42);
    }

    .nav-pill.danger:hover {
        background: rgba(248, 113, 113, 0.24);
        color: #fecaca;
        border-color: rgba(248, 113, 113, 0.35);
    }

    .icon-btn {
        display: inline-grid;
        place-items: center;
        width: 34px;
        height: 34px;
        border-radius: 999px;
        border: 1px solid transparent;
        background: transparent;
        color: rgba(255, 255, 255, 0.82);
        transition: background 0.15s ease, color 0.15s ease;
    }

    .icon-btn:hover {
        background: rgba(255, 255, 255, 0.12);
        color: #ffffff;
    }

    .error-banner {
        position: relative;
        z-index: 3;
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 16px;
        margin: 0 24px 10px;
        padding: 9px 14px;
        border-radius: 10px;
        background: rgba(248, 113, 113, 0.16);
        border: 1px solid rgba(248, 113, 113, 0.35);
        color: #fecaca;
        font-size: 0.88rem;
    }

    .stage {
        position: relative;
        z-index: 1;
        flex: 1;
        min-height: 0;
        display: flex;
        padding: 20px 24px;
    }

    .stage.in-room {
        padding: 8px 24px 12px;
    }

    .center-card {
        margin: auto;
        width: min(460px, 100%);
        padding: 32px;
        border-radius: 20px;
        background: var(--surface-strong);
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
        font-size: 0.8rem;
        font-weight: 600;
        padding: 2px 4px;
    }

    .link-btn:hover {
        text-decoration: underline;
    }

    /* Main Room Layout */
    .room-grid {
        display: grid;
        grid-template-columns: minmax(0, 1fr) clamp(320px, 27vw, 390px);
        gap: 24px;
        width: 100%;
        min-height: 0;
    }

    .main-stage {
        min-width: 0;
        min-height: 0;
        padding-top: 8px;
    }

    .main-stage.lyrics-on {
        display: grid;
        grid-template-columns: clamp(190px, 19vw, 260px) minmax(0, 1fr);
        gap: clamp(24px, 3vw, 44px);
        align-items: start;
    }

    .main-stage.lyrics-off {
        display: flex;
        align-items: flex-start;
        justify-content: flex-start;
    }

    .cover-column {
        display: flex;
        flex-direction: column;
        align-items: flex-start;
        gap: 14px;
        min-width: 0;
    }

    .main-stage.lyrics-off .cover-column {
        flex-direction: row;
        align-items: flex-start;
        gap: clamp(22px, 2.8vw, 40px);
        width: 100%;
    }

    .cover-frame {
        flex-shrink: 0;
        aspect-ratio: 1;
        border-radius: 12px;
        overflow: hidden;
        background: rgba(255, 255, 255, 0.06);
        border: 1px solid rgba(255, 255, 255, 0.08);
        box-shadow: 0 24px 64px rgba(0, 0, 0, 0.5);
        transition: width 0.25s cubic-bezier(0.22, 1, 0.36, 1);
    }

    .main-stage.lyrics-on .cover-frame {
        width: clamp(190px, 19vw, 260px);
    }

    .main-stage.lyrics-off .cover-frame {
        width: min(56vh, 460px);
        border-radius: 16px;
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
        color: rgba(255, 255, 255, 0.25);
    }

    .hero-meta {
        display: flex;
        flex-direction: column;
        align-items: flex-start;
        gap: 8px;
        min-width: 0;
        padding-top: 8px;
    }

    .hero-title {
        font-size: clamp(2rem, 3.6vw, 3.4rem);
        font-weight: 800;
        letter-spacing: -0.03em;
        line-height: 1.06;
        word-break: break-word;
    }

    .hero-title.muted {
        color: var(--muted);
    }

    .hero-artist {
        font-size: clamp(1.05rem, 1.65vw, 1.45rem);
        color: rgba(255, 255, 255, 0.72);
        line-height: 1.3;
    }

    .contributor {
        display: inline-flex;
        align-items: center;
        padding: 4px 11px;
        border-radius: 999px;
        font-size: 0.78rem;
        font-weight: 600;
        background: rgba(255, 255, 255, 0.12);
        border: 1px solid rgba(255, 255, 255, 0.12);
        color: rgba(255, 255, 255, 0.9);
    }

    .lyrics-column {
        height: 100%;
        min-height: 0;
        min-width: 0;
    }

    .sep {
        margin: 0 7px;
        opacity: 0.45;
    }

    /* Right Sidebar: Play queue + Bottom-right QR card */
    .side-panel {
        display: flex;
        flex-direction: column;
        gap: 12px;
        min-height: 0;
    }

    .queue-card,
    .qr-card {
        border-radius: 16px;
        background: var(--surface);
        border: 1px solid var(--border);
        backdrop-filter: blur(24px);
    }

    .queue-card {
        flex: 1;
        min-height: 0;
        display: flex;
        flex-direction: column;
        padding: 16px 14px;
    }

    .queue-head {
        display: flex;
        align-items: center;
        justify-content: space-between;
        padding: 0 4px 10px;
    }

    .queue-head h2 {
        font-size: 0.98rem;
        font-weight: 700;
        letter-spacing: -0.01em;
    }

    .queue-section-label {
        font-size: 0.72rem;
        font-weight: 600;
        text-transform: uppercase;
        letter-spacing: 0.06em;
        color: rgba(255, 255, 255, 0.5);
        padding: 4px 6px 6px;
    }

    .queue-section-label.next-label {
        margin-top: 8px;
    }

    .queue-empty {
        color: var(--muted);
        font-size: 0.88rem;
        margin: auto 0;
        text-align: center;
        padding: 12px;
    }

    .queue-list {
        list-style: none;
        flex: 1;
        min-height: 0;
        overflow-y: auto;
        display: flex;
        flex-direction: column;
        gap: 2px;
        padding-right: 2px;
    }

    .queue-item {
        display: flex;
        align-items: center;
        gap: 10px;
        padding: 7px 6px;
        border-radius: 10px;
        transition: background 0.14s ease;
    }

    .q-drag-handle {
        flex: 0 0 auto;
        color: rgba(255, 255, 255, 0.45);
        cursor: grab;
        font-size: 1.1rem;
        line-height: 1;
        user-select: none;
        touch-action: none;
        border: 0;
        background: transparent;
        padding: 0;
    }

    .queue-item.is-dragging {
        opacity: 0.45;
        cursor: grabbing;
    }

    .queue-item.drop-before {
        box-shadow: inset 0 2px var(--accent);
    }

    .queue-item.drop-after {
        box-shadow: inset 0 -2px var(--accent);
    }

    .queue-item:hover {
        background: rgba(255, 255, 255, 0.07);
    }

    .queue-item.is-current {
        background: rgba(255, 255, 255, 0.1);
        border: 1px solid rgba(255, 255, 255, 0.08);
    }

    .q-thumb {
        width: 38px;
        height: 38px;
        border-radius: 6px;
        object-fit: cover;
        flex-shrink: 0;
        background: rgba(255, 255, 255, 0.08);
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
        font-size: 0.88rem;
        font-weight: 600;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .q-sub {
        font-size: 0.76rem;
        color: var(--muted);
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .q-dur {
        font-size: 0.75rem;
        color: var(--muted);
        font-variant-numeric: tabular-nums;
        flex-shrink: 0;
    }

    .q-action {
        padding: 4px 6px;
        border: 0;
        border-radius: 6px;
        background: transparent;
        color: rgba(255, 255, 255, 0.58);
        font-size: 0.72rem;
        flex-shrink: 0;
    }

    .q-action:hover:not(:disabled) {
        background: rgba(255, 255, 255, 0.14);
        color: #ffffff;
    }

    .q-action:disabled {
        opacity: 0.35;
        cursor: not-allowed;
    }

    .q-remove {
        display: inline-grid;
        place-items: center;
        width: 26px;
        height: 26px;
        border-radius: 6px;
        border: none;
        background: transparent;
        color: rgba(255, 255, 255, 0.5);
        flex-shrink: 0;
        transition: background 0.14s ease, color 0.14s ease;
    }

    .q-remove:hover {
        background: rgba(255, 255, 255, 0.14);
        color: #ffffff;
    }

    /* Bottom-right compact QR card */
    .qr-card {
        flex-shrink: 0;
        display: flex;
        align-items: center;
        gap: 14px;
        padding: 12px;
        background: var(--surface-strong);
    }

    .qr-frame {
        flex-shrink: 0;
        display: grid;
        place-items: center;
        width: 108px;
        height: 108px;
        padding: 6px;
        border: none;
        border-radius: 10px;
        background: #ffffff;
        overflow: hidden;
        line-height: 0;
        appearance: none;
        -webkit-appearance: none;
        transition: transform 0.15s ease;
    }

    .qr-frame:hover {
        transform: scale(1.03);
    }

    .qr-frame img {
        width: 100%;
        height: 100%;
        object-fit: contain;
        display: block;
    }

    .qr-placeholder {
        width: 100%;
        height: 100%;
        display: grid;
        place-items: center;
        color: #0b0d12;
        opacity: 0.35;
    }

    .qr-info {
        display: flex;
        flex-direction: column;
        align-items: flex-start;
        gap: 3px;
        min-width: 0;
    }

    .qr-label {
        font-size: 0.68rem;
        color: rgba(255, 255, 255, 0.58);
        text-transform: uppercase;
        letter-spacing: 0.08em;
        font-weight: 600;
    }

    .room-code {
        font-family: ui-monospace, "Cascadia Code", "JetBrains Mono", monospace;
        font-size: clamp(1.55rem, 2.05vw, 2.05rem);
        font-weight: 800;
        letter-spacing: 0.12em;
        line-height: 1.05;
    }

    .join-url {
        max-width: 100%;
        font-size: 0.72rem;
        color: var(--muted);
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .qr-regen {
        display: inline-flex;
        align-items: center;
        gap: 5px;
        margin-top: 3px;
        padding: 2px 0;
        background: none;
        border: none;
        color: var(--accent);
        font-size: 0.74rem;
        font-weight: 600;
    }

    .qr-regen:hover {
        text-decoration: underline;
    }

    /* Bottom Player Bar (no quality badge) */
    .player-bar {
        position: relative;
        z-index: 3;
        flex-shrink: 0;
        display: grid;
        grid-template-columns: minmax(0, 1fr) minmax(300px, 1.35fr) minmax(0, 1fr);
        align-items: center;
        gap: 20px;
        height: 82px;
        padding: 0 24px;
        background: rgba(10, 12, 16, 0.68);
        border-top: 1px solid var(--border-subtle);
        backdrop-filter: blur(22px);
    }

    .player-left {
        min-width: 0;
    }

    .p-meta {
        display: flex;
        flex-direction: column;
        gap: 2px;
        min-width: 0;
    }

    .p-title {
        font-size: 0.94rem;
        font-weight: 700;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .p-title.muted {
        color: var(--muted);
    }

    .p-artist {
        font-size: 0.78rem;
        color: var(--muted);
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .player-center {
        display: flex;
        flex-direction: column;
        align-items: center;
        gap: 7px;
        min-width: 0;
    }

    .transport {
        display: flex;
        align-items: center;
        gap: 14px;
    }

    .ctrl-play {
        display: grid;
        place-items: center;
        width: 36px;
        height: 36px;
        border-radius: 999px;
        border: none;
        background: #f5f6f8;
        color: #0b0d12;
        transition: transform 0.14s ease, filter 0.14s ease;
    }

    .ctrl-play:hover {
        transform: scale(1.06);
        filter: brightness(1.05);
    }

    .ctrl-skip {
        display: grid;
        place-items: center;
        width: 34px;
        height: 34px;
        border-radius: 999px;
        border: none;
        background: transparent;
        color: rgba(255, 255, 255, 0.85);
        transition: background 0.14s ease, color 0.14s ease;
    }

    .ctrl-skip:hover {
        background: rgba(255, 255, 255, 0.12);
        color: #ffffff;
    }

    .ctrl-previous :global(svg) {
        transform: rotate(180deg);
    }

    .progress-row {
        display: grid;
        grid-template-columns: 38px 1fr 38px;
        align-items: center;
        gap: 10px;
        width: 100%;
        max-width: 520px;
    }

    .time-text {
        font-size: 0.72rem;
        color: var(--muted);
        font-variant-numeric: tabular-nums;
        text-align: center;
    }

    .progress-track {
        width: 100%;
        height: 16px;
        padding: 0;
        appearance: none;
        border-radius: 999px;
        background: transparent;
        cursor: pointer;
    }

    .progress-track::-webkit-slider-runnable-track {
        height: 4px;
        border-radius: 999px;
        background: linear-gradient(
            to right,
            var(--accent) 0%,
            var(--accent) var(--progress, 0%),
            rgba(255, 255, 255, 0.25) var(--progress, 0%),
            rgba(255, 255, 255, 0.25) 100%
        );
    }

    .progress-track::-moz-range-track {
        height: 4px;
        border-radius: 999px;
        background: linear-gradient(
            to right,
            var(--accent) 0%,
            var(--accent) var(--progress, 0%),
            rgba(255, 255, 255, 0.25) var(--progress, 0%),
            rgba(255, 255, 255, 0.25) 100%
        );
    }

    .progress-track::-webkit-slider-thumb {
        width: 12px;
        height: 12px;
        margin-top: -4px;
        appearance: none;
        border: 0;
        border-radius: 50%;
        background: #ffffff;
    }

    .progress-track::-moz-range-thumb {
        width: 12px;
        height: 12px;
        border: 0;
        border-radius: 50%;
        background: #ffffff;
    }

    .player-right {
        display: flex;
        align-items: center;
        justify-content: flex-end;
        gap: 8px;
        min-width: 0;
    }

    .player-toggle,
    .repeat-control {
        padding: 6px 8px;
        border: 1px solid var(--border);
        border-radius: 8px;
        background: rgba(255, 255, 255, 0.06);
        color: var(--text);
        font-size: 0.72rem;
        white-space: nowrap;
    }

    .player-toggle.active {
        color: var(--accent);
        border-color: var(--accent);
    }

    .player-toggle:disabled,
    .repeat-control:disabled,
    .volume-control input:disabled {
        opacity: 0.45;
        cursor: not-allowed;
    }

    .volume-control {
        display: flex;
        align-items: center;
        gap: 5px;
        color: var(--muted);
        font-size: 0.72rem;
    }

    .volume-control input {
        width: 72px;
        accent-color: var(--accent);
    }

    /* Modals */
    .modal-backdrop {
        position: fixed;
        inset: 0;
        z-index: 30;
        display: grid;
        place-items: center;
        padding: 20px;
        background: rgba(0, 0, 0, 0.68);
        backdrop-filter: blur(10px);
    }

    dialog.modal-backdrop {
        width: 100%;
        height: 100%;
        max-width: none;
        max-height: none;
        margin: 0;
        border: 0;
        color: inherit;
    }

    dialog.modal-backdrop::backdrop {
        background: transparent;
    }

    .modal {
        width: min(460px, 100%);
        padding: 24px;
        border-radius: 18px;
        background: var(--surface-solid);
        border: 1px solid var(--border);
    }

    .modal.qr-modal {
        width: min(360px, 100%);
    }

    .modal-head {
        display: flex;
        align-items: center;
        justify-content: space-between;
        margin-bottom: 18px;
    }

    .modal-head h2 {
        font-size: 1.12rem;
    }

    .qr-modal-body {
        display: flex;
        flex-direction: column;
        align-items: center;
        gap: 12px;
        text-align: center;
    }

    .qr-modal-frame {
        width: 260px;
        height: 260px;
        padding: 12px;
        border-radius: 16px;
        background: #ffffff;
    }

    .qr-modal-frame img {
        width: 100%;
        height: 100%;
        display: block;
    }

    .qr-modal-code {
        font-family: ui-monospace, "Cascadia Code", "JetBrains Mono", monospace;
        font-size: 2.2rem;
        font-weight: 800;
        letter-spacing: 0.16em;
    }

    .qr-modal-url {
        font-size: 0.82rem;
        color: var(--muted);
        word-break: break-all;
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

    @media (max-width: 1080px) {
        .main-stage.lyrics-off .cover-column {
            flex-direction: column;
            gap: 18px;
        }

        .main-stage.lyrics-off .cover-frame {
            width: min(44vh, 360px);
        }
    }

    @media (max-width: 900px) {
        .room-grid {
            grid-template-columns: 1fr;
            overflow-y: auto;
        }

        .main-stage.lyrics-on {
            grid-template-columns: 1fr;
        }

        .lyrics-column {
            min-height: 300px;
        }

        .player-bar {
            grid-template-columns: minmax(0, 0.8fr) minmax(250px, 1.3fr) minmax(180px, 1fr);
            gap: 8px;
            padding: 0 12px;
        }

        .player-right {
            gap: 5px;
        }
    }

    @media (max-width: 600px) {
        .player-bar {
            height: auto;
            min-height: 82px;
            grid-template-columns: 1fr 1fr;
            padding: 8px 10px;
        }

        .player-left {
            display: none;
        }

        .player-center {
            grid-column: 1;
        }

        .player-right {
            grid-column: 2;
            flex-wrap: wrap;
        }

        .volume-control input {
            width: 54px;
        }
    }
</style>