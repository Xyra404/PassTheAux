import { ContentBase, MediaItem, PlayState, redux } from "@luna/lib";
import type { NowPlaying, PlayerState, RepeatMode, Track } from "./protocol";
export type { PlayerState, RepeatMode } from "./protocol";

export type UnloadFn = () => void;

export interface TidalAdapterCallbacks {
    onNowPlaying: (nowPlaying: NowPlaying | null) => void;
    onPlaybackState: (state: {
        isPlaying: boolean;
        progressMs: number;
        updatedAtMs: number;
        isSeek: boolean;
    }) => void;
    onPlayerState?: (state: PlayerState) => void;
}

// Set to true if your local luna.d.ts expects 0..1 volume values instead of 0..100
const VOLUME_IS_NORMALIZED = false;
const SEEK_DRIFT_THRESHOLD_MS = 500;
const WATCHER_INTERVAL_MS = 1000;
const SEEK_SETTLE_DELAY_MS = 40;
const SEEK_CONFIRM_TOLERANCE_MS = 500;

const TRACK_ID_RE = /^[A-Za-z0-9_-]{1,64}$/;
const CONTROL_CHARS_RE = /[\u0000-\u001f\u007f]/g;
const MAX_METADATA_CHARS = 120;
const MAX_ARTISTS_JOIN = 10;
const MAX_COVER_URL_LEN = 512;
const MAX_DURATION_MS = 6 * 60 * 60 * 1000;
const MAX_REORDER_ITEMS = 500;

type DynamicRecord = Record<string, unknown>;
type AnyFn = (...args: unknown[]) => unknown;

function asRecord(value: unknown): DynamicRecord {
    return (typeof value === "object" || typeof value === "function") && value !== null
        ? (value as DynamicRecord)
        : {};
}

function getFn(obj: unknown, key: string): AnyFn | undefined {
    const val = asRecord(obj)[key];
    return typeof val === "function" ? (val as AnyFn).bind(obj) : undefined;
}

function sanitizeText(raw: unknown, maxChars = MAX_METADATA_CHARS): string {
    if (typeof raw !== "string") {
        return "";
    }
    return raw.replace(CONTROL_CHARS_RE, "").trim().slice(0, maxChars).trim();
}

function sanitizeCoverUrl(raw: unknown): string | null {
    if (typeof raw !== "string") {
        return null;
    }
    const trimmed = raw.trim();
    if (!trimmed || trimmed.length > MAX_COVER_URL_LEN) {
        return null;
    }
    try {
        const parsed = new URL(trimmed);
        if (
            parsed.protocol !== "https:" ||
            parsed.username ||
            parsed.password ||
            parsed.port
        ) {
            return null;
        }
        const host = parsed.hostname.toLowerCase();
        if (host === "resources.tidal.com" || host.endsWith(".tidal.com")) {
            return parsed.toString();
        }
    } catch {
        return null;
    }
    return null;
}

function parseTrackId(raw: string): number | string | null {
    if (typeof raw !== "string") {
        return null;
    }
    const trimmed = raw.trim();
    if (!TRACK_ID_RE.test(trimmed)) {
        return null;
    }
    if (/^\d+$/.test(trimmed)) {
        const num = Number(trimmed);
        return Number.isSafeInteger(num) ? num : trimmed;
    }
    return trimmed;
}

function extractElementTrackId(el: unknown): string | null {
    const rec = asRecord(el);
    const id = rec.mediaItemId ?? asRecord(rec.mediaItem).id ?? rec.id;
    if (typeof id !== "string" && typeof id !== "number") {
        return null;
    }
    const clean = String(id).trim();
    return TRACK_ID_RE.test(clean) ? clean : null;
}

function clampDurationMs(rawSeconds: unknown): number {
    if (typeof rawSeconds !== "number" || !Number.isFinite(rawSeconds) || rawSeconds <= 0) {
        return 0;
    }
    return Math.min(MAX_DURATION_MS, Math.round(rawSeconds * 1000));
}

function readDurationMs(item: unknown, tidalItem: DynamicRecord): number {
    const rec = asRecord(item);
    const playbackContext = asRecord(asRecord(PlayState).playbackContext);
    const rawDuration = tidalItem.duration ?? rec.duration ?? playbackContext.actualDuration;
    return clampDurationMs(rawDuration);
}

function getReduxState(): DynamicRecord {
    const getState = getFn(asRecord(asRecord(redux).store), "getState");
    return getState ? asRecord(getState()) : {};
}

function normalizeRepeatMode(raw: unknown): RepeatMode | null {
    if (raw === undefined || raw === null) return null;

    const repeatEnum = asRecord(asRecord(redux).RepeatMode);
    if (Object.keys(repeatEnum).length > 0) {
        if (raw === repeatEnum.Off || raw === repeatEnum.OFF) return "off";
        if (raw === repeatEnum.All || raw === repeatEnum.ALL) return "all";
        if (raw === repeatEnum.One || raw === repeatEnum.ONE) return "one";
    }

    if (typeof raw === "string") {
        const lower = raw.toLowerCase();
        if (lower === "off" || lower === "none") return "off";
        if (lower === "all" || lower === "queue") return "all";
        if (lower === "one" || lower === "track") return "one";
    }

    if (raw === 0) return "off";
    if (raw === 1) return "all";
    if (raw === 2) return "one";

    return null;
}

