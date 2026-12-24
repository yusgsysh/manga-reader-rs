//! Bookshelf list/add/remove/status.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Extension;
use chrono::Utc;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::db::{col_i64, col_str, col_time, ts_arg, uuid_blob, Arg};
use crate::gallerycache;
use crate::http::{json, json_ok, ApiError, ApiResult};
use crate::models::{BookshelfItem, BookshelfMutation, BookshelfStatus, ReadingProgress};

use super::common::{cleanup_gallery_cache, parse_gallery_path, record_delete, record_upsert};

struct ShelfRow {
    gallery_id: i64,
    token: String,
    created_at: Option<chrono::DateTime<Utc>>,
    updated_at: Option<chrono::DateTime<Utc>>,
}

pub async fn list_bookshelf(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let mut page: i64 = params.get("page").and_then(|v| v.parse().ok()).unwrap_or(0);
    if page < 0 {
        page = 0;
    }
    if page > 1_000_000 {
        return Err(ApiError::bad_request("page too large"));
    }
    let uid = principal.id;
    let page_size = 25i64;
    let offset = page * page_size;

    let total = state
        .db
        .fetch_one(
            "SELECT COUNT(*) AS n FROM bookshelf WHERE user_id = ?",
            vec![Arg::Blob(uuid_blob(uid))],
        )
        .await
        .map(|r| col_i64(&r, "n"))
        .map_err(|e| ApiError::internal(format!("count bookshelf failed: {e}")))?;
    let total_pages = if total == 0 {
        0
    } else {
        (total + page_size - 1) / page_size
    };

    let rows = state
        .db
        .fetch_all(
            "SELECT gallery_id, token, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM bookshelf WHERE user_id = ? ORDER BY updated_at DESC, gallery_id DESC, token DESC LIMIT ? OFFSET ?",
            vec![
                Arg::Blob(uuid_blob(uid)),
                Arg::Int(page_size),
                Arg::Int(offset),
            ],
        )
        .await
        .map_err(|e| ApiError::internal(format!("list bookshelf failed: {e}")))?;
    let items: Vec<ShelfRow> = rows
        .iter()
        .map(|r| ShelfRow {
            gallery_id: col_i64(r, "gallery_id"),
            token: col_str(r, "token"),
            created_at: col_time(r, "created_at"),
            updated_at: col_time(r, "updated_at"),
        })
        .collect();

    let mut progress_by_key: HashMap<(i64, String), ReadingProgress> = HashMap::new();
    if !items.is_empty() {
        let mut ids: Vec<i64> = Vec::new();
        for item in &items {
            if !ids.contains(&item.gallery_id) {
                ids.push(item.gallery_id);
            }
        }
        let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT gallery_id, token, current_page, progress, CASE WHEN completed THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS completed, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE user_id = ? AND gallery_id IN ({placeholders})"
        );
        let mut args = vec![Arg::Blob(uuid_blob(uid))];
        args.extend(ids.into_iter().map(Arg::Int));
        let prows = state
            .db
            .fetch_all(&sql, args)
            .await
            .map_err(|e| ApiError::internal(format!("list reading progress failed: {e}")))?;
        for row in prows {
            let p = ReadingProgress {
                gallery_id: col_i64(&row, "gallery_id"),
                token: col_str(&row, "token"),
                current_page: col_i64(&row, "current_page"),
                progress: row.try_get::<f64, _>("progress").unwrap_or(0.0),
                completed: crate::db::col_bool(&row, "completed"),
                created_at: col_time(&row, "created_at"),
                updated_at: col_time(&row, "updated_at"),
            };
            progress_by_key.insert((p.gallery_id, p.token.clone()), p);
        }
    }

    let refs: Vec<(i64, String)> = items
        .iter()
        .map(|i| (i.gallery_id, i.token.clone()))
        .collect();
    let metas = gallerycache::get_many(&state.db, &refs)
        .await
        .map_err(|e| ApiError::internal(format!("load gallery cache failed: {e}")))?;

    let mut results = Vec::with_capacity(items.len());
    for item in items {
        let meta = metas
            .iter()
            .find(|m| m.gallery_id == item.gallery_id && m.token == item.token);
        let mut out = BookshelfItem {
            id: item.gallery_id,
            token: item.token.clone(),
            created_at: item.created_at,
            updated_at: item.updated_at,
            ..Default::default()
        };
        if let Some(m) = meta {
            out.title = m.title.clone();
            out.title_jpn = m.title_jpn.clone();
            out.category = m.category.clone();
            out.thumbnail = m.thumbnail.clone();
            out.pages = m.page_count;
        }
        out.reading = progress_by_key.remove(&(item.gallery_id, item.token));
        results.push(out);
    }

    Ok(json(
        StatusCode::OK,
        &json!({
            "page": page,
            "page_size": results.len(),
            "total": total,
            "total_pages": total_pages,
            "results": results,
        }),
    ))
}

