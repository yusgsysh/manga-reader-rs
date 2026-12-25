//! Streaming gallery page list: shared detached walk, NDJSON streams and the
//! cache read-through / stale-while-revalidate refresh helpers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Extension;
use bytes::Bytes;
use serde_json::json;
use tokio::sync::{mpsc, watch, Mutex, Notify};
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::gallerycache;
use crate::http::{ApiError, ApiResult};
use crate::models::GalleryPageThumb;

use super::common::{
    gallery_url, parse_gallery_path, record_upsert, upstream_session, ENTITY_GALLERY_CACHE,
};

pub const GALLERY_PAGES_HARD_CAP: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
struct StreamState {
    page_urls: Vec<String>,
    thumbnails: Vec<GalleryPageThumb>,
    total: i64,
    done: bool,
    error: Option<String>,
}

pub struct PagesStream {
    state: Mutex<StreamState>,
    notify: Notify,
    finished: AtomicBool,
}

impl PagesStream {
    fn new() -> Self {
        Self {
            state: Mutex::new(StreamState::default()),
            notify: Notify::new(),
            finished: AtomicBool::new(false),
        }
    }

    pub async fn append(
        &self,
        total: i64,
        page_urls: Vec<String>,
        thumbnails: Vec<GalleryPageThumb>,
    ) {
        {
            let mut st = self.state.lock().await;
            if total > 0 {
                st.total = total;
            }
            st.page_urls.extend(page_urls);
            st.thumbnails.extend(thumbnails);
        }
        self.notify.notify_waiters();
    }

    pub async fn finish(&self, error: Option<String>) {
        {
            let mut st = self.state.lock().await;
            st.done = true;
            st.error = error;
        }
        self.finished.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    pub async fn wait_for_start(&self) -> Option<String> {
        loop {
            let notified = self.notify.notified();
            {
                let st = self.state.lock().await;
                if !st.page_urls.is_empty() || st.done {
                    return if st.page_urls.is_empty() {
                        Some(
                            st.error
                                .clone()
                                .unwrap_or_else(|| "empty page list".to_string()),
                        )
                    } else {
                        None
                    };
                }
            }
            notified.await;
        }
    }

    pub async fn total(&self) -> i64 {
        self.state.lock().await.total
    }

    pub async fn drain<F, C>(
        &self,
        mut cursor: usize,
        cancel: C,
        mut emit: F,
    ) -> (usize, Option<String>)
    where
        F: FnMut(i64, Vec<String>, Vec<GalleryPageThumb>) -> Result<(), String>,
        C: std::future::Future<Output = ()>,
    {
        let mut cancel = std::pin::pin!(cancel);
        loop {
            let notified = self.notify.notified();
            {
                let st = self.state.lock().await;
                if cursor < st.page_urls.len() {
                    let urls = st.page_urls[cursor..].to_vec();
                    let thumbs = st.thumbnails[cursor..].to_vec();
                    let total = st.total;
                    cursor = st.page_urls.len();
                    drop(st);
                    if let Err(err) = emit(total, urls, thumbs) {
                        return (cursor, Some(err));
                    }
                    continue;
                }
                if st.done {
                    return (cursor, st.error.clone());
                }
            }
            tokio::select! {
                _ = notified => {}
                _ = &mut cancel => {
                    return (cursor, Some("request cancelled".to_string()));
                }
            }
        }
    }
}

pub struct PagesHub {
    streams: Mutex<HashMap<String, Arc<PagesStream>>>,
}

impl PagesHub {
    fn new() -> Self {
        Self {
            streams: Mutex::new(HashMap::new()),
        }
    }

    pub async fn acquire(&self, key: &str) -> (Arc<PagesStream>, bool) {
        let mut map = self.streams.lock().await;
        if let Some(stream) = map.get(key) {
            if !stream.is_finished() {
                return (stream.clone(), false);
            }
        }
        let stream = Arc::new(PagesStream::new());
        map.insert(key.to_string(), stream.clone());
        (stream, true)
    }

    pub async fn release(&self, key: &str, stream: &Arc<PagesStream>) {
        let mut map = self.streams.lock().await;
        if let Some(existing) = map.get(key) {
            if Arc::ptr_eq(existing, stream) {
                map.remove(key);
            }
        }
    }
}

static PAGES_HUB: LazyLock<PagesHub> = LazyLock::new(PagesHub::new);
type FillFlight = watch::Receiver<Option<Result<(), String>>>;
static FILL_GROUP: LazyLock<Mutex<HashMap<String, FillFlight>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn pages_hub() -> &'static PagesHub {
    &PAGES_HUB
}

