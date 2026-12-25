//! Page thumbnail request parsing, decoded-sprite LRU cache (TTL + entry count
//! only) and crop helpers.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::Query;

use crate::http::ApiError;

pub const MAX_PAGE_THUMB_DIMENSION: i64 = 4096;
const DECODED_SPRITE_CACHE_TTL: Duration = Duration::from_secs(60);
const DECODED_SPRITE_CACHE_MAX_ENTRIES: usize = 4;

#[derive(Debug, Clone)]
pub struct CachedSprite {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

impl CachedSprite {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba: Arc::new(rgba),
        }
    }
}

struct Entry {
    sprite: Arc<CachedSprite>,
    expires_at: Instant,
}

/// Small LRU for decoded sprite bitmaps. Bounded by a short TTL and a fixed
/// entry count only.
pub struct DecodedSpriteCache {
    inner: Mutex<CacheInner>,
}

struct CacheInner {
    map: HashMap<String, Entry>,
    order: VecDeque<String>,
    ttl: Duration,
    max_entries: usize,
}

impl Default for DecodedSpriteCache {
    fn default() -> Self {
        Self::new(DECODED_SPRITE_CACHE_TTL, DECODED_SPRITE_CACHE_MAX_ENTRIES)
    }
}

impl DecodedSpriteCache {
    pub fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            inner: Mutex::new(CacheInner {
                map: HashMap::new(),
                order: VecDeque::new(),
                ttl,
                max_entries: max_entries.max(1),
            }),
        }
    }

    pub fn get(&self, key: &str) -> Option<Arc<CachedSprite>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = inner.map.get(key)?;
        let expired = Instant::now() >= entry.expires_at;
        if expired {
            inner.map.remove(key);
            inner.order.retain(|k| k != key);
            return None;
        }
        inner.order.retain(|k| k != key);
        inner.order.push_back(key.to_string());
        inner.map.get(key).map(|e| e.sprite.clone())
    }

    pub fn put(&self, key: String, sprite: Arc<CachedSprite>) {
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.map.contains_key(&key) {
            return;
        }
        let ttl = inner.ttl;
        let max_entries = inner.max_entries;
        let expired_keys: Vec<String> = inner
            .map
            .iter()
            .filter(|(_, e)| now >= e.expires_at)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired_keys {
            inner.map.remove(&k);
            inner.order.retain(|x| *x != k);
        }
        while inner.map.len() >= max_entries {
            let Some(oldest) = inner.order.pop_front() else {
                break;
            };
            inner.map.remove(&oldest);
        }
        inner.order.push_back(key.clone());
        inner.map.insert(
            key,
            Entry {
                sprite,
                expires_at: now + ttl,
            },
        );
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

#[derive(Debug, Clone)]
pub struct PageThumbRequest {
    pub sprite_url: String,
    pub rect: CropRect,
    pub gallery_id: i64,
    pub token: String,
    pub index: i64,
    pub by_index: bool,
}

fn query_get<'a>(params: &'a HashMap<String, String>, key: &str) -> &'a str {
    params.get(key).map(|s| s.as_str()).unwrap_or("")
}

fn parse_coord(params: &HashMap<String, String>, key: &str) -> Result<i64, String> {
    let raw = query_get(params, key);
    if raw.is_empty() {
        return Err(format!("missing {key} parameter"));
    }
    let value: i64 = raw
        .parse()
        .map_err(|_| format!("invalid {key} parameter"))?;
    if value < 0 {
        return Err(format!("invalid {key} parameter"));
    }
    Ok(value)
}

fn parse_dimension(params: &HashMap<String, String>, key: &str) -> Result<i64, String> {
    let value = parse_coord(params, key)?;
    if value == 0 || value > MAX_PAGE_THUMB_DIMENSION {
        return Err(format!("invalid {key} parameter"));
    }
    Ok(value)
}

pub fn parse_crop_rect(params: &HashMap<String, String>) -> Result<CropRect, String> {
    let x = parse_coord(params, "x")?;
    let y = parse_coord(params, "y")?;
    let w = parse_dimension(params, "w")?;
    let h = parse_dimension(params, "h")?;
    Ok(CropRect { x, y, w, h })
}

