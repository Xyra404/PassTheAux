import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { AppConfig, ClientSnapshot, HostCommand } from "./types";

const SNAPSHOT_EVENT = "client-snapshot";

export function getConfig(): Promise<AppConfig> {
    return invoke<AppConfig>("get_config");
}

export function saveConfig(config: AppConfig): Promise<AppConfig> {
    return invoke<AppConfig>("save_config", { config });
}

export function getSnapshot(): Promise<ClientSnapshot> {
    return invoke<ClientSnapshot>("get_snapshot");
}

export function connectServer(): Promise<void> {
    return invoke<void>("connect_server");
}

export function disconnectServer(): Promise<void> {
    return invoke<void>("disconnect_server");
}

export function sendHostCommand(command: HostCommand): Promise<void> {
    return invoke<void>("send_host_command", { command });
}

export function onSnapshot(callback: (snapshot: ClientSnapshot) => void): Promise<UnlistenFn> {
    return listen<ClientSnapshot>(SNAPSHOT_EVENT, (event) => {
        callback(event.payload);
    });
}