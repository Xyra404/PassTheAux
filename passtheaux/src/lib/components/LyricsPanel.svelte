<script lang="ts">
    import { untrack } from "svelte";
    import {
        fetchTrackLyrics,
        findActiveLyricIndex,
        type LyricsResult
    } from "$lib/lyrics";
    import type { Track } from "$lib/types";

    let {
        track = null,
        progressMs = 0,
        seekRevision = 0
    }: {
        track: Track | null;
        progressMs: number;
        seekRevision: number;
    } = $props();

    let result = $state<LyricsResult | null>(null);
    let loading = $state(false);
    let fetchError = $state<string | null>(null);
    let retryNonce = $state(0);
    let autoScrollPaused = $state(false);
    let scrollEl = $state<HTMLDivElement | null>(null);
    let activeIndex = $state(-1);

    let pauseTimer: ReturnType<typeof setTimeout> | undefined;
    let lastFetchKey = "";
    let lastRetryNonce = 0;
    let lastAutoScrollTrackId = "";
    let lastProgressTrackId = "";
    let lastSeekRevision = 0;
    let lastScrolledIndex = -2;
    let lastProgressMs = 0;
    let highWaterProgressMs = 0;

    const trackKey = $derived(track?.trackId ?? "");

    $effect(() => {
        const currentTrackId = track?.trackId ?? "";
        const currentProgress = progressMs;
        const currentSeekRevision = seekRevision;
        const lines = result?.status === "synced" ? result.lines : null;
        const nextIndex = lines ? findActiveLyricIndex(lines, currentProgress) : -1;

        if (currentTrackId !== lastProgressTrackId) {
            lastProgressTrackId = currentTrackId;
            lastSeekRevision = currentSeekRevision;
            lastProgressMs = currentProgress;
            highWaterProgressMs = currentProgress;
            lastScrolledIndex = -2;
            activeIndex = -1;
            return;
        }

        const isSeek = currentSeekRevision !== lastSeekRevision;
        lastSeekRevision = currentSeekRevision;
        const previousIndex = untrack(() => activeIndex);
        const isTinyBackwardCorrection =
            currentProgress < lastProgressMs &&
            currentProgress > highWaterProgressMs - 1500;
        const isRealBackwardSeek = currentProgress < highWaterProgressMs - 1500;
        if (isSeek || !(nextIndex < previousIndex && isTinyBackwardCorrection)) {
            activeIndex = nextIndex;
        }

        lastProgressMs = currentProgress;
        highWaterProgressMs = isSeek || isRealBackwardSeek
            ? currentProgress
            : Math.max(highWaterProgressMs, currentProgress);
    });

    function clearPauseTimer() {
        if (pauseTimer) {
            clearTimeout(pauseTimer);
            pauseTimer = undefined;
        }
    }

    function pauseAutoScroll() {
        if (!result || result.status !== "synced") return;
        autoScrollPaused = true;
        clearPauseTimer();
        pauseTimer = setTimeout(() => {
            autoScrollPaused = false;
            lastScrolledIndex = -2;
            lastProgressMs = progressMs;
            highWaterProgressMs = progressMs;
        }, 5000);
    }

    function resumeAndSync() {
        clearPauseTimer();
        autoScrollPaused = false;
        lastScrolledIndex = -2;
        lastProgressMs = progressMs;
        highWaterProgressMs = progressMs;
        scrollToActive(activeIndex, false);
    }

    function scrollToActive(index: number, instant: boolean): boolean {
        const container = scrollEl;
        if (!container) return false;

        if (index < 0) {
            container.scrollTo({ top: 0, behavior: instant ? "auto" : "smooth" });
            return true;
        }

        const el = container.querySelector<HTMLElement>(`[data-lyric-index="${index}"]`);
        if (!el) return false;

        const containerRect = container.getBoundingClientRect();
        const lineRect = el.getBoundingClientRect();
        const targetTop = Math.max(
            0,
            container.scrollTop +
                lineRect.top -
                containerRect.top -
                container.clientTop -
                container.clientHeight * 0.36
        );
        container.scrollTo({ top: targetTop, behavior: instant ? "auto" : "smooth" });
        return true;
    }

    $effect(() => {
        const container = scrollEl;
        if (!container) return;

        container.addEventListener("touchmove", pauseAutoScroll, { passive: true });
        return () => {
            container.removeEventListener("touchmove", pauseAutoScroll);
        };
    });

    $effect(() => {
        const container = scrollEl;
        if (!container) return;

        const onKeyDown = (e: KeyboardEvent) => {
            if (e.ctrlKey || e.altKey || e.metaKey) return;
            if (
                e.key === "ArrowUp" ||
                e.key === "ArrowDown" ||
                e.key === "PageUp" ||
                e.key === "PageDown" ||
                e.key === "Home" ||
                e.key === "End" ||
                e.key === " "
            ) {
                pauseAutoScroll();
            }
        };

        container.addEventListener("keydown", onKeyDown);
        return () => {
            container.removeEventListener("keydown", onKeyDown);
        };
    });

    $effect(() => {
        const currentKey = trackKey;
        const nonce = retryNonce;
        const currentTrack = untrack(() => track);
        const isNewTrack = currentKey !== lastFetchKey;
        const shouldForce = !isNewTrack && nonce !== lastRetryNonce;
        lastFetchKey = currentKey;
        lastRetryNonce = nonce;

        clearPauseTimer();
        autoScrollPaused = false;
        lastScrolledIndex = -2;

        if (!currentTrack) {
            result = null;
            fetchError = null;
            loading = false;
            return;
        }

        if (isNewTrack) {
            result = null;
            fetchError = null;
        }

        const controller = new AbortController();
        loading = true;
        fetchError = null;

        fetchTrackLyrics(
            {
                trackId: currentTrack.trackId,
                title: currentTrack.title,
                artist: currentTrack.artist,
                album: currentTrack.album,
                durationMs: currentTrack.durationMs
            },
            {
                signal: controller.signal,
                force: shouldForce
            }
        )
            .then((lyrics) => {
                if (controller.signal.aborted) return;
                result = lyrics;
                loading = false;
            })
            .catch((err) => {
                if (controller.signal.aborted) return;
                result = null;
                fetchError = err instanceof Error ? err.message : String(err);
                loading = false;
            });

        return () => {
            controller.abort();
            clearPauseTimer();
        };
    });

    $effect(() => {
        const currentTrackId = track?.trackId ?? "";
        const idx = activeIndex;
        const paused = autoScrollPaused;
        const status = result?.status;

        if (status !== "synced" || paused || !scrollEl) return;

        const isNewTrack = currentTrackId !== lastAutoScrollTrackId;
        if (!isNewTrack && idx === lastScrolledIndex) return;

        const frame = requestAnimationFrame(() => {
            if (
                currentTrackId !== (track?.trackId ?? "") ||
                idx !== activeIndex ||
                autoScrollPaused ||
                result?.status !== "synced"
            ) {
                return;
            }
            if (scrollToActive(idx, isNewTrack)) {
                lastAutoScrollTrackId = currentTrackId;
                lastScrolledIndex = idx;
            }
        });
        return () => cancelAnimationFrame(frame);
    });