fn walk_key(user_id: Uuid, gallery_id: i64, token: &str) -> String {
    format!("{user_id}/{gallery_id}:{token}")
}

async fn acquire_and_start(
    state: &SharedState,
    user_id: Uuid,
    gallery_id: i64,
    token: String,
    fresh: bool,
) -> Arc<PagesStream> {
    let key = walk_key(user_id, gallery_id, &token);
    let (stream, leader) = pages_hub().acquire(&key).await;
    if leader {
        let state = state.clone();
        let stream_clone = stream.clone();
        let key_clone = key.clone();
        let token_clone = token.clone();
        tokio::spawn(async move {
            let result: Result<(), String> = async {
                let session = state
                    .user_cookies
                    .client(user_id)
                    .await
                    .map_err(|e| format!("upstream session unavailable: {e}"))?;
                if fresh {
                    crate::exhentai::invalidate_fetch_mode(&session, "PAGES");
                }
                let url = gallery_url(&session, gallery_id, &token_clone);
                let stream_emit = stream_clone.clone();
                let walk = crate::exhentai::walk_gallery_pages(&session, &url, move |batch| {
                    let stream_emit = stream_emit.clone();
                    async move {
                        stream_emit
                            .append(batch.total, batch.page_urls, batch.thumbnails)
                            .await;
                        Ok(())
                    }
                });
                match tokio::time::timeout(GALLERY_PAGES_HARD_CAP, walk).await {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(err)) => Err(err.to_string()),
                    Err(_) => Err("gallery pages scrape timed out".to_string()),
                }
            }
            .await;
            stream_clone.finish(result.err()).await;
            pages_hub().release(&key_clone, &stream_clone).await;
        });
    }
    stream
}

/// Scrapes the shared walk, optionally forwards batches to `emit`, and (when
/// `cache` is true) replaces gallery_cache pages/thumbnails only on a verified
/// complete walk.
async fn finalize_stream(
    state: &SharedState,
    stream: &PagesStream,
    gallery_id: i64,
    token: &str,
    cache: bool,
    emit: Option<mpsc::UnboundedSender<PageEvent>>,
) -> (usize, Option<String>) {
    let mut page_urls: Vec<String> = Vec::new();
    let mut thumbnails: Vec<GalleryPageThumb> = Vec::new();
    let mut total = 0i64;
    let emit_clone = emit.clone();
    let (count, error) = stream
        .drain(0, std::future::pending::<()>(), |t, urls, thumbs| {
            total = t;
            page_urls.extend(urls.iter().cloned());
            thumbnails.extend(thumbs.iter().cloned());
            if let Some(tx) = &emit_clone {
                let _ = tx.send(PageEvent::Batch {
                    total: t,
                    page_urls: urls,
                    thumbnails: thumbs,
                });
            }
            Ok(())
        })
        .await;

    let mut terminal_error = error;
    if terminal_error.is_none() && (total <= 0 || count as i64 != total) {
        terminal_error = Some(format!(
            "incomplete page list: got {} pages, want {}",
            count, total
        ));
    }
    if terminal_error.is_none() && cache {
        let pages_err = gallerycache::replace_pages(&state.db, gallery_id, token, &page_urls).await;
        let thumb_err =
            gallerycache::replace_thumbnails(&state.db, gallery_id, token, &thumbnails).await;
        if let Err(err) = &pages_err {
            crate::log_event!(Warn, "gallery cache pages replace failed", "id" => gallery_id, "error" => err);
        }
        if let Err(err) = &thumb_err {
            crate::log_event!(Warn, "gallery cache thumbnails replace failed", "id" => gallery_id, "error" => err);
        }
        if pages_err.is_ok() || thumb_err.is_ok() {
            record_upsert(state, Uuid::nil(), ENTITY_GALLERY_CACHE, gallery_id, token).await;
        }
    }
    if let Some(tx) = &emit {
        let _ = tx.send(PageEvent::Terminal {
            error: terminal_error.clone(),
            total: count,
        });
    }
    (count, terminal_error)
}

async fn scrape_run(
    state: &SharedState,
    user_id: Uuid,
    gallery_id: i64,
    token: &str,
    cache: bool,
    emit: Option<mpsc::UnboundedSender<PageEvent>>,
) -> (usize, Option<String>) {
    let stream = acquire_and_start(state, user_id, gallery_id, token.to_string(), true).await;
    finalize_stream(state, &stream, gallery_id, token, cache, emit).await
}

