//! Persistent read-through gallery metadata/page cache (`gallery_cache`).
//! No TTLs: rows are trusted until explicitly replaced or cleaned up.

use chrono::{DateTime, Utc};
use sqlx::any::AnyRow;
use sqlx::Row;

use crate::db::{
    col_bool, col_i64, col_json, col_str, col_time, json_arg, opt_ts_arg, ts_arg, Arg, Db,
};
use crate::models::{GalleryCacheRow, GalleryPageThumb, GallerySnapshot, Tag};
use crate::sql;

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

pub async fn get(db: &Db, gallery_id: i64, token: &str) -> Result<Option<GalleryCacheRow>, String> {
    let sql = sql::render(
        "gallery_cache.get",
        &[("columns", sql::get("gallery_cache.columns"))],
    );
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
    let sql = sql::render(
        "gallery_cache.get_by_gallery_id",
        &[("columns", sql::get("gallery_cache.columns"))],
    );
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
    let sql = sql::render(
        "gallery_cache.get_many",
        &[
            ("columns", sql::get("gallery_cache.columns")),
            ("placeholders", &placeholders),
        ],
    );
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
    let sql = sql::get("gallery_cache.insert_full");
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
    let sql = sql::get("gallery_cache.update_full");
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
        sql::get("gallery_cache.delete"),
        vec![Arg::Int(gallery_id), Arg::Text(token.to_string())],
    )
    .await
    .map(|_| ())
    .map_err(|e| format!("delete gallery cache: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thumbs(specs: &[&str]) -> Vec<GalleryPageThumb> {
        specs
            .iter()
            .map(|spec| {
                if spec.is_empty() {
                    GalleryPageThumb::default()
                } else {
                    GalleryPageThumb {
                        sprite_url: (*spec).to_string(),
                        x: 1,
                        y: 2,
                        width: 3,
                        height: 4,
                    }
                }
            })
            .collect()
    }

    #[test]
    fn merge_thumbs_only_grows_and_only_non_empty_wins() {
        let stored = thumbs(&["a", "", "c"]);
        let incoming = thumbs(&["", "b", "", "d", "e"]);
        let merged = merge_thumbs(&stored, &incoming, 4);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0], stored[0], "empty incoming keeps stored");
        assert_eq!(merged[1], incoming[1], "non-empty incoming wins");
        assert_eq!(
            merged[2], stored[2],
            "empty incoming keeps stored beyond input"
        );
        assert_eq!(merged[3], incoming[3], "fill up to limit");

        let short = thumbs(&["x"]);
        let merged = merge_thumbs(&stored, &short, 10);
        assert_eq!(merged.len(), 3, "never shrinks below stored length");
        assert_eq!(merged[0].sprite_url, "x");
        assert_eq!(merged[1].sprite_url, "");
        assert_eq!(merged[2].sprite_url, "c");

        let capped = merge_thumbs(&thumbs(&[]), &incoming, 2);
        assert_eq!(capped.len(), 2, "limit caps growth");
        assert_eq!(capped[0].sprite_url, "");
        assert_eq!(capped[1].sprite_url, "b");
    }

    #[test]
    fn merged_snapshot_never_blanks_present_fields() {
        let existing = GalleryCacheRow {
            title: "t".into(),
            title_jpn: "tj".into(),
            category: "manga".into(),
            thumbnail: "thumb".into(),
            page_count: 12,
            rating: 4.0,
            rating_count: 9,
            uploader: "up".into(),
            posted: "1700000000".into(),
            posted_at: Some(chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
            language: "english".into(),
            translated: true,
            file_size: "1 MiB".into(),
            favorited: 3,
            expunged: true,
            tags: vec![Tag {
                namespace: "female".into(),
                name: "yuri".into(),
            }],
            ..GalleryCacheRow::default()
        };
        let empty = GallerySnapshot::default();
        assert_eq!(merged_snapshot(&existing, &empty), existing);

        let update = GallerySnapshot {
            title: "new".into(),
            page_count: 20,
            translated: false,
            expunged: false,
            rating: 0.0,
            tags: vec![Tag {
                namespace: "male".into(),
                name: "glasses".into(),
            }],
            ..GallerySnapshot::default()
        };
        let merged = merged_snapshot(&existing, &update);
        assert_eq!(merged.title, "new");
        assert_eq!(merged.title_jpn, "tj");
        assert_eq!(merged.page_count, 20);
        assert_eq!(merged.rating, 4.0, "zero rating keeps stored value");
        assert!(merged.translated, "false does not clear true");
        assert!(merged.expunged, "false does not clear true");
        assert_eq!(merged.tags.len(), 1);
        assert_eq!(merged.tags[0].namespace, "male");
    }
}
