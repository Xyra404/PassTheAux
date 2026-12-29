use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, RwLock};
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::Config;
use crate::protocol::{NowPlaying, RoomState, ServerMessage, Track};
use crate::tidal::TidalClient;

// Excludes visually ambiguous characters (0, O, 1, I, L)
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_LEN: usize = 6;

#[derive(Debug, Clone)]
pub enum WsOut {
    Text(String),
    Close(String),
}

pub type Tx = mpsc::UnboundedSender<WsOut>;

pub struct GuestEntry {
    pub tx: Tx,
    pub name: Option<String>,
    pub client_id: Option<String>,
}

#[derive(Default)]
pub struct RoomStore {
    pub room_code: Option<String>,
    pub join_url: Option<String>,
    pub locked: bool,
    pub now_playing: Option<NowPlaying>,
    pub queue: Vec<Track>,
    pub pending_removals: HashMap<String, (usize, Track)>,
    pub hosts: HashMap<u64, Tx>,
    pub bridge: Option<(u64, Tx)>,
    pub guests: HashMap<u64, GuestEntry>,
    pub last_add_by_client: HashMap<String, Instant>,
}

#[derive(Debug)]
pub enum EnqueueError {
    InvalidRoom,
    Locked,
    BridgeOffline,
    QueueFull(usize),
    Duplicate,
    RateLimited(u64),
}

pub struct AppState {
    pub config: Config,
    pub tidal: TidalClient,
    pub store: RwLock<RoomStore>,
    next_conn_id: AtomicU64,
}

impl AppState {
    pub fn new(config: Config, tidal: TidalClient) -> Self {
        Self {
            config,
            tidal,
            store: RwLock::new(RoomStore::default()),
            next_conn_id: AtomicU64::new(1),
        }
    }