pub fn parse_page_thumb_request(
    params: &HashMap<String, String>,
) -> Result<PageThumbRequest, ApiError> {
    let raw_url = query_get(params, "url");
    if !raw_url.is_empty() {
        crate::exhentai::validate_page_thumbnail_url(raw_url).map_err(ApiError::bad_request)?;
        let rect = parse_crop_rect(params).map_err(ApiError::bad_request)?;
        return Ok(PageThumbRequest {
            sprite_url: raw_url.to_string(),
            rect,
            gallery_id: 0,
            token: String::new(),
            index: 0,
            by_index: false,
        });
    }
    let id_raw = query_get(params, "id");
    let token = query_get(params, "token");
    if id_raw.is_empty() || token.is_empty() {
        return Err(ApiError::bad_request(
            "provide url+x+y+w+h or id+token+index",
        ));
    }
    let gallery_id: i64 = id_raw
        .parse()
        .map_err(|_| ApiError::bad_request("invalid id parameter"))?;
    let index_raw = query_get(params, "index");
    if index_raw.is_empty() {
        return Err(ApiError::bad_request("missing index parameter"));
    }
    let index: i64 = index_raw
        .parse()
        .map_err(|_| ApiError::bad_request("invalid index parameter"))?;
    if index < 0 {
        return Err(ApiError::bad_request("invalid index parameter"));
    }
    Ok(PageThumbRequest {
        sprite_url: String::new(),
        rect: CropRect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        },
        gallery_id,
        token: token.to_string(),
        index,
        by_index: true,
    })
}

use std::collections::HashMap as StdHashMap;
use std::sync::LazyLock;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Extension;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::http::ApiResult;
use crate::imagecache;
use crate::usercookie::UserSession;

use super::common::{gallery_url, upstream_session, upstream_session_short};
use super::image::{fetch_thumbnail, IMMUTABLE_CACHE_CONTROL, THUMBNAIL_CACHE_CONTROL};
use super::singleflight::{run as flight_run, FlightMap};

static PAGE_THUMB_LIVE_GROUP: FlightMap<Vec<u8>> =
    LazyLock::new(|| AsyncMutex::new(StdHashMap::new()));
static PAGE_THUMB_CACHED_GROUP: FlightMap<Vec<u8>> =
    LazyLock::new(|| AsyncMutex::new(StdHashMap::new()));
static CROP_GROUP: FlightMap<Vec<u8>> = LazyLock::new(|| AsyncMutex::new(StdHashMap::new()));
static SPRITE_GROUP: FlightMap<Vec<u8>> = LazyLock::new(|| AsyncMutex::new(StdHashMap::new()));
static DECODE_GROUP: FlightMap<DecodedSprite> =
    LazyLock::new(|| AsyncMutex::new(StdHashMap::new()));
static LIVE_SPRITE_GROUP: FlightMap<DecodedSprite> =
    LazyLock::new(|| AsyncMutex::new(StdHashMap::new()));

#[derive(Debug, Clone)]
pub struct DecodedSprite {
    pub sprite: Arc<CachedSprite>,
}

fn digest_crop(sprite_url: &str, rect: CropRect) -> String {
    imagecache::sha256_hex(&format!(
        "{}|{}|{}|{}|{}",
        sprite_url, rect.x, rect.y, rect.w, rect.h
    ))
}

fn is_bounds_error(err: &str) -> bool {
    err.starts_with("crop rectangle out of bounds")
}

fn is_expired_sprite_error(err: &str) -> bool {
    err.contains("HTTP 404")
}

async fn decode_sprite_shared(
    state: &SharedState,
    sprite_url: &str,
    sprite_bytes: &[u8],
) -> Result<Arc<CachedSprite>, String> {
    let cache = state.decoded_sprites.clone();
    if let Some(shared) = cache.get(sprite_url) {
        return Ok(shared);
    }
    let codec = state.webp.clone();
    let bytes = sprite_bytes.to_vec();
    let url = sprite_url.to_string();
    let cache_for_flight = cache.clone();
    let result = flight_run(&DECODE_GROUP, format!("decode:{url}"), move || async move {
        if let Some(shared) = cache_for_flight.get(&url) {
            return Ok(DecodedSprite { sprite: shared });
        }
        let img = tokio::task::spawn_blocking(move || {
            // Reject an oversized canvas from the header before libwebp or the
            // pure-Rust decoder allocates the full RGBA buffer.
            crate::imageproc::probe_sprite(&bytes)?;
            let img = codec
                .decode(&bytes)
                .map_err(|e| format!("decode sprite: {e}"))?;
            crate::imageproc::validate_sprite_dimensions(img.width, img.height)?;
            Ok::<_, String>(img)
        })
        .await
        .map_err(|e| format!("decode sprite task failed: {e}"))??;
        let shared = Arc::new(CachedSprite::new(img.width, img.height, img.rgba));
        cache_for_flight.put(url.clone(), shared.clone());
        Ok(DecodedSprite { sprite: shared })
    })
    .await?;
    Ok(result.sprite.clone())
}

