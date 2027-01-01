use crate::config::AppConfig;
use crate::protocol::{ClientSnapshot, ConnectionStatus, HostCommand, ServerMessage};
use futures_util::{SinkExt, StreamExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, watch, Mutex, RwLock};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use url::{Host, Url};

pub const SNAPSHOT_EVENT: &str = "client-snapshot";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(25);
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_WS_MESSAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_WS_WRITE_BUFFER_BYTES: usize = 512 * 1024;

fn local_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

pub struct AppState {
    pub config: RwLock<AppConfig>,
    pub config_path: PathBuf,
    pub snapshot: RwLock<ClientSnapshot>,
    pub cmd_tx: Mutex<Option<mpsc::Sender<HostCommand>>>,
    pub shutdown_tx: Mutex<Option<watch::Sender<bool>>>,
    pub save_lock: Mutex<()>,
    pub generation: AtomicU64,
}

impl AppState {
    pub fn new(config: AppConfig, config_path: PathBuf) -> Self {
        Self {
            config: RwLock::new(config),
            config_path,
            snapshot: RwLock::new(ClientSnapshot::default()),
            cmd_tx: Mutex::new(None),
            shutdown_tx: Mutex::new(None),
            save_lock: Mutex::new(()),
            generation: AtomicU64::new(0),
        }
    }
}

pub fn emit_snapshot(app: &AppHandle, snapshot: &ClientSnapshot) {
    let _ = app.emit(SNAPSHOT_EVENT, snapshot);
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => {
            let lower = domain.to_ascii_lowercase();
            lower == "localhost" || lower.ends_with(".localhost")
        }
        Some(Host::Ipv4(v4)) => v4.is_loopback(),
        Some(Host::Ipv6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        None => false,
    }
}

fn allow_insecure_ws_from_env() -> bool {
    std::env::var("PASSTHEAUX_ALLOW_INSECURE_WS")
        .ok()
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
}

fn build_ws_url(raw_url: &str) -> Result<Url, String> {
    let trimmed = raw_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Server URL is empty.".to_string());
    }

    let mut parsed =
        Url::parse(trimmed).map_err(|e| format!("Invalid server URL '{trimmed}': {e}"))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Server URL must not contain embedded credentials.".to_string());
    }
    if parsed.fragment().is_some() {
        return Err("Server URL must not contain a URL fragment.".to_string());
    }
    if parsed.host().is_none() {
        return Err("Server URL must include a valid host.".to_string());
    }

    let ws_scheme = match parsed.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => {
            return Err(format!(
                "Unsupported URL scheme '{other}'. Use https://, http://, wss://, or ws://."
            ));
        }
    };

    if ws_scheme == "ws" && !is_loopback_host(&parsed) && !allow_insecure_ws_from_env() {
        return Err(
            "Refusing insecure ws:// connection to a non-local host because it would expose your host token. Use https:// or wss:// (or set PASSTHEAUX_ALLOW_INSECURE_WS=1 only for a trusted LAN/Tailscale tunnel)."
                .to_string(),
        );
    }

    parsed
        .set_scheme(ws_scheme)
        .map_err(|_| "Failed to switch URL scheme to WebSocket.".to_string())?;

    let base_path = parsed.path().trim_end_matches('/');
    let ws_path = if base_path.ends_with("/ws") {
        base_path.to_string()
    } else {
        format!("{base_path}/ws")
    };
    parsed.set_path(&ws_path);
    parsed
        .query_pairs_mut()
        .clear()
        .append_pair("role", "host");

    Ok(parsed)
}

pub async fn start_connection(app: AppHandle, state: Arc<AppState>) {
    let gen = state.generation.fetch_add(1, Ordering::SeqCst) + 1;

    if let Some(prev) = state.shutdown_tx.lock().await.take() {
        let _ = prev.send(true);
    }
    *state.cmd_tx.lock().await = None;

    let config = state.config.read().await.clone();
    let ws_url = match build_ws_url(&config.server_url) {
        Ok(url) => url,
        Err(err) => {
            let mut snap = state.snapshot.write().await;
            snap.status = ConnectionStatus::Disconnected;
            snap.last_error = Some(err);
            emit_snapshot(&app, &snap);
            return;
        }
    };

    let host_token = config.host_token.trim().to_string();
    if host_token.is_empty() {
        let mut snap = state.snapshot.write().await;
        snap.status = ConnectionStatus::Disconnected;
        snap.last_error = Some("Host token is empty. Configure it in Settings.".to_string());
        emit_snapshot(&app, &snap);
        return;
    }
    if host_token
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        let mut snap = state.snapshot.write().await;
        snap.status = ConnectionStatus::Disconnected;
        snap.last_error =
            Some("Host token must not contain whitespace or control characters.".to_string());
        emit_snapshot(&app, &snap);
        return;
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    *state.shutdown_tx.lock().await = Some(shutdown_tx);

    {
        let mut snap = state.snapshot.write().await;
        snap.status = ConnectionStatus::Connecting;
        snap.last_error = None;
        emit_snapshot(&app, &snap);
    }

    tauri::async_runtime::spawn(run_ws_loop(
        app,
        state,
        gen,
        ws_url,
        host_token,
        shutdown_rx,
    ));
}

