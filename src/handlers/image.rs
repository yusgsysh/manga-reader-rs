//! Live and cached image proxies (`/api/image/*`, `/api/image-cache/*`).

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Extension;
use futures_util::StreamExt;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::http::{ApiError, ApiResult};
use crate::imagecache;
use crate::usercookie::UserSession;

use super::common::upstream_session;
use super::singleflight::{run as flight_run, FlightMap};

pub const THUMBNAIL_CACHE_CONTROL: &str = "private, max-age=3600";
pub const LIVE_IMAGE_CACHE_CONTROL: &str = "private, max-age=3600";
pub const IMMUTABLE_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";
const MAX_THUMBNAIL_RETRIES: usize = 2;
const PAGE_FETCH_RETRY_DELAY: Duration = Duration::from_millis(500);
const PAGE_IMAGE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct ImageResult {
    pub data: Vec<u8>,
    pub content_type: String,
    pub cache_hit: bool,
    pub stored: bool,
}

static IMAGE_GROUP: FlightMap<ImageResult> = LazyLock::new(|| Mutex::new(HashMap::new()));
static LIVE_THUMBNAIL_GROUP: FlightMap<(Vec<u8>, String)> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn query_url(params: &HashMap<String, String>) -> String {
    params.get("url").cloned().unwrap_or_default()
}

pub async fn fetch_thumbnail(
    session: &UserSession,
    thumbnail_url: &str,
) -> Result<(Vec<u8>, String), crate::exhentai::ExError> {
    let mut result = crate::exhentai::proxy_image(session, thumbnail_url).await;
    match &result {
        Ok(_) => return result,
        Err(err) if err.is_permanent() => return result,
        Err(_) => {}
    }
    for _ in 0..MAX_THUMBNAIL_RETRIES {
        crate::metrics::observe_upstream_retry(
            crate::metrics::endpoint(thumbnail_url),
            "thumbnail",
        );
        tokio::time::sleep(PAGE_FETCH_RETRY_DELAY).await;
        result = crate::exhentai::proxy_image(session, thumbnail_url).await;
        match &result {
            Ok(_) => return result,
            Err(err) if err.is_permanent() => return result,
            Err(_) => {}
        }
    }
    result
}

async fn write_cached_stream(
    state: &SharedState,
    key: &str,
    metric_kind: &str,
) -> Option<Response> {
    let cache = state.image_cache.as_ref()?;
    let mut stream = match cache.get_stream(key).await {
        Ok(stream) => stream,
        Err(_) => return None,
    };
    crate::metrics::observe_image_cache(metric_kind, "hit");
    let content_type = if stream.content_type.is_empty() {
        "application/octet-stream".to_string()
    } else {
        stream.content_type.clone()
    };
    let size = stream.size;
    let body = async_stream::stream! {
        while let Some(item) = stream.next().await {
            yield item.map_err(std::io::Error::other);
        }
    };
    let mut resp = Response::new(Body::from_stream(body));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
    );
    if let Ok(v) = HeaderValue::from_str(&content_type) {
        headers.insert(header::CONTENT_TYPE, v);
    }
    if size > 0 {
        if let Ok(v) = HeaderValue::from_str(&size.to_string()) {
            headers.insert(header::CONTENT_LENGTH, v);
        }
    }
    Some(resp)
}

pub async fn handle_thumbnail_live_inner(
    state: &SharedState,
    user_id: Uuid,
    params: &HashMap<String, String>,
) -> ApiResult {
    let raw_url = query_url(params);
    if raw_url.is_empty() {
        return Err(ApiError::bad_request("missing url parameter"));
    }
    crate::exhentai::validate_thumbnail_url(&raw_url).map_err(ApiError::bad_request)?;
    let session = upstream_session(state, user_id).await?;
    let flight_key = format!("{user_id}|live-thumb:{raw_url}");
    let session_clone = session.clone();
    let url = raw_url.clone();
    let fetched = flight_run(&LIVE_THUMBNAIL_GROUP, flight_key, move || async move {
        tokio::time::timeout(PAGE_IMAGE_TIMEOUT, fetch_thumbnail(&session_clone, &url))
            .await
            .map_err(|_| "request timed out".to_string())?
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| ApiError::bad_gateway(format!("download thumbnail failed: {e}")))?;
    let (data, content_type) = (*fetched).clone();
    let mut resp = Response::new(Body::from(data));
    *resp.status_mut() = StatusCode::OK;
    if let Ok(v) = HeaderValue::from_str(&content_type) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(THUMBNAIL_CACHE_CONTROL),
    );
    Ok(resp)
}

