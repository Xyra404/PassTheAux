declare module "@luna/lib" {
    export const ContentBase: Record<string, unknown>;
    export const MediaItem: {
        onMediaTransition: (
            unloads: Set<() => void>,
            callback: (item: unknown) => void | Promise<void>
        ) => void;
        [key: string]: unknown;
    };
    export const PlayState: {
        onState: (unloads: Set<() => void>, callback: (state: unknown) => void) => void;
        play: (mediaItemId?: number | string) => void;
        [key: string]: unknown;
    };
    export const redux: Record<string, unknown>;
}