async fn crop_decoded_sprite(
    state: &SharedState,
    shared: Arc<CachedSprite>,
    rect: CropRect,
) -> Result<Vec<u8>, String> {
    let codec = state.webp.clone();
    tokio::task::spawn_blocking(move || {
        let crop = crate::imageproc::crop_and_trim(
            shared.rgba.as_slice(),
            shared.width,
            shared.height,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
        )?;
        codec.encode_rgba(
            &crop.rgba,
            crop.width,
            crop.height,
            crate::imageproc::DEFAULT_CROP_QUALITY,
        )
    })
    .await
    .map_err(|e| format!("crop task failed: {e}"))?
}

async fn crop_sprite_rgba(
    state: &SharedState,
    sprite_url: &str,
    sprite_bytes: &[u8],
    rect: CropRect,
) -> Result<Vec<u8>, String> {
    let shared = decode_sprite_shared(state, sprite_url, sprite_bytes).await?;
    crop_decoded_sprite(state, shared, rect).await
}

/// Returns the decoded sprite for the online crop path.
///
/// The decoded-sprite LRU is checked before any upstream request, and all
/// cells of the same sprite share a single fetch + decode flight keyed by the
/// caller's user id (the fetch uses that user's upstream cookie).
async fn resolve_live_sprite(
    state: &SharedState,
    user_id: Uuid,
    session: &UserSession,
    sprite_url: &str,
) -> Result<Arc<CachedSprite>, String> {
    if let Some(shared) = state.decoded_sprites.get(sprite_url) {
        return Ok(shared);
    }
    let flight_key = format!("{user_id}|live-sprite:{sprite_url}");
    let state_clone = state.clone();
    let session = session.clone();
    let url = sprite_url.to_string();
    let result = flight_run(&LIVE_SPRITE_GROUP, flight_key, move || async move {
        if let Some(shared) = state_clone.decoded_sprites.get(&url) {
            return Ok(DecodedSprite { sprite: shared });
        }
        let (bytes, _ct) =
            tokio::time::timeout(Duration::from_secs(60), fetch_thumbnail(&session, &url))
                .await
                .map_err(|_| "sprite fetch timed out".to_string())?
                .map_err(|e| e.to_string())?;
        let sprite = decode_sprite_shared(&state_clone, &url, &bytes).await?;
        Ok(DecodedSprite { sprite })
    })
    .await?;
    Ok(result.sprite.clone())
}

async fn load_or_fetch_sprite(
    state: &SharedState,
    user_id: Uuid,
    session: &UserSession,
    sprite_url: &str,
) -> Result<Vec<u8>, String> {
    let key = imagecache::sprite_cache_key(sprite_url);
    let flight_key = format!("{user_id}|sprite:{key}");
    let state_clone = state.clone();
    let session = session.clone();
    let url = sprite_url.to_string();
    let key_clone = key.clone();
    flight_run(&SPRITE_GROUP, flight_key, move || async move {
        let result = tokio::time::timeout(Duration::from_secs(60), async {
            if let Some(cache) = &state_clone.image_cache {
                match cache.get(&key_clone).await {
                    Ok((data, _ct)) => {
                        crate::metrics::observe_image_cache("sprite", "hit");
                        return Ok::<Vec<u8>, String>(data);
                    }
                    Err(err) if imagecache::is_not_found(&err) => {
                        crate::metrics::observe_image_cache("sprite", "miss");
                    }
                    Err(err) => return Err(err),
                }
            }
            let (data, content_type) = fetch_thumbnail(&session, &url)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(cache) = &state_clone.image_cache {
                let mut meta = HashMap::new();
                meta.insert("source-url".to_string(), url.clone());
                if let Err(err) = cache
                    .put_with_meta(
                        &key_clone,
                        data.clone(),
                        &content_type,
                        &meta,
                        IMMUTABLE_CACHE_CONTROL,
                    )
                    .await
                {
                    crate::log_event!(
                        Error,
                        "sprite store failed",
                        "key" => &key_clone[..key_clone.len().min(16)],
                        "error" => err
                    );
                }
            }
            Ok(data)
        })
        .await
        .map_err(|_| "sprite fetch timed out".to_string())??;
        Ok(result)
    })
    .await
    .map(|arc| (*arc).clone())
}

