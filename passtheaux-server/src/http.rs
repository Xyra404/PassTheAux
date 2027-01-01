use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use tracing::{error, warn};

use crate::admin_auth::{
    check_admin_origin, check_csrf_header, extract_session_cookie, ADMIN_SESSION_COOKIE,
};
use crate::config::TrustedProxyHeader;
use crate::protocol::Track;
use crate::state::{ip_rate_key, AppState, EnqueueError};
use crate::tidal::TidalClient;

const MAX_ROOM_CODE_LEN: usize = 16;
const MAX_QUERY_CHARS: usize = 180;
const MAX_METADATA_CHARS: usize = 120;
const MAX_NAME_CHARS: usize = 32;
const MAX_CLIENT_ID_CHARS: usize = 64;
const MAX_COVER_URL_LEN: usize = 512;
const MAX_DURATION_MS: u64 = 6 * 60 * 60 * 1000;

const ROOM_RL_MAX: usize = 30;
const ROOM_RL_WINDOW: Duration = Duration::from_secs(60);
const SEARCH_RL_MAX: usize = 30;
const SEARCH_RL_WINDOW: Duration = Duration::from_secs(60);
const QUEUE_ADD_RL_MAX: usize = 15;
const QUEUE_ADD_RL_WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Deserialize)]
pub struct RoomQuery {
    pub room: String,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub room: String,
    pub q: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueAddRequest {
    pub room: String,
    pub track_id: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub cover_url: Option<String>,
    pub duration_ms: Option<u64>,
    pub added_by: Option<String>,
    pub client_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminQueueAddRequest {
    pub track_id: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub cover_url: Option<String>,
    pub duration_ms: Option<u64>,
    pub added_by: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AdminSearchQuery {
    pub q: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    ok: bool,
    bridge_connected: bool,
    room_active: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchResponse {
    results: Vec<Track>,
    search_configured: bool,
    message: Option<String>,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

pub fn extract_client_ip(
    headers: &HeaderMap,
    peer: SocketAddr,
    trust_proxy: bool,
    trusted_proxy_header: Option<TrustedProxyHeader>,
    trusted_proxy_hops: usize,
) -> IpAddr {
    if !trust_proxy {
        return peer.ip();
    }

    let trusted_ip = match trusted_proxy_header {
        Some(TrustedProxyHeader::CfConnectingIp) => header_single_ip(headers, "cf-connecting-ip"),
        Some(TrustedProxyHeader::XRealIp) => header_single_ip(headers, "x-real-ip"),
        Some(TrustedProxyHeader::XForwardedFor) => forwarded_ip(headers, trusted_proxy_hops),
        None => None,
    };
    trusted_ip.unwrap_or_else(|| peer.ip())
}

fn forwarded_ip(headers: &HeaderMap, trusted_proxy_hops: usize) -> Option<IpAddr> {
    let idx = trusted_proxy_hops.checked_sub(1)?;
    let mut chain = Vec::new();
    for value in headers.get_all("x-forwarded-for").iter() {
        let raw = value.to_str().ok()?;
        for part in raw.split(',') {
            chain.push(part.trim().parse::<IpAddr>().ok()?);
        }
    }
    chain.iter().rev().nth(idx).copied()
}

fn header_single_ip(headers: &HeaderMap, name: &str) -> Option<IpAddr> {
    let mut iter = headers.get_all(name).iter();
    let first = iter.next()?;
    if iter.next().is_some() {
        return None;
    }
    first.to_str().ok()?.trim().parse::<IpAddr>().ok()
}

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorBody { error: msg.into() })).into_response()
}

fn json_rate_limited(secs: u64, msg: impl Into<String>) -> Response {
    let mut res = json_error(StatusCode::TOO_MANY_REQUESTS, msg);
    if let Ok(val) = HeaderValue::from_str(&secs.max(1).to_string()) {
        res.headers_mut().insert(header::RETRY_AFTER, val);
    }
    res
}

fn normalize_room_code(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_ROOM_CODE_LEN
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(trimmed.to_ascii_uppercase())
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

fn sanitize_cover_url(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() || trimmed.len() > MAX_COVER_URL_LEN {
        return None;
    }
    let parsed = Url::parse(&trimmed).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "resources.tidal.com" || host.ends_with(".tidal.com") {
        Some(parsed.to_string())
    } else {
        None
    }
}

fn sanitize_track_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn sanitize_track(mut track: Track) -> Track {
    track.title = sanitize_text(&track.title, MAX_METADATA_CHARS);
    if track.title.is_empty() {
        track.title = format!("Tidal Track #{}", track.track_id);
    }
    track.artist = sanitize_text(&track.artist, MAX_METADATA_CHARS);
    if track.artist.is_empty() {
        track.artist = "Unknown Artist".to_string();
    }
    track.album = track
        .album
        .as_deref()
        .map(|s| sanitize_text(s, MAX_METADATA_CHARS))
        .filter(|s| !s.is_empty());
    track.cover_url = sanitize_cover_url(track.cover_url);
    track.duration_ms = track.duration_ms.min(MAX_DURATION_MS);
    track
}

fn fallback_track(track_id: &str) -> Track {
    Track {
        track_id: track_id.to_string(),
        title: format!("Tidal Track #{track_id}"),
        artist: "Tidal Link".to_string(),
        album: None,
        cover_url: None,
        duration_ms: 0,
        added_by: None,
        queue_item_id: None,
    }
}

pub async fn root_redirect() -> Redirect {
    Redirect::temporary("/join")
}

pub async fn join_page() -> Html<&'static str> {
    Html(include_str!("../static/join.html"))
}

pub async fn healthz(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    let (bridge_connected, room_active) = state.health_flags().await;
    Json(HealthResponse {
        ok: true,
        bridge_connected,
        room_active,
    })
}

pub async fn get_room(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(params): Query<RoomQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let client_ip = extract_client_ip(
        &headers,
        peer,
        state.config.trust_proxy,
        state.config.trusted_proxy_header,
        state.config.trusted_proxy_hops,
    );
    if let Err(wait) = state.room_rl.check(client_ip, ROOM_RL_MAX, ROOM_RL_WINDOW) {
        return json_rate_limited(wait, format!("Too many requests. Try again in {wait}s."));
    }

    let Some(room_code) = normalize_room_code(&params.room) else {
        return json_error(StatusCode::NOT_FOUND, "Invalid or expired room code.");
    };

    match state.room_state_if_matches(&room_code).await {
        Some(room_state) => (StatusCode::OK, Json(room_state)).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "Invalid or expired room code."),
    }
}

pub async fn search(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(params): Query<SearchQuery>,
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
        .search_rl
        .check(client_ip, SEARCH_RL_MAX, SEARCH_RL_WINDOW)
    {
        return json_rate_limited(wait, format!("Too many searches. Try again in {wait}s."));
    }

    let Some(room_code) = normalize_room_code(&params.room) else {
        return json_error(StatusCode::NOT_FOUND, "Invalid or expired room code.");
    };
    if !state.room_matches(&room_code).await {
        return json_error(StatusCode::NOT_FOUND, "Invalid or expired room code.");
    }

    let q = sanitize_text(&params.q, MAX_QUERY_CHARS + 1);
    if q.chars().count() > MAX_QUERY_CHARS {
        return json_error(
            StatusCode::BAD_REQUEST,
            format!("Search query must be {MAX_QUERY_CHARS} characters or fewer."),
        );
    }

    search_catalog(&state, &q).await
}

pub async fn admin_page(State(state): State<Arc<AppState>>) -> Response {
    if !state.config.admin_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    Html(include_str!("../static/admin.html")).into_response()
}

pub async fn admin_session(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    if !state.config.admin_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let identity = extract_session_cookie(&headers, ADMIN_SESSION_COOKIE)
        .and_then(|token| state.admin_auth.validate_session(&token));
    match identity {
        Some(identity) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "username": identity.username })),
        )
            .into_response(),
        None => json_error(StatusCode::UNAUTHORIZED, "Session expired. Sign in again."),
    }
}

