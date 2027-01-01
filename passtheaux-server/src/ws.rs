use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, watch, Semaphore, SemaphorePermit};
use tokio::time::{Instant, MissedTickBehavior};
use tracing::{debug, warn};

use crate::admin_auth::{check_admin_origin, extract_session_cookie, ADMIN_SESSION_COOKIE};
use crate::http::extract_client_ip;
use crate::protocol::{AdminCommand, BridgeEvent, GuestMessage, HostCommand, ServerMessage};
use crate::state::{ip_rate_key, AppState, GuestRejectReason, WsOut};

const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_WS_WRITE_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const BRIDGE_AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_PREAUTH_BRIDGES: usize = 16;
const MAX_PREAUTH_BRIDGES_PER_IP: usize = 3;
const MAX_PREAUTH_MESSAGES: usize = 5;
const MAX_BEARER_HEADER_LEN: usize = 4096;

const WS_UPGRADE_RL_MAX: usize = 30;
const WS_UPGRADE_RL_WINDOW: Duration = Duration::from_secs(60);

const GUEST_MSG_RL_MAX: usize = 30;
const GUEST_MSG_RL_WINDOW: Duration = Duration::from_secs(10);
const GUEST_SYNC_COOLDOWN: Duration = Duration::from_secs(1);
const ADMIN_MSG_RL_MAX: usize = 120;
const ADMIN_MSG_RL_WINDOW: Duration = Duration::from_secs(10);

static PREAUTH_BRIDGE_SLOTS: Semaphore = Semaphore::const_new(MAX_PREAUTH_BRIDGES);
static PREAUTH_BRIDGES_BY_IP: LazyLock<Mutex<HashMap<IpAddr, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct PreauthIpGuard {
    ip_key: IpAddr,
}

impl PreauthIpGuard {
    fn try_acquire(ip: IpAddr) -> Option<Self> {
        let ip_key = ip_rate_key(ip);
        let mut map = PREAUTH_BRIDGES_BY_IP
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let count = map.entry(ip_key).or_insert(0);
        if *count >= MAX_PREAUTH_BRIDGES_PER_IP {
            return None;
        }
        *count += 1;
        Some(Self { ip_key })
    }
}