pub async fn stop_connection(app: &AppHandle, state: &Arc<AppState>) {
    state.generation.fetch_add(1, Ordering::SeqCst);

    if let Some(prev) = state.shutdown_tx.lock().await.take() {
        let _ = prev.send(true);
    }
    *state.cmd_tx.lock().await = None;

    let mut snap = state.snapshot.write().await;
    snap.status = ConnectionStatus::Disconnected;
    snap.room.bridge_connected = false;
    emit_snapshot(app, &snap);
}

fn is_current(state: &AppState, gen: u64) -> bool {
    state.generation.load(Ordering::SeqCst) == gen
}

async fn run_ws_loop(
    app: AppHandle,
    state: Arc<AppState>,
    gen: u64,
    ws_url: Url,
    host_token: String,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut attempt: u32 = 0;
    let ws_config = WebSocketConfig::default()
        .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_WS_MESSAGE_BYTES))
        .max_write_buffer_size(MAX_WS_WRITE_BUFFER_BYTES);

    loop {
        if !is_current(&state, gen) || *shutdown_rx.borrow() {
            return;
        }

        let mut request = match ws_url.as_str().into_client_request() {
            Ok(req) => req,
            Err(e) => {
                if is_current(&state, gen) {
                    let mut snap = state.snapshot.write().await;
                    snap.status = ConnectionStatus::Disconnected;
                    snap.last_error = Some(format!("Failed to build WS request: {e}"));
                    emit_snapshot(&app, &snap);
                }
                return;
            }
        };

        match HeaderValue::from_str(&format!("Bearer {host_token}")) {
            Ok(mut val) => {
                val.set_sensitive(true);
                request.headers_mut().insert(AUTHORIZATION, val);
            }
            Err(_) => {
                if is_current(&state, gen) {
                    let mut snap = state.snapshot.write().await;
                    snap.status = ConnectionStatus::Disconnected;
                    snap.last_error = Some("Host token contains invalid header characters.".to_string());
                    emit_snapshot(&app, &snap);
                }
                return;
            }
        }

        let connect_result = tokio::select! {
            res = tokio::time::timeout(
                CONNECT_TIMEOUT,
                tokio_tungstenite::connect_async_with_config(request, Some(ws_config), false),
            ) => res,
            _ = shutdown_rx.changed() => return,
        };

        let disconnect_reason = match connect_result {
            Ok(Ok((ws_stream, _))) => {
                if !is_current(&state, gen) {
                    return;
                }

                attempt = 0;
                let (mut write, mut read) = ws_stream.split();
                let (out_tx, mut out_rx) = mpsc::channel::<HostCommand>(32);

                *state.cmd_tx.lock().await = Some(out_tx.clone());
                {
                    let mut snap = state.snapshot.write().await;
                    snap.status = ConnectionStatus::Connected;
                    snap.last_error = None;
                    emit_snapshot(&app, &snap);
                }

                let _ = out_tx.send(HostCommand::RequestSync).await;

                let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
                heartbeat.tick().await;
                let mut last_rx = Instant::now();

                let reason = loop {
                    tokio::select! {
                        _ = shutdown_rx.changed() => {
                            let _ = write.send(Message::Close(None)).await;
                            return;
                        }
                        maybe_cmd = out_rx.recv() => {
                            let Some(cmd) = maybe_cmd else {
                                break "Command channel closed".to_string();
                            };
                            match serde_json::to_string(&cmd) {
                                Ok(json) => {
                                    if let Err(e) = write.send(Message::Text(json.into())).await {
                                        break format!("Send failed: {e}");
                                    }
                                }
                                Err(e) => {
                                    eprintln!("[PassTheAux] Serialize error: {e}");
                                }
                            }
                        }
                        _ = heartbeat.tick() => {
                            if last_rx.elapsed() >= IDLE_TIMEOUT {
                                break "Connection timed out (no response from server)".to_string();
                            }
                            if let Err(e) = write.send(Message::Ping(vec![].into())).await {
                                break format!("Heartbeat failed: {e}");
                            }
                        }
                        maybe_msg = read.next() => {
                            match maybe_msg {
                                Some(Ok(Message::Text(text))) => {
                                    last_rx = Instant::now();
                                    handle_server_text(&app, &state, gen, text.as_str()).await;
                                }
                                Some(Ok(Message::Ping(payload))) => {
                                    last_rx = Instant::now();
                                    if let Err(e) = write.send(Message::Pong(payload)).await {
                                        break format!("Pong failed: {e}");
                                    }
                                }
                                Some(Ok(Message::Close(frame))) => {
                                    let detail = frame
                                        .map(|f| f.reason.to_string())
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or_else(|| "Server closed connection".to_string());
                                    break detail;
                                }
                                Some(Ok(_)) => {
                                    last_rx = Instant::now();
                                }
                                Some(Err(e)) => break format!("WebSocket error: {e}"),
                                None => break "Connection closed".to_string(),
                            }
                        }
                    }
                };

                if is_current(&state, gen) {
                    *state.cmd_tx.lock().await = None;
                }
                reason
            }
            Ok(Err(WsError::Http(resp)))
                if matches!(resp.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) =>
            {
                if is_current(&state, gen) {
                    let msg = match resp.status() {
                        StatusCode::UNAUTHORIZED => {
                            "Authentication failed (HTTP 401): check your host token.".to_string()
                        }
                        _ => "Connection rejected by server policy (HTTP 403).".to_string(),
                    };
                    let mut snap = state.snapshot.write().await;
                    snap.status = ConnectionStatus::Disconnected;
                    snap.room.bridge_connected = false;
                    snap.last_error = Some(msg);
                    emit_snapshot(&app, &snap);
                }
                return;
            }
            Ok(Err(e)) => e.to_string(),
            Err(_) => "Connection attempt timed out".to_string(),
        };

        if !is_current(&state, gen) || *shutdown_rx.borrow() {
            return;
        }

        attempt = attempt.saturating_add(1);
        let backoff_secs = (1u64 << attempt.saturating_sub(1).min(4)).min(15);

        {
            let mut snap = state.snapshot.write().await;
            snap.status = ConnectionStatus::Reconnecting {
                attempt,
                error: disconnect_reason.clone(),
            };
            snap.room.bridge_connected = false;
            snap.last_error = Some(disconnect_reason);
            emit_snapshot(&app, &snap);
        }

        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
            _ = shutdown_rx.changed() => return,
        }
    }
}