#[derive(Debug, Deserialize)]
pub struct AdminLoginRequest {
    pub username: String,
    pub password: String,
}

pub async fn admin_login(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<AdminLoginRequest>,
) -> Response {
    if !state.config.admin_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !check_admin_origin(&headers, &state.config) || !check_csrf_header(&headers) {
        return json_error(StatusCode::FORBIDDEN, "Admin request rejected.");
    }

    let client_ip = extract_client_ip(
        &headers,
        peer,
        state.config.trust_proxy,
        state.config.trusted_proxy_header,
        state.config.trusted_proxy_hops,
    );
    if let Err(wait) = state
        .admin_login_rl
        .check(client_ip, 8, Duration::from_secs(300))
    {
        return json_rate_limited(wait, "Too many sign-in attempts. Try again later.");
    }
    let global_ip = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    if let Err(wait) = state
        .admin_login_global_rl
        .check(global_ip, 10, Duration::from_secs(60))
    {
        return json_rate_limited(wait, "Admin sign-in is temporarily rate-limited.");
    }
    let hash_permit = match state.admin_login_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return json_rate_limited(2, "Admin sign-in is temporarily rate-limited.");
        }
    };

    match state
        .admin_auth
        .verify_credentials(&req.username, &req.password, hash_permit)
        .await
    {
        Ok(true) => {
            let (token, _) = state.admin_auth.create_session(&req.username);
            let Some(cookie) =
                admin_session_cookie(&state, &token, state.config.admin_session_ttl_secs)
            else {
                error!("could not construct admin session cookie");
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not create an admin session.",
                );
            };
            let mut response =
                (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response();
            response.headers_mut().insert(header::SET_COOKIE, cookie);
            response
        }
        Ok(false) => json_error(StatusCode::UNAUTHORIZED, "Invalid username or password."),
        Err(err) => {
            error!(error = %err, "admin credential verification failed");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not verify admin credentials.",
            )
        }
    }
}

