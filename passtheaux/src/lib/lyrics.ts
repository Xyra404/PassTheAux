export interface LyricLine {
    timeMs: number;
    text: string;
}

export type LyricsStatus = "synced" | "plain" | "instrumental" | "not_found";

export interface LyricsResult {
    status: LyricsStatus;
    lines: LyricLine[];
    plainText: string;
    source: "lrclib" | "bridge";
}

export interface LyricsQuery {
    trackId: string;
    title: string;
    artist: string;
    album?: string | null;
    durationMs?: number;
}

export interface PreloadedLyrics {
    syncedLyrics?: string | null;
    plainLyrics?: string | null;
    instrumental?: boolean;
}

interface LrclibRecord {
    id?: number;
    trackName?: string;
    artistName?: string;
    albumName?: string;
    duration?: number;
    instrumental?: boolean;
    plainLyrics?: string | null;
    syncedLyrics?: string | null;
}

const LRCLIB_BASE = "https://lrclib.net";
const MAX_CACHE_ENTRIES = 200;
const DURATION_MATCH_TOLERANCE_SEC = 4;
const DURATION_MAX_DRIFT_SEC = 10;

const lyricsCache = new Map<string, LyricsResult>();

function cacheKey(query: LyricsQuery): string {
    const durSec = query.durationMs ? Math.round(query.durationMs / 1000) : 0;
    return [
        query.artist.trim().toLowerCase(),
        query.title.trim().toLowerCase(),
        durSec
    ].join("::");
}

function writeCache(key: string, value: LyricsResult): LyricsResult {
    if (lyricsCache.size >= MAX_CACHE_ENTRIES) {
        const oldestKey = lyricsCache.keys().next().value;
        if (oldestKey !== undefined) {
            lyricsCache.delete(oldestKey);
        }
    }
    lyricsCache.set(key, value);
    return value;
}

export function cleanTrackTitle(title: string): string {
    let cleaned = title.trim();
    const suffixPatterns = [
        /\s*\((?:feat\vert{}ft\vert{}featuring\vert{}remaster(?:ed)?\vert{}deluxe\vert{}bonus\vert{}explicit\vert{}radio edit\vert{}album version\vert{}single version\vert{}live\vert{}mono\vert{}stereo)[^)]*\)\s*$/i,
        /\s*\[(?:feat\vert{}ft\vert{}featuring\vert{}remaster(?:ed)?\vert{}deluxe\vert{}bonus\vert{}explicit\vert{}radio edit\vert{}album version\vert{}single version\vert{}live\vert{}mono\vert{}stereo)[^\]]*\]\s*$/i,
        /\s*-\s*(?:remaster(?:ed)?|\d{4}\s+remaster|radio edit|single version|album version|explicit|clean).*$/i
    ];

    let changed = true;
    while (changed) {
        changed = false;
        for (const pattern of suffixPatterns) {
            const next = cleaned.replace(pattern, "").trim();
            if (next && next !== cleaned) {
                cleaned = next;
                changed = true;
            }
        }
    }
    return cleaned;
}

export function primaryArtistName(artist: string): string {
    const parts = artist.split(/\s*(?:,|;|&|\bfeat\.?\b|\bft\.?\b|\bfeaturing\b|\bx\b)\s*/i);
    return (parts[0] ?? artist).trim();
}

export function parseLrc(raw: string): LyricLine[] {
    const lines: LyricLine[] = [];
    let offsetMs = 0;

    const timestampRe = /\[(\d{1,3}):(\d{2})(?:[.:](\d{1,3}))?\]/g;
    const offsetRe = /^\[offset:\s*([+-]?\d+)\s*\]$/i;

    for (const rawLine of raw.split(/\r?\n/)) {
        const trimmed = rawLine.trim();
        if (!trimmed) continue;

        const offsetMatch = trimmed.match(offsetRe);
        if (offsetMatch) {
            offsetMs = Number.parseInt(offsetMatch[1], 10) || 0;
            continue;
        }

        const timestamps: number[] = [];
        let lastIndex = 0;
        timestampRe.lastIndex = 0;

        let match: RegExpExecArray | null;
        while ((match = timestampRe.exec(trimmed)) !== null) {
            if (match.index > lastIndex && trimmed.slice(lastIndex, match.index).trim() !== "") {
                break;
            }
            const minutes = Number.parseInt(match[1], 10);
            const seconds = Number.parseInt(match[2], 10);
            const fracRaw = match[3] ?? "0";
            const millis =
                fracRaw.length === 1
                    ? Number.parseInt(fracRaw, 10) * 100
                    : fracRaw.length === 2
                      ? Number.parseInt(fracRaw, 10) * 10
                      : Number.parseInt(fracRaw.slice(0, 3), 10);

            timestamps.push(minutes * 60_000 + seconds * 1_000 + millis);
            lastIndex = timestampRe.lastIndex;
        }

        if (timestamps.length === 0) continue;
        const text = trimmed.slice(lastIndex).trim();

        for (const t of timestamps) {
            lines.push({
                timeMs: Math.max(0, t - offsetMs),
                text
            });
        }
    }

    lines.sort((a, b) => a.timeMs - b.timeMs);
    return lines;
}

export function findActiveLyricIndex(lines: LyricLine[], progressMs: number): number {
    if (lines.length === 0) return -1;
    let low = 0;
    let high = lines.length;

    while (low < high) {
        const mid = (low + high) >>> 1;
        if (lines[mid].timeMs <= progressMs) {
            low = mid + 1;
        } else {
            high = mid;
        }
    }

    return low - 1;
}

