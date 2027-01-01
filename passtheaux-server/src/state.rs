use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::{mpsc, RwLock};
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::Config;
use crate::protocol::{NowPlaying, RoomState, ServerMessage, Track};
use crate::tidal::TidalClient;

// Excludes visually ambiguous characters (0, O, 1, I, L)
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_LEN: usize = 6;

const MAX_GUESTS_PER_IP: usize = 16;
const MAX_CLIENT_RATE_KEYS: usize = 2048;
const MAX_IP_RATE_KEYS: usize = 2048;
const IP_ADD_BURST_LIMIT: usize = 5;
const IP_ADD_BURST_WINDOW: Duration = Duration::from_secs(15);
const SEARCH_CACHE_MAX_ENTRIES: usize = 128;
const SEARCH_CACHE_TTL: Duration = Duration::from_secs(60);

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
    pub ip_key: Option<IpAddr>,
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
    pub add_times_by_ip: HashMap<IpAddr, VecDeque<Instant>>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestRejectReason {
    InvalidRoom,
    ServerFull,
    TooManyFromIp,
}

pub struct IpRateLimiter {
    buckets: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    max_keys: usize,
}

impl IpRateLimiter {
    pub fn new(max_keys: usize) -> Self {
        Self {
            buckets: Mutex::new(HashMap::new()),
            max_keys,
        }
    }

    pub fn check(&self, ip: IpAddr, max_hits: usize, window: Duration) -> Result<(), u64> {
        if max_hits == 0 {
            return Err(window.as_secs().max(1));
        }

        let key = ip_rate_key(ip);
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());

        if !buckets.contains_key(&key) && buckets.len() >= self.max_keys {
            buckets.retain(|_, hits| {
                while hits
                    .front()
                    .is_some_and(|ts| now.saturating_duration_since(*ts) >= window)
                {
                    hits.pop_front();
                }
                !hits.is_empty()
            });

            if buckets.len() >= self.max_keys {
                if let Some(oldest_key) = buckets
                    .iter()
                    .min_by_key(|(_, hits)| hits.back().copied())
                    .map(|(k, _)| *k)
                {
                    buckets.remove(&oldest_key);
                }
            }
        }

        let hits = buckets.entry(key).or_default();
        while hits
            .front()
            .is_some_and(|ts| now.saturating_duration_since(*ts) >= window)
        {
            hits.pop_front();
        }

        if hits.len() >= max_hits {
            let oldest = hits.front().copied().unwrap_or(now);
            let wait = window
                .saturating_sub(now.saturating_duration_since(oldest))
                .as_secs()
                .max(1);
            return Err(wait);
        }

        hits.push_back(now);
        Ok(())
    }
}

struct CacheEntry {
    value: Value,
    inserted_at: Instant,
}

pub struct SearchCache {
    entries: Mutex<HashMap<String, CacheEntry>>,
    max_entries: usize,
    ttl: Duration,
}

impl SearchCache {
    pub fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            max_entries,
            ttl,
        }
    }

    pub fn get(&self, query: &str) -> Option<Value> {
        let key = query.trim().to_lowercase();
        if key.is_empty() {
            return None;
        }
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = entries.get(&key) {
            if now.saturating_duration_since(entry.inserted_at) < self.ttl {
                return Some(entry.value.clone());
            }
            entries.remove(&key);
        }
        None
    }

    pub fn set(&self, query: &str, value: Value) {
        let key = query.trim().to_lowercase();
        if key.is_empty() || key.chars().count() > 200 {
            return;
        }
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if !entries.contains_key(&key) && entries.len() >= self.max_entries {
            entries.retain(|_, entry| now.saturating_duration_since(entry.inserted_at) < self.ttl);
            if entries.len() >= self.max_entries {
                if let Some(oldest_key) = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.inserted_at)
                    .map(|(k, _)| k.clone())
                {
                    entries.remove(&oldest_key);
                }
            }
        }
        entries.insert(
            key,
            CacheEntry {
                value,
                inserted_at: now,
            },
        );
    }
}

pub fn ip_rate_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                IpAddr::V4(v4)
            } else if v6.is_loopback() || v6.is_unspecified() {
                IpAddr::V6(v6)
            } else {
                // Group SLAAC/privacy IPv6 addresses by /64 prefix
                let bits = u128::from(v6) & 0xFFFF_FFFF_FFFF_FFFF_0000_0000_0000_0000;
                IpAddr::V6(Ipv6Addr::from(bits))
            }
        }
    }
}

