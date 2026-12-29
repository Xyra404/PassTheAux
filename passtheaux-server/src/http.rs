use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::protocol::Track;
use crate::state::{AppState, EnqueueError};
use crate::tidal::TidalClient;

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

fn json_error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorBody { error: msg.into() })).into_response()
}

fn sanitize_cover_url(raw: Option<String>) -> Option<String> {
    raw.map(|u| u.trim().to_string())
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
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
    Query(params): Query<RoomQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    match state.room_state_if_matches(&params.room).await {
        Some(room_state) => (StatusCode::OK, Json(room_state)).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "Invalid or expired room code."),
    }
}

pub async fn search(
    Query(params): Query<SearchQuery>,
    State(state): State<Arc<AppState>>,
) -> Response {
    if !state.room_matches(&params.room).await {
        return json_error(StatusCode::NOT_FOUND, "Invalid or expired room code.");
    }

    let q = params.q.trim();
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
            match state.tidal.get_track(&track_id).await {
                Ok(track) => {
                    return (
                        StatusCode::OK,
                        Json(SearchResponse {
                            results: vec![track],
                            search_configured: true,
                            message: None,
                        }),
                    )
                        .into_response();
                }
                Err(err) => {
                    let fallback = Track {
                        track_id: track_id.clone(),
                        title: format!("Tidal Track #{track_id}"),
                        artist: "Tidal Link".to_string(),
                        album: None,
                        cover_url: None,
                        duration_ms: 0,
                        added_by: None,
                        queue_item_id: None,
                    };
                    return (
                        StatusCode::OK,
                        Json(SearchResponse {
                            results: vec![fallback],
                            search_configured: true,
                            message: Some(format!("Metadata lookup failed ({err}); you can still add by ID.")),
                        }),
                    )
                        .into_response();
                }
            }
        }

        let fallback = Track {
            track_id: track_id.clone(),
            title: format!("Tidal Track #{track_id}"),
            artist: "Tidal Link".to_string(),
            album: None,
            cover_url: None,
            duration_ms: 0,
            added_by: None,
            queue_item_id: None,
        };
        return (
            StatusCode::OK,
            Json(SearchResponse {
                results: vec![fallback],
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

    match state.tidal.search_tracks(q).await {
        Ok(results) => (
            StatusCode::OK,
            Json(SearchResponse {
                results,
                search_configured: true,
                message: None,
            }),
        )
            .into_response(),
        Err(err) => json_error(StatusCode::BAD_GATEWAY, err),
    }
}

pub async fn queue_add(
    State(state): State<Arc<AppState>>,
    Json(req): Json<QueueAddRequest>,
) -> Response {
    let Some(track_id) = TidalClient::parse_track_id(&req.track_id)
        .or_else(|| sanitize_track_id(&req.track_id))
    else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid Tidal track ID.");
    };

    let added_by = req
        .added_by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(32).collect::<String>())
        .unwrap_or_else(|| "Guest".to_string());

    let client_key = req
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>())
        .unwrap_or_else(|| format!("name:{added_by}"));

    let provided_title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut track = if state.tidal.is_configured()
        && provided_title.is_none_or(|t| t.starts_with("Tidal Track #"))
    {
        state.tidal.get_track(&track_id).await.unwrap_or_else(|_| Track {
            track_id: track_id.clone(),
            title: provided_title
                .map(str::to_string)
                .unwrap_or_else(|| format!("Tidal Track #{track_id}")),
            artist: req
                .artist
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Tidal Track")
                .to_string(),
            album: req.album.clone(),
            cover_url: sanitize_cover_url(req.cover_url.clone()),
            duration_ms: req.duration_ms.unwrap_or(0),
            added_by: None,
            queue_item_id: None,
        })
    } else {
        Track {
            track_id: track_id.clone(),
            title: provided_title
                .map(|s| s.chars().take(120).collect())
                .unwrap_or_else(|| format!("Tidal Track #{track_id}")),
            artist: req
                .artist
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(120).collect())
                .unwrap_or_else(|| "Unknown Artist".to_string()),
            album: req
                .album
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(120).collect()),
            cover_url: sanitize_cover_url(req.cover_url),
            duration_ms: req.duration_ms.unwrap_or(0),
            added_by: None,
            queue_item_id: None,
        }
    };

    track.added_by = Some(added_by);

    match state.enqueue_track(&req.room, track, &client_key).await {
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
        Err(EnqueueError::Duplicate) => json_error(
            StatusCode::CONFLICT,
            "That track is already in the queue.",
        ),
        Err(EnqueueError::RateLimited(secs)) => json_error(
            StatusCode::TOO_MANY_REQUESTS,
            format!("Slow down a bit — wait {secs}s before adding another track."),
        ),
    }
}