#[derive(Debug, Clone)]
pub enum PageEvent {
    Batch {
        total: i64,
        page_urls: Vec<String>,
        thumbnails: Vec<GalleryPageThumb>,
    },
    Terminal {
        error: Option<String>,
        total: usize,
    },
}

pub async fn scrape_and_cache_shared(
    state: &SharedState,
    user_id: Uuid,
    gallery_id: i64,
    token: &str,
    emit: Option<mpsc::UnboundedSender<PageEvent>>,
) -> Result<(usize, String), String> {
    let (count, err) = scrape_run(state, user_id, gallery_id, token, true, emit).await;
    match (count, err) {
        (_, Some(e)) => Err(e),
        (c, None) => Ok((c, token.to_string())),
    }
}

fn ndjson_line(value: &serde_json::Value) -> Bytes {
    let mut line = serde_json::to_vec(value).unwrap_or_default();
    line.push(b'\n');
    Bytes::from(line)
}

fn meta_line(id: &str, token: &str, total: i64) -> Bytes {
    ndjson_line(&json!({"type":"meta","id":id,"token":token,"total":total}))
}

fn page_lines(urls: &[String], thumbs: &[GalleryPageThumb], written: &mut i64) -> Vec<Bytes> {
    let mut out = Vec::with_capacity(urls.len());
    for (i, url) in urls.iter().enumerate() {
        let index = *written + i as i64;
        let thumb = thumbs.get(i).filter(|t| !t.sprite_url.is_empty());
        let line = match thumb {
            Some(t) => json!({"type":"page","page_url":url,"index":index,"thumbnail":t}),
            None => json!({"type":"page","page_url":url,"index":index}),
        };
        out.push(ndjson_line(&line));
    }
    *written += urls.len() as i64;
    out
}

fn done_line(total: usize) -> Bytes {
    ndjson_line(&json!({"type":"done","total":total}))
}

fn error_line(error: &str) -> Bytes {
    ndjson_line(&json!({"type":"error","error":error}))
}