function toRuntimeRepeatMode(mode: RepeatMode): unknown {
    const repeatEnum = asRecord(asRecord(redux).RepeatMode);
    if (mode === "off") return repeatEnum.Off ?? repeatEnum.OFF ?? 0;
    if (mode === "all") return repeatEnum.All ?? repeatEnum.ALL ?? 1;
    return repeatEnum.One ?? repeatEnum.ONE ?? 2;
}

async function resolveTrack(item: unknown): Promise<Track | null> {
    const rec = asRecord(item);
    const id = rec.id;
    if (typeof id !== "string" && typeof id !== "number") {
        return null;
    }
    const trackId = String(id).trim();
    if (!TRACK_ID_RE.test(trackId)) {
        return null;
    }

    // Hydrate partial MediaItem objects (common for custom-queued tracks)
    const fetchFn = getFn(item, "fetchTidalMediaItem");
    if (fetchFn) {
        try {
            await fetchFn();
        } catch {
            // Continue with whatever metadata is already available
        }
    }

    let resolvedItem: unknown = item;
    let tidalItem = asRecord(asRecord(resolvedItem).tidalItem);

    if (!tidalItem.title || !tidalItem.duration) {
        const fromId = getFn(MediaItem, "fromId");
        if (fromId) {
            try {
                const fresh = await fromId(id);
                if (fresh) {
                    const freshFetch = getFn(fresh, "fetchTidalMediaItem");
                    if (freshFetch) {
                        await freshFetch();
                    }
                    resolvedItem = fresh;
                    tidalItem = asRecord(asRecord(fresh).tidalItem);
                }
            } catch {
                // Keep original item
            }
        }
    }

    const rawTitle = sanitizeText(tidalItem.title);
    const rawVersion = sanitizeText(tidalItem.version);

    let title = rawTitle
        ? rawVersion && !rawTitle.toLowerCase().includes(rawVersion.toLowerCase())
            ? sanitizeText(`${rawTitle} (${rawVersion})`)
            : rawTitle
        : "Unknown Title";

    const titleFn = getFn(resolvedItem, "title");
    if (titleFn) {
        try {
            const resolved = sanitizeText(await titleFn());
            if (resolved.length > 0) {
                title = resolved;
            }
        } catch {
            // Keep tidalItem.title fallback
        }
    }

    let artist = "Unknown Artist";
    const artistsFn = getFn(resolvedItem, "artists");
    if (artistsFn) {
        try {
            const artistPromises = (await artistsFn()) as unknown[];
            if (Array.isArray(artistPromises)) {
                const settled = await Promise.allSettled(artistPromises.slice(0, MAX_ARTISTS_JOIN));
                const names = settled
                    .filter((res): res is PromiseFulfilledResult<unknown> => res.status === "fulfilled")
                    .map((res) => sanitizeText(asRecord(res.value).name))
                    .filter((name) => name.length > 0);
                if (names.length > 0) {
                    artist = sanitizeText(names.join(", ")) || "Unknown Artist";
                }
            }
        } catch {
            // Keep default artist
        }
    }

    const albumObj = asRecord(tidalItem.album);
    const album = sanitizeText(albumObj.title) || null;

    let coverUrl: string | null = null;
    const coverFn = getFn(resolvedItem, "coverUrl");
    if (coverFn) {
        try {
            coverUrl = sanitizeCoverUrl(await coverFn({ res: "640" }));
        } catch {
            // Fall through to ContentBase fallback
        }
    }

    if (!coverUrl) {
        const getAlbumCoverUrl = getFn(ContentBase, "getAlbumCoverUrl");
        if (getAlbumCoverUrl && tidalItem.album) {
            coverUrl = sanitizeCoverUrl(getAlbumCoverUrl(tidalItem.album, { res: "640", type: "image" }));
        } else if (typeof albumObj.cover === "string" && albumObj.cover.length > 0) {
            const formatCoverUrl = getFn(ContentBase, "formatCoverUrl");
            if (formatCoverUrl) {
                coverUrl = sanitizeCoverUrl(formatCoverUrl(albumObj.cover, { res: "640", type: "image" }));
            }
        }
    }

    const durationMs = readDurationMs(resolvedItem, tidalItem);

    return {
        trackId,
        title,
        artist,
        album,
        coverUrl,
        durationMs
    };
}

export class TidalAdapter {
    private currentTrack: Track | null = null;
    private isPlaying = false;
    private progressMs = 0;
    private lastEmitProgressMs = 0;
    private lastEmitAtMs = 0;
    private lastPlayerStateKey = "";
    private transitionSeq = 0;
    private isTransitioning = false;
    private driftCandidate: {
        progressMs: number;
        observedAtMs: number;
        direction: -1 | 1;
    } | null = null;
    private lastInterceptSeekAtMs = 0;
    private disposed = false;
    private callbacks: TidalAdapterCallbacks | null = null;

