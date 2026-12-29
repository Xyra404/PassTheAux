mod commands;
mod config;
mod protocol;
mod ws;

use std::sync::Arc;
use tauri::Manager;
use ws::AppState;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .setup(|app| {
            #[cfg(desktop)]
            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;

            let path = config::config_path(app.handle())?;
            let cfg = config::load(&path);
            let should_autoconnect = cfg.auto_connect && !cfg.server_url.trim().is_empty();

            let state = Arc::new(AppState::new(cfg, path));
            app.manage(Arc::clone(&state));

            if should_autoconnect {
                let handle = app.handle().clone();
                let state_clone = Arc::clone(&state);
                tauri::async_runtime::spawn(async move {
                    ws::start_connection(handle, state_clone).await;
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::save_config,
            commands::get_snapshot,
            commands::connect_server,
            commands::disconnect_server,
            commands::send_host_command,
        ])
        .run(tauri::generate_context!())
        .expect("error while running PassTheAux");
}