fn ndjson_response(body: Body) -> Response {
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

fn body_from_events(id: String, token: String, mut rx: mpsc::UnboundedReceiver<PageEvent>) -> Body {
    let stream = async_stream::stream! {
        let mut meta_sent = false;
        let mut written = 0i64;
        while let Some(ev) = rx.recv().await {
            match ev {
                PageEvent::Batch { total, page_urls, thumbnails } => {
                    if !meta_sent {
                        yield Ok::<Bytes, std::io::Error>(meta_line(&id, &token, total));
                        meta_sent = true;
                    }
                    for line in page_lines(&page_urls, &thumbnails, &mut written) {
                        yield Ok(line);
                    }
                }
                PageEvent::Terminal { error, total } => {
                    match error {
                        Some(err) => yield Ok(error_line(&format!("fetch gallery pages failed: {err}"))),
                        None => yield Ok(done_line(total)),
                    }
                    break;
                }
            }
        }
    };
    Body::from_stream(stream)
}

fn replay_body(
    id: String,
    token: String,
    page_urls: Vec<String>,
    thumbnails: Vec<GalleryPageThumb>,
) -> Body {
    let stream = async_stream::stream! {
        let total = page_urls.len() as i64;
        yield Ok::<Bytes, std::io::Error>(meta_line(&id, &token, total));
        let mut written = 0i64;
        for line in page_lines(&page_urls, &thumbnails, &mut written) {
            yield Ok(line);
        }
        yield Ok(done_line(page_urls.len()));
    };
    Body::from_stream(stream)
}

pub async fn handle_gallery_pages(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let (tx, rx) = mpsc::unbounded_channel();
    let state_clone = state.clone();
    let token_clone = token.clone();
    let uid = principal.id;
    // Wait for the first batch (or an early failure) before committing status.
    let stream = acquire_and_start(&state_clone, uid, gallery_id, token_clone.clone(), false).await;
    if let Some(err) = stream.wait_for_start().await {
        return Err(ApiError::bad_gateway(format!(
            "fetch gallery pages failed: {err}"
        )));
    }
    let stream2 = stream.clone();
    tokio::spawn(async move {
        let _ = finalize_stream(
            &state_clone,
            &stream2,
            gallery_id,
            &token_clone,
            false,
            Some(tx),
        )
        .await;
    });
    Ok(ndjson_response(body_from_events(id, token, rx)))
}

pub async fn handle_cached_gallery_pages(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let uid = principal.id;
    let row = gallerycache::get(&state.db, gallery_id, &token)
        .await
        .map_err(|e| ApiError::internal(format!("read gallery cache failed: {e}")))?;
    if let Some(row) = row {
        if !row.pages.is_empty() {
            crate::metrics::observe_gallery_cache("pages", "hit");
            let body = replay_body(id, token.clone(), row.pages.clone(), row.thumbnails.clone());
            let stale = row
                .pages_fetched_at
                .map(|t| chrono::Utc::now() - t > chrono::Duration::hours(1))
                .unwrap_or(true);
            if stale {
                let state_clone = state.clone();
                let token_clone = token.clone();
                let cached = row.pages.len();
                tokio::spawn(async move {
                    verify_cached_page_count(state_clone, uid, gallery_id, token_clone, cached)
                        .await;
                });
            }
            return Ok(ndjson_response(body));
        }
    }
    crate::metrics::observe_gallery_cache("pages", "miss");
    let (tx, rx) = mpsc::unbounded_channel();
    let state_clone = state.clone();
    let token_clone = token.clone();
    let stream = acquire_and_start(&state_clone, uid, gallery_id, token_clone.clone(), false).await;
    if let Some(err) = stream.wait_for_start().await {
        return Err(ApiError::bad_gateway(format!(
            "fetch gallery pages failed: {err}"
        )));
    }
    let stream2 = stream.clone();
    tokio::spawn(async move {
        let _ = finalize_stream(
            &state_clone,
            &stream2,
            gallery_id,
            &token_clone,
            true,
            Some(tx),
        )
        .await;
    });
    Ok(ndjson_response(body_from_events(id, token, rx)))
}

pub async fn verify_cached_page_count(
    state: SharedState,
    user_id: Uuid,
    gallery_id: i64,
    token: String,
    cached: usize,
) {
    let Ok(session) = state.user_cookies.client(user_id).await else {
        return;
    };
    let url = gallery_url(&session, gallery_id, &token);
    let total = match tokio::time::timeout(
        Duration::from_secs(30),
        crate::exhentai::scrape_gallery_total(&session, &url),
    )
    .await
    {
        Ok(Ok(total)) => total,
        _ => return,
    };
    if total as usize == cached {
        return;
    }
    crate::log_event!(Info, "cached page count changed; refreshing", "id" => gallery_id, "cached" => cached, "upstream" => total);
    refresh_pages_background(state, user_id, gallery_id, token).await;
}

pub async fn refresh_pages_background(
    state: SharedState,
    user_id: Uuid,
    gallery_id: i64,
    token: String,
) {
    let key = walk_key(user_id, gallery_id, &token);
    let existing = {
        let map = FILL_GROUP.lock().await;
        map.get(&key).cloned()
    };
    let rx = if let Some(rx) = existing {
        rx
    } else {
        let (tx, rx) = watch::channel(None);
        {
            let mut map = FILL_GROUP.lock().await;
            if let Some(rx) = map.get(&key) {
                rx.clone()
            } else {
                map.insert(key.clone(), rx.clone());
                let state_clone = state.clone();
                let key_clone = key.clone();
                tokio::spawn(async move {
                    let result =
                        scrape_and_cache_shared(&state_clone, user_id, gallery_id, &token, None)
                            .await
                            .map(|_| ());
                    let _ = tx.send(Some(result));
                    FILL_GROUP.lock().await.remove(&key_clone);
                });
                rx
            }
        }
    };
    let mut rx = rx;
    let _ = rx.changed().await;
}

pub async fn refresh_pages_sync(
    state: SharedState,
    user_id: Uuid,
    gallery_id: i64,
    token: String,
) -> Result<(), String> {
    let key = walk_key(user_id, gallery_id, &token);
    let existing = {
        let map = FILL_GROUP.lock().await;
        map.get(&key).cloned()
    };
    let mut rx = if let Some(rx) = existing {
        rx
    } else {
        let (tx, rx) = watch::channel(None);
        let mut map = FILL_GROUP.lock().await;
        if let Some(existing) = map.get(&key) {
            existing.clone()
        } else {
            map.insert(key.clone(), rx.clone());
            drop(map);
            let state_clone = state.clone();
            let token_clone = token.clone();
            let key_clone = key.clone();
            tokio::spawn(async move {
                let result =
                    scrape_and_cache_shared(&state_clone, user_id, gallery_id, &token_clone, None)
                        .await
                        .map(|_| ());
                let _ = tx.send(Some(result));
                FILL_GROUP.lock().await.remove(&key_clone);
            });
            rx
        }
    };
    loop {
        let current = rx.borrow().clone();
        if let Some(result) = current {
            return result;
        }
        if rx.changed().await.is_err() {
            return Err("gallery pages refresh aborted".to_string());
        }
    }
}

pub async fn refresh_pages_after_permanent_failure(
    state: SharedState,
    user_id: Uuid,
    page_url: &str,
) {
    let Some(gallery_id) = crate::exhentai::page_url_gallery_id(page_url) else {
        return;
    };
    let row = match gallerycache::get_by_gallery_id(&state.db, gallery_id).await {
        Ok(Some(row)) => row,
        _ => return,
    };
    tokio::spawn(async move {
        refresh_pages_background(state, user_id, gallery_id, row.token).await;
    });
}

pub async fn resolve_gallery_page_thumb(
    state: &SharedState,
    user_id: Uuid,
    gallery_id: i64,
    token: &str,
    index: i64,
) -> Result<(GalleryPageThumb, bool), String> {
    if let Ok(Some(row)) = gallerycache::get(&state.db, gallery_id, token).await {
        if index >= 0 && (index as usize) < row.thumbnails.len() {
            let thumb = row.thumbnails[index as usize].clone();
            if !thumb.sprite_url.is_empty() {
                crate::metrics::observe_gallery_cache("page_thumb", "hit");
                return Ok((thumb, true));
            }
            // Present but without geometry: fall through to a fresh walk.
        } else if !row.thumbnails.is_empty() {
            crate::metrics::observe_gallery_cache("page_thumb", "hit");
            return Ok((GalleryPageThumb::default(), false));
        }
        crate::metrics::observe_gallery_cache("page_thumb", "miss");
    } else {
        crate::metrics::observe_gallery_cache("page_thumb", "miss");
    }

    let state_clone = state.clone();
    let token_owned = token.to_string();
    tokio::spawn(async move {
        refresh_pages_background(state_clone, user_id, gallery_id, token_owned).await;
    });

    let stream = acquire_and_start(state, user_id, gallery_id, token.to_string(), false).await;
    let mut found_thumb: Option<GalleryPageThumb> = None;
    let mut offset = 0usize;
    let index_usize = if index < 0 {
        usize::MAX
    } else {
        index as usize
    };
    let drain_res = tokio::time::timeout(
        Duration::from_secs(15),
        stream.drain(0, std::future::pending::<()>(), |total, _urls, thumbs| {
            if total > 0 && index >= total {
                return Err("resolved".to_string());
            }
            let local = index_usize.wrapping_sub(offset);
            if local < thumbs.len() {
                found_thumb = Some(thumbs[local].clone());
                return Err("resolved".to_string());
            }
            offset += thumbs.len();
            Ok(())
        }),
    )
    .await;
    match drain_res {
        Ok((_, Some(err))) if err == "resolved" => {
            let thumb = found_thumb.unwrap_or_default();
            let found = !thumb.sprite_url.is_empty();
            Ok((thumb, found))
        }
        Ok((_, Some(err))) => Err(err),
        Ok((_, None)) => Ok((GalleryPageThumb::default(), false)),
        Err(_) => {
            let session = upstream_session(state, user_id)
                .await
                .map_err(|e| e.message)?;
            let url = gallery_url(&session, gallery_id, token);
            let (thumb, found) = crate::exhentai::scrape_gallery_page_thumb(&session, &url, index)
                .await
                .map_err(|e| e.to_string())?;
            if found {
                backfill_thumbnail(state, gallery_id, token, index, &thumb).await;
            }
            Ok((thumb, found))
        }
    }
}

pub async fn backfill_thumbnail(
    state: &SharedState,
    gallery_id: i64,
    token: &str,
    index: i64,
    thumb: &GalleryPageThumb,
) {
    if index < 0 {
        return;
    }
    let mut sparse = vec![GalleryPageThumb::default(); index as usize + 1];
    sparse[index as usize] = thumb.clone();
    match gallerycache::upsert_thumbnails(&state.db, gallery_id, token, &sparse).await {
        Ok(()) => {
            record_upsert(state, Uuid::nil(), ENTITY_GALLERY_CACHE, gallery_id, token).await;
        }
        Err(err) => {
            crate::log_event!(Warn, "page-thumbnail backfill failed", "id" => gallery_id, "index" => index, "error" => err);
        }
    }
}