</script>

<div class="lyrics-shell">
    {#if !track}
        <div class="lyrics-state">
            <p class="state-title">Waiting for music</p>
            <p class="state-sub">Synced lyrics will appear automatically when a track plays.</p>
        </div>
    {:else if loading}
        <div class="lyrics-skeleton" aria-label="Loading lyrics">
            <span class="sk-line w-65"></span>
            <span class="sk-line w-85"></span>
            <span class="sk-line w-55"></span>
            <span class="sk-line w-90"></span>
            <span class="sk-line w-70"></span>
            <span class="sk-line w-50"></span>
        </div>
    {:else if fetchError}
        <div class="lyrics-state">
            <p class="state-title">Lyrics unavailable</p>
            <p class="state-sub">Could not reach LRCLIB ({fetchError}).</p>
            <button type="button" class="retry-btn" onclick={() => (retryNonce += 1)}>
                Try again
            </button>
        </div>
    {:else if !result || result.status === "not_found"}
        <div class="lyrics-state">
            <p class="state-title">No lyrics found</p>
            <p class="state-sub">
                We couldn't find lyrics for "{track.title}" by {track.artist}.
            </p>
        </div>
    {:else if result.status === "instrumental"}
        <div class="lyrics-state">
            <p class="state-title">Instrumental</p>
            <p class="state-sub">Sit back and enjoy the music.</p>
        </div>
    {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div
            class="lyrics-scroll"
            bind:this={scrollEl}
            tabindex="0"
            role="region"
            aria-label="Lyrics"
            onwheel={pauseAutoScroll}
        >
            {#if result.status === "synced"}
                <div class="lyrics-list synced">
                    {#each result.lines as line, i (`${i}-${line.timeMs}`)}
                        {#if line.text}
                            <p
                                data-lyric-index={i}
                                class={[
                                    "lyric-line",
                                    {
                                        active: i === activeIndex,
                                        past: activeIndex >= 0 && i < activeIndex,
                                        upcoming: activeIndex < 0 || i > activeIndex
                                    }
                                ]}
                            >
                                {line.text}
                            </p>
                        {:else}
                            <p
                                data-lyric-index={i}
                                class={["lyric-break", { active: i === activeIndex }]}
                                aria-hidden="true"
                            >
                                • • •
                            </p>
                        {/if}
                    {/each}
                </div>
            {:else}
                <div class="lyrics-list plain">
                    <span class="plain-badge">Unsynced lyrics</span>
                    {#each result.lines as line, i (`plain-${i}`)}
                        {#if line.text.trim()}
                            <p class="lyric-plain-line">{line.text}</p>
                        {:else}
                            <div class="lyric-gap"></div>
                        {/if}
                    {/each}
                </div>
            {/if}
            <div class="lyrics-source">Lyrics via LRCLIB</div>
        </div>

        {#if result.status === "synced" && autoScrollPaused}
            <button type="button" class="resync-btn" onclick={resumeAndSync}>
                Resync lyrics
            </button>
        {/if}
    {/if}
</div>

<style>
    .lyrics-shell {
        position: relative;
        height: 100%;
        min-height: 0;
        display: flex;
        flex-direction: column;
    }

    .lyrics-scroll {
        position: relative;
        flex: 1;
        min-height: 0;
        overflow-y: auto;
        padding: 3vh 20px 34vh 0;
        scrollbar-width: none;
        mask-image: linear-gradient(
            to bottom,
            transparent 0%,
            rgba(0, 0, 0, 0.8) 8%,
            #000 16%,
            #000 84%,
            transparent 100%
        );
        -webkit-mask-image: linear-gradient(
            to bottom,
            transparent 0%,
            rgba(0, 0, 0, 0.8) 8%,
            #000 16%,
            #000 84%,
            transparent 100%
        );
    }

    .lyrics-scroll::-webkit-scrollbar {
        display: none;
    }

    .lyrics-list {
        display: flex;
        flex-direction: column;
        gap: 1.1rem;
        max-width: 780px;
    }

    .lyric-line {
        font-size: clamp(1.5rem, 2.65vw, 2.45rem);
        font-weight: 700;
        line-height: 1.24;
        letter-spacing: -0.02em;
        color: rgba(255, 255, 255, 0.42);
        transform-origin: left center;
        transition:
            color 0.28s ease,
            opacity 0.28s ease,
            transform 0.28s cubic-bezier(0.22, 1, 0.36, 1);
    }

    .lyric-line.past {
        color: rgba(255, 255, 255, 0.36);
    }

    .lyric-line.upcoming {
        color: rgba(255, 255, 255, 0.56);
    }

    .lyric-line.active {
        color: #ffffff;
        transform: scale(1.02);
        text-shadow: 0 4px 28px rgba(0, 0, 0, 0.35);
    }

    .lyric-break {
        font-size: 1.25rem;
        letter-spacing: 0.35em;
        color: rgba(255, 255, 255, 0.24);
        transition: color 0.25s ease;
    }

    .lyric-break.active {
        color: rgba(255, 255, 255, 0.88);
    }

    .plain-badge {
        align-self: flex-start;
        padding: 4px 10px;
        border-radius: 999px;
        font-size: 0.72rem;
        font-weight: 600;
        letter-spacing: 0.05em;
        text-transform: uppercase;
        color: rgba(255, 255, 255, 0.75);
        background: rgba(255, 255, 255, 0.1);
        border: 1px solid rgba(255, 255, 255, 0.12);
        margin-bottom: 6px;
    }

    .lyrics-list.plain {
        gap: 0.6rem;
    }

    .lyric-plain-line {
        font-size: clamp(1.25rem, 2vw, 1.8rem);
        font-weight: 600;
        line-height: 1.36;
        color: rgba(255, 255, 255, 0.88);
    }

    .lyric-gap {
        height: 0.65rem;
    }

    .lyrics-source {
        margin-top: 2.2rem;
        font-size: 0.76rem;
        color: rgba(255, 255, 255, 0.38);
    }

    .lyrics-state {
        margin: auto 0;
        max-width: 460px;
        display: flex;
        flex-direction: column;
        align-items: flex-start;
        gap: 8px;
    }

    .state-title {
        font-size: clamp(1.35rem, 2.3vw, 1.95rem);
        font-weight: 700;
        letter-spacing: -0.02em;
        color: rgba(255, 255, 255, 0.86);
    }

    .state-sub {
        font-size: 0.95rem;
        line-height: 1.45;
        color: rgba(255, 255, 255, 0.58);
    }

    .retry-btn {
        margin-top: 8px;
        padding: 7px 14px;
        border-radius: 999px;
        border: 1px solid rgba(255, 255, 255, 0.22);
        background: rgba(255, 255, 255, 0.1);
        color: #ffffff;
        font-size: 0.84rem;
        font-weight: 600;
    }

    .retry-btn:hover {
        background: rgba(255, 255, 255, 0.18);
    }

    .resync-btn {
        position: absolute;
        bottom: 14px;
        left: 0;
        padding: 7px 15px;
        border-radius: 999px;
        border: 1px solid rgba(255, 255, 255, 0.2);
        background: rgba(15, 17, 22, 0.8);
        backdrop-filter: blur(12px);
        color: #ffffff;
        font-size: 0.82rem;
        font-weight: 600;
        box-shadow: 0 8px 24px rgba(0, 0, 0, 0.42);
    }

    .resync-btn:hover {
        background: rgba(255, 255, 255, 0.18);
    }

    .lyrics-skeleton {
        display: flex;
        flex-direction: column;
        gap: 20px;
        padding-top: 10vh;
        max-width: 660px;
    }

    .sk-line {
        height: 26px;
        border-radius: 8px;
        background: linear-gradient(
            90deg,
            rgba(255, 255, 255, 0.08) 0%,
            rgba(255, 255, 255, 0.16) 50%,
            rgba(255, 255, 255, 0.08) 100%
        );
        background-size: 200% 100%;
        animation: shimmer 1.6s ease-in-out infinite;
    }

    .w-50 { width: 50%; }
    .w-55 { width: 55%; }
    .w-65 { width: 65%; }
    .w-70 { width: 70%; }
    .w-85 { width: 85%; }
    .w-90 { width: 90%; }

    @keyframes shimmer {
        0% { background-position: 200% 0; }
        100% { background-position: -200% 0; }
    }
</style>