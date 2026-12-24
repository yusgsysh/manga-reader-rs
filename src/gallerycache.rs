//! Persistent read-through gallery metadata/page cache (`gallery_cache`).
//! No TTLs: rows are trusted until explicitly replaced or cleaned up.

use chrono::{DateTime, Utc};
use sqlx::any::AnyRow;
use sqlx::Row;

use crate::db::{
    col_bool, col_i64, col_json, col_str, col_time, json_arg, opt_ts_arg, ts_arg, Arg, Db,
};
use crate::models::{GalleryCacheRow, GalleryPageThumb, GallerySnapshot, Tag};

fn row_to_cache(row: &AnyRow) -> GalleryCacheRow {
    let tags: Vec<Tag> = serde_json::from_value(col_json(row, "tags")).unwrap_or_default();
    let pages: Vec<String> = serde_json::from_value(col_json(row, "pages")).unwrap_or_default();
    let thumbs: Vec<GalleryPageThumb> =
        serde_json::from_value(col_json(row, "thumbnails")).unwrap_or_default();
    GalleryCacheRow {
        gallery_id: col_i64(row, "gallery_id"),
        token: col_str(row, "token"),
        created_at: col_time(row, "created_at"),
        title: col_str(row, "title"),
        title_jpn: col_str(row, "title_jpn"),
        category: col_str(row, "category"),
        thumbnail: col_str(row, "thumbnail"),
        page_count: col_i64(row, "page_count"),
        rating: row.try_get::<f64, _>("rating").unwrap_or(0.0),
        rating_count: col_i64(row, "rating_count"),
        uploader: col_str(row, "uploader"),
        posted: col_str(row, "posted"),
        posted_at: col_time(row, "posted_at"),
        language: col_str(row, "language"),
        translated: col_bool(row, "translated"),
        file_size: col_str(row, "file_size"),
        favorited: col_i64(row, "favorited"),
        expunged: col_bool(row, "expunged"),
        tags,
        pages,
        thumbnails: thumbs,
        meta_fetched_at: col_time(row, "meta_fetched_at"),
        details_fetched_at: col_time(row, "details_fetched_at"),
        pages_fetched_at: col_time(row, "pages_fetched_at"),
        thumbnail_fetched_at: col_time(row, "thumbnail_fetched_at"),
        updated_at: col_time(row, "updated_at"),
    }
}

const SELECT_COLS: &str = "gallery_id, token, CAST(created_at AS TEXT) AS created_at, title, title_jpn, category, thumbnail, page_count, rating, rating_count, uploader, posted, CAST(posted_at AS TEXT) AS posted_at, language, CASE WHEN translated THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS translated, file_size, favorited, CASE WHEN expunged THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS expunged, COALESCE(CAST(tags AS TEXT), '') AS tags, COALESCE(CAST(pages AS TEXT), '') AS pages, COALESCE(CAST(thumbnails AS TEXT), '') AS thumbnails, CAST(meta_fetched_at AS TEXT) AS meta_fetched_at, CAST(details_fetched_at AS TEXT) AS details_fetched_at, CAST(pages_fetched_at AS TEXT) AS pages_fetched_at, CAST(thumbnail_fetched_at AS TEXT) AS thumbnail_fetched_at, CAST(updated_at AS TEXT) AS updated_at";

pub async fn get(db: &Db, gallery_id: i64, token: &str) -> Result<Option<GalleryCacheRow>, String> {
    let sql = format!("SELECT {SELECT_COLS} FROM gallery_cache WHERE gallery_id = ? AND token = ?");
    let row = db
        .fetch_optional(
            &sql,
            vec![Arg::Int(gallery_id), Arg::Text(token.to_string())],
        )
        .await
        .map_err(|e| format!("read gallery cache: {e}"))?;
    Ok(row.as_ref().map(row_to_cache))
}

pub async fn get_by_gallery_id(
    db: &Db,
    gallery_id: i64,
) -> Result<Option<GalleryCacheRow>, String> {
    let sql = format!("SELECT {SELECT_COLS} FROM gallery_cache WHERE gallery_id = ? LIMIT 1");
    let row = db
        .fetch_optional(&sql, vec![Arg::Int(gallery_id)])
        .await
        .map_err(|e| format!("read gallery cache: {e}"))?;
    Ok(row.as_ref().map(row_to_cache))
}

