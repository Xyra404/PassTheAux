use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, Semaphore, SemaphorePermit};
use tokio::time::MissedTickBehavior;
use tracing::{debug, warn};

use crate::protocol::{now_ms, BridgeEvent, GuestMessage, HostCommand, ServerMessage};
use crate::state::{AppState, WsOut};

const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024;
const BRIDGE_AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_PREAUTH_BRIDGES: usize = 8;

static PREAUTH_BRIDGE_SLOTS: Semaphore = Semaphore::const_new(MAX_PREAUTH_BRIDGES);

#[derive(Debug, Deserialize)]
pub struct WsParams {
    pub role: String,
    pub room: Option<String>,
}

fn tokens_match(provided: &str, expected: &str) -> bool {
    provided.as_bytes().ct_eq(expected.as_bytes()).into()
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("Bearer ") {
        Some(rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("bearer ") {
        Some(rest.trim())
    } else {
        None
    }
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    Query(params): Query<WsParams>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let ws = ws.max_message_size(MAX_WS_MESSAGE_BYTES);

    match params.role.as_str() {
        "host" => {
            let authorized = extract_bearer(&headers)
                .is_some_and(|tok| tokens_match(tok, &state.config.host_token));
            if !authorized {
                return (StatusCode::UNAUTHORIZED, "Invalid host token").into_response();
            }
            ws.on_upgrade(move |socket| handle_host(socket, state))
        }
        "bridge" => {
            let Ok(permit) = PREAUTH_BRIDGE_SLOTS.try_acquire() else {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many pending bridge connections",
                )
                    .into_response();
            };
            ws.on_upgrade(move |socket| handle_bridge(socket, state, permit))
        }
        "guest" => {
            let Some(room) = params.room.map(|r| r.trim().to_uppercase()) else {
                return (StatusCode::BAD_REQUEST, "Missing room query parameter").into_response();
            };
            if room.is_empty()
                || room.len() > 16
                || !room.bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return (StatusCode::BAD_REQUEST, "Invalid room code format").into_response();
            }
            if !state.room_matches(&room).await {
                return (StatusCode::NOT_FOUND, "Invalid or expired room code").into_response();
            }
            ws.on_upgrade(move |socket| handle_guest(socket, state, room))
        }
        _ => (StatusCode::BAD_REQUEST, "Unknown role").into_response(),
    }
}

