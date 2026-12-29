import { ContentBase, MediaItem, PlayState, redux } from "@luna/lib";
import type { NowPlaying, Track } from "./protocol";

export type UnloadFn = () => void;

type DynamicRecord = Record<string, unknown>;
type AnyFn = (...args: unknown[]) => unknown;

function asRecord(value: unknown): DynamicRecord {
    return typeof value === "object" && value !== null ? (value as DynamicRecord) : {};
}

function getFn(obj: unknown, key: string): AnyFn | undefined {
    const val = asRecord(obj)[key];
    return typeof val === "function" ? (val as AnyFn).bind(obj) : undefined;
}

function parseTrackId(raw: string): number | string {
    const trimmed = raw.trim();
    return /^\d+$/.test(trimmed) ? Number(trimmed) : trimmed;
}

function readDurationMs(item: unknown, tidalItem: DynamicRecord): number {
    const rec = asRecord(item);
    const playbackContext = asRecord(asRecord(PlayState).playbackContext);
    const rawDuration = tidalItem.duration ?? rec.duration ?? playbackContext.actualDuration;
    return typeof rawDuration === "number" && Number.isFinite(rawDuration) && rawDuration > 0
        ? Math.round(rawDuration * 1000)
        : 0;
}

async function resolveTrack(item: unknown): Promise<Track | null> {
    const rec = asRecord(item);
    const id = rec.id;
    if (id === undefined || id === null) return null;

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

    const rawTitle =
        typeof tidalItem.title === "string" && tidalItem.title.trim().length > 0
            ? tidalItem.title.trim()
            : null;
    const rawVersion =
        typeof tidalItem.version === "string" && tidalItem.version.trim().length > 0
            ? tidalItem.version.trim()
            : null;

    let title = rawTitle
        ? rawVersion && !rawTitle.toLowerCase().includes(rawVersion.toLowerCase())
            ? `${rawTitle} (${rawVersion})`
            : rawTitle
        : "Unknown Title";

    const titleFn = getFn(resolvedItem, "title");
    if (titleFn) {
        try {
            const resolved = await titleFn();
            if (typeof resolved === "string" && resolved.trim().length > 0) {
                title = resolved.trim();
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
                const resolved = await Promise.all(artistPromises);
                const names = resolved
                    .map((a) => asRecord(a).name)
                    .filter((name): name is string => typeof name === "string" && name.length > 0);
                if (names.length > 0) {
                    artist = names.join(", ");
                }
            }
        } catch {
            // Keep default artist
        }
    }

    const albumObj = asRecord(tidalItem.album);
    const album = typeof albumObj.title === "string" ? albumObj.title : null;

    let coverUrl: string | null = null;
    const coverFn = getFn(resolvedItem, "coverUrl");
    if (coverFn) {
        try {
            const url = await coverFn({ res: "640" });
            if (typeof url === "string" && url.length > 0) {
                coverUrl = url;
            }
        } catch {
            // Fall through to ContentBase fallback
        }
    }

    if (!coverUrl) {
        const getAlbumCoverUrl = getFn(ContentBase, "getAlbumCoverUrl");
        if (getAlbumCoverUrl && tidalItem.album) {
            const url = getAlbumCoverUrl(tidalItem.album, { res: "640", type: "image" });
            if (typeof url === "string" && url.length > 0) {
                coverUrl = url;
            }
        } else if (typeof albumObj.cover === "string" && albumObj.cover.length > 0) {
            const formatCoverUrl = getFn(ContentBase, "formatCoverUrl");
            if (formatCoverUrl) {
                coverUrl = String(formatCoverUrl(albumObj.cover, { res: "640", type: "image" }));
            }
        }
    }

    const durationMs = readDurationMs(resolvedItem, tidalItem);

    return {
        trackId: String(id),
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

    public attach(
        unloads: Set<UnloadFn>,
        callbacks: {
            onNowPlaying: (nowPlaying: NowPlaying | null) => void;
            onPlaybackState: (state: {
                isPlaying: boolean;
                progressMs: number;
                updatedAtMs: number;
            }) => void;
        }
    ): void {
        MediaItem.onMediaTransition(unloads, async (item: unknown) => {
            const track = await resolveTrack(item);
            this.currentTrack = track;
            this.progressMs = 0;
            callbacks.onNowPlaying(this.getNowPlaying());
        });

        PlayState.onState(unloads, (state: unknown) => {
            this.isPlaying = state === "PLAYING";

            // Backfill duration if Tidal hadn't populated actualDuration during transition
            if (this.currentTrack && this.currentTrack.durationMs === 0) {
                const playbackContext = asRecord(asRecord(PlayState).playbackContext);
                const actualDuration = playbackContext.actualDuration;
                if (typeof actualDuration === "number" && Number.isFinite(actualDuration) && actualDuration > 0) {
                    this.currentTrack = {
                        ...this.currentTrack,
                        durationMs: Math.round(actualDuration * 1000)
                    };
                    callbacks.onNowPlaying(this.getNowPlaying());
                }
            }

            callbacks.onPlaybackState({
                isPlaying: this.isPlaying,
                progressMs: this.readProgressMs(),
                updatedAtMs: Date.now()
            });
        });
    }

    public getNowPlaying(): NowPlaying | null {
        if (!this.currentTrack) return null;
        return {
            track: this.currentTrack,
            progressMs: this.readProgressMs(),
            isPlaying: this.isPlaying,
            updatedAtMs: Date.now()
        };
    }

    private readProgressMs(): number {
        const playStateRec = asRecord(PlayState);
        const rawTime =
            typeof playStateRec.currentTime === "number" && Number.isFinite(playStateRec.currentTime)
                ? playStateRec.currentTime
                : playStateRec.playTime;

        if (typeof rawTime === "number" && Number.isFinite(rawTime)) {
            const ms = Math.max(0, Math.round(rawTime * 1000));
            if (ms > 0 || this.progressMs === 0) {
                this.progressMs = ms;
            }
        }
        return this.progressMs;
    }

    public async enqueueTrack(trackId: string): Promise<void> {
        const parsedId = parseTrackId(trackId);

        const playLast = getFn(PlayState, "playLast") ?? getFn(PlayState, "addToQueue");
        if (playLast) {
            await playLast(parsedId);
            return;
        }

        const playNext = getFn(PlayState, "playNext");
        if (playNext) {
            await playNext(parsedId);
            return;
        }

        const actions = asRecord(asRecord(redux).actions);
        const queueAction = getFn(actions, "playQueue/ADD_LAST");
        if (queueAction) {
            queueAction({ mediaItemIds: [parsedId] });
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

        const playQueue = asRecord(asRecord(PlayState).playQueue);
        const moveTo = getFn(PlayState, "moveTo");
        if (moveTo && typeof playQueue.currentIndex === "number") {
            moveTo(playQueue.currentIndex + 1);
            return;
        }

        throw new Error("No skip/next action found in this runtime.");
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
        PlayState.play();
    }

    public togglePlay(): void {
        if (this.isPlaying) {
            this.pause();
        } else {
            this.resume();
        }
    }

    public removeTrack(trackId: string): boolean {
        const targetId = String(trackId).trim();
        const playStateRec = asRecord(PlayState);
        const playQueue = asRecord(playStateRec.playQueue);
        const elements = Array.isArray(playQueue.elements) ? playQueue.elements : null;
        const updatePlayQueue = getFn(PlayState, "updatePlayQueue");

        const reduxRec = asRecord(redux);
        const store = asRecord(reduxRec.store);
        const getState = getFn(store, "getState");
        const state = getState ? asRecord(getState()) : {};
        const actions = asRecord(reduxRec.actions);

        console.log("[PassTheAux Bridge] removeTrack debug", {
            targetId,
            playStateKeys: Object.getOwnPropertyNames(PlayState),
            reduxKeys: Object.keys(reduxRec),
            playQueueActions: Object.keys(actions).filter((k) => k.toLowerCase().includes("queue")),
            stateKeys: Object.keys(state),
            reduxPlayQueue: state.playQueue ?? null
        });

        if (!elements || !updatePlayQueue) {
            throw new Error("PlayState.updatePlayQueue() or playQueue.elements not available in this runtime.");
        }

        const currentIndex = typeof playQueue.currentIndex === "number" ? playQueue.currentIndex : -1;
        let removeIdx = -1;

        // Only match upcoming items after the currently playing track
        for (let i = currentIndex + 1; i < elements.length; i += 1) {
            const el = asRecord(elements[i]);
            const mediaItemId = el.mediaItemId ?? asRecord(el.mediaItem).id ?? el.id;
            if (mediaItemId !== undefined && mediaItemId !== null && String(mediaItemId) === targetId) {
                removeIdx = i;
                break;
            }
        }

        if (removeIdx === -1) {
            return false;
        }

        const nextElements = elements.filter((_, idx) => idx !== removeIdx);
        updatePlayQueue({ elements: nextElements });
        return true;
    }
}