fn sanitize_text(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn prune_ip_add_times(map: &mut HashMap<IpAddr, VecDeque<Instant>>, now: Instant) {
    map.retain(|_, hits| {
        while hits
            .front()
            .is_some_and(|ts| now.saturating_duration_since(*ts) >= IP_ADD_BURST_WINDOW)
        {
            hits.pop_front();
        }
        !hits.is_empty()
    });
}

pub struct AppState {
    pub config: Config,
    pub tidal: TidalClient,
    pub store: RwLock<RoomStore>,
    pub room_rl: IpRateLimiter,
    pub search_rl: IpRateLimiter,
    pub queue_add_rl: IpRateLimiter,
    pub ws_upgrade_rl: IpRateLimiter,
    pub search_cache: SearchCache,
    next_conn_id: AtomicU64,
}

impl AppState {
    pub fn new(config: Config, tidal: TidalClient) -> Self {
        Self {
            config,
            tidal,
            store: RwLock::new(RoomStore::default()),
            room_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            search_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            queue_add_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            ws_upgrade_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            search_cache: SearchCache::new(SEARCH_CACHE_MAX_ENTRIES, SEARCH_CACHE_TTL),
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

    pub async fn register_guest_with_ip(
        &self,
        conn_id: u64,
        room_code: &str,
        ip: Option<IpAddr>,
        tx: Tx,
    ) -> Result<(), GuestRejectReason> {
        let normalized = room_code.trim().to_uppercase();
        let ip_key = ip.map(ip_rate_key);
        let mut store = self.store.write().await;

        if normalized.is_empty() || store.room_code.as_deref() != Some(normalized.as_str()) {
            return Err(GuestRejectReason::InvalidRoom);
        }
        if store.guests.len() >= self.config.max_guests {
            warn!(
                max_guests = self.config.max_guests,
                "rejecting guest: server capacity reached"
            );
            return Err(GuestRejectReason::ServerFull);
        }
        if let Some(key) = ip_key {
            let from_ip = store
                .guests
                .values()
                .filter(|entry| entry.ip_key == Some(key))
                .count();
            if from_ip >= MAX_GUESTS_PER_IP {
                warn!(
                    ip = %key,
                    max_per_ip = MAX_GUESTS_PER_IP,
                    "rejecting guest: per-IP connection limit reached"
                );
                return Err(GuestRejectReason::TooManyFromIp);
            }
        }

        store.guests.insert(
            conn_id,
            GuestEntry {
                tx,
                name: None,
                client_id: None,
                ip_key,
            },
        );
        info!(conn_id, guest_count = store.guests.len(), "guest connected");
        Self::broadcast_locked(&mut store);
        Ok(())
    }

    pub async fn update_guest_meta(
        &self,
        conn_id: u64,
        name: Option<String>,
        client_id: Option<String>,
    ) {
        let mut store = self.store.write().await;
        if let Some(entry) = store.guests.get_mut(&conn_id) {
            entry.name = name
                .map(|s| sanitize_text(&s, 32))
                .filter(|s| !s.is_empty());
            entry.client_id = client_id
                .map(|s| sanitize_text(&s, 64))
                .filter(|s| !s.is_empty());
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

    pub async fn update_now_playing(&self, mut np: Option<NowPlaying>) {
        let mut store = self.store.write().await;
        let previous_seek_revision = np.as_ref().and_then(|current| {
            store
                .now_playing
                .as_ref()
                .filter(|previous| previous.track.track_id == current.track.track_id)
                .map(|previous| previous.seek_revision)
        });
        if let (Some(current), Some(seek_revision)) = (np.as_mut(), previous_seek_revision) {
            current.seek_revision = seek_revision;
        }
        if let Some(ref current) = np {
            let changed_track = store
                .now_playing
                .as_ref()
                .map(|prev| prev.track.track_id != current.track.track_id)
                .unwrap_or(true);
            if changed_track {
                store
                    .pending_removals
                    .retain(|_, (_, t)| t.track_id != current.track.track_id);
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

    pub async fn update_playback_state(
        &self,
        is_playing: bool,
        progress_ms: u64,
        updated_at_ms: u64,
        is_seek: bool,
    ) {
        let mut store = self.store.write().await;
        if let Some(ref mut np) = store.now_playing {
            np.is_playing = is_playing;
            np.progress_ms = progress_ms;
            np.updated_at_ms = updated_at_ms;
            if is_seek {
                np.seek_revision = np.seek_revision.saturating_add(1);
            }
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
        let safe_action = sanitize_text(action, 64);

        if action == "cmd_queue_remove" {
            if let Some(qid) = queue_item_id {
                if let Some((orig_pos, track)) = store.pending_removals.remove(qid) {
                    if ok {
                        info!(action = %safe_action, queue_item_id = qid, "bridge ack ok");
                        return;
                    }
                    let idx = orig_pos.min(store.queue.len());
                    store.queue.insert(idx, track);
                } else if ok {
                    info!(action = %safe_action, queue_item_id = qid, "bridge ack ok");
                    return;
                }
            } else if ok {
                info!(action = %safe_action, "bridge ack ok");
                return;
            }

            let err_msg = sanitize_text(error.unwrap_or("Bridge action failed"), 256);
            warn!(
                action = %safe_action,
                queue_item_id,
                error = %err_msg,
                "bridge ack failed; restored track"
            );
            let err_payload = ServerMessage::Error {
                message: format!("Tidal bridge error ({safe_action}): {err_msg}"),
            }
            .to_json();
            store
                .hosts
                .retain(|_, tx| tx.send(WsOut::Text(err_payload.clone())).is_ok());
            Self::broadcast_locked(&mut store);
            return;
        }

        if ok {
            info!(action = %safe_action, queue_item_id, "bridge ack ok");
            return;
        }
        let err_msg = sanitize_text(error.unwrap_or("Bridge action failed"), 256);
        warn!(
            action = %safe_action,
            queue_item_id,
            error = %err_msg,
            "bridge ack failed"
        );

        if action == "queue_add" || action == "cmd_queue_add" {
            if let Some(qid) = queue_item_id {
                store.queue.retain(|t| t.queue_item_id.as_deref() != Some(qid));
            }
        }
        let err_payload = ServerMessage::Error {
            message: format!("Tidal bridge error ({safe_action}): {err_msg}"),
        }
        .to_json();
        store
            .hosts
            .retain(|_, tx| tx.send(WsOut::Text(err_payload.clone())).is_ok());
        Self::broadcast_locked(&mut store);
    }

    pub async fn enqueue_track_with_ip(
        &self,
        room_code: &str,
        track: Track,
        client_key: &str,
        client_ip: IpAddr,
    ) -> Result<Track, EnqueueError> {
        self.enqueue_track_inner(room_code, track, client_key, Some(client_ip))
            .await
    }

    async fn enqueue_track_inner(
        &self,
        room_code: &str,
        mut track: Track,
        client_key: &str,
        client_ip: Option<IpAddr>,
    ) -> Result<Track, EnqueueError> {
        let normalized = room_code.trim().to_uppercase();
        let ip_key = client_ip.map(ip_rate_key);
        let clean_client_key = sanitize_text(client_key, 64);
        let effective_client_key = match ip_key {
            Some(ip) => format!("{ip}|{clean_client_key}"),
            None => clean_client_key,
        };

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

        let now = Instant::now();

        // Per-IP burst limit stops callers who spoof clientId on every request while letting
        // multiple friends on the same Wi-Fi NAT add songs concurrently.
        if let Some(ip) = ip_key {
            if let Some(hits) = store.add_times_by_ip.get_mut(&ip) {
                while hits
                    .front()
                    .is_some_and(|ts| now.saturating_duration_since(*ts) >= IP_ADD_BURST_WINDOW)
                {
                    hits.pop_front();
                }
                if hits.len() >= IP_ADD_BURST_LIMIT {
                    let oldest = hits.front().copied().unwrap_or(now);
                    let wait = IP_ADD_BURST_WINDOW
                        .saturating_sub(now.saturating_duration_since(oldest))
                        .as_secs()
                        .max(1);
                    return Err(EnqueueError::RateLimited(wait));
                }
            }
        }

        let cooldown = Duration::from_secs(self.config.add_cooldown_secs);
        if cooldown > Duration::ZERO {
            if let Some(prev) = store.last_add_by_client.get(&effective_client_key) {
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

        if let Some(ip) = ip_key {
            if !store.add_times_by_ip.contains_key(&ip) && store.add_times_by_ip.len() > 256 {
                prune_ip_add_times(&mut store.add_times_by_ip, now);
                if store.add_times_by_ip.len() >= MAX_IP_RATE_KEYS {
                    if let Some(oldest_key) = store
                        .add_times_by_ip
                        .iter()
                        .min_by_key(|(_, hits)| hits.back().copied())
                        .map(|(k, _)| *k)
                    {
                        store.add_times_by_ip.remove(&oldest_key);
                    }
                }
            }
            let hits = store.add_times_by_ip.entry(ip).or_default();
            while hits
                .front()
                .is_some_and(|ts| now.saturating_duration_since(*ts) >= IP_ADD_BURST_WINDOW)
            {
                hits.pop_front();
            }
            hits.push_back(now);
        }

        if cooldown > Duration::ZERO {
            if !store.last_add_by_client.contains_key(&effective_client_key)
                && store.last_add_by_client.len() > 256
            {
                let prune_after = cooldown.max(Duration::from_secs(60));
                store
                    .last_add_by_client
                    .retain(|_, ts| now.saturating_duration_since(*ts) < prune_after);
                if store.last_add_by_client.len() >= MAX_CLIENT_RATE_KEYS {
                    if let Some(oldest_key) = store
                        .last_add_by_client
                        .iter()
                        .min_by_key(|(_, ts)| **ts)
                        .map(|(k, _)| k.clone())
                    {
                        store.last_add_by_client.remove(&oldest_key);
                    }
                }
            }
            store.last_add_by_client.insert(effective_client_key, now);
        }

        store.queue.push(track.clone());
        Self::broadcast_locked(&mut store);
        Ok(track)
    }
}