//! Shared handler helpers: principal extraction, path parsing, upstream
//! session resolution, gallery prefetch and sync hooks.

use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::gallerycache;
use crate::http::ApiError;
use crate::models::{self, GallerySnapshot};
use crate::usercookie::UserSession;

pub const ENTITY_BOOKSHELF: &str = "bookshelf";
pub const ENTITY_READING_PROGRESS: &str = "reading_progress";
pub const ENTITY_GALLERY_CACHE: &str = "gallery_cache";

pub fn require_user(principal: &Principal) -> Uuid {
    principal.id
}

pub fn parse_gallery_path(id: &str, token: &str) -> Result<(i64, String), ApiError> {
    let gid: i64 = id
        .trim()
        .parse()
        .map_err(|_| ApiError::bad_request("invalid gallery id"))?;
    if token.is_empty() {
        return Err(ApiError::bad_request("invalid gallery token"));
    }
    Ok((gid, token.to_string()))
}

pub fn parse_uuid_param(raw: &str) -> Result<Uuid, ApiError> {
    let id = Uuid::parse_str(raw.trim()).map_err(|_| ApiError::bad_request("invalid id"))?;
    if id.is_nil() {
        return Err(ApiError::bad_request("invalid id"));
    }
    Ok(id)
}

pub async fn upstream_session(state: &SharedState, user_id: Uuid) -> Result<UserSession, ApiError> {
    state.user_cookies.client(user_id).await.map_err(|err| {
        if crate::usercookie::is_not_configured(&err) {
            ApiError::precondition_failed("exhentai cookie is not configured; add it in settings")
        } else {
            ApiError::bad_gateway("exhentai session unavailable")
        }
    })
}

pub async fn upstream_session_short(
    state: &SharedState,
    user_id: Uuid,
) -> Result<UserSession, ApiError> {
    state.user_cookies.client(user_id).await.map_err(|err| {
        if crate::usercookie::is_not_configured(&err) {
            ApiError::precondition_failed("exhentai cookie is not configured")
        } else {
            ApiError::bad_gateway("exhentai session unavailable")
        }
    })
}

pub fn gallery_url(session: &UserSession, id: i64, token: &str) -> String {
    crate::exhentai::gallery_url_at(session.base_url(), &id.to_string(), token)
}

pub fn metadata_to_gallery(meta: &crate::exhentai::GalleryMetadata) -> models::Gallery {
    let rating = meta.rating.parse::<f64>().unwrap_or(0.0);
    let page_count = meta.filecount.parse::<i64>().unwrap_or(0);
    let posted_at = if meta.posted.is_empty() {
        None
    } else {
        meta.posted
            .parse::<i64>()
            .ok()
            .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0))
    };
    models::Gallery {
        id: meta.gid,
        token: meta.token.clone(),
        title: meta.title.clone(),
        title_jpn: meta.title_jpn.clone(),
        category: models::map_category(&meta.category),
        thumbnail: meta.thumb.clone(),
        page_count,
        rating,
        rating_count: 0,
        uploader: meta.uploader.clone(),
        posted_at,
        tags: models::parse_tags(&meta.tags),
        file_size: String::new(),
        expunged: meta.expunged,
    }
}

pub fn snapshot_from_gallery_meta(meta: &crate::exhentai::GalleryMetadata) -> GallerySnapshot {
    models::snapshot_from_gallery(&metadata_to_gallery(meta))
}

pub fn snapshot_from_cache_row(row: &models::GalleryCacheRow) -> GallerySnapshot {
    GallerySnapshot {
        title: row.title.clone(),
        title_jpn: row.title_jpn.clone(),
        category: row.category.clone(),
        thumbnail: row.thumbnail.clone(),
        page_count: row.page_count,
        rating: row.rating,
        rating_count: row.rating_count,
        uploader: row.uploader.clone(),
        posted: row.posted.clone(),
        posted_at: row.posted_at,
        language: row.language.clone(),
        translated: row.translated,
        file_size: row.file_size.clone(),
        favorited: row.favorited,
        expunged: row.expunged,
        tags: row.tags.clone(),
    }
}