fn spawn_writer(
    mut ws_tx: futures_util::stream::SplitSink<WebSocket, Message>,
) -> (mpsc::UnboundedSender<WsOut>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<WsOut>();

    let handle = tokio::spawn(async move {
        let mut ping_interval = tokio::time::interval(PING_INTERVAL);
        ping_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        ping_interval.tick().await;

        loop {
            tokio::select! {
                item = rx.recv() => {
                    match item {
                        Some(WsOut::Text(text)) => {
                            if ws_tx.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
                        }
                        Some(WsOut::Close(reason)) => {
                            let err = ServerMessage::Error { message: reason }.to_json();
                            let _ = ws_tx.send(Message::Text(err.into())).await;
                            let _ = ws_tx.send(Message::Close(None)).await;
                            break;
                        }
                        None => break,
                    }
                }
                _ = ping_interval.tick() => {
                    if ws_tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    (tx, handle)
}

async fn finish_writer(tx: mpsc::UnboundedSender<WsOut>, writer: tokio::task::JoinHandle<()>) {
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
}

async fn handle_host(socket: WebSocket, state: Arc<AppState>) {
    let conn_id = state.next_id();
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, writer) = spawn_writer(ws_tx);

    state.register_host(conn_id, tx.clone()).await;

    loop {
        let msg = match tokio::time::timeout(IDLE_TIMEOUT, ws_rx.next()).await {
            Ok(Some(Ok(msg))) => msg,
            Ok(Some(Err(e))) => {
                debug!(conn_id, error = %e, "host ws receive error");
                break;
            }
            Ok(None) => break,
            Err(_) => {
                debug!(conn_id, "host ws idle timeout");
                break;
            }
        };

        match msg {
            Message::Text(text) => {
                let cmd: HostCommand = match serde_json::from_str(text.as_str()) {
                    Ok(cmd) => cmd,
                    Err(e) => {
                        warn!(conn_id, error = %e, "invalid host command JSON");
                        let _ = tx.send(WsOut::Text(
                            ServerMessage::Error {
                                message: "Invalid command payload".to_string(),
                            }
                            .to_json(),
                        ));
                        continue;
                    }
                };

                match cmd {
                    HostCommand::StartRoom => state.start_room().await,
                    HostCommand::EndRoom => state.end_room().await,
                    HostCommand::RegenerateCode => state.regenerate_code().await,
                    HostCommand::SetLocked { locked } => state.set_locked(locked).await,
                    HostCommand::RemoveTrack { queue_item_id } => {
                        state.remove_track(&queue_item_id).await;
                    }
                    HostCommand::ClearQueue => state.clear_queue().await,
                    HostCommand::Skip => {
                        if !state.send_to_bridge(&ServerMessage::CmdSkip).await {
                            state
                                .send_to_hosts(&ServerMessage::Error {
                                    message: "Tidal bridge is not connected.".to_string(),
                                })
                                .await;
                        }
                    }
                    HostCommand::TogglePlay => {
                        if !state.send_to_bridge(&ServerMessage::CmdTogglePlay).await {
                            state
                                .send_to_hosts(&ServerMessage::Error {
                                    message: "Tidal bridge is not connected.".to_string(),
                                })
                                .await;
                        }
                    }
                    HostCommand::RequestSync => {
                        let snap = state.snapshot().await;
                        let _ = tx.send(WsOut::Text(
                            ServerMessage::StateSync { state: snap }.to_json(),
                        ));
                        let _ = state.send_to_bridge(&ServerMessage::CmdRequestSync).await;
                    }
                    HostCommand::Ping => {
                        let _ = tx.send(WsOut::Text(ServerMessage::Pong.to_json()));
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    state.unregister_host(conn_id).await;
    finish_writer(tx, writer).await;
}

async fn handle_bridge(
    socket: WebSocket,
    state: Arc<AppState>,
    auth_permit: SemaphorePermit<'static>,
) {
    let conn_id = state.next_id();
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, writer) = spawn_writer(ws_tx);

    // Phase 1: Require auth frame within deadline (ignore early telemetry frames).
    let mut auth_permit = Some(auth_permit);
    let deadline = tokio::time::Instant::now() + BRIDGE_AUTH_TIMEOUT;
    let mut authenticated = false;

    loop {
        let msg = match tokio::time::timeout_at(deadline, ws_rx.next()).await {
            Ok(Some(Ok(msg))) => msg,
            Ok(Some(Err(e))) => {
                debug!(conn_id, error = %e, "bridge pre-auth ws receive error");
                break;
            }
            Ok(None) => break,
            Err(_) => {
                let _ = tx.send(WsOut::Close("Bridge auth timed out.".to_string()));
                break;
            }
        };

        match msg {
            Message::Text(text) => match serde_json::from_str::<BridgeEvent>(text.as_str()) {
                Ok(BridgeEvent::Auth { token }) => {
                    if tokens_match(token.trim(), &state.config.bridge_token) {
                        state.register_bridge(conn_id, tx.clone()).await;
                        authenticated = true;
                        drop(auth_permit.take());
                        break;
                    }
                    warn!(conn_id, "bridge presented invalid token");
                    let _ = tx.send(WsOut::Close("Invalid bridge token.".to_string()));
                    break;
                }
                Ok(BridgeEvent::Ping) => {
                    let _ = tx.send(WsOut::Text(ServerMessage::Pong.to_json()));
                }
                Ok(_) => {
                    // Client may emit now_playing right after auth before auth_ok arrives.
                    debug!(conn_id, "ignoring pre-auth bridge message");
                }
                Err(e) => {
                    warn!(conn_id, error = %e, "invalid pre-auth bridge JSON");
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    if !authenticated {
        finish_writer(tx, writer).await;
        return;
    }

    // Phase 2: Authenticated bridge event loop.
    loop {
        let msg = match tokio::time::timeout(IDLE_TIMEOUT, ws_rx.next()).await {
            Ok(Some(Ok(msg))) => msg,
            Ok(Some(Err(e))) => {
                debug!(conn_id, error = %e, "bridge ws receive error");
                break;
            }
            Ok(None) => break,
            Err(_) => {
                warn!(conn_id, "bridge ws idle timeout");
                break;
            }
        };

        match msg {
            Message::Text(text) => match serde_json::from_str::<BridgeEvent>(text.as_str()) {
                Ok(BridgeEvent::Auth { .. }) => {
                    let _ = tx.send(WsOut::Text(ServerMessage::AuthOk.to_json()));
                }
                Ok(BridgeEvent::Ping) => {
                    let _ = tx.send(WsOut::Text(ServerMessage::Pong.to_json()));
                }
                Ok(BridgeEvent::NowPlaying { mut now_playing }) => {
                    if let Some(np) = now_playing.as_mut() {
                        np.updated_at_ms = now_ms();
                    }
                    state.update_now_playing(now_playing).await;
                }
                Ok(BridgeEvent::PlaybackState {
                    is_playing,
                    progress_ms,
                    updated_at_ms: _,
                }) => {
                    state
                        .update_playback_state(is_playing, progress_ms, now_ms())
                        .await;
                }
                Ok(BridgeEvent::Ack {
                    action,
                    queue_item_id,
                    ok,
                    error,
                }) => {
                    state
                        .handle_bridge_ack(
                            &action,
                            queue_item_id.as_deref(),
                            ok,
                            error.as_deref(),
                        )
                        .await;
                }
                Err(e) => {
                    warn!(conn_id, error = %e, "invalid bridge event JSON");
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    state.unregister_bridge(conn_id).await;
    finish_writer(tx, writer).await;
}

async fn handle_guest(socket: WebSocket, state: Arc<AppState>, room_code: String) {
    let conn_id = state.next_id();
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, writer) = spawn_writer(ws_tx);

    if !state.register_guest(conn_id, &room_code, tx.clone()).await {
        let _ = tx.send(WsOut::Close("Invalid or expired room code.".to_string()));
        finish_writer(tx, writer).await;
        return;
    }

    loop {
        let msg = match tokio::time::timeout(IDLE_TIMEOUT, ws_rx.next()).await {
            Ok(Some(Ok(msg))) => msg,
            Ok(Some(Err(e))) => {
                debug!(conn_id, error = %e, "guest ws receive error");
                break;
            }
            Ok(None) => break,
            Err(_) => {
                debug!(conn_id, "guest ws idle timeout");
                break;
            }
        };

        match msg {
            Message::Text(text) => match serde_json::from_str::<GuestMessage>(text.as_str()) {
                Ok(GuestMessage::Join { name, client_id }) => {
                    state.update_guest_meta(conn_id, name, client_id).await;
                }
                Ok(GuestMessage::Ping) => {
                    let _ = tx.send(WsOut::Text(ServerMessage::Pong.to_json()));
                }
                Ok(GuestMessage::RequestSync) => {
                    if let Some(snap) = state.room_state_if_matches(&room_code).await {
                        let _ = tx.send(WsOut::Text(
                            ServerMessage::StateSync { state: snap }.to_json(),
                        ));
                    } else {
                        let _ = tx.send(WsOut::Close("Room is no longer active.".to_string()));
                        break;
                    }
                }
                Err(e) => {
                    debug!(conn_id, error = %e, "ignoring invalid guest message");
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    state.unregister_guest(conn_id).await;
    finish_writer(tx, writer).await;
}