pub async fn admin_logout(headers: HeaderMap, State(state): State<Arc<AppState>>) -> Response {
    if !state.config.admin_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !check_admin_origin(&headers, &state.config) || !check_csrf_header(&headers) {
        return json_error(StatusCode::FORBIDDEN, "Admin request rejected.");
    }

    if let Some(token) = extract_session_cookie(&headers, ADMIN_SESSION_COOKIE) {
        if let Some(session_hash) = state.admin_auth.revoke_session(&token) {
            state.kick_admin_session(session_hash, "Signed out.").await;
        }
    }
    let Some(cookie) = admin_session_cookie(&state, "", 0) else {
        error!("could not construct cleared admin session cookie");
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not clear the admin session.",
        );
    };
    let mut response = (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response();
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response
}

fn admin_session_cookie(state: &AppState, token: &str, max_age: u64) -> Option<HeaderValue> {
    let secure = if state.config.public_base_url.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "{ADMIN_SESSION_COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}"
    ))
    .ok()
}

pub async fn admin_search(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(params): Query<AdminSearchQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    if !state.config.admin_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if extract_session_cookie(&headers, ADMIN_SESSION_COOKIE)
        .and_then(|token| state.admin_auth.validate_session(&token))
        .is_none()
    {
        return json_error(StatusCode::UNAUTHORIZED, "Session expired. Sign in again.");
    }

    let client_ip = extract_client_ip(
        &headers,
        peer,
        state.config.trust_proxy,
        state.config.trusted_proxy_header,
        state.config.trusted_proxy_hops,
    );
    if let Err(wait) = state
        .admin_api_rl
        .check(client_ip, 120, Duration::from_secs(60))
    {
        return json_rate_limited(wait, format!("Too many requests. Try again in {wait}s."));
    }

    let q = sanitize_text(&params.q, MAX_QUERY_CHARS + 1);
    if q.chars().count() > MAX_QUERY_CHARS {
        return json_error(
            StatusCode::BAD_REQUEST,
            format!("Search query must be {MAX_QUERY_CHARS} characters or fewer."),
        );
    }
    search_catalog(&state, &q).await
}