/// Resolves metadata for a bookshelf add, falling back to the cached snapshot
/// when the upstream API is unreachable.
pub async fn resolve_gallery_for_bookshelf(
    state: &SharedState,
    user_id: Uuid,
    gallery_id: i64,
    token: &str,
) -> Result<(GallerySnapshot, bool), ApiError> {
    let session = upstream_session(state, user_id).await?;
    match crate::exhentai::post_gallery_metadata(&session, gallery_id, token).await {
        Ok(meta) => Ok((snapshot_from_gallery_meta(&meta), false)),
        Err(upstream_err) => match gallerycache::get(&state.db, gallery_id, token).await {
            Ok(Some(row)) if !row.title.is_empty() => Ok((snapshot_from_cache_row(&row), true)),
            Ok(_) => Err(ApiError::bad_gateway(format!(
                "exhentai api failed: {upstream_err}"
            ))),
            Err(cache_err) => Err(ApiError::bad_gateway(format!(
                "exhentai api failed: {upstream_err} (cache read failed: {cache_err})"
            ))),
        },
    }
}

pub async fn prefetch_gallery(state: SharedState, user_id: Uuid, gallery_id: i64, token: String) {
    let Ok(session) = state.user_cookies.client(user_id).await else {
        return;
    };
    let url = gallery_url(&session, gallery_id, &token);

    match crate::exhentai::post_gallery_metadata(&session, gallery_id, &token).await {
        Ok(meta) => {
            let snap = snapshot_from_gallery_meta(&meta);
            match gallerycache::upsert_meta(&state.db, gallery_id, &token, &snap, false).await {
                Ok(()) => {
                    record_upsert(
                        &state,
                        Uuid::nil(),
                        ENTITY_GALLERY_CACHE,
                        gallery_id,
                        &token,
                    )
                    .await;
                }
                Err(err) => {
                    crate::log_event!(Warn, "gallery prefetch meta failed", "id" => gallery_id, "error" => err);
                }
            }
        }
        Err(err) => {
            crate::log_event!(Debug, "gallery prefetch meta failed", "id" => gallery_id, "error" => err.to_string());
        }
    }

    if let Err(err) = crate::handlers::gallery_pages::scrape_and_cache_shared(
        &state, user_id, gallery_id, &token, None,
    )
    .await
    {
        crate::log_event!(Debug, "gallery prefetch pages failed", "id" => gallery_id, "error" => err);
    }

    match crate::exhentai::scrape_gallery_details(&session, &url).await {
        Ok(detail) => {
            let details = models::GalleryDetails::from_sdk(&detail);
            let snap = models::snapshot_from_details(&details);
            match gallerycache::upsert_meta(&state.db, gallery_id, &token, &snap, true).await {
                Ok(()) => {
                    record_upsert(
                        &state,
                        Uuid::nil(),
                        ENTITY_GALLERY_CACHE,
                        gallery_id,
                        &token,
                    )
                    .await;
                }
                Err(err) => {
                    crate::log_event!(Warn, "gallery prefetch details upsert failed", "id" => gallery_id, "error" => err);
                }
            }
        }
        Err(err) => {
            crate::log_event!(Debug, "gallery prefetch details failed", "id" => gallery_id, "error" => err.to_string());
        }
    }
}

pub async fn record_upsert(
    state: &SharedState,
    user_id: Uuid,
    entity: &str,
    gallery_id: i64,
    token: &str,
) {
    if let Err(err) = state
        .sync
        .record_upsert(user_id, entity, gallery_id, token)
        .await
    {
        crate::log_event!(
            Warn,
            "sync record failed",
            "entity" => entity,
            "id" => gallery_id,
            "error" => err
        );
    }
}

pub async fn record_delete(
    state: &SharedState,
    user_id: Uuid,
    entity: &str,
    gallery_id: i64,
    token: &str,
) {
    if let Err(err) = state
        .sync
        .record_delete(user_id, entity, gallery_id, token)
        .await
    {
        crate::log_event!(
            Warn,
            "sync record failed",
            "entity" => entity,
            "id" => gallery_id,
            "error" => err
        );
    }
}

pub async fn record_deletes(
    state: &SharedState,
    user_id: Uuid,
    entity: &str,
    keys: &[(i64, String)],
) {
    if keys.is_empty() {
        return;
    }
    if let Err(err) = state.sync.record_deletes(user_id, entity, keys).await {
        crate::log_event!(
            Warn,
            "sync record failed",
            "entity" => entity,
            "count" => keys.len(),
            "error" => err
        );
    }
}

pub async fn cleanup_gallery_cache(state: &SharedState) {
    match state.db.cleanup_gallery_cache().await {
        Ok(keys) => {
            if !keys.is_empty() {
                record_deletes(state, Uuid::nil(), ENTITY_GALLERY_CACHE, &keys).await;
            }
        }
        Err(err) => {
            crate::log_event!(
                Warn,
                "gallery cache cleanup failed",
                "error" => err.to_string()
            );
        }
    }
}

pub fn internal_error(msg: &str) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, msg)
}