    public attach(unloads: Set<UnloadFn>, callbacks: TidalAdapterCallbacks): void {
        this.disposed = false;
        this.callbacks = callbacks;
        this.lastPlayerStateKey = "";
        this.driftCandidate = null;
        this.lastInterceptSeekAtMs = 0;

        unloads.add(() => {
            this.disposed = true;
            this.transitionSeq += 1;
            this.driftCandidate = null;
            this.callbacks = null;
        });

        MediaItem.onMediaTransition(unloads, async (item: unknown) => {
            const seq = ++this.transitionSeq;
            const transitionStartedAt = Date.now();
            this.isTransitioning = true;
            this.driftCandidate = null;
            this.isPlaying = this.isCurrentlyPlaying();
            try {
                const track = await resolveTrack(item);
                if (this.disposed || seq !== this.transitionSeq) return;

                const now = Date.now();
                this.isPlaying = this.isCurrentlyPlaying();
                this.currentTrack = track;
                const freshMs = this.readFreshProgressMs();
                const initialProgressMs =
                    freshMs !== null && freshMs > 0
                        ? this.clampProgressMs(freshMs)
                        : this.isPlaying
                          ? this.clampProgressMs(Math.min(now - transitionStartedAt, 3000))
                          : 0;
                this.progressMs = initialProgressMs;
                this.lastEmitProgressMs = initialProgressMs;
                this.lastEmitAtMs = now;
                this.callbacks?.onNowPlaying(
                    track
                        ? {
                              track,
                              progressMs: initialProgressMs,
                              isPlaying: this.isPlaying,
                              updatedAtMs: now
                          }
                        : null
                );
            } catch (err) {
                const msg = err instanceof Error ? err.message : "unknown error";
                console.warn("[PassTheAux Bridge] Track transition error:", sanitizeText(msg, 200));
            } finally {
                if (seq === this.transitionSeq) {
                    this.isTransitioning = false;
                }
            }
        });

        PlayState.onState(unloads, (state: unknown) => {
            if (this.disposed) return;
            this.isPlaying = state === "PLAYING";

            if (this.isTransitioning) return;

            // Backfill duration if Tidal hadn't populated actualDuration during transition
            if (this.currentTrack && this.currentTrack.durationMs === 0) {
                const playbackContext = asRecord(asRecord(PlayState).playbackContext);
                const durationMs = clampDurationMs(playbackContext.actualDuration);
                if (durationMs > 0) {
                    this.currentTrack = {
                        ...this.currentTrack,
                        durationMs
                    };
                    this.callbacks?.onNowPlaying(this.getNowPlaying());
                }
            }

            this.emitPlaybackState();
            this.emitPlayerStateIfChanged();
        });

        // Immediate hook on TIDAL's seek Redux action (falls back cleanly to drift watcher below)
        const intercept = getFn(redux, "intercept");
        if (intercept) {
            let pendingSeekTimer: ReturnType<typeof setTimeout> | null = null;
            try {
                intercept("playbackControls/SEEK", unloads, (payload: unknown): void => {
                    if (this.disposed) return;
                    if (pendingSeekTimer !== null) clearTimeout(pendingSeekTimer);
                    pendingSeekTimer = setTimeout(() => {
                        pendingSeekTimer = null;
                        if (this.disposed || this.isTransitioning || !this.currentTrack) return;

                        const payloadRec = asRecord(payload);
                        const rawSec =
                            typeof payload === "number"
                                ? payload
                                : (payloadRec.time ?? payloadRec.currentTime ?? payloadRec.position);
                        const targetMs =
                            typeof rawSec === "number" && Number.isFinite(rawSec)
                                ? this.clampProgressMs(Math.round(rawSec * 1000))
                                : undefined;

                        const actualMs = this.readProgressMs();
                        const now = Date.now();
                        const expectedMs = this.isPlaying
                            ? this.lastEmitProgressMs + Math.max(0, now - this.lastEmitAtMs)
                            : this.lastEmitProgressMs;
                        const useTarget =
                            targetMs !== undefined &&
                            Math.abs(actualMs - expectedMs) < SEEK_CONFIRM_TOLERANCE_MS;

                        this.lastInterceptSeekAtMs = now;
                        this.driftCandidate = null;
                        this.emitPlaybackState(useTarget ? targetMs : actualMs, true);
                    }, SEEK_SETTLE_DELAY_MS);
                });
                unloads.add(() => {
                    if (pendingSeekTimer !== null) {
                        clearTimeout(pendingSeekTimer);
                        pendingSeekTimer = null;
                    }
                });
            } catch {
                // Drift watcher below handles seeks if intercept signature differs in this build
            }
        }

        // Fallback watcher: catches seeks (playing or paused) and external player-state changes
        const watcherTimer = setInterval(() => {
            if (this.disposed) return;

            if (!this.isTransitioning && this.currentTrack) {
                const actualMs = this.readProgressMs();
                const now = Date.now();
                const expectedMs = this.isPlaying
                    ? this.lastEmitProgressMs + Math.max(0, now - this.lastEmitAtMs)
                    : this.lastEmitProgressMs;
                const driftMs = actualMs - expectedMs;
                const direction: -1 | 0 | 1 =
                    driftMs > SEEK_DRIFT_THRESHOLD_MS
                        ? 1
                        : driftMs < -SEEK_DRIFT_THRESHOLD_MS
                          ? -1
                          : 0;

                if (now - this.lastInterceptSeekAtMs < WATCHER_INTERVAL_MS * 2) {
                    this.driftCandidate = null;
                } else if (direction === 0) {
                    this.driftCandidate = null;
                } else if (this.driftCandidate && this.driftCandidate.direction === direction) {
                    const candidateExpectedMs =
                        this.driftCandidate.progressMs +
                        (this.isPlaying ? now - this.driftCandidate.observedAtMs : 0);
                    if (Math.abs(actualMs - candidateExpectedMs) <= SEEK_CONFIRM_TOLERANCE_MS) {
                        this.driftCandidate = null;
                        this.emitPlaybackState(actualMs, true);
                    } else {
                        this.driftCandidate = { progressMs: actualMs, observedAtMs: now, direction };
                    }
                } else {
                    this.driftCandidate = { progressMs: actualMs, observedAtMs: now, direction };
                }
            }

            this.emitPlayerStateIfChanged();
        }, WATCHER_INTERVAL_MS);

        unloads.add(() => {
            clearInterval(watcherTimer);
            this.driftCandidate = null;
        });
        void this.seedInitialState();
    }

