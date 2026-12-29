use std::collections::HashMap;
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::RwLock;

use crate::protocol::Track;

const TOKEN_URL: &str = "https://auth.tidal.com/v1/oauth2/token";
const API_BASE: &str = "https://openapi.tidal.com/v2";

struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

pub struct TidalClient {
    http: Client,
    client_id: Option<String>,
    client_secret: Option<String>,
    country_code: String,
    token: RwLock<Option<CachedToken>>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

impl TidalClient {
    pub fn new(
        client_id: Option<String>,
        client_secret: Option<String>,
        country_code: String,
    ) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            http,
            client_id,
            client_secret,
            country_code,
            token: RwLock::new(None),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.client_id.is_some() && self.client_secret.is_some()
    }

    /// Parses raw numeric track IDs or Tidal track URLs like:
    /// https://tidal.com/browse/track/12345678
    /// https://listen.tidal.com/track/12345678?u
    pub fn parse_track_id(input: &str) -> Option<String> {
        let trimmed = input.trim();
        if !trimmed.is_empty() && trimmed.len() <= 20 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return Some(trimmed.to_string());
        }

        if let Some(pos) = trimmed.find("/track/") {
            let after = &trimmed[pos + "/track/".len()..];
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() && digits.len() <= 20 {
                return Some(digits);
            }
        }

        None
    }

    async fn get_token(&self) -> Result<String, String> {
        {
            let guard = self.token.read().await;
            if let Some(ref cached) = *guard {
                if Instant::now() + Duration::from_secs(60) < cached.expires_at {
                    return Ok(cached.access_token.clone());
                }
            }
        }

        let client_id = self
            .client_id
            .as_deref()
            .ok_or_else(|| "TIDAL_CLIENT_ID is not configured".to_string())?;
        let client_secret = self
            .client_secret
            .as_deref()
            .ok_or_else(|| "TIDAL_CLIENT_SECRET is not configured".to_string())?;

        let resp = self
            .http
            .post(TOKEN_URL)
            .basic_auth(client_id, Some(client_secret))
            .form(&[("grant_type", "client_credentials")])
            .send()
            .await
            .map_err(|e| format!("Tidal token request failed: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("Tidal token endpoint returned HTTP {}", resp.status()));
        }

        let body: TokenResponse = resp
            .json()
            .await
            .map_err(|e| format!("Invalid Tidal token response: {e}"))?;

        let expires_in = body.expires_in.max(120);
        let access_token = body.access_token.clone();

        let mut guard = self.token.write().await;
        *guard = Some(CachedToken {
            access_token: body.access_token,
            expires_at: Instant::now() + Duration::from_secs(expires_in),
        });

        Ok(access_token)
    }

    async fn fetch_json(&self, url: &str, params: &[(&str, &str)]) -> Result<Value, String> {
        let token = self.get_token().await?;
        let resp = self
            .http
            .get(url)
            .bearer_auth(&token)
            .header(
                "Accept",
                "application/vnd.api+json, application/vnd.tidal.v1+json, application/json",
            )
            .query(params)
            .send()
            .await
            .map_err(|e| format!("Tidal API request failed: {e}"))?;

        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            let mut guard = self.token.write().await;
            *guard = None;
            return Err("Tidal API token expired; please retry.".to_string());
        }

        if !resp.status().is_success() {
            return Err(format!("Tidal API returned HTTP {}", resp.status()));
        }

        resp.json::<Value>()
            .await
            .map_err(|e| format!("Invalid Tidal JSON response: {e}"))
    }

    pub async fn search_tracks(&self, query: &str) -> Result<Vec<Track>, String> {
        let trimmed: String = query.trim().chars().take(256).collect();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }

        let url = format!("{API_BASE}/searchResults");
        let params = [
            ("filter[query]", trimmed.as_str()),
            ("countryCode", self.country_code.as_str()),
            ("explicitFilter", "INCLUDE"),
            ("include", "tracks,tracks.artists,tracks.albums,tracks.albums.coverArt"),
        ];

        let json = self.fetch_json(&url, &params).await?;
        let included = build_included_map(&json);

        // Handle both array (2026 contract) and legacy object shapes for `data`
        let root = json
            .get("data")
            .and_then(|d| {
                d.as_array()
                    .and_then(|arr| arr.first())
                    .or_else(|| d.is_object().then_some(d))
            });

        let Some(root) = root else {
            return Ok(Vec::new());
        };

        let mut tracks = Vec::new();
        if let Some(track_refs) = root
            .pointer("/relationships/tracks/data")
            .and_then(Value::as_array)
        {
            for tref in track_refs.iter().take(15) {
                let Some(id) = tref.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(track_obj) = included.get(&("tracks", id)) {
                    if let Some(track) = parse_track_resource(track_obj, &included) {
                        tracks.push(track);
                    }
                }
            }
        }

        Ok(tracks)
    }

    pub async fn get_track(&self, track_id: &str) -> Result<Track, String> {
        let url = format!("{API_BASE}/tracks/{track_id}");
        let params = [
            ("countryCode", self.country_code.as_str()),
            ("include", "artists,albums,albums.coverArt"),
        ];

        let json = self.fetch_json(&url, &params).await?;
        let included = build_included_map(&json);
        let data = json
            .get("data")
            .ok_or_else(|| "Track not found in Tidal response".to_string())?;

        parse_track_resource(data, &included)
            .ok_or_else(|| "Could not parse Tidal track metadata".to_string())
    }
}