async fn load_or_crop_thumbnail(
    state: &SharedState,
    user_id: Uuid,
    session: &UserSession,
    sprite_url: &str,
    rect: CropRect,
) -> Result<Vec<u8>, String> {
    let flight_key = format!("{user_id}|crop:{}", digest_crop(sprite_url, rect));
    let state_clone = state.clone();
    let session = session.clone();
    let url = sprite_url.to_string();
    flight_run(&CROP_GROUP, flight_key, move || async move {
        let result = tokio::time::timeout(Duration::from_secs(60), async {
            let crop_key = imagecache::crop_cache_key(&url, rect.x, rect.y, rect.w, rect.h);
            if let Some(cache) = &state_clone.image_cache {
                match cache.get(&crop_key).await {
                    Ok((data, _)) => {
                        crate::metrics::observe_image_cache("page_crop", "hit");
                        return Ok::<Vec<u8>, String>(data);
                    }
                    Err(err) if imagecache::is_not_found(&err) => {
                        crate::metrics::observe_image_cache("page_crop", "miss");
                    }
                    Err(err) => {
                        crate::log_event!(
                            Warn,
                            "crop cache read failed; recomputing",
                            "key" => &crop_key[..crop_key.len().min(16)],
                            "error" => err
                        );
                    }
                }
            }
            let sprite = load_or_fetch_sprite(&state_clone, user_id, &session, &url).await?;
            let crop = crop_sprite_rgba(&state_clone, &url, &sprite, rect).await?;
            if let Some(cache) = &state_clone.image_cache {
                let mut meta = HashMap::new();
                meta.insert("source-url".to_string(), url.clone());
                if let Err(err) = cache
                    .put_with_meta(
                        &crop_key,
                        crop.clone(),
                        "image/webp",
                        &meta,
                        IMMUTABLE_CACHE_CONTROL,
                    )
                    .await
                {
                    crate::log_event!(
                        Error,
                        "crop store failed",
                        "key" => &crop_key[..crop_key.len().min(16)],
                        "error" => err
                    );
                }
            }
            Ok(crop)
        })
        .await
        .map_err(|_| "crop timed out".to_string())??;
        Ok(result)
    })
    .await
    .map(|arc| (*arc).clone())
}

fn thumb_rect(thumb: &crate::models::GalleryPageThumb) -> CropRect {
    CropRect {
        x: thumb.x,
        y: thumb.y,
        w: thumb.width,
        h: thumb.height,
    }
}

async fn crop_live(
    state: &SharedState,
    user_id: Uuid,
    session: &UserSession,
    sprite_url: &str,
    rect: CropRect,
) -> Result<Vec<u8>, String> {
    let flight_key = format!("{user_id}|live:{}", digest_crop(sprite_url, rect));
    let state_clone = state.clone();
    let session = session.clone();
    let url = sprite_url.to_string();
    flight_run(&PAGE_THUMB_LIVE_GROUP, flight_key, move || async move {
        let result = tokio::time::timeout(Duration::from_secs(60), async {
            let shared = resolve_live_sprite(&state_clone, user_id, &session, &url).await?;
            crop_decoded_sprite(&state_clone, shared, rect).await
        })
        .await
        .map_err(|_| "crop request timed out".to_string())??;
        Ok(result)
    })
    .await
    .map(|arc| (*arc).clone())
}

async fn resolve_live_rect(
    _state: &SharedState,
    _user_id: Uuid,
    session: &UserSession,
    req: &PageThumbRequest,
) -> Result<(String, CropRect, bool), ApiError> {
    if !req.by_index {
        return Ok((req.sprite_url.clone(), req.rect, true));
    }
    let url = gallery_url(session, req.gallery_id, &req.token);
    let (thumb, found) =
        crate::exhentai::scrape_gallery_page_thumb_cached(session, &url, req.index)
            .await
            .map_err(|e| ApiError::bad_gateway(format!("resolve page thumbnail failed: {e}")))?;
    if !found {
        return Err(ApiError::not_found("page thumbnail not found"));
    }
    Ok((thumb.sprite_url.clone(), thumb_rect(&thumb), true))
}

fn webp_response(data: Vec<u8>, cache_control: &'static str) -> Response {
    let mut resp = Response::new(Body::from(data));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/webp"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    resp
}