    public getNowPlaying(): NowPlaying | null {
        if (!this.currentTrack) return null;
        const now = Date.now();
        const freshProgressMs = this.readFreshProgressMs();
        const expectedProgressMs = this.isPlaying
            ? this.lastEmitProgressMs + Math.max(0, now - this.lastEmitAtMs)
            : this.lastEmitProgressMs;
        return {
            track: this.currentTrack,
            progressMs: this.clampProgressMs(freshProgressMs ?? expectedProgressMs),
            isPlaying: this.isPlaying,
            updatedAtMs: now
        };
    }

    public getPlayerState(): PlayerState {
        const playStateRec = asRecord(PlayState);
        const playbackControls = asRecord(getReduxState().playbackControls);
        const playQueue = asRecord(getReduxState().playQueue);

        const rawVolume =
            typeof playStateRec.volume === "number"
                ? playStateRec.volume
                : playbackControls.volume;
        const volume =
            typeof rawVolume === "number" && Number.isFinite(rawVolume)
                ? Math.max(0, Math.min(100, Math.round(VOLUME_IS_NORMALIZED ? rawVolume * 100 : rawVolume)))
                : null;

        const rawMuted =
            typeof playStateRec.muted === "boolean"
                ? playStateRec.muted
                : typeof playStateRec.mute === "boolean"
                    ? playStateRec.mute
                    : playbackControls.muted;
        const muted = typeof rawMuted === "boolean" ? rawMuted : null;

        const rawShuffle =
            typeof playStateRec.shuffle === "boolean"
                ? playStateRec.shuffle
                : playQueue.shuffleModeEnabled;
        const shuffle = typeof rawShuffle === "boolean" ? rawShuffle : null;

        const repeatMode = normalizeRepeatMode(
            playStateRec.repeatMode ?? playQueue.repeatMode
        );

        return { volume, muted, shuffle, repeatMode };
    }

    private clampProgressMs(rawMs: number): number {
        const maxMs =
            this.currentTrack && this.currentTrack.durationMs > 0
                ? this.currentTrack.durationMs
                : MAX_DURATION_MS;
        return Math.max(0, Math.min(maxMs, Math.round(rawMs)));
    }

    private emitPlaybackState(overrideProgressMs?: number, isSeek = false): void {
        if (this.disposed || !this.callbacks) return;
        this.driftCandidate = null;
        const now = Date.now();
        const rawProgress = overrideProgressMs ?? this.readProgressMs();
        const progressMs = this.clampProgressMs(rawProgress);
        const expectedMs = this.isPlaying
            ? this.lastEmitProgressMs + Math.max(0, now - this.lastEmitAtMs)
            : this.lastEmitProgressMs;
        if (!isSeek && progressMs < expectedMs - SEEK_DRIFT_THRESHOLD_MS) return;

        this.progressMs = progressMs;
        this.lastEmitProgressMs = progressMs;
        this.lastEmitAtMs = now;
        this.callbacks.onPlaybackState({
            isPlaying: this.isPlaying,
            progressMs,
            updatedAtMs: now,
            isSeek
        });
    }

    private emitPlayerStateIfChanged(): void {
        if (this.disposed || !this.callbacks?.onPlayerState) return;
        const state = this.getPlayerState();
        const key = `${state.volume}|${state.muted}|${state.shuffle}|${state.repeatMode}`;
        if (key !== this.lastPlayerStateKey) {
            this.lastPlayerStateKey = key;
            this.callbacks.onPlayerState(state);
        }
    }

