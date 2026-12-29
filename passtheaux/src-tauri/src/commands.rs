use crate::config::{self, AppConfig};
use crate::protocol::{ClientSnapshot, HostCommand};
use crate::ws::{self, AppState};
use std::sync::Arc;
use tauri::{AppHandle, State};

#[tauri::command]
pub async fn get_config(state: State<'_, Arc<AppState>>) -> Result<AppConfig, String> {
    Ok(state.config.read().await.clone())
}

#[tauri::command]
pub async fn save_config(
    state: State<'_, Arc<AppState>>,
    config: AppConfig,
) -> Result<AppConfig, String> {
    let clean = config.sanitized();
    config::save(&state.config_path, &clean)?;
    *state.config.write().await = clean.clone();
    Ok(clean)
}

#[tauri::command]
pub async fn get_snapshot(state: State<'_, Arc<AppState>>) -> Result<ClientSnapshot, String> {
    Ok(state.snapshot.read().await.clone())
}

#[tauri::command]
pub async fn connect_server(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    ws::start_connection(app, Arc::clone(state.inner())).await;
    Ok(())
}

#[tauri::command]
pub async fn disconnect_server(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    ws::stop_connection(&app, state.inner()).await;
    Ok(())
}

#[tauri::command]
pub async fn send_host_command(
    state: State<'_, Arc<AppState>>,
    command: HostCommand,
) -> Result<(), String> {
    let tx = state.cmd_tx.lock().await.clone();
    let Some(tx) = tx else {
        return Err("Not connected to server.".to_string());
    };
    tx.send(command)
        .await
        .map_err(|_| "Failed to send command: connection dropped.".to_string())
}