    pub fn next_id(&self) -> u64 {
        self.next_conn_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn build_room_state(store: &RoomStore) -> RoomState {
        RoomState {
            room_code: store.room_code.clone(),
            join_url: store.join_url.clone(),
            locked: store.locked,
            bridge_connected: store.bridge.is_some(),
            guest_count: store.guests.len() as u32,
            now_playing: store.now_playing.clone(),
            queue: store.queue.clone(),
        }
    }

    pub fn make_join_url(&self, code: &str) -> String {
        format!("{}/join?room={code}", self.config.public_base_url)
    }

    fn generate_code() -> String {
        (0..CODE_LEN)
            .map(|_| {
                let idx = rand::random_range(0..CODE_ALPHABET.len());
                CODE_ALPHABET[idx] as char
            })
            .collect()
    }

    fn broadcast_locked(store: &mut RoomStore) {
        let payload = ServerMessage::StateSync {
            state: Self::build_room_state(store),
        }
        .to_json();

        store
            .hosts
            .retain(|_, tx| tx.send(WsOut::Text(payload.clone())).is_ok());
        store
            .guests
            .retain(|_, entry| entry.tx.send(WsOut::Text(payload.clone())).is_ok());
    }

    fn restore_pending_removals_locked(store: &mut RoomStore) {
        let mut pending: Vec<(usize, Track)> = store
            .pending_removals
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        // Sort ascending by original index so sequential inserts preserve order
        pending.sort_by_key(|(pos, _)| *pos);
        for (orig_pos, track) in pending {
            let idx = orig_pos.min(store.queue.len());
            store.queue.insert(idx, track);
        }
    }

    fn kick_all_guests_locked(store: &mut RoomStore, reason: &str) {
        for (_, entry) in store.guests.drain() {
            let _ = entry.tx.send(WsOut::Close(reason.to_string()));
        }
    }

    pub async fn snapshot(&self) -> RoomState {
        let store = self.store.read().await;
        Self::build_room_state(&store)
    }

    pub async fn room_state_if_matches(&self, code: &str) -> Option<RoomState> {
        let normalized = code.trim().to_uppercase();
        if normalized.is_empty() {
            return None;
        }
        let store = self.store.read().await;
        if store.room_code.as_deref() == Some(normalized.as_str()) {
            Some(Self::build_room_state(&store))
        } else {
            None
        }
    }

    pub async fn room_matches(&self, code: &str) -> bool {
        let normalized = code.trim().to_uppercase();
        if normalized.is_empty() {
            return false;
        }
        let store = self.store.read().await;
        store.room_code.as_deref() == Some(normalized.as_str())
    }

    pub async fn health_flags(&self) -> (bool, bool) {
        let store = self.store.read().await;
        (store.bridge.is_some(), store.room_code.is_some())
    }

    pub async fn register_host(&self, conn_id: u64, tx: Tx) {
        let mut store = self.store.write().await;
        let payload = ServerMessage::StateSync {
            state: Self::build_room_state(&store),
        }
        .to_json();
        let _ = tx.send(WsOut::Text(payload));
        store.hosts.insert(conn_id, tx);
        info!(conn_id, host_count = store.hosts.len(), "host connected");
    }

    pub async fn unregister_host(&self, conn_id: u64) {
        let mut store = self.store.write().await;
        store.hosts.remove(&conn_id);
        info!(conn_id, host_count = store.hosts.len(), "host disconnected");
    }

    pub async fn register_bridge(&self, conn_id: u64, tx: Tx) {
        let mut store = self.store.write().await;
        if let Some((old_id, old_tx)) = store.bridge.replace((conn_id, tx.clone())) {
            info!(old_id, new_id = conn_id, "replacing previous bridge connection");
            let _ = old_tx.send(WsOut::Close(
                "Replaced by a newer bridge connection.".to_string(),
            ));
        }
        let _ = tx.send(WsOut::Text(ServerMessage::AuthOk.to_json()));
        info!(conn_id, "bridge authenticated");
        Self::broadcast_locked(&mut store);
    }

    pub async fn unregister_bridge(&self, conn_id: u64) {
        let mut store = self.store.write().await;
        let is_active = store.bridge.as_ref().is_some_and(|(id, _)| *id == conn_id);
        if is_active {
            store.bridge = None;
            Self::restore_pending_removals_locked(&mut store);
            info!(conn_id, "bridge disconnected");
            Self::broadcast_locked(&mut store);
        }
    }

    pub async fn register_guest(&self, conn_id: u64, room_code: &str, tx: Tx) -> bool {
        let normalized = room_code.trim().to_uppercase();
        let mut store = self.store.write().await;
        if store.room_code.as_deref() != Some(normalized.as_str()) {
            return false;
        }
        store.guests.insert(
            conn_id,
            GuestEntry {
                tx,
                name: None,
                client_id: None,
            },
        );
        info!(conn_id, guest_count = store.guests.len(), "guest connected");
        Self::broadcast_locked(&mut store);
        true
    }

    pub async fn update_guest_meta(
        &self,
        conn_id: u64,
        name: Option<String>,
        client_id: Option<String>,
    ) {
        let mut store = self.store.write().await;
        if let Some(entry) = store.guests.get_mut(&conn_id) {
            entry.name = name.map(|s| s.trim().chars().take(32).collect());
            entry.client_id = client_id.map(|s| s.trim().chars().take(64).collect());
        }
    }

    pub async fn unregister_guest(&self, conn_id: u64) {
        let mut store = self.store.write().await;
        if store.guests.remove(&conn_id).is_some() {
            info!(conn_id, guest_count = store.guests.len(), "guest disconnected");
            Self::broadcast_locked(&mut store);
        }
    }

    pub async fn send_to_hosts(&self, msg: &ServerMessage) {
        let payload = msg.to_json();
        let mut store = self.store.write().await;
        store
            .hosts
            .retain(|_, tx| tx.send(WsOut::Text(payload.clone())).is_ok());
    }

    pub async fn send_to_bridge(&self, msg: &ServerMessage) -> bool {
        let payload = msg.to_json();
        let mut store = self.store.write().await;
        let sent = store
            .bridge
            .as_ref()
            .is_some_and(|(_, tx)| tx.send(WsOut::Text(payload)).is_ok());
        if !sent && store.bridge.is_some() {
            store.bridge = None;
            Self::restore_pending_removals_locked(&mut store);
            Self::broadcast_locked(&mut store);
        }
        sent
    }

    pub async fn start_room(&self) {
        let mut store = self.store.write().await;
        if store.room_code.is_none() {
            let code = Self::generate_code();
            let join_url = self.make_join_url(&code);
            store.room_code = Some(code.clone());
            store.join_url = Some(join_url);
            store.locked = false;
            info!(room_code = %code, "room started");
        }
        Self::broadcast_locked(&mut store);
    }

    pub async fn end_room(&self) {
        let mut store = self.store.write().await;
        store.room_code = None;
        store.join_url = None;
        store.locked = false;
        store.queue.clear();
        store.pending_removals.clear();
        store.last_add_by_client.clear();
        Self::kick_all_guests_locked(&mut store, "The host ended the room.");
        info!("room ended");
        Self::broadcast_locked(&mut store);
    }

    pub async fn regenerate_code(&self) {
        let mut store = self.store.write().await;
        if store.room_code.is_none() {
            return;
        }
        let code = Self::generate_code();
        let join_url = self.make_join_url(&code);
        store.room_code = Some(code.clone());
        store.join_url = Some(join_url);
        Self::kick_all_guests_locked(
            &mut store,
            "The room code changed. Scan the new QR code to rejoin.",
        );
        info!(room_code = %code, "room code regenerated");
        Self::broadcast_locked(&mut store);
    }

    pub async fn set_locked(&self, locked: bool) {
        let mut store = self.store.write().await;
        store.locked = locked;
        Self::broadcast_locked(&mut store);
    }

    pub async fn remove_track(&self, queue_item_id: &str) {
        let mut store = self.store.write().await;
        let Some(pos) = store
            .queue
            .iter()
            .position(|t| t.queue_item_id.as_deref() == Some(queue_item_id))
        else {
            return;
        };

        let removed = store.queue.remove(pos);
        let cmd = ServerMessage::CmdQueueRemove {
            track_id: removed.track_id.clone(),
            queue_item_id: queue_item_id.to_string(),
        }
        .to_json();

        let bridge_alive = store
            .bridge
            .as_ref()
            .is_some_and(|(_, tx)| tx.send(WsOut::Text(cmd)).is_ok());

        if !bridge_alive {
            // Immediate rollback if the bridge is offline or the channel is closed
            let idx = pos.min(store.queue.len());
            store.queue.insert(idx, removed);
            if store.bridge.is_some() {
                store.bridge = None;
                Self::restore_pending_removals_locked(&mut store);
            }
            let err_payload = ServerMessage::Error {
                message: "Tidal bridge is offline; track was not removed from queue.".to_string(),
            }
            .to_json();
            store
                .hosts
                .retain(|_, tx| tx.send(WsOut::Text(err_payload.clone())).is_ok());
        } else {
            // Hold onto the removed item until the bridge confirms with an ack
            store
                .pending_removals
                .insert(queue_item_id.to_string(), (pos, removed));
        }

        Self::broadcast_locked(&mut store);
    }

    pub async fn clear_queue(&self) {
        let mut store = self.store.write().await;
        if store.queue.is_empty() && store.pending_removals.is_empty() {
            return;
        }

        let to_remove = std::mem::take(&mut store.queue);
        let mut failed: Vec<Track> = Vec::new();
        let mut bridge_dead = false;

        for (pos, track) in to_remove.into_iter().enumerate() {
            let Some(qid) = track.queue_item_id.clone() else {
                continue;
            };

            if bridge_dead {
                failed.push(track);
                continue;
            }

            let cmd = ServerMessage::CmdQueueRemove {
                track_id: track.track_id.clone(),
                queue_item_id: qid.clone(),
            }
            .to_json();

            let sent = store
                .bridge
                .as_ref()
                .is_some_and(|(_, tx)| tx.send(WsOut::Text(cmd)).is_ok());

            if sent {
                store.pending_removals.insert(qid, (pos, track));
            } else {
                bridge_dead = true;
                failed.push(track);
            }
        }

        if bridge_dead {
            store.queue = failed;
            if store.bridge.is_some() {
                store.bridge = None;
                Self::restore_pending_removals_locked(&mut store);
            }
        }

        Self::broadcast_locked(&mut store);
    }

    pub async fn update_now_playing(&self, np: Option<NowPlaying>) {
        let mut store = self.store.write().await;
        if let Some(ref current) = np {
            let changed_track = store
                .now_playing
                .as_ref()
                .map(|prev| prev.track.track_id != current.track.track_id)
                .unwrap_or(true);
            if changed_track {
                if let Some(pos) = store
                    .queue
                    .iter()
                    .position(|t| t.track_id == current.track.track_id)
                {
                    store.queue.remove(pos);
                }
            }
        }
        store.now_playing = np;
        Self::broadcast_locked(&mut store);
    }

    pub async fn update_playback_state(&self, is_playing: bool, progress_ms: u64, updated_at_ms: u64) {
        let mut store = self.store.write().await;
        if let Some(ref mut np) = store.now_playing {
            np.is_playing = is_playing;
            np.progress_ms = progress_ms;
            np.updated_at_ms = updated_at_ms;
            Self::broadcast_locked(&mut store);
        }
    }

    pub async fn handle_bridge_ack(
        &self,
        action: &str,
        queue_item_id: Option<&str>,
        ok: bool,
        error: Option<&str>,
    ) {
        let mut store = self.store.write().await;

        if action == "cmd_queue_remove" {
            if let Some(qid) = queue_item_id {
                if let Some((orig_pos, track)) = store.pending_removals.remove(qid) {
                    if ok {
                        info!(action, queue_item_id = qid, "bridge ack ok");
                        return;
                    }
                    let idx = orig_pos.min(store.queue.len());
                    store.queue.insert(idx, track);
                } else if ok {
                    info!(action, queue_item_id = qid, "bridge ack ok");
                    return;
                }
            } else if ok {
                info!(action, "bridge ack ok");
                return;
            }

            let err_msg = error.unwrap_or("Bridge action failed");
            warn!(action, queue_item_id, error = err_msg, "bridge ack failed; restored track");
            let err_payload = ServerMessage::Error {
                message: format!("Tidal bridge error ({action}): {err_msg}"),
            }
            .to_json();
            store
                .hosts
                .retain(|_, tx| tx.send(WsOut::Text(err_payload.clone())).is_ok());
            Self::broadcast_locked(&mut store);
            return;
        }

        if ok {
            info!(action, queue_item_id, "bridge ack ok");
            return;
        }
        let err_msg = error.unwrap_or("Bridge action failed");
        warn!(action, queue_item_id, error = err_msg, "bridge ack failed");

        if action == "queue_add" || action == "cmd_queue_add" {
            if let Some(qid) = queue_item_id {
                store.queue.retain(|t| t.queue_item_id.as_deref() != Some(qid));
            }
        }
        let err_payload = ServerMessage::Error {
            message: format!("Tidal bridge error ({action}): {err_msg}"),
        }
        .to_json();
        store
            .hosts
            .retain(|_, tx| tx.send(WsOut::Text(err_payload.clone())).is_ok());
        Self::broadcast_locked(&mut store);
    }

    pub async fn enqueue_track(
        &self,
        room_code: &str,
        mut track: Track,
        client_key: &str,
    ) -> Result<Track, EnqueueError> {
        let normalized = room_code.trim().to_uppercase();
        let mut store = self.store.write().await;

        if store.room_code.as_deref() != Some(normalized.as_str()) {
            return Err(EnqueueError::InvalidRoom);
        }
        if store.locked {
            return Err(EnqueueError::Locked);
        }
        if store.bridge.is_none() {
            return Err(EnqueueError::BridgeOffline);
        }
        if store.queue.len() >= self.config.max_queue_len {
            return Err(EnqueueError::QueueFull(self.config.max_queue_len));
        }
        if store.queue.iter().any(|t| t.track_id == track.track_id) {
            return Err(EnqueueError::Duplicate);
        }

        let cooldown = Duration::from_secs(self.config.add_cooldown_secs);
        let now = Instant::now();
        if cooldown > Duration::ZERO {
            if let Some(prev) = store.last_add_by_client.get(client_key) {
                let elapsed = now.saturating_duration_since(*prev);
                if elapsed < cooldown {
                    let wait = (cooldown - elapsed).as_secs().max(1);
                    return Err(EnqueueError::RateLimited(wait));
                }
            }
        }

        let queue_item_id = Uuid::new_v4().to_string();
        track.queue_item_id = Some(queue_item_id.clone());

        let cmd = ServerMessage::CmdQueueAdd {
            track_id: track.track_id.clone(),
            queue_item_id: queue_item_id.clone(),
        }
        .to_json();

        let bridge_ok = store
            .bridge
            .as_ref()
            .is_some_and(|(_, tx)| tx.send(WsOut::Text(cmd)).is_ok());

        if !bridge_ok {
            store.bridge = None;
            Self::restore_pending_removals_locked(&mut store);
            Self::broadcast_locked(&mut store);
            return Err(EnqueueError::BridgeOffline);
        }

        store.last_add_by_client.insert(client_key.to_string(), now);
        if store.last_add_by_client.len() > 256 {
            let cutoff = Duration::from_secs(300);
            store
                .last_add_by_client
                .retain(|_, ts| now.saturating_duration_since(*ts) < cutoff);
        }

        store.queue.push(track.clone());
        Self::broadcast_locked(&mut store);
        Ok(track)
    }
}