pub async fn handle_thumbnail(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    handle_thumbnail_live_inner(&state, principal.id, &params).await
}

async fn load_or_fetch_thumbnail(
    state: &SharedState,
    user_id: Uuid,
    key: &str,
    raw_url: &str,
) -> Result<ImageResult, String> {
    let session = state.user_cookies.client(user_id).await?;
    let cache = state.image_cache.clone();
    let flight_key = format!("{user_id}|{key}");
    let key_owned = key.to_string();
    let url_owned = raw_url.to_string();
    flight_run(&IMAGE_GROUP, flight_key, move || async move {
        let cache = cache.ok_or_else(|| "image cache not configured".to_string())?;
        let flight = tokio::time::timeout(Duration::from_secs(60), async {
            match cache.get(&key_owned).await {
                Ok((data, content_type)) => {
                    crate::metrics::observe_image_cache("thumbnail", "hit");
                    return Ok(ImageResult {
                        data,
                        content_type,
                        cache_hit: true,
                        stored: true,
                    });
                }
                Err(err) if imagecache::is_not_found(&err) => {
                    crate::metrics::observe_image_cache("thumbnail", "miss");
                }
                Err(err) => return Err(err),
            }
            let (data, content_type) = fetch_thumbnail(&session, &url_owned)
                .await
                .map_err(|e| e.to_string())?;
            let mut meta = HashMap::new();
            meta.insert("source-url".to_string(), url_owned.clone());
            let stored = match cache
                .put_with_meta(&key_owned, data.clone(), &content_type, &meta, IMMUTABLE_CACHE_CONTROL)
                .await
            {
                Ok(()) => true,
                Err(err) => {
                    crate::log_event!(Error, "cached-thumbnail store failed", "key" => &key_owned[..key_owned.len().min(16)], "error" => err);
                    false
                }
            };
            Ok(ImageResult {
                data,
                content_type,
                cache_hit: false,
                stored,
            })
        })
        .await
        .map_err(|_| "thumbnail fetch timed out".to_string())??;
        Ok(flight)
    })
    .await
    .map(|arc| (*arc).clone())
}

pub async fn handle_cached_thumbnail(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let raw_url = query_url(&params);
    if raw_url.is_empty() {
        return Err(ApiError::bad_request("missing url parameter"));
    }
    crate::exhentai::validate_thumbnail_url(&raw_url).map_err(ApiError::bad_request)?;
    if state.image_cache.is_none() {
        return handle_thumbnail_live_inner(&state, principal.id, &params).await;
    }
    let key = imagecache::thumbnail_cache_key(&raw_url);
    if let Some(resp) = write_cached_stream(&state, &key, "thumbnail").await {
        return Ok(resp);
    }
    let result = load_or_fetch_thumbnail(&state, principal.id, &key, &raw_url)
        .await
        .map_err(|err| {
            if imagecache::is_not_found(&err) {
                ApiError::not_found("thumbnail not found")
            } else {
                ApiError::bad_gateway(format!("download thumbnail failed: {err}"))
            }
        })?;
    let mut resp = Response::new(Body::from(result.data));
    *resp.status_mut() = StatusCode::OK;
    if let Ok(v) = HeaderValue::from_str(&result.content_type) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
    );
    Ok(resp)
}