pub async fn add_bookshelf(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let uid = principal.id;

    let exists = state
        .db
        .fetch_optional(
            "SELECT id FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ? LIMIT 1",
            vec![
                Arg::Blob(uuid_blob(uid)),
                Arg::Int(gallery_id),
                Arg::Text(token.clone()),
            ],
        )
        .await
        .map_err(|e| ApiError::internal(format!("check bookshelf failed: {e}")))?
        .is_some();
    if exists {
        return Ok(json_ok(&BookshelfMutation {
            success: true,
            in_bookshelf: true,
            offline: false,
        }));
    }

    let (snapshot, offline) =
        super::common::resolve_gallery_for_bookshelf(&state, uid, gallery_id, &token)
            .await
            .map_err(|e| ApiError::bad_gateway(format!("exhentai api failed: {}", e.message)))?;

    let now = Utc::now();
    let insert = state
        .db
        .execute(
            "INSERT INTO bookshelf (id, user_id, gallery_id, token, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
            vec![
                Arg::Blob(uuid_blob(Uuid::now_v7())),
                Arg::Blob(uuid_blob(uid)),
                Arg::Int(gallery_id),
                Arg::Text(token.clone()),
                ts_arg(now),
                ts_arg(now),
            ],
        )
        .await;
    if let Err(e) = insert {
        if !crate::db::Db::is_unique_violation(&e) {
            return Err(ApiError::internal(format!("add bookshelf failed: {e}")));
        }
    }

    if let Err(err) =
        gallerycache::upsert_meta(&state.db, gallery_id, &token, &snapshot, false).await
    {
        crate::log_event!(Warn, "gallery prefetch meta failed", "id" => gallery_id, "error" => err);
    } else {
        super::common::record_upsert(
            &state,
            Uuid::nil(),
            super::common::ENTITY_GALLERY_CACHE,
            gallery_id,
            &token,
        )
        .await;
    }

    record_upsert(
        &state,
        uid,
        super::common::ENTITY_BOOKSHELF,
        gallery_id,
        &token,
    )
    .await;

    let prefetch_state = state.clone();
    let prefetch_token = token.clone();
    tokio::spawn(async move {
        super::common::prefetch_gallery(prefetch_state, uid, gallery_id, prefetch_token).await;
    });

    Ok(json_ok(&BookshelfMutation {
        success: true,
        in_bookshelf: true,
        offline,
    }))
}

pub async fn remove_bookshelf(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let uid = principal.id;
    state
        .db
        .execute(
            "DELETE FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ?",
            vec![
                Arg::Blob(uuid_blob(uid)),
                Arg::Int(gallery_id),
                Arg::Text(token.clone()),
            ],
        )
        .await
        .map_err(|e| ApiError::internal(format!("remove bookshelf failed: {e}")))?;
    record_delete(
        &state,
        uid,
        super::common::ENTITY_BOOKSHELF,
        gallery_id,
        &token,
    )
    .await;
    cleanup_gallery_cache(&state).await;
    Ok(json_ok(&BookshelfMutation {
        success: true,
        in_bookshelf: false,
        offline: false,
    }))
}

pub async fn bookshelf_status(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let row = state
        .db
        .fetch_optional(
            "SELECT CAST(created_at AS TEXT) AS created_at FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ? LIMIT 1",
            vec![
                Arg::Blob(uuid_blob(principal.id)),
                Arg::Int(gallery_id),
                Arg::Text(token),
            ],
        )
        .await
        .map_err(|e| ApiError::internal(format!("check bookshelf failed: {e}")))?;
    match row {
        Some(r) => Ok(json_ok(&BookshelfStatus {
            in_bookshelf: true,
            created_at: col_time(&r, "created_at"),
        })),
        None => Ok(json_ok(&BookshelfStatus {
            in_bookshelf: false,
            created_at: None,
        })),
    }
}
