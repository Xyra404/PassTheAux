<script lang="ts">
    import { onMount, onDestroy } from "svelte";
    import type { Update } from "@tauri-apps/plugin-updater";
    import {
        checkForAppUpdate,
        installAppUpdate,
        disposeAppUpdate,
        type DownloadProgress
    } from "$lib/updater";

    let pendingUpdate = $state<Update | null>(null);
    let dismissed = $state(false);
    let installing = $state(false);
    let errorMsg = $state<string | null>(null);
    let progress = $state<DownloadProgress | null>(null);

    const statusText = $derived.by(() => {
        if (!installing) {
            return null;
        }
        if (progress?.percent !== null && progress?.percent !== undefined) {
            return `Downloading update... ${progress.percent}%`;
        }
        return "Downloading update...";
    });

    async function runCheck() {
        try {
            const next = await checkForAppUpdate();
            if (next) {
                await disposeAppUpdate(pendingUpdate);
                pendingUpdate = next;
                dismissed = false;
                errorMsg = null;
            }
        } catch (err) {
            // Silent on startup so offline hosts or dev builds without latest.json don't get spammed.
            console.debug("[PassTheAux Updater] check skipped/failed:", err);
        }
    }

    async function handleInstall() {
        if (!pendingUpdate || installing) {
            return;
        }
        installing = true;
        errorMsg = null;
        progress = null;

        try {
            await installAppUpdate(pendingUpdate, (p) => {
                progress = p;
            });
        } catch (err) {
            errorMsg = err instanceof Error ? err.message : "Failed to install update.";
            installing = false;
        }
    }

    async function handleDismiss() {
        dismissed = true;
        const toClose = pendingUpdate;
        pendingUpdate = null;
        await disposeAppUpdate(toClose);
    }

    onMount(() => {
        if (!import.meta.env.DEV) {
            void runCheck();
        }
    });

    onDestroy(() => {
        void disposeAppUpdate(pendingUpdate);
    });
</script>

{#if pendingUpdate && !dismissed}
    <div class="update-banner" role="status" aria-live="polite">
        <div class="update-info">
            <strong>PassTheAux v{pendingUpdate.version} is available</strong>
            {#if statusText}
                <span class="update-sub">{statusText}</span>
            {:else if errorMsg}
                <span class="update-err">{errorMsg}</span>
            {:else}
                <span class="update-sub">Installed: v{pendingUpdate.currentVersion}</span>
            {/if}
        </div>

        <div class="update-actions">
            {#if installing}
                {#if progress?.percent !== null && progress?.percent !== undefined}
                    <div class="update-bar" aria-label="Update download progress">
                        <div class="update-bar-fill" style:width={`${progress.percent}%`}></div>
                    </div>
                {/if}
            {:else}
                <button class="update-btn primary" type="button" onclick={handleInstall}>
                    Update & Restart
                </button>
                <button class="update-btn" type="button" onclick={handleDismiss}>
                    Later
                </button>
            {/if}
        </div>
    </div>
{/if}

<style>
    .update-banner {
        position: fixed;
        right: 1rem;
        bottom: 1rem;
        z-index: 1000;
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 1rem;
        max-width: 28rem;
        padding: 0.75rem 1rem;
        border: 1px solid rgba(255, 255, 255, 0.14);
        border-radius: 12px;
        background: rgba(20, 20, 24, 0.94);
        color: #f4f4f6;
        backdrop-filter: blur(12px);
        box-shadow: 0 12px 32px rgba(0, 0, 0, 0.4);
        font-size: 0.875rem;
    }

    .update-info {
        display: flex;
        flex-direction: column;
        gap: 0.15rem;
    }

    .update-sub {
        color: rgba(244, 244, 246, 0.7);
        font-size: 0.8rem;
    }

    .update-err {
        color: #ff7b7b;
        font-size: 0.8rem;
    }

    .update-actions {
        display: flex;
        align-items: center;
        gap: 0.5rem;
        flex-shrink: 0;
    }

    .update-btn {
        padding: 0.4rem 0.75rem;
        border: 1px solid rgba(255, 255, 255, 0.18);
        border-radius: 8px;
        background: transparent;
        color: #f4f4f6;
        cursor: pointer;
        font-size: 0.8rem;
        font-weight: 500;
    }

    .update-btn.primary {
        border-color: transparent;
        background: #3b82f6;
        color: #ffffff;
    }

    .update-bar {
        width: 7rem;
        height: 6px;
        border-radius: 999px;
        overflow: hidden;
        background: rgba(255, 255, 255, 0.14);
    }

    .update-bar-fill {
        height: 100%;
        background: #3b82f6;
        transition: width 150ms linear;
    }
</style>