    private readProgressMs(): number {
        const freshProgressMs = this.readFreshProgressMs();
        if (freshProgressMs !== null) {
            this.progressMs = this.clampProgressMs(freshProgressMs);
        }
        return this.progressMs;
    }

    private readFreshProgressMs(): number | null {
        const playStateRec = asRecord(PlayState);
        const currentTime = playStateRec.currentTime;
        const playTime = playStateRec.playTime;
        if (typeof currentTime === "number" && Number.isFinite(currentTime) && currentTime > 0) {
            return currentTime * 1000;
        }
        if (currentTime === 0 && typeof playTime === "number" && Number.isFinite(playTime)) {
            if (Date.now() - this.lastInterceptSeekAtMs < WATCHER_INTERVAL_MS * 2) {
                return this.lastEmitProgressMs +
                    (this.isPlaying ? Math.max(0, Date.now() - this.lastEmitAtMs) : 0);
            }
            return playTime * 1000;
        }
        if (typeof playTime === "number" && Number.isFinite(playTime)) {
            return playTime * 1000;
        }
        return typeof currentTime === "number" && Number.isFinite(currentTime)
            ? currentTime * 1000
            : null;
    }

    private isCurrentlyPlaying(): boolean {
        const playStateRec = asRecord(PlayState);
        if (typeof playStateRec.playing === "boolean") {
            return playStateRec.playing;
        }
        if (playStateRec.state === "PLAYING") {
            return true;
        }
        if (playStateRec.state === "PAUSED" || playStateRec.state === "STOPPED") {
            return false;
        }
        return this.isPlaying;
    }

    private async seedInitialState(): Promise<void> {
        const seq = ++this.transitionSeq;
        let item: unknown = null;
        const fromPlaybackContext = getFn(MediaItem, "fromPlaybackContext");
        if (fromPlaybackContext) {
            try {
                item = await fromPlaybackContext();
            } catch (err) {
                console.warn("[PassTheAux Bridge] Could not read the active Tidal item:", err);
            }
        }

        const fromId = getFn(MediaItem, "fromId");
        if (!item && fromId) {
            const playbackContext = asRecord(asRecord(PlayState).playbackContext);
            const id = playbackContext.actualProductId;
            if ((typeof id === "string" || typeof id === "number") && TRACK_ID_RE.test(String(id))) {
                try {
                    item = await fromId(id);
                } catch (err) {
                    console.warn("[PassTheAux Bridge] Could not resolve the active Tidal item:", err);
                }
            }
        }

        if (!item && fromId) {
            const { elements, currentIndex } = this.readPlayQueue();
            const id =
                elements && currentIndex >= 0 && currentIndex < elements.length
                    ? extractElementTrackId(elements[currentIndex])
                    : null;
            if (id) {
                try {
                    item = await fromId(parseTrackId(id) ?? id);
                } catch (err) {
                    console.warn("[PassTheAux Bridge] Could not resolve the current queue item:", err);
                }
            }
        }

        if (!item) {
            return;
        }

        try {
            const track = await resolveTrack(item);
            if (this.disposed || seq !== this.transitionSeq || !track) {
                return;
            }
            this.isPlaying = this.isCurrentlyPlaying();
            this.currentTrack = track;
            this.progressMs = this.clampProgressMs(this.readFreshProgressMs() ?? 0);
            this.lastEmitProgressMs = this.progressMs;
            this.lastEmitAtMs = Date.now();
            this.callbacks?.onNowPlaying({
                track,
                progressMs: this.progressMs,
                isPlaying: this.isPlaying,
                updatedAtMs: this.lastEmitAtMs
            });
            this.emitPlayerStateIfChanged();
        } catch (err) {
            const msg = err instanceof Error ? err.message : "unknown error";
            console.warn("[PassTheAux Bridge] Initial playback state failed:", sanitizeText(msg, 200));
        }
    }

    private readPlayQueue(): { elements: unknown[] | null; currentIndex: number } {
        let playQueue = asRecord(asRecord(PlayState).playQueue);
        if (!Array.isArray(playQueue.elements)) {
            playQueue = asRecord(getReduxState().playQueue);
        }

        const elements = Array.isArray(playQueue.elements) ? playQueue.elements : null;
        const currentIndex =
            typeof playQueue.currentIndex === "number" && Number.isFinite(playQueue.currentIndex)
                ? playQueue.currentIndex
                : -1;

        return { elements, currentIndex };
    }

    public async enqueueTrack(trackId: string): Promise<void> {
        const parsedId = parseTrackId(trackId);
        if (parsedId === null) {
            throw new Error("Invalid track ID.");
        }

        const playLast = getFn(PlayState, "playLast") ?? getFn(PlayState, "addToQueue");
        if (playLast) {
            await playLast(parsedId);
            return;
        }

        const actions = asRecord(asRecord(redux).actions);
        const queueAction = getFn(actions, "playQueue/ADD_LAST");
        if (queueAction) {
            await queueAction({ mediaItemIds: [parsedId], context: { type: "UNKNOWN" } });
            return;
        }

        throw new Error(
            "No queue-append API matched in this TidaLuna/Tidalfast build. Update enqueueTrack() in src/tidal-adapter.ts after checking luna.d.ts."
        );
    }