export function normalizeLyricsRecord(
    record: PreloadedLyrics,
    source: "lrclib" | "bridge"
): LyricsResult | null {
    if (record.syncedLyrics && record.syncedLyrics.trim().length > 0) {
        const lines = parseLrc(record.syncedLyrics);
        if (lines.length > 0) {
            return {
                status: "synced",
                lines,
                plainText: record.plainLyrics?.trim() ?? lines.map((l) => l.text).join("\n"),
                source
            };
        }
    }

    if (record.instrumental) {
        return {
            status: "instrumental",
            lines: [],
            plainText: "",
            source
        };
    }

    if (record.plainLyrics && record.plainLyrics.trim().length > 0) {
        const text = record.plainLyrics.trim();
        return {
            status: "plain",
            lines: text.split(/\r?\n/).map((line) => ({ timeMs: -1, text: line })),
            plainText: text,
            source
        };
    }

    return null;
}

async function fetchJsonSafe<T>(url: string, signal?: AbortSignal): Promise<T | null> {
    const res = await fetch(url, { signal });
    if (res.status === 404) {
        return null;
    }
    if (res.status === 429) {
        const retryAfter = res.headers.get("retry-after");
        throw new Error(
            retryAfter
                ? `Rate limited by LRCLIB (retry in ${retryAfter}s)`
                : "Rate limited by LRCLIB"
        );
    }
    if (!res.ok) {
        throw new Error(`LRCLIB returned HTTP ${res.status}`);
    }
    const contentType = res.headers.get("content-type") ?? "";
    if (!contentType.includes("application/json")) {
        return null;
    }
    return (await res.json()) as T;
}

async function queryGet(
    title: string,
    artist: string,
    album: string | null | undefined,
    durationSec: number | null,
    signal?: AbortSignal
): Promise<LyricsResult | null> {
    const params = new URLSearchParams({
        track_name: title,
        artist_name: artist
    });
    if (album && album.trim().length > 0) {
        params.set("album_name", album.trim());
    }
    if (durationSec && durationSec >= 1 && durationSec <= 3600) {
        params.set("duration", String(durationSec));
    }

    const record = await fetchJsonSafe<LrclibRecord>(
        `${LRCLIB_BASE}/api/get?${params.toString()}`,
        signal
    );
    return record ? normalizeLyricsRecord(record, "lrclib") : null;
}

function pickBestSearchMatch(
    records: LrclibRecord[],
    durationSec: number | null
): LrclibRecord | null {
    let best: LrclibRecord | null = null;
    let bestScore = -Infinity;

    for (const record of records) {
        const hasSynced = Boolean(record.syncedLyrics && record.syncedLyrics.trim().length > 0);
        const hasPlain = Boolean(record.plainLyrics && record.plainLyrics.trim().length > 0);
        const isInstrumental = Boolean(record.instrumental);

        if (!hasSynced && !hasPlain && !isInstrumental) continue;

        let score = 0;
        if (hasSynced) score += 100;
        else if (hasPlain) score += 40;
        else if (isInstrumental) score += 10;

        if (durationSec && durationSec > 0 && typeof record.duration === "number") {
            const diff = Math.abs(record.duration - durationSec);
            if (diff > DURATION_MAX_DRIFT_SEC) {
                continue;
            }
            if (diff <= DURATION_MATCH_TOLERANCE_SEC) {
                score += 50 - diff * 5;
            } else {
                score += 20 - diff * 2;
            }
        }

        if (score > bestScore) {
            bestScore = score;
            best = record;
        }
    }

    return best;
}

async function querySearch(
    title: string,
    artist: string,
    durationSec: number | null,
    signal?: AbortSignal
): Promise<LyricsResult | null> {
    const params = new URLSearchParams({
        track_name: title,
        artist_name: artist
    });

    const records = await fetchJsonSafe<LrclibRecord[]>(
        `${LRCLIB_BASE}/api/search?${params.toString()}`,
        signal
    );
    if (!Array.isArray(records) || records.length === 0) {
        return null;
    }

    const best = pickBestSearchMatch(records, durationSec);
    return best ? normalizeLyricsRecord(best, "lrclib") : null;
}

export async function fetchTrackLyrics(
    query: LyricsQuery,
    options?: { signal?: AbortSignal; force?: boolean; preloaded?: PreloadedLyrics | null }
): Promise<LyricsResult> {
    if (options?.preloaded) {
        const fromBridge = normalizeLyricsRecord(options.preloaded, "bridge");
        if (fromBridge) {
            return fromBridge;
        }
    }

    const title = query.title.trim();
    const artist = query.artist.trim();
    if (!title || !artist) {
        return { status: "not_found", lines: [], plainText: "", source: "lrclib" };
    }

    const key = cacheKey(query);
    if (!options?.force && lyricsCache.has(key)) {
        return lyricsCache.get(key)!;
    }

    const durationSec =
        query.durationMs && query.durationMs > 0 ? Math.round(query.durationMs / 1000) : null;
    const signal = options?.signal;

    let result = await queryGet(title, artist, query.album, durationSec, signal);

    if (!result) {
        result = await querySearch(title, artist, durationSec, signal);
    }

    if (!result) {
        const cleanedTitle = cleanTrackTitle(title);
        const primaryArtist = primaryArtistName(artist);
        if (cleanedTitle !== title || primaryArtist !== artist) {
            result = await queryGet(cleanedTitle, primaryArtist, null, durationSec, signal);
            if (!result) {
                result = await querySearch(cleanedTitle, primaryArtist, durationSec, signal);
            }
        }
    }

    const finalResult: LyricsResult = result ?? {
        status: "not_found",
        lines: [],
        plainText: "",
        source: "lrclib"
    };

    return writeCache(key, finalResult);
}