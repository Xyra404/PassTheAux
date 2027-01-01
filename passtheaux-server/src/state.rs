use std::collections::{BTreeSet, HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tokio::sync::{mpsc, RwLock, Semaphore};
use tracing::{info, warn};
use uuid::Uuid;

use crate::admin_auth::AdminAuth;
use crate::config::Config;
use crate::protocol::{
    AdminSettings, AdminState, GuestInfo, NowPlaying, PlayerState, RoomState, ServerMessage, Track,
};
use crate::tidal::TidalClient;

// Excludes visually ambiguous characters (0, O, 1, I, L)
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_LEN: usize = 6;

const MAX_GUESTS_PER_IP: usize = 16;
const MAX_BANS: usize = 512;
const MAX_CLIENT_RATE_KEYS: usize = 2048;
const MAX_IP_RATE_KEYS: usize = 2048;
const IP_ADD_BURST_LIMIT: usize = 5;
const IP_ADD_BURST_WINDOW: Duration = Duration::from_secs(15);
const SEARCH_CACHE_MAX_ENTRIES: usize = 128;
const SEARCH_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_CLOCK_SKEW_MS: u64 = 10_000;

fn server_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn normalize_updated_at_ms(raw: u64) -> u64 {
    let now = server_now_ms();
    if raw == 0 || raw.abs_diff(now) > MAX_CLOCK_SKEW_MS {
        now
    } else {
        raw
    }
}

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

pub struct AdminEntry {
    pub tx: Tx,
    pub session_hash: [u8; 32],
}

#[derive(Default)]
pub struct RoomStore {
    pub room_code: Option<String>,
    pub join_url: Option<String>,
    pub locked: bool,
    pub now_playing: Option<NowPlaying>,
    pub player_state: Option<PlayerState>,
    pub queue: Vec<Track>,
    pub pending_removals: HashMap<String, (usize, Track)>,
    pub pending_play_now: HashMap<String, String>,
    pub pending_reorders: HashMap<String, Vec<String>>,
    pub hosts: HashMap<u64, Tx>,
    pub admins: HashMap<u64, AdminEntry>,
    pub bridge: Option<(u64, Tx)>,
    pub guests: HashMap<u64, GuestEntry>,
    pub max_queue_len: usize,
    pub add_cooldown_secs: u64,
    pub banned_ips: BTreeSet<IpAddr>,
    pub banned_clients: BTreeSet<String>,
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
    Banned,
    RateLimited(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestRejectReason {
    InvalidRoom,
    ServerFull,
    TooManyFromIp,
    Banned,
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
    pub admin_login_rl: IpRateLimiter,
    pub admin_login_global_rl: IpRateLimiter,
    pub admin_api_rl: IpRateLimiter,
    pub admin_login_slots: std::sync::Arc<Semaphore>,
    pub admin_auth: AdminAuth,
    pub search_cache: SearchCache,
    next_conn_id: AtomicU64,
}

impl AppState {
    pub fn new(config: Config, tidal: TidalClient) -> Self {
        let admin_auth = AdminAuth::new(
            config.admin_username.clone(),
            config.admin_password_hash.clone(),
            config.admin_session_ttl_secs,
        );
        let mut store = RoomStore::default();
        store.max_queue_len = config.max_queue_len;
        store.add_cooldown_secs = config.add_cooldown_secs;
        Self {
            config,
            tidal,
            store: RwLock::new(store),
            room_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            search_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            queue_add_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            ws_upgrade_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            admin_login_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            admin_login_global_rl: IpRateLimiter::new(1),
            admin_api_rl: IpRateLimiter::new(MAX_IP_RATE_KEYS),
            admin_login_slots: std::sync::Arc::new(Semaphore::new(2)),
            admin_auth,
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
            player_state: store.player_state.clone(),
        }
    }

    pub fn build_admin_state(store: &RoomStore) -> AdminState {
        let mut guests: Vec<_> = store
            .guests
            .iter()
            .map(|(conn_id, guest)| GuestInfo {
                conn_id: *conn_id,
                name: guest.name.clone(),
                ip: guest.ip_key.map(|ip| ip.to_string()),
                client_id: guest.client_id.clone(),
            })
            .collect();
        guests.sort_by_key(|guest| guest.conn_id);

        AdminState {
            room: Self::build_room_state(store),
            host_count: store.hosts.len(),
            settings: AdminSettings {
                max_queue_len: store.max_queue_len,
                add_cooldown_secs: store.add_cooldown_secs,
            },
            guests,
            banned_ips: store.banned_ips.iter().map(ToString::to_string).collect(),
            banned_clients: store.banned_clients.iter().cloned().collect(),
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

    fn broadcast_admins_locked(store: &mut RoomStore) {
        let payload = ServerMessage::AdminSync {
            state: Self::build_admin_state(store),
        }
        .to_json();
        store
            .admins
            .retain(|_, entry| entry.tx.send(WsOut::Text(payload.clone())).is_ok());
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
        Self::broadcast_admins_locked(store);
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

    fn apply_queue_order_locked(store: &mut RoomStore, order_ids: &[String]) {
        let mut remaining = std::mem::take(&mut store.queue);
        let mut reordered = Vec::with_capacity(remaining.len());
        for id in order_ids {
            if let Some(pos) = remaining
                .iter()
                .position(|track| track.queue_item_id.as_deref() == Some(id.as_str()))
            {
                reordered.push(remaining.remove(pos));
            }
        }
        reordered.extend(remaining);
        store.queue = reordered;
    }

    fn handle_bridge_lost_locked(store: &mut RoomStore) {
        store.bridge = None;
        store.player_state = None;
        Self::restore_pending_removals_locked(store);
        store.pending_play_now.clear();
        let pending_reorders = std::mem::take(&mut store.pending_reorders);
        for (_, previous_order) in pending_reorders {
            Self::apply_queue_order_locked(store, &previous_order);
        }
        Self::broadcast_locked(store);
    }

    fn send_error_to_hosts_locked(store: &mut RoomStore, message: String) {
        let payload = ServerMessage::Error { message }.to_json();
        store
            .hosts
            .retain(|_, tx| tx.send(WsOut::Text(payload.clone())).is_ok());
        store
            .admins
            .retain(|_, entry| entry.tx.send(WsOut::Text(payload.clone())).is_ok());
    }

    fn send_error_to_admins_locked(store: &mut RoomStore, message: &str) {
        let payload = ServerMessage::Error {
            message: message.to_string(),
        }
        .to_json();
        store
            .admins
            .retain(|_, entry| entry.tx.send(WsOut::Text(payload.clone())).is_ok());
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
        Self::broadcast_admins_locked(&mut store);
    }

    pub async fn unregister_host(&self, conn_id: u64) {
        let mut store = self.store.write().await;
        store.hosts.remove(&conn_id);
        info!(conn_id, host_count = store.hosts.len(), "host disconnected");
        Self::broadcast_admins_locked(&mut store);
    }

    pub async fn register_admin(&self, conn_id: u64, session_hash: [u8; 32], tx: Tx) {
        let mut store = self.store.write().await;
        store.admins.insert(
            conn_id,
            AdminEntry {
                tx: tx.clone(),
                session_hash,
            },
        );
        let payload = ServerMessage::AdminSync {
            state: Self::build_admin_state(&store),
        }
        .to_json();
        let _ = tx.send(WsOut::Text(payload));
    }

    pub async fn send_admin_sync(&self, conn_id: u64) {
        let store = self.store.read().await;
        if let Some(admin) = store.admins.get(&conn_id) {
            let payload = ServerMessage::AdminSync {
                state: Self::build_admin_state(&store),
            }
            .to_json();
            let _ = admin.tx.send(WsOut::Text(payload));
        }
    }

    pub async fn unregister_admin(&self, conn_id: u64) {
        self.store.write().await.admins.remove(&conn_id);
    }

    pub async fn kick_admin_session(&self, session_hash: [u8; 32], reason: &str) {
        let mut store = self.store.write().await;
        store.admins.retain(|_, entry| {
            if entry.session_hash == session_hash {
                let _ = entry.tx.send(WsOut::Close(reason.to_string()));
                false
            } else {
                true
            }
        });
    }

    pub async fn cleanup_expired_admin_sessions(&self) {
        for session_hash in self.admin_auth.drain_expired_sessions() {
            self.kick_admin_session(session_hash, "Session expired. Sign in again.")
                .await;
        }
    }

    pub async fn is_ip_banned(&self, ip: IpAddr) -> bool {
        self.store
            .read()
            .await
            .banned_ips
            .contains(&ip_rate_key(ip))
    }

    pub async fn register_bridge(&self, conn_id: u64, tx: Tx) {
        let mut store = self.store.write().await;
        if let Some((old_id, old_tx)) = store.bridge.take() {
            info!(
                old_id,
                new_id = conn_id,
                "replacing previous bridge connection"
            );
            let _ = old_tx.send(WsOut::Close(
                "Replaced by a newer bridge connection.".to_string(),
            ));
            Self::handle_bridge_lost_locked(&mut store);
        }
        store.bridge = Some((conn_id, tx.clone()));
        let _ = tx.send(WsOut::Text(ServerMessage::AuthOk.to_json()));
        info!(conn_id, "bridge authenticated");
        Self::broadcast_locked(&mut store);
    }

    pub async fn unregister_bridge(&self, conn_id: u64) {
        let mut store = self.store.write().await;
        let is_active = store.bridge.as_ref().is_some_and(|(id, _)| *id == conn_id);
        if is_active {
            Self::handle_bridge_lost_locked(&mut store);
            info!(conn_id, "bridge disconnected");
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
        if ip_key.is_some_and(|key| store.banned_ips.contains(&key)) {
            return Err(GuestRejectReason::Banned);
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
        let client_id = client_id
            .map(|s| sanitize_text(&s, 64))
            .filter(|s| !s.is_empty());
        if client_id
            .as_ref()
            .is_some_and(|id| store.banned_clients.contains(id))
        {
            if let Some(entry) = store.guests.remove(&conn_id) {
                let _ = entry.tx.send(WsOut::Close(
                    "You have been banned from this room.".to_string(),
                ));
                Self::broadcast_locked(&mut store);
            }
            return;
        }
        if let Some(entry) = store.guests.get_mut(&conn_id) {
            entry.name = name
                .map(|s| sanitize_text(&s, 32))
                .filter(|s| !s.is_empty());
            entry.client_id = client_id;
            Self::broadcast_admins_locked(&mut store);
        }
    }

    pub async fn unregister_guest(&self, conn_id: u64) {
        let mut store = self.store.write().await;
        if store.guests.remove(&conn_id).is_some() {
            info!(
                conn_id,
                guest_count = store.guests.len(),
                "guest disconnected"
            );
            Self::broadcast_locked(&mut store);
        }
    }

    pub async fn kick_guest(&self, conn_id: u64) {
        let mut store = self.store.write().await;
        if let Some(entry) = store.guests.remove(&conn_id) {
            let _ = entry
                .tx
                .send(WsOut::Close("You were removed by the host.".to_string()));
            Self::broadcast_locked(&mut store);
        } else {
            Self::send_error_to_admins_locked(&mut store, "Guest is no longer connected.");
        }
    }

    pub async fn ban_guest(&self, conn_id: u64) {
        let mut store = self.store.write().await;
        let Some(target) = store.guests.get(&conn_id) else {
            Self::send_error_to_admins_locked(&mut store, "Guest is no longer connected.");
            return;
        };
        let ip_key = target.ip_key;
        let client_id = target.client_id.clone();
        let needs_ip = ip_key.is_some_and(|ip| !store.banned_ips.contains(&ip));
        let needs_client = client_id
            .as_ref()
            .is_some_and(|id| !store.banned_clients.contains(id));
        if (needs_ip && store.banned_ips.len() >= MAX_BANS)
            || (needs_client && store.banned_clients.len() >= MAX_BANS)
        {
            Self::send_error_to_admins_locked(&mut store, "Ban list is full.");
            return;
        }

        if let Some(ip) = ip_key {
            store.banned_ips.insert(ip_rate_key(ip));
        }
        if let Some(client_id) = &client_id {
            store.banned_clients.insert(client_id.clone());
        }

        let matching_ids: Vec<_> = store
            .guests
            .iter()
            .filter_map(|(id, guest)| {
                let matches_ip = ip_key.is_some() && guest.ip_key == ip_key;
                let matches_client = client_id
                    .as_ref()
                    .is_some_and(|target_id| guest.client_id.as_ref() == Some(target_id));
                (matches_ip || matches_client || *id == conn_id).then_some(*id)
            })
            .collect();
        for id in matching_ids {
            if let Some(guest) = store.guests.remove(&id) {
                let _ = guest.tx.send(WsOut::Close(
                    "You have been banned from this room.".to_string(),
                ));
            }
        }
        if ip_key.is_none() && client_id.is_none() {
            Self::send_error_to_admins_locked(
                &mut store,
                "Guest was disconnected but has no IP or client ID to ban.",
            );
        }
        Self::broadcast_locked(&mut store);
    }

    pub async fn unban_ip(&self, raw_ip: &str) {
        let Ok(ip) = raw_ip.trim().parse::<IpAddr>() else {
            let mut store = self.store.write().await;
            Self::send_error_to_admins_locked(&mut store, "Invalid IP address.");
            return;
        };
        let mut store = self.store.write().await;
        store.banned_ips.remove(&ip_rate_key(ip));
        Self::broadcast_admins_locked(&mut store);
    }

    pub async fn unban_client(&self, client_id: &str) {
        let client_id = sanitize_text(client_id, 64);
        if client_id.is_empty() {
            let mut store = self.store.write().await;
            Self::send_error_to_admins_locked(&mut store, "Invalid client ID.");
            return;
        }
        let mut store = self.store.write().await;
        store.banned_clients.remove(&client_id);
        Self::broadcast_admins_locked(&mut store);
    }

    pub async fn update_limits(&self, max_queue_len: usize, add_cooldown_secs: u64) {
        if !(1..=500).contains(&max_queue_len) || add_cooldown_secs > 300 {
            self.send_to_admins(&ServerMessage::Error {
                message: "Queue limit must be 1..=500 and add cooldown must be 0..=300 seconds."
                    .to_string(),
            })
            .await;
            return;
        }
        let mut store = self.store.write().await;
        store.max_queue_len = max_queue_len;
        store.add_cooldown_secs = add_cooldown_secs;
        Self::broadcast_admins_locked(&mut store);
    }

    pub async fn send_to_admins(&self, msg: &ServerMessage) {
        let payload = msg.to_json();
        let mut store = self.store.write().await;
        store
            .admins
            .retain(|_, entry| entry.tx.send(WsOut::Text(payload.clone())).is_ok());
    }

    pub async fn send_to_hosts_and_admins(&self, msg: &ServerMessage) {
        let payload = msg.to_json();
        let mut store = self.store.write().await;
        store
            .hosts
            .retain(|_, tx| tx.send(WsOut::Text(payload.clone())).is_ok());
        store
            .admins
            .retain(|_, entry| entry.tx.send(WsOut::Text(payload.clone())).is_ok());
    }

    pub async fn send_to_bridge(&self, msg: &ServerMessage) -> bool {
        let payload = msg.to_json();
        let mut store = self.store.write().await;
        let sent = store
            .bridge
            .as_ref()
            .is_some_and(|(_, tx)| tx.send(WsOut::Text(payload)).is_ok());
        if !sent && store.bridge.is_some() {
            Self::handle_bridge_lost_locked(&mut store);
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
        store.pending_play_now.clear();
        store.pending_reorders.clear();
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
            let idx = pos.min(store.queue.len());
            store.queue.insert(idx, removed);
            Self::handle_bridge_lost_locked(&mut store);
            Self::send_error_to_hosts_locked(
                &mut store,
                "Tidal bridge is offline; track was not removed from queue.".to_string(),
            );
            return;
        }

        store
            .pending_removals
            .insert(queue_item_id.to_string(), (pos, removed));
        Self::broadcast_locked(&mut store);
    }

    pub async fn clear_queue(&self) {
        let mut store = self.store.write().await;
        if store.queue.is_empty() && store.pending_removals.is_empty() {
            return;
        }

        let to_remove = std::mem::take(&mut store.queue);
        let mut failed: Vec<(usize, Track)> = Vec::new();
        let mut bridge_dead = store.bridge.is_none();

        for (pos, track) in to_remove.into_iter().enumerate() {
            let Some(qid) = track.queue_item_id.clone() else {
                warn!(track_id = %track.track_id, "keeping queue item without queueItemId during clear");
                failed.push((pos, track));
                continue;
            };

            if bridge_dead {
                failed.push((pos, track));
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
                failed.push((pos, track));
            }
        }

        failed.sort_by_key(|(pos, _)| *pos);
        store.queue = failed.into_iter().map(|(_, track)| track).collect();
        if bridge_dead {
            Self::handle_bridge_lost_locked(&mut store);
        } else {
            Self::broadcast_locked(&mut store);
        }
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
        if let Some(current) = np.as_mut() {
            current.updated_at_ms = normalize_updated_at_ms(current.updated_at_ms);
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
                let pending_play_now = store
                    .pending_play_now
                    .values()
                    .any(|track_id| track_id == &current.track.track_id);
                if !pending_play_now {
                    if let Some(pos) = store
                        .queue
                        .iter()
                        .position(|t| t.track_id == current.track.track_id)
                    {
                        store.queue.remove(pos);
                    }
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
            np.updated_at_ms = normalize_updated_at_ms(updated_at_ms);
            if is_seek {
                np.seek_revision = np.seek_revision.saturating_add(1);
            }
            Self::broadcast_locked(&mut store);
        }
    }

    pub async fn update_player_state(&self, player_state: PlayerState) {
        let mut store = self.store.write().await;
        if store.player_state.as_ref() != Some(&player_state) {
            store.player_state = Some(player_state);
            Self::broadcast_locked(&mut store);
        }
    }

    pub async fn play_now(&self, queue_item_id: &str) {
        let mut store = self.store.write().await;
        let Some(track) = store
            .queue
            .iter()
            .find(|track| track.queue_item_id.as_deref() == Some(queue_item_id))
        else {
            Self::send_error_to_hosts_locked(
                &mut store,
                "The selected queue item no longer exists.".to_string(),
            );
            return;
        };
        let track_id = track.track_id.clone();
        let Some(bridge_tx) = store.bridge.as_ref().map(|(_, tx)| tx.clone()) else {
            Self::send_error_to_hosts_locked(
                &mut store,
                "Tidal bridge is not connected.".to_string(),
            );
            return;
        };
        let message = ServerMessage::CmdPlayNow {
            track_id: track_id.clone(),
            queue_item_id: Some(queue_item_id.to_string()),
        }
        .to_json();
        if bridge_tx.send(WsOut::Text(message)).is_err() {
            Self::handle_bridge_lost_locked(&mut store);
            Self::send_error_to_hosts_locked(
                &mut store,
                "Tidal bridge is not connected.".to_string(),
            );
            return;
        }
        store
            .pending_play_now
            .insert(queue_item_id.to_string(), track_id);
    }

    pub async fn reorder_queue(&self, ordered_queue_item_ids: &[String]) {
        let mut store = self.store.write().await;
        if ordered_queue_item_ids.is_empty() {
            Self::send_error_to_hosts_locked(
                &mut store,
                "Queue reorder requires at least one item.".to_string(),
            );
            return;
        }
        let Some(bridge_tx) = store.bridge.as_ref().map(|(_, tx)| tx.clone()) else {
            Self::send_error_to_hosts_locked(
                &mut store,
                "Tidal bridge is not connected.".to_string(),
            );
            return;
        };

        let previous_order: Vec<String> = store
            .queue
            .iter()
            .filter_map(|track| track.queue_item_id.clone())
            .collect();
        let mut seen = std::collections::HashSet::new();
        let mut next_order = Vec::with_capacity(previous_order.len());
        for id in ordered_queue_item_ids {
            if store
                .queue
                .iter()
                .any(|track| track.queue_item_id.as_deref() == Some(id.as_str()))
                && seen.insert(id.clone())
            {
                next_order.push(id.clone());
            }
        }
        for id in &previous_order {
            if seen.insert(id.clone()) {
                next_order.push(id.clone());
            }
        }
        if next_order == previous_order {
            return;
        }

        let ordered_track_ids: Vec<String> = next_order
            .iter()
            .filter_map(|id| {
                store
                    .queue
                    .iter()
                    .find(|track| track.queue_item_id.as_deref() == Some(id.as_str()))
                    .map(|track| track.track_id.clone())
            })
            .collect();
        let request_id = Uuid::new_v4().to_string();
        store
            .pending_reorders
            .insert(request_id.clone(), previous_order.clone());
        Self::apply_queue_order_locked(&mut store, &next_order);
        let message = ServerMessage::CmdQueueReorder {
            ordered_track_ids,
            request_id: request_id.clone(),
        }
        .to_json();
        if bridge_tx.send(WsOut::Text(message)).is_err() {
            Self::apply_queue_order_locked(&mut store, &previous_order);
            Self::handle_bridge_lost_locked(&mut store);
            Self::send_error_to_hosts_locked(
                &mut store,
                "Tidal bridge is not connected.".to_string(),
            );
            return;
        }
        Self::broadcast_locked(&mut store);
    }

    pub async fn play_track(&self, track_id: &str) {
        let mut store = self.store.write().await;
        let Some(bridge_tx) = store.bridge.as_ref().map(|(_, tx)| tx.clone()) else {
            Self::send_error_to_hosts_locked(
                &mut store,
                "Tidal bridge is not connected.".to_string(),
            );
            return;
        };
        let message = ServerMessage::CmdPlayTrack {
            track_id: track_id.to_string(),
        }
        .to_json();
        if bridge_tx.send(WsOut::Text(message)).is_err() {
            Self::handle_bridge_lost_locked(&mut store);
            Self::send_error_to_hosts_locked(
                &mut store,
                "Tidal bridge is not connected.".to_string(),
            );
        }
    }

    pub async fn handle_bridge_ack(
        &self,
        action: &str,
        queue_item_id: Option<&str>,
        request_id: Option<&str>,
        ok: bool,
        error: Option<&str>,
    ) {
        let mut store = self.store.write().await;
        let safe_action = sanitize_text(action, 64);

        if action == "cmd_play_now" {
            if let Some(qid) = queue_item_id {
                let was_pending = store.pending_play_now.remove(qid).is_some();
                if ok {
                    if !was_pending {
                        return;
                    }
                    if let Some(pos) = store
                        .queue
                        .iter()
                        .position(|track| track.queue_item_id.as_deref() == Some(qid))
                    {
                        store.queue.drain(..=pos);
                        Self::broadcast_locked(&mut store);
                    }
                    info!(action = %safe_action, queue_item_id = qid, "bridge ack ok");
                    return;
                }
            } else if ok {
                warn!(action = %safe_action, "play-now ack is missing queueItemId");
                return;
            }
        }

        if action == "cmd_queue_reorder" {
            let previous_order = request_id.and_then(|id| store.pending_reorders.remove(id));
            let rolled_back = previous_order.is_some();
            if ok {
                if let Some(request_id) = request_id {
                    info!(action = %safe_action, request_id, "bridge ack ok");
                } else {
                    warn!(action = %safe_action, "queue-reorder ack is missing requestId");
                }
                return;
            }
            if let Some(previous_order) = previous_order {
                Self::apply_queue_order_locked(&mut store, &previous_order);
            } else if request_id.is_none() {
                warn!(action = %safe_action, "queue-reorder ack is missing requestId");
            }
            let err_msg = sanitize_text(error.unwrap_or("Bridge action failed"), 256);
            Self::send_error_to_hosts_locked(
                &mut store,
                format!("Tidal bridge error ({safe_action}): {err_msg}"),
            );
            if rolled_back {
                Self::broadcast_locked(&mut store);
            }
            return;
        }

        if action == "cmd_queue_remove" {
            let mut restored = false;
            if let Some(qid) = queue_item_id {
                if let Some((orig_pos, track)) = store.pending_removals.remove(qid) {
                    if ok {
                        info!(action = %safe_action, queue_item_id = qid, "bridge ack ok");
                        return;
                    }
                    let idx = orig_pos.min(store.queue.len());
                    store.queue.insert(idx, track);
                    restored = true;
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
            Self::send_error_to_hosts_locked(
                &mut store,
                format!("Tidal bridge error ({safe_action}): {err_msg}"),
            );
            if restored {
                Self::broadcast_locked(&mut store);
            }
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

        let mut queue_changed = false;
        if action == "queue_add" || action == "cmd_queue_add" {
            if let Some(qid) = queue_item_id {
                let previous_len = store.queue.len();
                store
                    .queue
                    .retain(|t| t.queue_item_id.as_deref() != Some(qid));
                queue_changed = store.queue.len() != previous_len;
            }
        }
        Self::send_error_to_hosts_locked(
            &mut store,
            format!("Tidal bridge error ({safe_action}): {err_msg}"),
        );
        if queue_changed {
            Self::broadcast_locked(&mut store);
        }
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

    pub async fn enqueue_track_as_admin(&self, mut track: Track) -> Result<Track, EnqueueError> {
        let mut store = self.store.write().await;
        if store.bridge.is_none() {
            return Err(EnqueueError::BridgeOffline);
        }
        if store.queue.len() >= store.max_queue_len {
            return Err(EnqueueError::QueueFull(store.max_queue_len));
        }
        if store
            .queue
            .iter()
            .any(|queued| queued.track_id == track.track_id)
        {
            return Err(EnqueueError::Duplicate);
        }

        let queue_item_id = Uuid::new_v4().to_string();
        track.queue_item_id = Some(queue_item_id.clone());
        let message = ServerMessage::CmdQueueAdd {
            track_id: track.track_id.clone(),
            queue_item_id,
        }
        .to_json();
        let bridge_sent = store
            .bridge
            .as_ref()
            .is_some_and(|(_, tx)| tx.send(WsOut::Text(message)).is_ok());
        if !bridge_sent {
            Self::handle_bridge_lost_locked(&mut store);
            return Err(EnqueueError::BridgeOffline);
        }

        store.queue.push(track.clone());
        Self::broadcast_locked(&mut store);
        Ok(track)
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
            None => clean_client_key.clone(),
        };

        let mut store = self.store.write().await;

        if store.room_code.as_deref() != Some(normalized.as_str()) {
            return Err(EnqueueError::InvalidRoom);
        }
        if store.locked {
            return Err(EnqueueError::Locked);
        }
        if ip_key.is_some_and(|ip| store.banned_ips.contains(&ip))
            || store.banned_clients.contains(&clean_client_key)
        {
            return Err(EnqueueError::Banned);
        }
        if store.bridge.is_none() {
            return Err(EnqueueError::BridgeOffline);
        }
        if store.queue.len() >= store.max_queue_len {
            return Err(EnqueueError::QueueFull(store.max_queue_len));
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

        let cooldown = Duration::from_secs(store.add_cooldown_secs);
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
            Self::handle_bridge_lost_locked(&mut store);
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

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::{
        ip_rate_key, normalize_updated_at_ms, server_now_ms, AppState, RoomStore, Track, Tx, WsOut,
    };
    use crate::config::Config;
    use crate::tidal::TidalClient;
    use tokio::sync::mpsc;

    fn track(track_id: &str, queue_item_id: &str) -> Track {
        Track {
            track_id: track_id.to_string(),
            title: track_id.to_string(),
            artist: "artist".to_string(),
            album: None,
            cover_url: None,
            duration_ms: 0,
            added_by: None,
            queue_item_id: Some(queue_item_id.to_string()),
        }
    }

    fn state() -> AppState {
        let config = Config {
            bind_addr: "127.0.0.1:8787".to_string(),
            public_base_url: "http://localhost:8787".to_string(),
            host_token: "host".to_string(),
            bridge_token: "bridge".to_string(),
            allowed_origins: Vec::new(),
            trust_proxy: false,
            trusted_proxy_header: None,
            trusted_proxy_hops: 0,
            max_guests: 100,
            tidal_client_id: None,
            tidal_client_secret: None,
            tidal_country_code: "FR".to_string(),
            max_queue_len: 50,
            add_cooldown_secs: 2,
            admin_username: None,
            admin_password_hash: None,
            admin_session_ttl_secs: 86_400,
        };
        AppState::new(config, TidalClient::new(None, None, "FR".to_string()))
    }

    fn connected_bridge() -> (Tx, mpsc::UnboundedReceiver<WsOut>) {
        mpsc::unbounded_channel()
    }

    fn received_close(rx: &mut mpsc::UnboundedReceiver<WsOut>) -> bool {
        while let Ok(message) = rx.try_recv() {
            if matches!(message, WsOut::Close(_)) {
                return true;
            }
        }
        false
    }

    fn drain_messages(rx: &mut mpsc::UnboundedReceiver<WsOut>) -> Vec<WsOut> {
        let mut messages = Vec::new();
        while let Ok(message) = rx.try_recv() {
            messages.push(message);
        }
        messages
    }

    #[test]
    fn normalizes_zero_and_out_of_range_timestamps() {
        let before = server_now_ms();
        let normalized_zero = normalize_updated_at_ms(0);
        let normalized_skewed = normalize_updated_at_ms(before + 60_000);
        let after = server_now_ms();

        assert!((before..=after).contains(&normalized_zero));
        assert!((before..=after).contains(&normalized_skewed));
        assert_eq!(normalize_updated_at_ms(before + 500), before + 500);
    }

    #[test]
    fn queue_order_keeps_items_added_after_the_requested_order() {
        let mut store = RoomStore::default();
        store.queue = vec![track("a", "qa"), track("b", "qb"), track("c", "qc")];

        AppState::apply_queue_order_locked(&mut store, &["qb".to_string(), "qa".to_string()]);

        let ids: Vec<_> = store
            .queue
            .iter()
            .map(|track| track.queue_item_id.as_deref().unwrap())
            .collect();
        assert_eq!(ids, ["qb", "qa", "qc"]);
    }

    #[tokio::test]
    async fn play_now_waits_for_success_ack_before_draining_queue() {
        let state = state();
        let (bridge_tx, mut bridge_rx) = connected_bridge();
        {
            let mut store = state.store.write().await;
            store.bridge = Some((1, bridge_tx));
            store.queue = vec![track("a", "qa"), track("b", "qb"), track("c", "qc")];
        }

        state.play_now("qb").await;
        assert!(matches!(
            bridge_rx.try_recv(),
            Ok(WsOut::Text(text)) if text.contains("\"type\":\"cmd_play_now\"")
                && text.contains("\"queueItemId\":\"qb\"")
        ));
        assert_eq!(
            state
                .store
                .read()
                .await
                .queue
                .iter()
                .map(|track| track.track_id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );

        state
            .handle_bridge_ack("cmd_play_now", Some("qb"), None, true, None)
            .await;
        let store = state.store.read().await;
        assert_eq!(
            store
                .queue
                .iter()
                .map(|track| track.track_id.as_str())
                .collect::<Vec<_>>(),
            ["c"]
        );
        assert!(store.pending_play_now.is_empty());
    }

    #[tokio::test]
    async fn reorder_ack_rolls_back_or_confirms_optimistic_order() {
        let state = state();
        let (bridge_tx, mut bridge_rx) = connected_bridge();
        {
            let mut store = state.store.write().await;
            store.bridge = Some((1, bridge_tx));
            store.queue = vec![track("a", "qa"), track("b", "qb"), track("c", "qc")];
        }

        let requested = vec!["qc".to_string(), "qa".to_string()];
        state.reorder_queue(&requested).await;
        let request_id = match bridge_rx.try_recv().unwrap() {
            WsOut::Text(text) => {
                let message: serde_json::Value = serde_json::from_str(&text).unwrap();
                message["requestId"].as_str().unwrap().to_string()
            }
            WsOut::Close(_) => panic!("unexpected bridge close"),
        };
        state
            .handle_bridge_ack(
                "cmd_queue_reorder",
                None,
                Some(&request_id),
                false,
                Some("rejected"),
            )
            .await;
        assert_eq!(
            state
                .store
                .read()
                .await
                .queue
                .iter()
                .map(|track| track.track_id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );

        state.reorder_queue(&requested).await;
        let request_id = match bridge_rx.try_recv().unwrap() {
            WsOut::Text(text) => {
                let message: serde_json::Value = serde_json::from_str(&text).unwrap();
                message["requestId"].as_str().unwrap().to_string()
            }
            WsOut::Close(_) => panic!("unexpected bridge close"),
        };
        state
            .handle_bridge_ack("cmd_queue_reorder", None, Some(&request_id), true, None)
            .await;
        assert_eq!(
            state
                .store
                .read()
                .await
                .queue
                .iter()
                .map(|track| track.track_id.as_str())
                .collect::<Vec<_>>(),
            ["c", "a", "b"]
        );
    }

    #[tokio::test]
    async fn ban_guest_disconnects_ip_and_client_matches_and_unban_normalizes_ipv6() {
        let state = state();
        state.start_room().await;
        let room_code = state.store.read().await.room_code.clone().unwrap();
        let ip_a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let ip_same_prefix: IpAddr = "2001:db8:1:2::99".parse().unwrap();
        let ip_other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        let (tx_a, mut rx_a) = connected_bridge();
        let (tx_b, mut rx_b) = connected_bridge();
        let (tx_c, mut rx_c) = connected_bridge();

        state
            .register_guest_with_ip(10, &room_code, Some(ip_a), tx_a)
            .await
            .unwrap();
        state
            .register_guest_with_ip(11, &room_code, Some(ip_same_prefix), tx_b)
            .await
            .unwrap();
        state
            .register_guest_with_ip(12, &room_code, Some(ip_other), tx_c)
            .await
            .unwrap();
        state
            .update_guest_meta(10, Some("A".into()), Some("same-client".into()))
            .await;
        state
            .update_guest_meta(12, Some("C".into()), Some("same-client".into()))
            .await;

        state.ban_guest(10).await;
        let store = state.store.read().await;
        assert!(store.guests.is_empty());
        assert!(store.banned_ips.contains(&ip_rate_key(ip_a)));
        assert!(store.banned_clients.contains("same-client"));
        drop(store);

        assert!(received_close(&mut rx_a));
        assert!(received_close(&mut rx_b));
        assert!(received_close(&mut rx_c));
        assert!(state.is_ip_banned(ip_same_prefix).await);

        state.unban_ip(&ip_same_prefix.to_string()).await;
        assert!(!state.is_ip_banned(ip_a).await);
        state.unban_client("same-client").await;
        assert!(!state
            .store
            .read()
            .await
            .banned_clients
            .contains("same-client"));
    }

    #[tokio::test]
    async fn banned_ip_and_client_are_rejected_on_rejoin_and_join_metadata() {
        let state = state();
        state.start_room().await;
        let room_code = state.store.read().await.room_code.clone().unwrap();
        let ip: IpAddr = "198.51.100.5".parse().unwrap();
        {
            let mut store = state.store.write().await;
            store.banned_ips.insert(ip_rate_key(ip));
            store.banned_clients.insert("blocked-client".to_string());
        }

        let (tx, _) = connected_bridge();
        assert!(matches!(
            state
                .register_guest_with_ip(1, &room_code, Some(ip), tx)
                .await,
            Err(super::GuestRejectReason::Banned)
        ));

        let (tx, mut rx) = connected_bridge();
        state
            .register_guest_with_ip(2, &room_code, Some("198.51.100.6".parse().unwrap()), tx)
            .await
            .unwrap();
        state
            .update_guest_meta(2, Some("Blocked".into()), Some("blocked-client".into()))
            .await;
        assert!(received_close(&mut rx));
        assert!(!state.store.read().await.guests.contains_key(&2));
    }

    #[tokio::test]
    async fn dynamic_limits_initialize_from_config_and_validate_updates() {
        let state = state();
        {
            let store = state.store.read().await;
            assert_eq!(store.max_queue_len, 50);
            assert_eq!(store.add_cooldown_secs, 2);
        }
        state.update_limits(500, 0).await;
        {
            let store = state.store.read().await;
            assert_eq!(store.max_queue_len, 500);
            assert_eq!(store.add_cooldown_secs, 0);
        }
        state.update_limits(0, 301).await;
        let store = state.store.read().await;
        assert_eq!(store.max_queue_len, 500);
        assert_eq!(store.add_cooldown_secs, 0);
    }

    #[tokio::test]
    async fn kick_guest_disconnects_without_banning() {
        let state = state();
        state.start_room().await;
        let room_code = state.store.read().await.room_code.clone().unwrap();
        let ip: IpAddr = "198.51.100.8".parse().unwrap();
        let (tx, mut rx) = connected_bridge();
        state
            .register_guest_with_ip(4, &room_code, Some(ip), tx)
            .await
            .unwrap();

        state.kick_guest(4).await;
        assert!(received_close(&mut rx));
        assert!(!state.is_ip_banned(ip).await);
    }

    #[tokio::test]
    async fn admin_sync_includes_private_guest_details_but_is_never_sent_to_other_roles() {
        let state = state();
        state.start_room().await;
        let room_code = state.store.read().await.room_code.clone().unwrap();
        let (host_tx, mut host_rx) = connected_bridge();
        let (guest_tx, mut guest_rx) = connected_bridge();
        let (admin_tx, mut admin_rx) = connected_bridge();

        state.register_host(1, host_tx).await;
        state
            .register_guest_with_ip(
                2,
                &room_code,
                Some("198.51.100.10".parse().unwrap()),
                guest_tx,
            )
            .await
            .unwrap();
        state
            .update_guest_meta(2, Some("Alex".into()), Some("client-abc".into()))
            .await;
        state.register_admin(3, [7; 32], admin_tx).await;
        state.set_locked(true).await;

        let host_messages = drain_messages(&mut host_rx);
        let guest_messages = drain_messages(&mut guest_rx);
        let admin_messages = drain_messages(&mut admin_rx);
        let only_state_sync = |messages: &[WsOut]| {
            messages.iter().all(|message| match message {
                WsOut::Text(text) => {
                    serde_json::from_str::<serde_json::Value>(text)
                        .ok()
                        .and_then(|value| value["type"].as_str().map(str::to_string))
                        .as_deref()
                        == Some("state_sync")
                }
                WsOut::Close(_) => false,
            })
        };
        assert!(only_state_sync(&host_messages));
        assert!(only_state_sync(&guest_messages));
        assert!(!admin_messages.is_empty());
        assert!(admin_messages.iter().all(|message| match message {
            WsOut::Text(text) => serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .is_some_and(|value| {
                    value["type"] == "admin_sync"
                        && value["state"]["guests"][0]["name"] == "Alex"
                        && value["state"]["guests"][0]["clientId"] == "client-abc"
                        && value["state"]["guests"][0]["ip"] == "198.51.100.10"
                }),
            WsOut::Close(_) => false,
        }));
    }
}
