import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";

export interface DownloadProgress {
    downloadedBytes: number;
    totalBytes: number;
    percent: number | null;
}

export async function checkForAppUpdate(): Promise<Update | null> {
    return await check();
}

export async function installAppUpdate(
    update: Update,
    onProgress?: (progress: DownloadProgress) => void
): Promise<void> {
    let downloadedBytes = 0;
    let totalBytes = 0;

    await update.downloadAndInstall((event) => {
        if (event.event === "Started") {
            totalBytes = event.data.contentLength ?? 0;
            onProgress?.({
                downloadedBytes: 0,
                totalBytes,
                percent: totalBytes > 0 ? 0 : null
            });
        } else if (event.event === "Progress") {
            downloadedBytes += event.data.chunkLength;
            const percent =
                totalBytes > 0
                    ? Math.min(100, Math.round((downloadedBytes / totalBytes) * 100))
                    : null;
            onProgress?.({
                downloadedBytes,
                totalBytes,
                percent
            });
        } else if (event.event === "Finished") {
            onProgress?.({
                downloadedBytes,
                totalBytes: totalBytes || downloadedBytes,
                percent: 100
            });
        }
    });

    // Windows exits automatically once the installer starts; Linux needs an explicit relaunch.
    await relaunch();
}

export async function disposeAppUpdate(update: Update | null): Promise<void> {
    if (update) {
        await update.close();
    }
}