impl Drop for PreauthIpGuard {
    fn drop(&mut self) {
        let mut map = PREAUTH_BRIDGES_BY_IP
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = map.get_mut(&self.ip_key) {
            if *count <= 1 {
                map.remove(&self.ip_key);
            } else {
                *count -= 1;
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct WsParams {
    pub role: String,
    pub room: Option<String>,
}

fn tokens_match(provided: &str, expected: &str) -> bool {
    let provided_hash = Sha256::digest(provided.as_bytes());
    let expected_hash = Sha256::digest(expected.as_bytes());
    provided_hash
        .as_slice()
        .ct_eq(expected_hash.as_slice())
        .into()
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let mut iter = headers.get_all(header::AUTHORIZATION).iter();
    let first = iter.next()?;
    if iter.next().is_some() {
        return None;
    }
    let raw = first.to_str().ok()?;
    if raw.len() > MAX_BEARER_HEADER_LEN {
        return None;
    }
    let (scheme, rest) = raw.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = rest.trim();
    if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(token)
}

fn check_origin(headers: &HeaderMap, state: &AppState) -> bool {
    let mut iter = headers.get_all(header::ORIGIN).iter();
    let Some(first) = iter.next() else {
        // Native clients (Tauri host, CLI) omit Origin; browsers always send it.
        return true;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(origin) = first.to_str() else {
        return false;
    };
    state.config.is_origin_allowed(origin)
}

fn rate_limited_response(secs: u64, message: &str) -> Response {
    let mut res = (StatusCode::TOO_MANY_REQUESTS, message.to_string()).into_response();
    if let Ok(val) = HeaderValue::from_str(&secs.max(1).to_string()) {
        res.headers_mut().insert(header::RETRY_AFTER, val);
    }
    res
}

pub async fn ws_handler(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
    Query(params): Query<WsParams>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let client_ip = extract_client_ip(
        &headers,
        peer,
        state.config.trust_proxy,
        state.config.trusted_proxy_header,
        state.config.trusted_proxy_hops,
    );
    if let Err(wait) = state
        .ws_upgrade_rl
        .check(client_ip, WS_UPGRADE_RL_MAX, WS_UPGRADE_RL_WINDOW)
    {
        return rate_limited_response(wait, &format!("Too many requests. Try again in {wait}s."));
    }

    let ws = ws
        .max_message_size(MAX_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_MESSAGE_BYTES)
        .max_write_buffer_size(MAX_WS_WRITE_BUFFER_BYTES);

    match params.role.as_str() {
        "host" => {
            if !check_origin(&headers, &state) {
                warn!(ip = %client_ip, "rejected host ws upgrade with disallowed Origin");
                return (StatusCode::FORBIDDEN, "Origin not allowed").into_response();
            }
            let authorized = extract_bearer(&headers)
                .is_some_and(|tok| tokens_match(tok, &state.config.host_token));
            if !authorized {
                warn!(ip = %client_ip, "rejected unauthorized host ws upgrade");
                return (StatusCode::UNAUTHORIZED, "Invalid host token").into_response();
            }
            ws.on_upgrade(move |socket| handle_host(socket, state))
        }
        "bridge" => {
            // Origin is not checked on bridge upgrades: the plugin runs inside Tidal's Electron
            // renderer and authenticates explicitly via an in-frame BRIDGE_TOKEN message.
            let Ok(permit) = PREAUTH_BRIDGE_SLOTS.try_acquire() else {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many pending bridge connections",
                )
                    .into_response();
            };
            let Some(ip_guard) = PreauthIpGuard::try_acquire(client_ip) else {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many pending bridge connections from your network",
                )
                    .into_response();
            };
            ws.on_upgrade(move |socket| handle_bridge(socket, state, client_ip, permit, ip_guard))
        }
        "guest" => {
            if !check_origin(&headers, &state) {
                warn!(ip = %client_ip, "rejected guest ws upgrade with disallowed Origin");
                return (StatusCode::FORBIDDEN, "Origin not allowed").into_response();
            }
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
            if state.is_ip_banned(client_ip).await {
                return (StatusCode::FORBIDDEN, "You are banned from this room").into_response();
            }
            ws.on_upgrade(move |socket| handle_guest(socket, state, room, client_ip))
        }
        "admin" => {
            if !state.config.admin_enabled() {
                return StatusCode::NOT_FOUND.into_response();
            }
            if !check_admin_origin(&headers, &state.config) {
                warn!(ip = %client_ip, "rejected admin ws upgrade with missing or disallowed Origin");
                return (StatusCode::FORBIDDEN, "Origin not allowed").into_response();
            }
            let identity = extract_session_cookie(&headers, ADMIN_SESSION_COOKIE)
                .and_then(|token| state.admin_auth.validate_session(&token));
            let Some(identity) = identity else {
                return (StatusCode::UNAUTHORIZED, "Session expired. Sign in again.")
                    .into_response();
            };
            ws.on_upgrade(move |socket| {
                handle_admin(socket, state, identity.username, identity.session_hash)
            })
        }
        _ => (StatusCode::BAD_REQUEST, "Unknown role").into_response(),
    }
}

fn spawn_writer(
    mut ws_tx: futures_util::stream::SplitSink<WebSocket, Message>,
) -> (
    mpsc::UnboundedSender<WsOut>,
    watch::Receiver<bool>,
    tokio::task::JoinHandle<()>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel::<WsOut>();
    let (closed_tx, closed_rx) = watch::channel(false);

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
                            let _ = ws_tx.flush().await;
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
        let _ = closed_tx.send(true);
    });

    (tx, closed_rx, handle)
}

async fn forward_to_bridge(state: &AppState, message: ServerMessage) {
    if !state.send_to_bridge(&message).await {
        state
            .send_to_hosts_and_admins(&ServerMessage::Error {
                message: "Tidal bridge is not connected.".to_string(),
            })
            .await;
    }
}

async fn finish_writer(tx: mpsc::UnboundedSender<WsOut>, writer: tokio::task::JoinHandle<()>) {
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
}

async fn handle_host(socket: WebSocket, state: Arc<AppState>) {
    let conn_id = state.next_id();
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, mut closed_rx, writer) = spawn_writer(ws_tx);

    state.register_host(conn_id, tx.clone()).await;