fn build_included_map<'a>(json: &'a Value) -> HashMap<(&'a str, &'a str), &'a Value> {
    let mut map = HashMap::new();
    if let Some(items) = json.get("included").and_then(Value::as_array) {
        for item in items {
            if let (Some(kind), Some(id)) = (
                item.get("type").and_then(Value::as_str),
                item.get("id").and_then(Value::as_str),
            ) {
                map.insert((kind, id), item);
            }
        }
    }
    map
}

fn parse_track_resource(
    track_obj: &Value,
    included: &HashMap<(&str, &str), &Value>,
) -> Option<Track> {
    let track_id = track_obj.get("id").and_then(Value::as_str)?.to_string();
    let attrs = track_obj.get("attributes")?;

    let title = attrs
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Unknown Title")
        .to_string();

    let duration_ms = attrs
        .get("duration")
        .and_then(Value::as_str)
        .map(parse_iso_duration_ms)
        .or_else(|| {
            attrs
                .get("duration")
                .and_then(Value::as_u64)
                .map(|secs| secs.saturating_mul(1000))
        })
        .unwrap_or(0);

    let mut artist_names = Vec::new();
    if let Some(artist_refs) = track_obj
        .pointer("/relationships/artists/data")
        .and_then(Value::as_array)
    {
        for aref in artist_refs {
            if let Some(id) = aref.get("id").and_then(Value::as_str) {
                if let Some(artist_obj) = included.get(&("artists", id)) {
                    if let Some(name) = artist_obj.pointer("/attributes/name").and_then(Value::as_str) {
                        artist_names.push(name.to_string());
                    }
                }
            }
        }
    }
    let artist = if artist_names.is_empty() {
        "Unknown Artist".to_string()
    } else {
        artist_names.join(", ")
    };

    let mut album: Option<String> = None;
    let mut cover_url: Option<String> = None;
    if let Some(album_id) = track_obj
        .pointer("/relationships/albums/data/0/id")
        .and_then(Value::as_str)
    {
        if let Some(album_obj) = included.get(&("albums", album_id)) {
            album = album_obj
                .pointer("/attributes/title")
                .and_then(Value::as_str)
                .map(str::to_string);

            cover_url = resolve_cover_url(album_obj, included);
        }
    }

    Some(Track {
        track_id,
        title,
        artist,
        album,
        cover_url,
        duration_ms,
        added_by: None,
        queue_item_id: None,
    })
}

fn resolve_cover_url(
    album_obj: &Value,
    included: &HashMap<(&str, &str), &Value>,
) -> Option<String> {
    if let Some(links) = album_obj
        .pointer("/attributes/imageLinks")
        .and_then(Value::as_array)
    {
        if let Some(href) = pick_image_link(links) {
            return Some(href);
        }
    }

    if let Some(art_id) = album_obj
        .pointer("/relationships/coverArt/data/0/id")
        .and_then(Value::as_str)
    {
        if let Some(art_obj) = included
            .get(&("artworks", art_id))
            .or_else(|| included.get(&("coverArt", art_id)))
        {
            if let Some(files) = art_obj.pointer("/attributes/files").and_then(Value::as_array) {
                if let Some(href) = pick_image_link(files) {
                    return Some(href);
                }
            }
        }
    }

    None
}

fn pick_image_link(items: &[Value]) -> Option<String> {
    let mut best: Option<(i64, String)> = None;
    for item in items {
        let Some(href) = item.get("href").and_then(Value::as_str) else {
            continue;
        };
        if !href.starts_with("https://") && !href.starts_with("http://") {
            continue;
        }
        let width = item
            .pointer("/meta/width")
            .and_then(Value::as_i64)
            .unwrap_or(640);
        let distance = (width - 320).abs();
        match &best {
            Some((best_dist, _)) if distance >= *best_dist => {}
            _ => best = Some((distance, href.to_string())),
        }
    }
    best.map(|(_, url)| url)
}

fn parse_iso_duration_ms(raw: &str) -> u64 {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix("PT") {
        let mut num = String::new();
        let mut total_secs: f64 = 0.0;
        for ch in rest.chars() {
            if ch.is_ascii_digit() || ch == '.' {
                num.push(ch);
            } else {
                let val = num.parse::<f64>().unwrap_or(0.0);
                num.clear();
                match ch {
                    'H' => total_secs += val * 3600.0,
                    'M' => total_secs += val * 60.0,
                    'S' => total_secs += val,
                    _ => {}
                }
            }
        }
        return (total_secs * 1000.0).round() as u64;
    }

    s.parse::<u64>().map(|secs| secs.saturating_mul(1000)).unwrap_or(0)
}