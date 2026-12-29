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

async function resolveTrack(item: unknown): Promise<Track | null> {
    const rec = asRecord(item);
    const id = rec.id;
    if (id === undefined || id === null) return null;

    // Confirmed pattern from TidaLuna docs: await item.title(), await item.artists() -> a?.name.
    const titleFn = getFn(item, "title");
    const title = titleFn ? String((await titleFn()) ?? "Unknown Title") : "Unknown Title";

    let artist = "Unknown Artist";
    const artistsFn = getFn(item, "artists");
    if (artistsFn) {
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
    }

    // TODO (verify in luna.d.ts): confirm album title, cover id, and duration units on MediaItem.
    const tidalItem = asRecord(rec.tidalItem);
    const albumObj = asRecord(tidalItem.album);
    const album = typeof albumObj.title === "string" ? albumObj.title : null;

    const rawCover = albumObj.cover;
    let coverUrl: string | null = null;
    if (typeof rawCover === "string" && rawCover.length > 0) {
        const formatCoverUrl = getFn(ContentBase, "formatCoverUrl");
        coverUrl = formatCoverUrl
            ? String(formatCoverUrl(rawCover, { res: "640" }))
            : null;
    }

    const rawDuration = tidalItem.duration ?? rec.duration;
    const durationMs =
        typeof rawDuration === "number" && Number.isFinite(rawDuration)
            ? Math.round(rawDuration * 1000)
            : 0;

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
        // TODO (verify in luna.d.ts): confirm exact PlayState playback-position property (seconds vs ms).
        const playStateRec = asRecord(PlayState);
        const rawTime = playStateRec.playTime;
        if (typeof rawTime === "number" && Number.isFinite(rawTime)) {
            this.progressMs = Math.max(0, Math.round(rawTime * 1000));
        }
        return this.progressMs;
    }

    public async enqueueTrack(trackId: string): Promise<void> {
        const parsedId = parseTrackId(trackId);

        // TODO (verify in luna.d.ts): confirm the exact append-to-end-of-queue action in TidaLuna / Tidalfast.
        // PlayState.play(id) is documented to call playNext(id) + next(), so check redux.playQueue
        // or PlayState for an append-to-end helper first before falling back to playNext.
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
        // TODO (verify in luna.d.ts): confirm PlayState.next() signature in Tidalfast.
        const nextFn = getFn(PlayState, "next");
        if (nextFn) {
            nextFn();
            return;
        }
        throw new Error("PlayState.next() not found in this runtime.");
    }

    public pause(): void {
        const pauseFn = getFn(PlayState, "pause");
        if (pauseFn) {
            pauseFn();
            return;
        }
        // Confirmed action name from TidaLuna docs: "playbackControls/PAUSE".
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
}