pub async fn handle_page_thumbnail(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let req = parse_page_thumb_request(&params)?;
    let session = upstream_session(&state, principal.id).await?;
    let (sprite_url, rect, found) = resolve_live_rect(&state, principal.id, &session, &req).await?;
    if !found {
        return Err(ApiError::not_found("page thumbnail not found"));
    }
    match crop_live(&state, principal.id, &session, &sprite_url, rect).await {
        Ok(data) => Ok(webp_response(data, THUMBNAIL_CACHE_CONTROL)),
        Err(err) => {
            if is_bounds_error(&err) {
                Err(ApiError::bad_request(err))
            } else {
                crate::log_event!(Error, "page-thumbnail crop failed", "url" => crate::exhentai::sanitize_url(&sprite_url), "error" => err);
                Err(ApiError::bad_gateway(format!(
                    "crop page thumbnail failed: {err}"
                )))
            }
        }
    }
}

async fn load_cached_index_thumbnail(
    state: &SharedState,
    user_id: Uuid,
    session: &UserSession,
    req: &PageThumbRequest,
) -> Result<Vec<u8>, String> {
    let flight_key = format!("{user_id}/{}:{}:{}", req.gallery_id, req.token, req.index);
    let state_clone = state.clone();
    let session = session.clone();
    let req_clone = req.clone();
    flight_run(&PAGE_THUMB_CACHED_GROUP, flight_key, move || async move {
        let result = tokio::time::timeout(Duration::from_secs(120), async {
            let (thumb, found) = super::gallery_pages::resolve_gallery_page_thumb(
                &state_clone,
                user_id,
                req_clone.gallery_id,
                &req_clone.token,
                req_clone.index,
            )
            .await?;
            if !found {
                return Err("page thumbnail not found".to_string());
            }
            let expired_url = thumb.sprite_url.clone();
            let rect = thumb_rect(&thumb);
            match load_or_crop_thumbnail(&state_clone, user_id, &session, &expired_url, rect).await {
                Ok(data) => return Ok(data),
                Err(err) if is_expired_sprite_error(&err) => {
                    crate::log_event!(Info, "cached sprite expired; refreshing gallery cache", "id" => req_clone.gallery_id, "token" => &req_clone.token, "index" => req_clone.index);
                    let refresh_state = state_clone.clone();
                    let token = req_clone.token.clone();
                    let _ = tokio::time::timeout(
                        Duration::from_secs(30),
                        super::gallery_pages::refresh_pages_sync(
                            refresh_state,
                            user_id,
                            req_clone.gallery_id,
                            token,
                        ),
                    )
                    .await;
                }
                Err(err) => return Err(err),
            }
            let mut new_thumb = thumb;
            if let Ok((refreshed, true)) = super::gallery_pages::resolve_gallery_page_thumb(
                &state_clone,
                user_id,
                req_clone.gallery_id,
                &req_clone.token,
                req_clone.index,
            )
            .await
            {
                new_thumb = refreshed;
            }
            if new_thumb.sprite_url == expired_url {
                let url = gallery_url(&session, req_clone.gallery_id, &req_clone.token);
                match crate::exhentai::scrape_gallery_page_thumb(
                    &session,
                    &url,
                    req_clone.index,
                )
                .await
                {
                    Ok((fresh, true)) => {
                        super::gallery_pages::backfill_thumbnail(
                            &state_clone,
                            req_clone.gallery_id,
                            &req_clone.token,
                            req_clone.index,
                            &fresh,
                        )
                        .await;
                        new_thumb = fresh;
                    }
                    Ok(_) => {}
                    Err(err) => {
                        crate::log_event!(Warn, "sprite expiry fresh scrape failed", "id" => req_clone.gallery_id, "error" => err.to_string());
                    }
                }
            }
            if new_thumb.sprite_url == expired_url {
                return Err(format!("HTTP 404: {}", "sprite expired"));
            }
            load_or_crop_thumbnail(
                &state_clone,
                user_id,
                &session,
                &new_thumb.sprite_url,
                thumb_rect(&new_thumb),
            )
            .await
        })
        .await
        .map_err(|_| "page thumbnail flow timed out".to_string())??;
        Ok(result)
    })
    .await
    .map(|arc| (*arc).clone())
}