pub async fn admin_queue_add(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<AdminQueueAddRequest>,
) -> Response {
    if !state.config.admin_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if extract_session_cookie(&headers, ADMIN_SESSION_COOKIE)
        .and_then(|token| state.admin_auth.validate_session(&token))
        .is_none()
    {
        return json_error(StatusCode::UNAUTHORIZED, "Session expired. Sign in again.");
    }
    if !check_admin_origin(&headers, &state.config) || !check_csrf_header(&headers) {
        return json_error(StatusCode::FORBIDDEN, "Admin request rejected.");
    }

    let client_ip = extract_client_ip(
        &headers,
        peer,
        state.config.trust_proxy,
        state.config.trusted_proxy_header,
        state.config.trusted_proxy_hops,
    );
    if let Err(wait) = state
        .admin_api_rl
        .check(client_ip, 120, Duration::from_secs(60))
    {
        return json_rate_limited(wait, format!("Too many requests. Try again in {wait}s."));
    }

    let Some(track_id) =
        TidalClient::parse_track_id(&req.track_id).or_else(|| sanitize_track_id(&req.track_id))
    else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid Tidal track ID.");
    };
    {
        let store = state.store.read().await;
        if store.bridge.is_none() {
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Host Tidal player is currently offline.",
            );
        }
        if store.queue.len() >= store.max_queue_len {
            return json_error(
                StatusCode::TOO_MANY_REQUESTS,
                format!("The queue is full ({} tracks max).", store.max_queue_len),
            );
        }
        if store.queue.iter().any(|queued| queued.track_id == track_id) {
            return json_error(StatusCode::CONFLICT, "That track is already in the queue.");
        }
    }

    let mut track = if state.tidal.is_configured() {
        match state.tidal.get_track(&track_id).await {
            Ok(track) => sanitize_track(track),
            Err(err) => {
                warn!(track_id = %track_id, error = %err, "Tidal track verification failed during admin_queue_add");
                fallback_track(&track_id)
            }
        }
    } else {
        sanitize_track(Track {
            track_id: track_id.clone(),
            title: req
                .title
                .unwrap_or_else(|| format!("Tidal Track #{track_id}")),
            artist: req.artist.unwrap_or_else(|| "Unknown Artist".to_string()),
            album: req.album,
            cover_url: req.cover_url,
            duration_ms: req.duration_ms.unwrap_or(0),
            added_by: None,
            queue_item_id: None,
        })
    };
    track.added_by = Some(
        req.added_by
            .as_deref()
            .map(|name| sanitize_text(name, MAX_NAME_CHARS))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Admin".to_string()),
    );

    match state.enqueue_track_as_admin(track).await {
        Ok(track) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "track": track })),
        )
            .into_response(),
        Err(EnqueueError::BridgeOffline) => json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Host Tidal player is currently offline.",
        ),
        Err(EnqueueError::QueueFull(max)) => json_error(
            StatusCode::TOO_MANY_REQUESTS,
            format!("The queue is full ({max} tracks max)."),
        ),
        Err(EnqueueError::Duplicate) => {
            json_error(StatusCode::CONFLICT, "That track is already in the queue.")
        }
        Err(EnqueueError::Banned) => {
            json_error(StatusCode::FORBIDDEN, "This track cannot be added.")
        }
        Err(EnqueueError::InvalidRoom | EnqueueError::Locked | EnqueueError::RateLimited(_)) => {
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Unexpected admin queue validation failure.",
            )
        }
    }
}

