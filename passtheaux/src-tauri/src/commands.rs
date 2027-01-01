use crate::config::{self, AppConfig};
use crate::protocol::{ClientSnapshot, HostCommand};
use crate::ws::{self, AppState};
use std::sync::Arc;
use tauri::{AppHandle, State};
use tokio::sync::mpsc::error::TrySendError;

const MAX_HOST_TOKEN_LEN: usize = 1024;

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
    if clean.host_token.len() > MAX_HOST_TOKEN_LEN {
        return Err(format!(
            "Host token must be {MAX_HOST_TOKEN_LEN} characters or fewer."
        ));
    }
    if clean
        .host_token
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Host token must not contain whitespace or control characters.".to_string());
    }

    let _save_guard = state.save_lock.lock().await;

    let path = state.config_path.clone();
    let to_save = clean.clone();
    tauri::async_runtime::spawn_blocking(move || config::save(&path, &to_save))
        .await
        .map_err(|e| format!("Failed to save config task: {e}"))??;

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
    match tx.try_send(command) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => Err("Command queue is busy; try again.".to_string()),
        Err(TrySendError::Closed(_)) => {
            Err("Failed to send command: connection dropped.".to_string())
        }
    }
}