use std::collections::HashMap;
use std::time::{Duration, Instant};

use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::RwLock;

use crate::protocol::Track;

const TOKEN_URL: &str = "https://auth.tidal.com/v1/oauth2/token";
const API_BASE: &str = "https://openapi.tidal.com/v2";

const MAX_TRACK_ID_LEN: usize = 20;
const MAX_QUERY_CHARS: usize = 180;
const MAX_METADATA_CHARS: usize = 120;
const MAX_COVER_URL_LEN: usize = 512;
const MAX_ARTISTS_JOIN: usize = 10;
const MAX_DURATION_MS: u64 = 6 * 60 * 60 * 1000;
const MAX_API_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_TOKEN_TTL_SECS: u64 = 24 * 60 * 60;
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(60);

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
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .redirect(Policy::none())
            .build()
            .expect("failed to build Tidal HTTP client");

        Self {
            http,
            client_id,
            client_secret,
            country_code: country_code.trim().to_ascii_uppercase(),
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
        if is_valid_numeric_id(trimmed) {
            return Some(trimmed.to_string());
        }

        let parsed = if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
            Url::parse(trimmed).ok()?
        } else {
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with("tidal.com/")
                || lower.starts_with("listen.tidal.com/")
                || lower.starts_with("www.tidal.com/")
            {
                Url::parse(&format!("https://{trimmed}")).ok()?
            } else {
                return None;
            }
        };

        if !matches!(parsed.scheme(), "https" | "http")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return None;
        }

        let host = parsed.host_str()?.to_ascii_lowercase();
        if host != "tidal.com" && !host.ends_with(".tidal.com") {
            return None;
        }

        let mut segments = parsed.path_segments()?;
        while let Some(seg) = segments.next() {
            if seg.eq_ignore_ascii_case("track") {
                if let Some(id_seg) = segments.next() {
                    if is_valid_numeric_id(id_seg) {
                        return Some(id_seg.to_string());
                    }
                }
            }
        }

        None
    }

    async fn get_token(&self) -> Result<String, String> {
        {
            let guard = self.token.read().await;
            if let Some(ref cached) = *guard {
                if token_is_fresh(cached) {
                    return Ok(cached.access_token.clone());
                }
            }
        }

        let mut guard = self.token.write().await;
        if let Some(ref cached) = *guard {
            if token_is_fresh(cached) {
                return Ok(cached.access_token.clone());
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

        let body: TokenResponse = read_json_limited(resp, MAX_TOKEN_RESPONSE_BYTES).await?;
        let access_token = body.access_token.trim().to_string();
        if access_token.is_empty()
            || access_token
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err("Invalid Tidal access token received.".to_string());
        }

        let expires_in = body.expires_in.clamp(120, MAX_TOKEN_TTL_SECS);
        let expires_at = Instant::now()
            .checked_add(Duration::from_secs(expires_in))
            .unwrap_or_else(Instant::now);

        *guard = Some(CachedToken {
            access_token: access_token.clone(),
            expires_at,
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

        if resp.status() == StatusCode::UNAUTHORIZED {
            let mut guard = self.token.write().await;
            if guard
                .as_ref()
                .is_some_and(|cached| cached.access_token == token)
            {
                *guard = None;
            }
            return Err("Tidal API token expired; please retry.".to_string());
        }

        if !resp.status().is_success() {
            return Err(format!("Tidal API returned HTTP {}", resp.status()));
        }

        read_json_limited(resp, MAX_API_RESPONSE_BYTES).await
    }

    pub async fn search_tracks(&self, query: &str) -> Result<Vec<Track>, String> {
        let trimmed = sanitize_text(query, MAX_QUERY_CHARS);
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
        let root = json.get("data").and_then(|d| {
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
        let clean_id = track_id.trim();
        if !is_valid_numeric_id(clean_id) {
            return Err("Invalid Tidal track ID format.".to_string());
        }

        let url = format!("{API_BASE}/tracks/{clean_id}");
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

fn is_valid_numeric_id(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= MAX_TRACK_ID_LEN && raw.bytes().all(|b| b.is_ascii_digit())
}

fn token_is_fresh(cached: &CachedToken) -> bool {
    Instant::now()
        .checked_add(TOKEN_REFRESH_MARGIN)
        .is_some_and(|deadline| deadline < cached.expires_at)
}

async fn read_json_limited<T: DeserializeOwned>(
    mut resp: Response,
    max_bytes: usize,
) -> Result<T, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err("Tidal response exceeded maximum allowed size.".to_string());
        }
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed to read Tidal response body: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err("Tidal response exceeded maximum allowed size.".to_string());
        }
        buf.extend_from_slice(&chunk);
    }

    serde_json::from_slice(&buf).map_err(|e| format!("Invalid Tidal JSON response: {e}"))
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

fn sanitize_cover_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_COVER_URL_LEN {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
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
    let raw_id = track_obj.get("id").and_then(Value::as_str)?;
    if !is_valid_numeric_id(raw_id) {
        return None;
    }
    let track_id = raw_id.to_string();
    let attrs = track_obj.get("attributes")?;

    let title = attrs
        .get("title")
        .and_then(Value::as_str)
        .map(|s| sanitize_text(s, MAX_METADATA_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown Title".to_string());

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
        .unwrap_or(0)
        .min(MAX_DURATION_MS);

    let mut artist_names = Vec::new();
    if let Some(artist_refs) = track_obj
        .pointer("/relationships/artists/data")
        .and_then(Value::as_array)
    {
        for aref in artist_refs.iter().take(MAX_ARTISTS_JOIN) {
            if let Some(id) = aref.get("id").and_then(Value::as_str) {
                if let Some(artist_obj) = included.get(&("artists", id)) {
                    if let Some(name) = artist_obj
                        .pointer("/attributes/name")
                        .and_then(Value::as_str)
                        .map(|s| sanitize_text(s, MAX_METADATA_CHARS))
                        .filter(|s| !s.is_empty())
                    {
                        artist_names.push(name);
                    }
                }
            }
        }
    }
    let artist = if artist_names.is_empty() {
        "Unknown Artist".to_string()
    } else {
        sanitize_text(&artist_names.join(", "), MAX_METADATA_CHARS)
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
                .map(|s| sanitize_text(s, MAX_METADATA_CHARS))
                .filter(|s| !s.is_empty());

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
        let Some(safe_href) = sanitize_cover_url(href) else {
            continue;
        };
        let width = item
            .pointer("/meta/width")
            .and_then(Value::as_i64)
            .unwrap_or(640);
        let distance = (width - 320).abs();
        match &best {
            Some((best_dist, _)) if distance >= *best_dist => {}
            _ => best = Some((distance, safe_href)),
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
                let val = num
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .unwrap_or(0.0);
                num.clear();
                match ch {
                    'H' => total_secs += val * 3600.0,
                    'M' => total_secs += val * 60.0,
                    'S' => total_secs += val,
                    _ => {}
                }
            }
        }
        if !total_secs.is_finite() || total_secs < 0.0 {
            return 0;
        }
        return ((total_secs * 1000.0).round() as u64).min(MAX_DURATION_MS);
    }

    s.parse::<u64>()
        .map(|secs| secs.saturating_mul(1000))
        .unwrap_or(0)
        .min(MAX_DURATION_MS)
}