async fn search_catalog(state: &AppState, q: &str) -> Response {
    let configured = state.tidal.is_configured();
    if q.is_empty() {
        return (
            StatusCode::OK,
            Json(SearchResponse {
                results: Vec::new(),
                search_configured: configured,
                message: None,
            }),
        )
            .into_response();
    }

    if let Some(track_id) = TidalClient::parse_track_id(q) {
        if configured {
            let cache_key = format!("id:{track_id}");
            if let Some(cached) = state.search_cache.get(&cache_key) {
                return (StatusCode::OK, Json(cached)).into_response();
            }
            return match state.tidal.get_track(&track_id).await {
                Ok(track) => {
                    let body = SearchResponse {
                        results: vec![sanitize_track(track)],
                        search_configured: true,
                        message: None,
                    };
                    if let Ok(value) = serde_json::to_value(&body) {
                        state.search_cache.set(&cache_key, value);
                    }
                    (StatusCode::OK, Json(body)).into_response()
                }
                Err(err) => {
                    warn!(track_id = %track_id, error = %err, "Tidal track lookup failed");
                    (
                        StatusCode::OK,
                        Json(SearchResponse {
                            results: vec![fallback_track(&track_id)],
                            search_configured: true,
                            message: Some(
                                "Metadata lookup failed; you can still add by ID.".to_string(),
                            ),
                        }),
                    )
                        .into_response()
                }
            };
        }
        return (
            StatusCode::OK,
            Json(SearchResponse {
                results: vec![fallback_track(&track_id)],
                search_configured: false,
                message: None,
            }),
        )
            .into_response();
    }

    if !configured {
        return (
            StatusCode::OK,
            Json(SearchResponse {
                results: Vec::new(),
                search_configured: false,
                message: Some(
                    "Catalog search is not configured on this server yet. Paste a Tidal track link or track ID instead."
                        .to_string(),
                ),
            }),
        )
            .into_response();
    }

    let cache_key = format!("q:{}", q.to_lowercase());
    if let Some(cached) = state.search_cache.get(&cache_key) {
        return (StatusCode::OK, Json(cached)).into_response();
    }
    match state.tidal.search_tracks(q).await {
        Ok(results) => {
            let body = SearchResponse {
                results: results.into_iter().map(sanitize_track).collect(),
                search_configured: true,
                message: None,
            };
            if let Ok(value) = serde_json::to_value(&body) {
                state.search_cache.set(&cache_key, value);
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        Err(err) => {
            warn!(error = %err, "Tidal catalog search failed");
            json_error(
                StatusCode::BAD_GATEWAY,
                "Search is temporarily unavailable. Try again shortly.",
            )
        }
    }
}

pub async fn queue_add(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(req): Json<QueueAddRequest>,
) -> Response {
    let client_ip = extract_client_ip(
        &headers,
        peer,
        state.config.trust_proxy,
        state.config.trusted_proxy_header,
        state.config.trusted_proxy_hops,
    );
    if let Err(wait) = state
        .queue_add_rl
        .check(client_ip, QUEUE_ADD_RL_MAX, QUEUE_ADD_RL_WINDOW)
    {
        return json_rate_limited(wait, format!("Too many requests. Try again in {wait}s."));
    }

    let Some(room_code) = normalize_room_code(&req.room) else {
        return json_error(StatusCode::NOT_FOUND, "Invalid or expired room code.");
    };

    let Some(track_id) =
        TidalClient::parse_track_id(&req.track_id).or_else(|| sanitize_track_id(&req.track_id))
    else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid Tidal track ID.");
    };

    let added_by = req
        .added_by
        .as_deref()
        .map(|s| sanitize_text(s, MAX_NAME_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Guest".to_string());

    let client_key = req
        .client_id
        .as_deref()
        .map(|s| sanitize_text(s, MAX_CLIENT_ID_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("name:{added_by}"));

    // Pre-check room state before triggering outbound Tidal metadata lookups.
    {
        let store = state.store.read().await;
        if store.room_code.as_deref() != Some(room_code.as_str()) {
            return json_error(StatusCode::NOT_FOUND, "Invalid or expired room code.");
        }
        if store.locked {
            return json_error(StatusCode::FORBIDDEN, "The host locked the queue.");
        }
        if store.banned_ips.contains(&ip_rate_key(client_ip))
            || store.banned_clients.contains(&client_key)
        {
            return json_error(StatusCode::FORBIDDEN, "You are banned from this room.");
        }
        if store.bridge.is_none() {
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Host Tidal player is currently offline.",
            );
        }
        if store.queue.len() >= store.max_queue_len {
            return json_error(
                StatusCode::TOO_MANY_REQUESTS,
                format!("The queue is full ({} tracks max).", store.max_queue_len),
            );
        }
        if store.queue.iter().any(|t| t.track_id == track_id) {
            return json_error(StatusCode::CONFLICT, "That track is already in the queue.");
        }
    }

    let mut track = if state.tidal.is_configured() {
        match state.tidal.get_track(&track_id).await {
            Ok(verified) => sanitize_track(verified),
            Err(err) => {
                warn!(track_id = %track_id, error = %err, "Tidal track verification failed during queue_add");
                fallback_track(&track_id)
            }
        }
    } else {
        sanitize_track(Track {
            track_id: track_id.clone(),
            title: req
                .title
                .unwrap_or_else(|| format!("Tidal Track #{track_id}")),
            artist: req.artist.unwrap_or_else(|| "Unknown Artist".to_string()),
            album: req.album,
            cover_url: req.cover_url,
            duration_ms: req.duration_ms.unwrap_or(0),
            added_by: None,
            queue_item_id: None,
        })
    };

    track.added_by = Some(added_by);

    match state
        .enqueue_track_with_ip(&room_code, track, &client_key, client_ip)
        .await
    {
        Ok(added) => (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "track": added })),
        )
            .into_response(),
        Err(EnqueueError::InvalidRoom) => {
            json_error(StatusCode::NOT_FOUND, "Invalid or expired room code.")
        }
        Err(EnqueueError::Locked) => {
            json_error(StatusCode::FORBIDDEN, "The host locked the queue.")
        }
        Err(EnqueueError::BridgeOffline) => json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Host Tidal player is currently offline.",
        ),
        Err(EnqueueError::QueueFull(max)) => json_error(
            StatusCode::TOO_MANY_REQUESTS,
            format!("The queue is full ({max} tracks max)."),
        ),
        Err(EnqueueError::Duplicate) => {
            json_error(StatusCode::CONFLICT, "That track is already in the queue.")
        }
        Err(EnqueueError::Banned) => {
            json_error(StatusCode::FORBIDDEN, "You are banned from this room.")
        }
        Err(EnqueueError::RateLimited(secs)) => json_rate_limited(
            secs,
            format!("Slow down a bit — wait {secs}s before adding another track."),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn peer() -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 8787))
    }

    #[test]
    fn proxy_ip_uses_only_the_configured_header() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-connecting-ip", HeaderValue::from_static("198.51.100.1"));
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.2"));

        assert_eq!(
            extract_client_ip(&headers, peer(), true, Some(TrustedProxyHeader::XRealIp), 0),
            "198.51.100.2".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            extract_client_ip(&headers, peer(), true, None, 0),
            peer().ip()
        );
    }

    #[test]
    fn forwarded_for_selects_from_the_right_by_trusted_hops() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("192.0.2.99, 198.51.100.7, 198.51.100.8"),
        );

        assert_eq!(
            extract_client_ip(
                &headers,
                peer(),
                true,
                Some(TrustedProxyHeader::XForwardedFor),
                1
            ),
            "198.51.100.8".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            extract_client_ip(
                &headers,
                peer(),
                true,
                Some(TrustedProxyHeader::XForwardedFor),
                2
            ),
            "198.51.100.7".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn invalid_or_short_forwarded_for_uses_peer_ip() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("198.51.100.7, not-an-ip"),
        );

        assert_eq!(
            extract_client_ip(
                &headers,
                peer(),
                true,
                Some(TrustedProxyHeader::XForwardedFor),
                1
            ),
            peer().ip()
        );

        headers.insert("x-forwarded-for", HeaderValue::from_static("198.51.100.7"));
        assert_eq!(
            extract_client_ip(
                &headers,
                peer(),
                true,
                Some(TrustedProxyHeader::XForwardedFor),
                2
            ),
            peer().ip()
        );
    }
}