    public skip(): void {
        const nextFn = getFn(PlayState, "next");
        if (nextFn) {
            nextFn();
            return;
        }

        const actions = asRecord(asRecord(redux).actions);
        const nextAction =
            getFn(actions, "playQueue/MOVE_NEXT") ?? getFn(actions, "playbackControls/SKIP_FORWARD");
        if (nextAction) {
            nextAction();
            return;
        }

        const { currentIndex } = this.readPlayQueue();
        const moveTo = getFn(PlayState, "moveTo");
        if (moveTo && currentIndex >= 0) {
            moveTo(currentIndex + 1);
            return;
        }

        throw new Error("No skip/next action found in this runtime.");
    }

    public previous(): void {
        const prevFn = getFn(PlayState, "previous");
        if (prevFn) {
            prevFn();
            return;
        }

        const actions = asRecord(asRecord(redux).actions);
        const prevAction =
            getFn(actions, "playQueue/MOVE_PREVIOUS") ??
            getFn(actions, "playbackControls/SKIP_BACKWARD");
        if (prevAction) {
            prevAction();
            return;
        }

        const { currentIndex } = this.readPlayQueue();
        const moveTo = getFn(PlayState, "moveTo");
        if (moveTo && currentIndex > 0) {
            moveTo(currentIndex - 1);
            return;
        }

        throw new Error("No previous action found in this runtime.");
    }

    public seek(positionMs: number): void {
        if (typeof positionMs !== "number" || !Number.isFinite(positionMs)) return;

        const clampedMs = this.clampProgressMs(positionMs);
        const seekFn = getFn(PlayState, "seek");
        if (seekFn) {
            this.lastInterceptSeekAtMs = Date.now();
            seekFn(clampedMs / 1000);
            this.emitPlaybackState(clampedMs, true);
            return;
        }

        throw new Error("PlayState.seek() not available in this runtime.");
    }

    public setVolume(volume: number): void {
        if (typeof volume !== "number" || !Number.isFinite(volume)) return;
        const clamped = Math.max(0, Math.min(100, Math.round(volume)));
        const runtimeValue = VOLUME_IS_NORMALIZED ? clamped / 100 : clamped;

        const setVolumeFn = getFn(PlayState, "setVolume");
        if (setVolumeFn) {
            setVolumeFn(runtimeValue);
            this.emitPlayerStateIfChanged();
            return;
        }

        const actions = asRecord(asRecord(redux).actions);
        const setVolumeAction = getFn(actions, "playbackControls/SET_VOLUME");
        if (setVolumeAction) {
            setVolumeAction({ volume: runtimeValue });
            this.emitPlayerStateIfChanged();
            return;
        }

        throw new Error("No setVolume action found in this runtime. Check luna.d.ts.");
    }

    public toggleMute(): void {
        const current = this.getPlayerState().muted;
        const setMuteFn = getFn(PlayState, "setMute") ?? getFn(PlayState, "setMuted");
        if (setMuteFn && current !== null) {
            setMuteFn(!current);
            this.emitPlayerStateIfChanged();
            return;
        }

        const toggleMuteFn = getFn(PlayState, "toggleMute");
        if (toggleMuteFn) {
            toggleMuteFn();
            this.emitPlayerStateIfChanged();
            return;
        }

        const actions = asRecord(asRecord(redux).actions);
        const toggleMuteAction = getFn(actions, "playbackControls/TOGGLE_MUTE");
        if (toggleMuteAction) {
            toggleMuteAction();
            this.emitPlayerStateIfChanged();
            return;
        }

        throw new Error("No mute action found in this runtime. Check luna.d.ts.");
    }

    public setMuted(muted: boolean): void {
        const setMuteFn = getFn(PlayState, "setMute") ?? getFn(PlayState, "setMuted");
        if (setMuteFn) {
            setMuteFn(muted);
            this.emitPlayerStateIfChanged();
            return;
        }

        const current = this.getPlayerState().muted;
        if (current === null) {
            throw new Error("Cannot set mute state because the current mute state is unknown.");
        }
        if (current === muted) {
            return;
        }

        const toggleMuteFn =
            getFn(PlayState, "toggleMute") ??
            getFn(asRecord(asRecord(redux).actions), "playbackControls/TOGGLE_MUTE");
        if (!toggleMuteFn) {
            throw new Error("No mute action found in this runtime. Check luna.d.ts.");
        }
        toggleMuteFn();
        this.emitPlayerStateIfChanged();
    }

    public setShuffle(enabled: boolean): void {
        const setShuffleFn = getFn(PlayState, "setShuffle");
        if (setShuffleFn) {
            if (Boolean(enabled)) {
                setShuffleFn(true, true);
            } else {
                setShuffleFn(false);
            }
            this.emitPlayerStateIfChanged();
            return;
        }

        throw new Error("PlayState.setShuffle() not available in this runtime.");
    }