async fn handle_server_text(app: &AppHandle, state: &Arc<AppState>, gen: u64, raw: &str) {
    if !is_current(state, gen) {
        return;
    }

    match serde_json::from_str::<ServerMessage>(raw) {
        Ok(ServerMessage::StateSync { state: mut room }) => {
            let mut snap = state.snapshot.write().await;
            let playback_changed = match (&snap.room.now_playing, &room.now_playing) {
                (Some(previous), Some(next)) => {
                    previous.track.track_id != next.track.track_id
                        || previous.progress_ms != next.progress_ms
                        || previous.is_playing != next.is_playing
                }
                (None, None) => false,
                _ => true,
            };
            if playback_changed {
                if let Some(now_playing) = room.now_playing.as_mut() {
                    now_playing.updated_at_ms = local_now_ms();
                }
            }
            snap.room = room;
            snap.last_error = None;
            emit_snapshot(app, &snap);
        }
        Ok(ServerMessage::Error { message }) => {
            let mut snap = state.snapshot.write().await;
            snap.last_error = Some(message);
            emit_snapshot(app, &snap);
        }
        Ok(ServerMessage::Pong) => {}
        Err(e) => {
            eprintln!(
                "[PassTheAux] Unrecognized server message ({e}; {} bytes)",
                raw.len()
            );
            let mut snap = state.snapshot.write().await;
            snap.last_error = Some(format!("Invalid message from server: {e}"));
            emit_snapshot(app, &snap);
        }
    }
}