    loop {
        let msg = tokio::select! {
            _ = closed_rx.changed() => break,
            result = tokio::time::timeout(IDLE_TIMEOUT, ws_rx.next()) => match result {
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
                    HostCommand::Skip => forward_to_bridge(&state, ServerMessage::CmdSkip).await,
                    HostCommand::Pause => forward_to_bridge(&state, ServerMessage::CmdPause).await,
                    HostCommand::Play => forward_to_bridge(&state, ServerMessage::CmdPlay).await,
                    HostCommand::TogglePlay => {
                        forward_to_bridge(&state, ServerMessage::CmdTogglePlay).await
                    }
                    HostCommand::Previous => {
                        forward_to_bridge(&state, ServerMessage::CmdPrevious).await
                    }
                    HostCommand::Seek { position_ms } => {
                        forward_to_bridge(&state, ServerMessage::CmdSeek { position_ms }).await
                    }
                    HostCommand::SetVolume { volume } => {
                        forward_to_bridge(&state, ServerMessage::CmdSetVolume { volume }).await
                    }
                    HostCommand::ToggleMute => {
                        forward_to_bridge(&state, ServerMessage::CmdToggleMute).await
                    }
                    HostCommand::SetShuffle { enabled } => {
                        forward_to_bridge(&state, ServerMessage::CmdSetShuffle { enabled }).await
                    }
                    HostCommand::SetRepeatMode { mode } => {
                        forward_to_bridge(&state, ServerMessage::CmdSetRepeatMode { mode }).await
                    }
                    HostCommand::PlayNow { queue_item_id } => {
                        state.play_now(&queue_item_id).await;
                    }
                    HostCommand::ReorderQueue {
                        ordered_queue_item_ids,
                    } => {
                        state.reorder_queue(&ordered_queue_item_ids).await;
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
    client_ip: IpAddr,
    auth_permit: SemaphorePermit<'static>,
    ip_guard: PreauthIpGuard,
) {
    let conn_id = state.next_id();
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, mut closed_rx, writer) = spawn_writer(ws_tx);

    // Phase 1: Require auth frame within deadline (ignore a few early telemetry frames).
    let mut auth_permit = Some(auth_permit);
    let mut ip_guard = Some(ip_guard);
    let deadline = Instant::now() + BRIDGE_AUTH_TIMEOUT;
    let mut preauth_frames: usize = 0;
    let mut authenticated = false;

    loop {
        let msg = tokio::select! {
            _ = closed_rx.changed() => break,
            result = tokio::time::timeout_at(deadline, ws_rx.next()) => match result {
                Ok(Some(Ok(msg))) => msg,
                Ok(Some(Err(e))) => {
                    debug!(conn_id, ip = %client_ip, error = %e, "bridge pre-auth ws receive error");
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    warn!(conn_id, ip = %client_ip, "bridge auth timed out");
                    let _ = tx.send(WsOut::Close("Bridge auth timed out.".to_string()));
                    break;
                }
            }
        };

        if !matches!(
            &msg,
            Message::Close(_) | Message::Ping(_) | Message::Pong(_)
        ) {
            preauth_frames += 1;
            if preauth_frames > MAX_PREAUTH_MESSAGES {
                let _ = tx.send(WsOut::Close("Bridge auth required.".to_string()));
                break;
            }
        }

        match msg {
            Message::Text(text) => match serde_json::from_str::<BridgeEvent>(text.as_str()) {
                Ok(BridgeEvent::Auth { token }) => {
                    if tokens_match(token.trim(), &state.config.bridge_token) {
                        state.register_bridge(conn_id, tx.clone()).await;
                        authenticated = true;
                        drop(auth_permit.take());
                        drop(ip_guard.take());
                        break;
                    }
                    warn!(conn_id, ip = %client_ip, "bridge presented invalid token");
                    let _ = tx.send(WsOut::Close("Invalid bridge token.".to_string()));
                    break;
                }
                Ok(BridgeEvent::Ping) => {
                    let _ = tx.send(WsOut::Text(ServerMessage::Pong.to_json()));
                }
                Ok(_) => {
                    debug!(conn_id, "ignoring pre-auth bridge message");
                }
                Err(e) => {
                    warn!(conn_id, ip = %client_ip, error = %e, "invalid pre-auth bridge JSON");
                }
            },
            Message::Binary(_) => {
                let _ = tx.send(WsOut::Close(
                    "Binary frames are not supported before bridge authentication.".to_string(),
                ));
                break;
            }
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
        let msg = tokio::select! {
            _ = closed_rx.changed() => break,
            result = tokio::time::timeout(IDLE_TIMEOUT, ws_rx.next()) => match result {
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
                Ok(BridgeEvent::NowPlaying { now_playing }) => {
                    state.update_now_playing(now_playing).await;
                }
                Ok(BridgeEvent::PlayerState { player_state }) => {
                    state.update_player_state(player_state).await;
                }
                Ok(BridgeEvent::PlaybackState {
                    is_playing,
                    progress_ms,
                    updated_at_ms,
                    is_seek,
                }) => {
                    state
                        .update_playback_state(is_playing, progress_ms, updated_at_ms, is_seek)
                        .await;
                }
                Ok(BridgeEvent::Ack {
                    action,
                    queue_item_id,
                    request_id,
                    ok,
                    error,
                }) => {
                    state
                        .handle_bridge_ack(
                            &action,
                            queue_item_id.as_deref(),
                            request_id.as_deref(),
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

async fn handle_guest(
    socket: WebSocket,
    state: Arc<AppState>,
    room_code: String,
    client_ip: IpAddr,
) {
    let conn_id = state.next_id();
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, mut closed_rx, writer) = spawn_writer(ws_tx);

    if let Err(reason) = state
        .register_guest_with_ip(conn_id, &room_code, Some(client_ip), tx.clone())
        .await
    {
        let close_msg = match reason {
            GuestRejectReason::InvalidRoom => "Invalid or expired room code.",
            GuestRejectReason::ServerFull => "Server guest limit reached. Try again later.",
            GuestRejectReason::TooManyFromIp => "Too many connections from your network.",
            GuestRejectReason::Banned => "You are banned from this room.",
        };
        let _ = tx.send(WsOut::Close(close_msg.to_string()));
        finish_writer(tx, writer).await;
        return;
    }

    let mut msg_times: VecDeque<Instant> = VecDeque::new();
    let mut last_sync_at: Option<Instant> = None;

    loop {
        let msg = tokio::select! {
            _ = closed_rx.changed() => break,
            result = tokio::time::timeout(IDLE_TIMEOUT, ws_rx.next()) => match result {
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
            }
        };

        match msg {
            Message::Text(text) => {
                let now = Instant::now();
                while msg_times
                    .front()
                    .is_some_and(|ts| now.saturating_duration_since(*ts) >= GUEST_MSG_RL_WINDOW)
                {
                    msg_times.pop_front();
                }
                if msg_times.len() >= GUEST_MSG_RL_MAX {
                    warn!(conn_id, ip = %client_ip, "guest ws rate limit exceeded");
                    let _ = tx.send(WsOut::Close("Rate limit exceeded.".to_string()));
                    break;
                }
                msg_times.push_back(now);

                match serde_json::from_str::<GuestMessage>(text.as_str()) {
                    Ok(GuestMessage::Join { name, client_id }) => {
                        state.update_guest_meta(conn_id, name, client_id).await;
                    }
                    Ok(GuestMessage::Ping) => {
                        let _ = tx.send(WsOut::Text(ServerMessage::Pong.to_json()));
                    }
                    Ok(GuestMessage::RequestSync) => {
                        if last_sync_at.is_some_and(|ts| {
                            now.saturating_duration_since(ts) < GUEST_SYNC_COOLDOWN
                        }) {
                            continue;
                        }
                        last_sync_at = Some(now);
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
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    state.unregister_guest(conn_id).await;
    finish_writer(tx, writer).await;
}

async fn handle_admin(
    socket: WebSocket,
    state: Arc<AppState>,
    _username: String,
    session_hash: [u8; 32],
) {
    let conn_id = state.next_id();
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, mut closed_rx, writer) = spawn_writer(ws_tx);
    state
        .register_admin(conn_id, session_hash, tx.clone())
        .await;

    let mut msg_times: VecDeque<Instant> = VecDeque::new();
    let mut session_check = tokio::time::interval(Duration::from_secs(10));
    session_check.tick().await;

    loop {
        let msg = tokio::select! {
            _ = closed_rx.changed() => break,
            _ = session_check.tick() => {
                if !state.admin_auth.is_session_active(&session_hash) {
                    let _ = tx.send(WsOut::Close("Session expired. Sign in again.".to_string()));
                    break;
                }
                continue;
            }
            result = tokio::time::timeout(IDLE_TIMEOUT, ws_rx.next()) => match result {
                Ok(Some(Ok(msg))) => msg,
                Ok(Some(Err(err))) => {
                    debug!(conn_id, error = %err, "admin ws receive error");
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    debug!(conn_id, "admin ws idle timeout");
                    break;
                }
            }
        };

        if !state.admin_auth.is_session_active(&session_hash) {
            let _ = tx.send(WsOut::Close("Session expired. Sign in again.".to_string()));
            break;
        }

        match msg {
            Message::Text(text) => {
                let now = Instant::now();
                while msg_times
                    .front()
                    .is_some_and(|ts| now.saturating_duration_since(*ts) >= ADMIN_MSG_RL_WINDOW)
                {
                    msg_times.pop_front();
                }
                if msg_times.len() >= ADMIN_MSG_RL_MAX {
                    let _ = tx.send(WsOut::Close("Admin rate limit exceeded.".to_string()));
                    break;
                }
                msg_times.push_back(now);

                let cmd: AdminCommand = match serde_json::from_str(text.as_str()) {
                    Ok(cmd) => cmd,
                    Err(err) => {
                        warn!(conn_id, error = %err, "invalid admin command JSON");
                        let _ = tx.send(WsOut::Text(
                            ServerMessage::Error {
                                message: "Invalid admin command payload.".to_string(),
                            }
                            .to_json(),
                        ));
                        continue;
                    }
                };

                match cmd {
                    AdminCommand::Ping => {
                        let _ = tx.send(WsOut::Text(ServerMessage::Pong.to_json()));
                    }
                    AdminCommand::RequestSync => {
                        state.send_admin_sync(conn_id).await;
                        let _ = state.send_to_bridge(&ServerMessage::CmdRequestSync).await;
                    }
                    AdminCommand::Previous => {
                        forward_to_bridge(&state, ServerMessage::CmdPrevious).await;
                    }
                    AdminCommand::Skip => {
                        forward_to_bridge(&state, ServerMessage::CmdSkip).await;
                    }
                    AdminCommand::Pause => {
                        forward_to_bridge(&state, ServerMessage::CmdPause).await;
                    }
                    AdminCommand::Play => {
                        forward_to_bridge(&state, ServerMessage::CmdPlay).await;
                    }
                    AdminCommand::SetShuffle { enabled } => {
                        forward_to_bridge(&state, ServerMessage::CmdSetShuffle { enabled }).await;
                    }
                    AdminCommand::SetRepeat { mode } => {
                        forward_to_bridge(&state, ServerMessage::CmdSetRepeat { mode }).await;
                    }
                    AdminCommand::SetMuted { muted } => {
                        forward_to_bridge(&state, ServerMessage::CmdSetMuted { muted }).await;
                    }
                    AdminCommand::Seek { position_ms } => {
                        forward_to_bridge(&state, ServerMessage::CmdSeek { position_ms }).await;
                    }
                    AdminCommand::SetVolume { volume } => {
                        forward_to_bridge(&state, ServerMessage::CmdSetVolume { volume }).await;
                    }
                    AdminCommand::StartRoom => state.start_room().await,
                    AdminCommand::EndRoom => state.end_room().await,
                    AdminCommand::SetLocked { locked } => state.set_locked(locked).await,
                    AdminCommand::RegenerateCode => state.regenerate_code().await,
                    AdminCommand::UpdateLimits {
                        max_queue_len,
                        add_cooldown_secs,
                    } => state.update_limits(max_queue_len, add_cooldown_secs).await,
                    AdminCommand::ClearQueue => state.clear_queue().await,
                    AdminCommand::RemoveTrack { queue_item_id } => {
                        state.remove_track(&queue_item_id).await;
                    }
                    AdminCommand::ReorderQueue { queue_item_ids } => {
                        state.reorder_queue(&queue_item_ids).await;
                    }
                    AdminCommand::PlayTrack { track_id } => {
                        state.play_track(&track_id).await;
                    }
                    AdminCommand::KickGuest { conn_id } => state.kick_guest(conn_id).await,
                    AdminCommand::BanGuest { conn_id } => state.ban_guest(conn_id).await,
                    AdminCommand::UnbanIp { ip } => state.unban_ip(&ip).await,
                    AdminCommand::UnbanClient { client_id } => {
                        state.unban_client(&client_id).await;
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    state.unregister_admin(conn_id).await;
    finish_writer(tx, writer).await;
}