    public setRepeatMode(mode: RepeatMode): void {
        if (mode !== "off" && mode !== "all" && mode !== "one") {
            return;
        }
        const runtimeMode = toRuntimeRepeatMode(mode);
        const setRepeatFn = getFn(PlayState, "setRepeatMode");
        if (setRepeatFn) {
            setRepeatFn(runtimeMode);
            this.emitPlayerStateIfChanged();
            return;
        }

        const actions = asRecord(asRecord(redux).actions);
        const setRepeatAction = getFn(actions, "playQueue/SET_REPEAT_MODE");
        if (setRepeatAction) {
            setRepeatAction(runtimeMode);
            this.emitPlayerStateIfChanged();
            return;
        }

        throw new Error("No repeatMode action found in this runtime. Check luna.d.ts.");
    }

    public pause(): void {
        const pauseFn = getFn(PlayState, "pause");
        if (pauseFn) {
            pauseFn();
            return;
        }
        const actions = asRecord(asRecord(redux).actions);
        const pauseAction = getFn(actions, "playbackControls/PAUSE");
        if (pauseAction) {
            pauseAction();
            return;
        }
        throw new Error("Pause action not found in this runtime.");
    }

    public resume(): void {
        const playFn = getFn(PlayState, "play");
        if (playFn) {
            playFn();
            return;
        }
        const actions = asRecord(asRecord(redux).actions);
        const playAction = getFn(actions, "playbackControls/PLAY");
        if (playAction) {
            playAction();
            return;
        }
        throw new Error("Play action not found in this runtime.");
    }

    public togglePlay(): void {
        if (this.isCurrentlyPlaying()) {
            this.pause();
        } else {
            this.resume();
        }
    }

    public async playNow(trackId: string): Promise<boolean> {
        const targetId = String(trackId).trim();
        if (!TRACK_ID_RE.test(targetId)) {
            throw new Error("Invalid track ID.");
        }

        const { elements, currentIndex } = this.readPlayQueue();
        if (!elements) {
            throw new Error("playQueue.elements not available in this runtime.");
        }

        let targetIdx = -1;
        for (let i = currentIndex + 1; i < elements.length; i += 1) {
            if (extractElementTrackId(elements[i]) === targetId) {
                targetIdx = i;
                break;
            }
        }

        if (targetIdx === -1) {
            return false;
        }

        const updatePlayQueue = getFn(PlayState, "updatePlayQueue");
        if (updatePlayQueue) {
            await updatePlayQueue({ currentIndex: targetIdx });
            const playFn = getFn(PlayState, "play");
            if (playFn) {
                await playFn();
            } else {
                this.resume();
            }
            return true;
        }

        const moveTo = getFn(PlayState, "moveTo");
        if (moveTo) {
            await moveTo(targetIdx);
            const playFn = getFn(PlayState, "play");
            if (playFn) {
                await playFn();
            } else {
                this.resume();
            }
            return true;
        }

        throw new Error("PlayState.updatePlayQueue() or PlayState.moveTo() not available in this runtime.");
    }

    public async playTrack(trackId: string): Promise<"queue" | "direct" | "play_next"> {
        const targetId = String(trackId).trim();
        if (!TRACK_ID_RE.test(targetId)) {
            throw new Error("Invalid track ID.");
        }

        const parsedId = parseTrackId(targetId);
        if (parsedId === null) {
            throw new Error("Invalid track ID.");
        }
        const { elements, currentIndex } = this.readPlayQueue();
        if (elements) {
            const targetIdx = elements.findIndex(
                (element) => extractElementTrackId(element) === targetId
            );
            if (targetIdx >= currentIndex && targetIdx >= 0) {
                const updatePlayQueue = getFn(PlayState, "updatePlayQueue");
                if (updatePlayQueue) {
                    await updatePlayQueue({ currentIndex: targetIdx });
                } else {
                    const moveTo = getFn(PlayState, "moveTo");
                    if (!moveTo) {
                        throw new Error(
                            "No PlayState.updatePlayQueue() or PlayState.moveTo() API is available."
                        );
                    }
                    await moveTo(targetIdx);
                }
                const playFn = getFn(PlayState, "play");
                if (playFn) {
                    await playFn();
                } else {
                    this.resume();
                }
                return "queue";
            }
        }

        const directPlay = getFn(PlayState, "play");
        if (directPlay) {
            await directPlay(parsedId);
            return "direct";
        }

        const playNext = getFn(PlayState, "playNext");
        if (playNext) {
            await playNext(parsedId);
            this.skip();
            return "play_next";
        }

        const actions = asRecord(asRecord(redux).actions);
        const addNext = getFn(actions, "playQueue/ADD_NEXT");
        if (addNext) {
            await addNext({ mediaItemIds: [parsedId], context: { type: "UNKNOWN" } });
            this.skip();
            return "play_next";
        }
        throw new Error("No direct play or play-next API is available in this runtime.");
    }