async fn load_or_fetch_image(
    state: &SharedState,
    user_id: Uuid,
    key: &str,
    page_url: &str,
) -> Result<ImageResult, String> {
    let session = state.user_cookies.client(user_id).await?;
    let cache = state.image_cache.clone();
    let flight_key = format!("{user_id}|{key}");
    let key_owned = key.to_string();
    let page_owned = page_url.to_string();
    let state_clone = state.clone();
    flight_run(&IMAGE_GROUP, flight_key, move || async move {
        let cache = cache.ok_or_else(|| "image cache not configured".to_string())?;
        let flight = tokio::time::timeout(Duration::from_secs(60), async {
            match cache.get(&key_owned).await {
                Ok((data, content_type)) => {
                    crate::metrics::observe_image_cache("page_image", "hit");
                    return Ok(ImageResult {
                        data,
                        content_type,
                        cache_hit: true,
                        stored: true,
                    });
                }
                Err(err) if imagecache::is_not_found(&err) => {
                    crate::metrics::observe_image_cache("page_image", "miss");
                }
                Err(err) => return Err(err),
            }
            let (data, content_type) = match crate::exhentai::fetch_page_image(&session, &page_owned).await {
                Ok(v) => v,
                Err(err) => {
                    if err.is_permanent() {
                        super::gallery_pages::refresh_pages_after_permanent_failure(
                            state_clone,
                            user_id,
                            &page_owned,
                        )
                        .await;
                    }
                    return Err(err.to_string());
                }
            };
            let stored = match cache
                .put(&key_owned, data.clone(), &content_type, IMMUTABLE_CACHE_CONTROL)
                .await
            {
                Ok(()) => true,
                Err(err) => {
                    crate::log_event!(Error, "cached-image store failed", "key" => &key_owned[..key_owned.len().min(16)], "error" => err);
                    false
                }
            };
            Ok(ImageResult {
                data,
                content_type,
                cache_hit: false,
                stored,
            })
        })
        .await
        .map_err(|_| "image fetch timed out".to_string())??;
        Ok(flight)
    })
    .await
    .map(|arc| (*arc).clone())
}

pub async fn handle_page_image_live_inner(
    state: &SharedState,
    user_id: Uuid,
    params: &HashMap<String, String>,
) -> ApiResult {
    let page_url = query_url(params);
    if page_url.is_empty() {
        return Err(ApiError::bad_request("missing url parameter"));
    }
    crate::exhentai::validate_page_url(&page_url).map_err(ApiError::bad_request)?;
    let session = upstream_session(state, user_id).await?;
    let stream = tokio::time::timeout(
        PAGE_IMAGE_TIMEOUT,
        crate::exhentai::fetch_page_image_stream(&session, &page_url),
    )
    .await
    .map_err(|_| ApiError::bad_gateway("download image failed: request timed out"))?
    .map_err(|e| ApiError::bad_gateway(format!("download image failed: {e}")))?;
    let content_type = stream.content_type.clone();
    let size = stream.size;
    let body_stream = stream.into_stream();
    let body = async_stream::stream! {
        let mut s = std::pin::pin!(body_stream);
        while let Some(item) = s.next().await {
            yield item.map_err(|e| std::io::Error::other(e.to_string()));
        }
    };
    let mut resp = Response::new(Body::from_stream(body));
    *resp.status_mut() = StatusCode::OK;
    if !content_type.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&content_type) {
            resp.headers_mut().insert(header::CONTENT_TYPE, v);
        }
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(LIVE_IMAGE_CACHE_CONTROL),
    );
    if size > 0 && size <= crate::exhentai::MAX_IMAGE_BYTES as i64 {
        if let Ok(v) = HeaderValue::from_str(&size.to_string()) {
            resp.headers_mut().insert(header::CONTENT_LENGTH, v);
        }
    }
    Ok(resp)
}

pub async fn handle_page_image(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    handle_page_image_live_inner(&state, principal.id, &params).await
}

pub async fn handle_cached_image(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let page_url = query_url(&params);
    if page_url.is_empty() {
        return Err(ApiError::bad_request("missing url parameter"));
    }
    crate::exhentai::validate_page_url(&page_url).map_err(ApiError::bad_request)?;
    if state.image_cache.is_none() {
        return handle_page_image_live_inner(&state, principal.id, &params).await;
    }
    let key = imagecache::image_cache_key(&page_url);
    if let Some(resp) = write_cached_stream(&state, &key, "page_image").await {
        return Ok(resp);
    }
    let result = load_or_fetch_image(&state, principal.id, &key, &page_url)
        .await
        .map_err(|err| {
            if imagecache::is_not_found(&err) {
                ApiError::not_found("image not found")
            } else {
                ApiError::bad_gateway(format!("download image failed: {err}"))
            }
        })?;
    let mut resp = Response::new(Body::from(result.data));
    *resp.status_mut() = StatusCode::OK;
    if let Ok(v) = HeaderValue::from_str(&result.content_type) {
        resp.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
    );
    Ok(resp)
}