pub async fn get_many(db: &Db, refs: &[(i64, String)]) -> Result<Vec<GalleryCacheRow>, String> {
    if refs.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids: Vec<i64> = Vec::new();
    for (id, _) in refs {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    let sql =
        format!("SELECT {SELECT_COLS} FROM gallery_cache WHERE gallery_id IN ({placeholders})");
    let args = ids.into_iter().map(Arg::Int).collect();
    let rows = db
        .fetch_all(&sql, args)
        .await
        .map_err(|e| format!("read gallery cache: {e}"))?;
    let wanted: std::collections::HashSet<(i64, &str)> = refs
        .iter()
        .map(|(id, token)| (*id, token.as_str()))
        .collect();
    Ok(rows
        .iter()
        .map(row_to_cache)
        .filter(|row| wanted.contains(&(row.gallery_id, row.token.as_str())))
        .collect())
}

fn merged_snapshot(existing: &GalleryCacheRow, snap: &GallerySnapshot) -> GalleryCacheRow {
    let mut out = existing.clone();
    if !snap.title.is_empty() {
        out.title = snap.title.clone();
    }
    if !snap.title_jpn.is_empty() {
        out.title_jpn = snap.title_jpn.clone();
    }
    if !snap.category.is_empty() {
        out.category = snap.category.clone();
    }
    if !snap.thumbnail.is_empty() {
        out.thumbnail = snap.thumbnail.clone();
    }
    if snap.page_count != 0 {
        out.page_count = snap.page_count;
    }
    if snap.rating != 0.0 {
        out.rating = snap.rating;
    }
    if snap.rating_count != 0 {
        out.rating_count = snap.rating_count;
    }
    if !snap.uploader.is_empty() {
        out.uploader = snap.uploader.clone();
    }
    if !snap.posted.is_empty() {
        out.posted = snap.posted.clone();
    }
    if snap.posted_at.is_some() {
        out.posted_at = snap.posted_at;
    }
    if !snap.language.is_empty() {
        out.language = snap.language.clone();
    }
    if snap.translated {
        out.translated = true;
    }
    if !snap.file_size.is_empty() {
        out.file_size = snap.file_size.clone();
    }
    if snap.favorited != 0 {
        out.favorited = snap.favorited;
    }
    if snap.expunged {
        out.expunged = true;
    }
    if !snap.tags.is_empty() {
        out.tags = snap.tags.clone();
    }
    out
}

fn created_row_from_snapshot(
    gallery_id: i64,
    token: &str,
    snap: &GallerySnapshot,
    details: bool,
    now: DateTime<Utc>,
) -> GalleryCacheRow {
    GalleryCacheRow {
        gallery_id,
        token: token.to_string(),
        created_at: Some(now),
        title: snap.title.clone(),
        title_jpn: snap.title_jpn.clone(),
        category: snap.category.clone(),
        thumbnail: snap.thumbnail.clone(),
        page_count: snap.page_count,
        rating: snap.rating,
        rating_count: snap.rating_count,
        uploader: snap.uploader.clone(),
        posted: snap.posted.clone(),
        posted_at: snap.posted_at,
        language: snap.language.clone(),
        translated: snap.translated,
        file_size: snap.file_size.clone(),
        favorited: snap.favorited,
        expunged: snap.expunged,
        tags: snap.tags.clone(),
        pages: Vec::new(),
        thumbnails: Vec::new(),
        meta_fetched_at: Some(now),
        details_fetched_at: if details { Some(now) } else { None },
        pages_fetched_at: None,
        thumbnail_fetched_at: None,
        updated_at: Some(now),
    }
}

async fn insert_full(db: &Db, row: &GalleryCacheRow) -> Result<(), sqlx::Error> {
    let now = row.updated_at.unwrap_or_else(Utc::now);
    let created = row.created_at.unwrap_or(now);
    let sql = "INSERT INTO gallery_cache (gallery_id, token, created_at, title, title_jpn, category, thumbnail, page_count, rating, rating_count, uploader, posted, posted_at, language, translated, file_size, favorited, expunged, tags, pages, thumbnails, meta_fetched_at, details_fetched_at, pages_fetched_at, thumbnail_fetched_at, updated_at) VALUES (?, ?, CAST(? AS TIMESTAMPTZ), ?, ?, ?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), ?, ?, ?, ?, ?, CAST(? AS JSONB), CAST(? AS JSONB), CAST(? AS JSONB), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))";
    let tags = serde_json::to_value(&row.tags).unwrap_or(serde_json::json!([]));
    let pages = serde_json::to_value(&row.pages).unwrap_or(serde_json::json!([]));
    let thumbs = serde_json::to_value(&row.thumbnails).unwrap_or(serde_json::json!([]));
    let args = vec![
        Arg::Int(row.gallery_id),
        Arg::Text(row.token.clone()),
        ts_arg(created),
        Arg::Text(row.title.clone()),
        Arg::Text(row.title_jpn.clone()),
        Arg::Text(row.category.clone()),
        Arg::Text(row.thumbnail.clone()),
        Arg::Int(row.page_count),
        Arg::Float(row.rating),
        Arg::Int(row.rating_count),
        Arg::Text(row.uploader.clone()),
        Arg::Text(row.posted.clone()),
        opt_ts_arg(row.posted_at),
        Arg::Text(row.language.clone()),
        Arg::Bool(row.translated),
        Arg::Text(row.file_size.clone()),
        Arg::Int(row.favorited),
        Arg::Bool(row.expunged),
        json_arg(&tags),
        json_arg(&pages),
        json_arg(&thumbs),
        opt_ts_arg(row.meta_fetched_at),
        opt_ts_arg(row.details_fetched_at),
        opt_ts_arg(row.pages_fetched_at),
        opt_ts_arg(row.thumbnail_fetched_at),
        ts_arg(now),
    ];
    db.execute(sql, args).await.map(|_| ())
}

async fn update_full(db: &Db, row: &GalleryCacheRow) -> Result<(), sqlx::Error> {
    let now = row.updated_at.unwrap_or_else(Utc::now);
    let tags = serde_json::to_value(&row.tags).unwrap_or(serde_json::json!([]));
    let pages = serde_json::to_value(&row.pages).unwrap_or(serde_json::json!([]));
    let thumbs = serde_json::to_value(&row.thumbnails).unwrap_or(serde_json::json!([]));
    let sql = "UPDATE gallery_cache SET title = ?, title_jpn = ?, category = ?, thumbnail = ?, page_count = ?, rating = ?, rating_count = ?, uploader = ?, posted = ?, posted_at = CAST(? AS TIMESTAMPTZ), language = ?, translated = ?, file_size = ?, favorited = ?, expunged = ?, tags = CAST(? AS JSONB), pages = CAST(? AS JSONB), thumbnails = CAST(? AS JSONB), meta_fetched_at = CAST(? AS TIMESTAMPTZ), details_fetched_at = CAST(? AS TIMESTAMPTZ), pages_fetched_at = CAST(? AS TIMESTAMPTZ), thumbnail_fetched_at = CAST(? AS TIMESTAMPTZ), updated_at = CAST(? AS TIMESTAMPTZ) WHERE gallery_id = ? AND token = ?";
    let args = vec![
        Arg::Text(row.title.clone()),
        Arg::Text(row.title_jpn.clone()),
        Arg::Text(row.category.clone()),
        Arg::Text(row.thumbnail.clone()),
        Arg::Int(row.page_count),
        Arg::Float(row.rating),
        Arg::Int(row.rating_count),
        Arg::Text(row.uploader.clone()),
        Arg::Text(row.posted.clone()),
        opt_ts_arg(row.posted_at),
        Arg::Text(row.language.clone()),
        Arg::Bool(row.translated),
        Arg::Text(row.file_size.clone()),
        Arg::Int(row.favorited),
        Arg::Bool(row.expunged),
        json_arg(&tags),
        json_arg(&pages),
        json_arg(&thumbs),
        opt_ts_arg(row.meta_fetched_at),
        opt_ts_arg(row.details_fetched_at),
        opt_ts_arg(row.pages_fetched_at),
        opt_ts_arg(row.thumbnail_fetched_at),
        ts_arg(now),
        Arg::Int(row.gallery_id),
        Arg::Text(row.token.clone()),
    ];
    db.execute(sql, args).await.map(|_| ())
}

async fn upsert_meta_once(
    db: &Db,
    gallery_id: i64,
    token: &str,
    snap: &GallerySnapshot,
    details: bool,
) -> Result<(), sqlx::Error> {
    let now = Utc::now();
    match get(db, gallery_id, token)
        .await
        .map_err(|_| sqlx::Error::Configuration("cache read failed".into()))?
    {
        None => {
            let row = created_row_from_snapshot(gallery_id, token, snap, details, now);
            insert_full(db, &row).await
        }
        Some(existing) => {
            let mut updated = merged_snapshot(&existing, snap);
            updated.meta_fetched_at = Some(now);
            if details {
                updated.details_fetched_at = Some(now);
            }
            updated.updated_at = Some(now);
            update_full(db, &updated).await
        }
    }
}

pub async fn upsert_meta(
    db: &Db,
    gallery_id: i64,
    token: &str,
    snap: &GallerySnapshot,
    details: bool,
) -> Result<(), String> {
    match upsert_meta_once(db, gallery_id, token, snap, details).await {
        Ok(()) => Ok(()),
        Err(e) if Db::is_unique_violation(&e) => {
            upsert_meta_once(db, gallery_id, token, snap, details)
                .await
                .map_err(|e| format!("write gallery cache: {e}"))
        }
        Err(e) => Err(format!("write gallery cache: {e}")),
    }
}

fn count_thumbnails(thumbs: &[GalleryPageThumb]) -> usize {
    thumbs.iter().filter(|t| !t.sprite_url.is_empty()).count()
}

fn merge_thumbs(
    stored: &[GalleryPageThumb],
    incoming: &[GalleryPageThumb],
    limit: usize,
) -> Vec<GalleryPageThumb> {
    let n = incoming.len().min(limit).max(stored.len());
    let mut merged = stored.to_vec();
    merged.resize_with(n, GalleryPageThumb::default);
    for (i, item) in incoming.iter().enumerate().take(n) {
        if !item.sprite_url.is_empty() {
            merged[i] = item.clone();
        }
    }
    merged
}

pub async fn upsert_thumbnails(
    db: &Db,
    gallery_id: i64,
    token: &str,
    thumbnails: &[GalleryPageThumb],
) -> Result<(), String> {
    let Some(mut existing) = get(db, gallery_id, token).await? else {
        return Ok(());
    };
    if existing.pages.is_empty() {
        return Ok(());
    }
    let now = Utc::now();
    existing.thumbnail_fetched_at = Some(now);
    if count_thumbnails(thumbnails) > 0 {
        let merged = merge_thumbs(&existing.thumbnails, thumbnails, existing.pages.len());
        if merged != existing.thumbnails {
            existing.thumbnails = merged;
        }
    }
    existing.updated_at = Some(now);
    update_full(db, &existing)
        .await
        .map_err(|e| format!("write gallery cache thumbnails: {e}"))
}

pub async fn replace_pages(
    db: &Db,
    gallery_id: i64,
    token: &str,
    page_urls: &[String],
) -> Result<(), String> {
    let now = Utc::now();
    if let Some(mut existing) = get(db, gallery_id, token).await? {
        existing.pages = page_urls.to_vec();
        existing.pages_fetched_at = Some(now);
        existing.updated_at = Some(now);
        return update_full(db, &existing)
            .await
            .map_err(|e| format!("write gallery pages: {e}"));
    }
    let row = GalleryCacheRow {
        gallery_id,
        token: token.to_string(),
        created_at: Some(now),
        pages: page_urls.to_vec(),
        pages_fetched_at: Some(now),
        updated_at: Some(now),
        ..Default::default()
    };
    match insert_full(db, &row).await {
        Ok(()) => Ok(()),
        Err(e) if Db::is_unique_violation(&e) => {
            let mut existing = get(db, gallery_id, token)
                .await?
                .ok_or_else(|| format!("write gallery pages: {e}"))?;
            existing.pages = page_urls.to_vec();
            existing.pages_fetched_at = Some(now);
            existing.updated_at = Some(now);
            update_full(db, &existing)
                .await
                .map_err(|e| format!("write gallery pages: {e}"))
        }
        Err(e) => Err(format!("write gallery pages: {e}")),
    }
}

pub async fn replace_thumbnails(
    db: &Db,
    gallery_id: i64,
    token: &str,
    thumbnails: &[GalleryPageThumb],
) -> Result<(), String> {
    let now = Utc::now();
    if let Some(mut existing) = get(db, gallery_id, token).await? {
        existing.thumbnails = thumbnails.to_vec();
        existing.thumbnail_fetched_at = Some(now);
        existing.updated_at = Some(now);
        return update_full(db, &existing)
            .await
            .map_err(|e| format!("write gallery thumbnails: {e}"));
    }
    let row = GalleryCacheRow {
        gallery_id,
        token: token.to_string(),
        created_at: Some(now),
        thumbnails: thumbnails.to_vec(),
        thumbnail_fetched_at: Some(now),
        updated_at: Some(now),
        ..Default::default()
    };
    match insert_full(db, &row).await {
        Ok(()) => Ok(()),
        Err(e) if Db::is_unique_violation(&e) => {
            let mut existing = get(db, gallery_id, token)
                .await?
                .ok_or_else(|| format!("write gallery thumbnails: {e}"))?;
            existing.thumbnails = thumbnails.to_vec();
            existing.thumbnail_fetched_at = Some(now);
            existing.updated_at = Some(now);
            update_full(db, &existing)
                .await
                .map_err(|e| format!("write gallery thumbnails: {e}"))
        }
        Err(e) => Err(format!("write gallery thumbnails: {e}")),
    }
}

pub async fn delete(db: &Db, gallery_id: i64, token: &str) -> Result<(), String> {
    db.execute(
        "DELETE FROM gallery_cache WHERE gallery_id = ? AND token = ?",
        vec![Arg::Int(gallery_id), Arg::Text(token.to_string())],
    )
    .await
    .map(|_| ())
    .map_err(|e| format!("delete gallery cache: {e}"))
}