    public async removeTrack(trackId: string): Promise<boolean> {
        const targetId = String(trackId).trim();
        if (!TRACK_ID_RE.test(targetId)) {
            throw new Error("Invalid track ID.");
        }

        const { elements, currentIndex } = this.readPlayQueue();
        const updatePlayQueue = getFn(PlayState, "updatePlayQueue");

        if (!elements || !updatePlayQueue) {
            throw new Error("PlayState.updatePlayQueue() or playQueue.elements not available in this runtime.");
        }

        let removeIdx = -1;

        // Only match upcoming items after the currently playing track
        for (let i = currentIndex + 1; i < elements.length; i += 1) {
            if (extractElementTrackId(elements[i]) === targetId) {
                removeIdx = i;
                break;
            }
        }

        if (removeIdx === -1) {
            return false;
        }

        const nextElements = elements.filter((_, idx) => idx !== removeIdx);
        await updatePlayQueue({ elements: nextElements });
        return true;
    }

    public async reorderUpcoming(orderedTrackIds: string[]): Promise<boolean> {
        if (!Array.isArray(orderedTrackIds)) {
            return false;
        }

        const { elements, currentIndex } = this.readPlayQueue();
        const updatePlayQueue = getFn(PlayState, "updatePlayQueue");

        if (!elements || !updatePlayQueue) {
            throw new Error(
                `Queue API missing: elements=${Boolean(elements)}, updatePlayQueue=${Boolean(updatePlayQueue)}`
            );
        }

        const wantedIds = orderedTrackIds
            .slice(0, MAX_REORDER_ITEMS)
            .filter((id): id is string => typeof id === "string")
            .map((id) => id.trim())
            .filter((id) => TRACK_ID_RE.test(id));
        if (wantedIds.length < 2) {
            return false;
        }

        const remainingCounts = new Map<string, number>();
        for (const id of wantedIds) {
            remainingCounts.set(id, (remainingCounts.get(id) ?? 0) + 1);
        }

        // Capture only as many upcoming occurrences per trackId as requested so extra manual duplicates stay put
        const startIdx = Math.max(0, currentIndex + 1);
        const matchedSlots: number[] = [];
        const matchedById = new Map<string, unknown[]>();

        for (let i = startIdx; i < elements.length; i += 1) {
            const id = extractElementTrackId(elements[i]);
            if (!id) continue;
            const remaining = remainingCounts.get(id) ?? 0;
            if (remaining <= 0) continue;

            remainingCounts.set(id, remaining - 1);
            matchedSlots.push(i);
            const bucket = matchedById.get(id) ?? [];
            bucket.push(elements[i]);
            matchedById.set(id, bucket);
        }

        if (matchedSlots.length < 2) {
            const upcoming = elements
                .slice(startIdx, startIdx + 6)
                .map((el) => extractElementTrackId(el) ?? Object.keys(asRecord(el)).slice(0, 4).join("+"));
            throw new Error(
                `Match ${matchedSlots.length}/${wantedIds.length} (ci=${currentIndex}, len=${elements.length}, up=[${upcoming.join(",")}])`
            );
        }

        const reordered: unknown[] = [];
        const reorderedIds: string[] = [];
        for (const id of wantedIds) {
            const next = matchedById.get(id)?.shift();
            if (next !== undefined) {
                reordered.push(next);
                reorderedIds.push(id);
            }
        }

        const nextElements = [...elements];
        matchedSlots.forEach((slotIdx, i) => {
            if (reordered[i] !== undefined) {
                nextElements[slotIdx] = reordered[i];
            }
        });

        const reorderedWasApplied = (queueElements: unknown[] | null): boolean =>
            queueElements !== null &&
            reorderedIds.every(
                (id, index) => extractElementTrackId(queueElements[matchedSlots[index]]) === id
            );

        const moveTrack = getFn(asRecord(asRecord(redux).actions), "playQueue/MOVE_TRACK");
        if (moveTrack) {
            const simulatedElements = [...elements];
            try {
                for (let index = 0; index < reordered.length; index += 1) {
                    const targetIndex = matchedSlots[index];
                    const fromIndex = simulatedElements.indexOf(reordered[index]);
                    if (fromIndex === -1 || fromIndex === targetIndex) continue;
                    await moveTrack({ fromIndex, toIndex: targetIndex });
                    const [moved] = simulatedElements.splice(fromIndex, 1);
                    simulatedElements.splice(targetIndex, 0, moved);
                }
                await new Promise((r) => setTimeout(r, 50));
                if (reorderedWasApplied(this.readPlayQueue().elements)) {
                    return true;
                }
            } catch (err) {
                const message = err instanceof Error ? err.message : String(err);
                console.warn(
                    "[PassTheAux Bridge] Tidal MOVE_TRACK action failed; falling back to queue reset:",
                    sanitizeText(message, 200)
                );
            }
        }

        await updatePlayQueue({ elements: nextElements });
        await new Promise((r) => setTimeout(r, 50));
        if (!reorderedWasApplied(this.readPlayQueue().elements)) {
            throw new Error(
                `Tidalfast ignored reorder (moveTrack=${Boolean(moveTrack)}, ci=${currentIndex}, len=${elements.length})`
            );
        }
        return true;
    }
}