pub async fn handle_cached_page_thumbnail(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let req = parse_page_thumb_request(&params)?;
    if state.image_cache.is_none() {
        return handle_page_thumbnail(State(state), Extension(principal), Query(params)).await;
    }
    let session = upstream_session_short(&state, principal.id).await?;
    let result = if req.by_index {
        load_cached_index_thumbnail(&state, principal.id, &session, &req).await
    } else {
        load_or_crop_thumbnail(&state, principal.id, &session, &req.sprite_url, req.rect).await
    };
    match result {
        Ok(data) => Ok(webp_response(data, IMMUTABLE_CACHE_CONTROL)),
        Err(err) => {
            if err == "page thumbnail not found" {
                Err(ApiError::not_found("page thumbnail not found"))
            } else if is_bounds_error(&err) {
                Err(ApiError::bad_request(err))
            } else {
                crate::log_event!(Error, "cached page-thumbnail failed", "id" => req.gallery_id, "index" => req.index, "error" => err);
                Err(ApiError::bad_gateway(format!(
                    "crop page thumbnail failed: {err}"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sprite() -> Arc<CachedSprite> {
        Arc::new(CachedSprite::new(1, 1, vec![0, 0, 0, 0]))
    }

    #[test]
    fn default_cache_ttl_and_capacity_match_policy() {
        let cache = DecodedSpriteCache::default();
        let inner = cache.inner.lock().expect("cache lock");
        assert_eq!(inner.ttl, Duration::from_secs(60));
        assert_eq!(inner.max_entries, 4);
    }

    #[test]
    fn cache_is_bounded_by_entries_and_ttl() {
        let cache = DecodedSpriteCache::new(Duration::from_millis(20), 2);
        cache.put("a".into(), sprite());
        cache.put("b".into(), sprite());
        assert_eq!(cache.len(), 2);
        cache.put("c".into(), sprite());
        assert_eq!(cache.len(), 2);
        assert!(cache.get("a").is_none());
        assert!(cache.get("b").is_some());
        std::thread::sleep(Duration::from_millis(30));
        assert!(cache.get("b").is_none());
    }

    #[test]
    fn thumbnail_request_parsing_enforces_bounds_and_allowlists() {
        let mut params = HashMap::new();
        for (key, value) in [
            ("url", "https://cdn.hath.network/a.webp"),
            ("x", "0"),
            ("y", "10"),
            ("w", "4096"),
            ("h", "1"),
        ] {
            params.insert(key.to_string(), value.to_string());
        }
        let req = parse_page_thumb_request(&params).expect("valid direct request");
        assert!(!req.by_index);
        assert_eq!(req.sprite_url, "https://cdn.hath.network/a.webp");
        assert_eq!(
            req.rect,
            CropRect {
                x: 0,
                y: 10,
                w: 4096,
                h: 1
            }
        );
        for (key, bad) in [
            ("w", "0"),
            ("h", "4097"),
            ("x", "-1"),
            ("y", ""),
            ("w", "abc"),
            ("url", "https://localhost/a.webp"),
            ("url", "https://evil.example/a.webp"),
        ] {
            let mut bad_params = params.clone();
            bad_params.insert(key.to_string(), bad.to_string());
            assert!(
                parse_page_thumb_request(&bad_params).is_err(),
                "{key}={bad:?} must be rejected"
            );
        }
        let mut indexed = HashMap::new();
        indexed.insert("id".to_string(), "123".to_string());
        indexed.insert("token".to_string(), "tok".to_string());
        indexed.insert("index".to_string(), "4".to_string());
        let req = parse_page_thumb_request(&indexed).expect("index request");
        assert!(req.by_index);
        assert_eq!(req.gallery_id, 123);
        assert_eq!(req.index, 4);
        for (key, value) in [("index", "-1"), ("index", ""), ("id", "x"), ("token", "")] {
            let mut bad = indexed.clone();
            bad.insert(key.to_string(), value.to_string());
            assert!(parse_page_thumb_request(&bad).is_err(), "{key}={value:?}");
        }
    }

    #[test]
    fn error_classifiers_match_historical_sprite_expiry_flow() {
        assert!(is_bounds_error("crop rectangle out of bounds: x"));
        assert!(!is_bounds_error("decorate failed"));
        assert!(is_expired_sprite_error(
            "request failed: HTTP 404: not found"
        ));
        assert!(!is_expired_sprite_error("request failed: HTTP 500"));
        let rect = CropRect {
            x: 1,
            y: 2,
            w: 3,
            h: 4,
        };
        assert_eq!(
            digest_crop("https://cdn.hath.network/s.webp", rect),
            imagecache::sha256_hex("https://cdn.hath.network/s.webp|1|2|3|4")
        );
    }
}
