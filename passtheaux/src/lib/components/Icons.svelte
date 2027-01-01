<script lang="ts">
    type IconName =
        | "play"
        | "pause"
        | "skip"
        | "lock"
        | "unlock"
        | "lyrics"
        | "expand"
        | "compress"
        | "settings"
        | "close"
        | "refresh"
        | "music"
        | "power"
        | "qr";

    let { name, size = 18 }: { name: IconName; size?: number } = $props();
</script>

<svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    xmlns="http://www.w3.org/2000/svg"
    aria-hidden="true"
>
    {#if name === "play"}
        <path d="M7 5.2v13.6a.8.8 0 0 0 1.22.68l10.8-6.8a.8.8 0 0 0 0-1.36L8.22 4.52A.8.8 0 0 0 7 5.2Z" fill="currentColor" />
    {:else if name === "pause"}
        <rect x="6.5" y="4.5" width="4" height="15" rx="1.2" fill="currentColor" />
        <rect x="13.5" y="4.5" width="4" height="15" rx="1.2" fill="currentColor" />
    {:else if name === "skip"}
        <path d="M5.5 5.4v13.2a.7.7 0 0 0 1.1.58l9.2-6.6a.7.7 0 0 0 0-1.16l-9.2-6.6a.7.7 0 0 0-1.1.58Z" fill="currentColor" />
        <rect x="16.5" y="5" width="2.4" height="14" rx="1" fill="currentColor" />
    {:else if name === "lock"}
        <rect x="5" y="10.5" width="14" height="9.5" rx="2" stroke="currentColor" stroke-width="1.8" />
        <path d="M8.5 10.5V7.8a3.5 3.5 0 0 1 7 0v2.7" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" />
    {:else if name === "unlock"}
        <rect x="5" y="10.5" width="14" height="9.5" rx="2" stroke="currentColor" stroke-width="1.8" />
        <path d="M8.5 10.5V7.8a3.5 3.5 0 0 1 6.7-1.4" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" />
    {:else if name === "lyrics"}
        <path d="M4.5 6.5A2 2 0 0 1 6.5 4.5h11a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H10l-4.2 3.2A.5.5 0 0 1 5 19.3V16.5H6.5a2 2 0 0 1-2-2v-8Z" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round" />
        <path d="M8.2 8.7h7.6M8.2 12.1h5.2" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" />
    {:else if name === "expand"}
        <path d="M9 4.5H5.5a1 1 0 0 0-1 1V9M15 4.5h3.5a1 1 0 0 1 1 1V9M19.5 15v3.5a1 1 0 0 1-1 1H15M9 19.5H5.5a1 1 0 0 1-1-1V15" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
    {:else if name === "compress"}
        <path d="M4.5 9H8a1 1 0 0 0 1-1V4.5M19.5 9H16a1 1 0 0 1-1-1V4.5M15 19.5V16a1 1 0 0 1 1-1h3.5M9 19.5V16a1 1 0 0 0-1-1H4.5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
    {:else if name === "settings"}
        <circle cx="12" cy="12" r="3" stroke="currentColor" stroke-width="1.8" />
        <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.01a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" />
    {:else if name === "close"}
        <path d="M6.5 6.5l11 11M17.5 6.5l-11 11" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" />
    {:else if name === "refresh"}
        <path d="M20 11a8 8 0 1 0-2.34 5.66L20 14.3M20 5v6h-6" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
    {:else if name === "music"}
        <path d="M9.5 18V7.2l9-2V16" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" />
        <circle cx="7" cy="18" r="2.5" stroke="currentColor" stroke-width="1.7" />
        <circle cx="16" cy="16" r="2.5" stroke="currentColor" stroke-width="1.7" />
    {:else if name === "power"}
        <path d="M12 3.8v7.4M7.2 6.6a7.2 7.2 0 1 0 9.6 0" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" />
    {:else if name === "qr"}
        <rect x="4" y="4" width="6" height="6" rx="1" stroke="currentColor" stroke-width="1.7" />
        <rect x="14" y="4" width="6" height="6" rx="1" stroke="currentColor" stroke-width="1.7" />
        <rect x="4" y="14" width="6" height="6" rx="1" stroke="currentColor" stroke-width="1.7" />
        <path d="M14.5 14.5h2v2h-2zM18.5 14.5H20v2h-1.5zM14.5 18.5H16V20h-1.5zM18 18h2v2h-2z" fill="currentColor" />
    {/if}
</svg>