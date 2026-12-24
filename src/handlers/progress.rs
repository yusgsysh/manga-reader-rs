//! Reading progress: get/update, recently read and retention cleanup.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Extension;
use chrono::{Duration, Utc};
use serde_json::json;
use sqlx::any::AnyRow;
use sqlx::Row;
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::db::{col_bool, col_i64, col_str, col_time, ts_arg, uuid_blob, Arg, Db};
use crate::gallerycache;
use crate::http::{json, json_ok, parse_json_body, ApiError, ApiResult};
use crate::models::{ReadingProgress, UpdateProgressRequest};

use super::common::{cleanup_gallery_cache, parse_gallery_path, record_deletes, record_upsert};

fn progress_from_row(row: &AnyRow) -> ReadingProgress {
    ReadingProgress {
        gallery_id: col_i64(row, "gallery_id"),
        token: col_str(row, "token"),
        current_page: col_i64(row, "current_page"),
        progress: row.try_get::<f64, _>("progress").unwrap_or(0.0),
        completed: col_bool(row, "completed"),
        created_at: col_time(row, "created_at"),
        updated_at: col_time(row, "updated_at"),
    }
}

fn progress_select_sql(where_clause: &str) -> String {
    format!(
        "SELECT gallery_id, token, current_page, progress, CASE WHEN completed THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS completed, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE {where_clause}"
    )
}

async fn fetch_progress(
    db: &Db,
    user_id: Uuid,
    gallery_id: i64,
    token: &str,
) -> Result<Option<ReadingProgress>, sqlx::Error> {
    let sql = progress_select_sql("user_id = ? AND gallery_id = ? AND token = ? LIMIT 1");
    let row = db
        .fetch_optional(
            &sql,
            vec![
                Arg::Blob(uuid_blob(user_id)),
                Arg::Int(gallery_id),
                Arg::Text(token.to_string()),
            ],
        )
        .await?;
    Ok(row.as_ref().map(progress_from_row))
}

pub async fn get_progress(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let p = fetch_progress(&state.db, principal.id, gallery_id, &token)
        .await
        .map_err(|e| ApiError::internal(format!("get progress failed: {e}")))?
        .unwrap_or_else(|| ReadingProgress {
            gallery_id,
            token: token.clone(),
            ..Default::default()
        });
    Ok(json_ok(&p))
}

pub async fn update_progress(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let mut req: UpdateProgressRequest = parse_json_body(&body, 64 << 10)
        .map_err(|_| ApiError::bad_request("invalid request body"))?;
    if req.current_page < 0 {
        return Err(ApiError::bad_request("current_page must be >= 0"));
    }
    if !(0.0..=1.0).contains(&req.progress) {
        return Err(ApiError::bad_request("progress must be between 0 and 1"));
    }
    if req.completed {
        req.progress = 1.0;
    }

    let uid = principal.id;
    let now = Utc::now();
    let update_sql = "UPDATE reading_progress SET current_page = ?, progress = ?, completed = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ? AND gallery_id = ? AND token = ?";
    let update_args = || {
        vec![
            Arg::Int(req.current_page),
            Arg::Float(req.progress),
            Arg::Bool(req.completed),
            ts_arg(now),
            Arg::Blob(uuid_blob(uid)),
            Arg::Int(gallery_id),
            Arg::Text(token.clone()),
        ]
    };

    let updated = state
        .db
        .execute(update_sql, update_args())
        .await
        .map_err(|e| ApiError::internal(format!("update progress failed: {e}")))?
        .rows_affected();
    if updated == 0 {
        let insert_sql = "INSERT INTO reading_progress (id, user_id, gallery_id, token, current_page, progress, completed, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))";
        let insert = state
            .db
            .execute(
                insert_sql,
                vec![
                    Arg::Blob(uuid_blob(Uuid::now_v7())),
                    Arg::Blob(uuid_blob(uid)),
                    Arg::Int(gallery_id),
                    Arg::Text(token.clone()),
                    Arg::Int(req.current_page),
                    Arg::Float(req.progress),
                    Arg::Bool(req.completed),
                    ts_arg(now),
                    ts_arg(now),
                ],
            )
            .await;
        if insert.is_err() {
            state
                .db
                .execute(update_sql, update_args())
                .await
                .map_err(|e| ApiError::internal(format!("update progress failed: {e}")))?;
        }
    }

    record_upsert(
        &state,
        uid,
        super::common::ENTITY_READING_PROGRESS,
        gallery_id,
        &token,
    )
    .await;

    let bumped = state
        .db
        .execute(
            "UPDATE bookshelf SET updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ? AND gallery_id = ? AND token = ?",
            vec![
                ts_arg(now),
                Arg::Blob(uuid_blob(uid)),
                Arg::Int(gallery_id),
                Arg::Text(token.clone()),
            ],
        )
        .await
        .map(|r| r.rows_affected())
        .unwrap_or(0);
    if bumped > 0 {
        record_upsert(
            &state,
            uid,
            super::common::ENTITY_BOOKSHELF,
            gallery_id,
            &token,
        )
        .await;
    }

    let p = fetch_progress(&state.db, uid, gallery_id, &token)
        .await
        .map_err(|e| ApiError::internal(format!("read progress failed: {e}")))?
        .ok_or_else(|| ApiError::internal("read progress failed"))?;
    Ok(json_ok(&p))
}

pub async fn recently_read(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let page: i64 = params.get("page").and_then(|v| v.parse().ok()).unwrap_or(0);
    if page < 0 {
        return Err(ApiError::bad_request("invalid page"));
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
            "SELECT COUNT(*) AS n FROM reading_progress WHERE user_id = ?",
            vec![Arg::Blob(uuid_blob(uid))],
        )
        .await
        .map(|r| col_i64(&r, "n"))
        .map_err(|e| ApiError::internal(format!("count recently read failed: {e}")))?;
    let total_pages = if total == 0 {
        0
    } else {
        (total + page_size - 1) / page_size
    };
    let sql = progress_select_sql("user_id = ? ORDER BY updated_at DESC LIMIT ? OFFSET ?");
    let rows = state
        .db
        .fetch_all(
            &sql,
            vec![
                Arg::Blob(uuid_blob(uid)),
                Arg::Int(page_size),
                Arg::Int(offset),
            ],
        )
        .await
        .map_err(|e| ApiError::internal(format!("list recently read failed: {e}")))?;
    let progress: Vec<ReadingProgress> = rows.iter().map(progress_from_row).collect();
    let refs: Vec<(i64, String)> = progress
        .iter()
        .map(|p| (p.gallery_id, p.token.clone()))
        .collect();
    let metas = gallerycache::get_many(&state.db, &refs)
        .await
        .map_err(|e| ApiError::internal(format!("load gallery cache failed: {e}")))?;
    let mut items = Vec::with_capacity(progress.len());
    for p in &progress {
        let meta = metas
            .iter()
            .find(|m| m.gallery_id == p.gallery_id && m.token == p.token);
        let (title, title_jpn, category, thumbnail, pages) = match meta {
            Some(m) => (
                m.title.clone(),
                m.title_jpn.clone(),
                m.category.clone(),
                m.thumbnail.clone(),
                m.page_count,
            ),
            None => (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                0,
            ),
        };
        items.push(json!({
            "id": p.gallery_id,
            "token": p.token,
            "title": title,
            "title_jpn": title_jpn,
            "category": category,
            "thumbnail": thumbnail,
            "pages": pages,
            "reading": p,
        }));
    }
    Ok(json(
        StatusCode::OK,
        &json!({
            "page": page,
            "page_size": page_size,
            "total": total,
            "total_pages": total_pages,
            "results": items,
        }),
    ))
}

pub async fn cleanup_progress(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let raw = params.get("days").map(|s| s.as_str()).unwrap_or("30");
    let days: i64 = raw
        .parse()
        .map_err(|_| ApiError::bad_request("days must be a non-negative integer"))?;
    if days < 0 {
        return Err(ApiError::bad_request("days must be a non-negative integer"));
    }
    let uid = principal.id;
    let cutoff = Utc::now() - Duration::days(days);

    // Collect purge keys for sync tombstones before deleting.
    let select = if days == 0 {
        "SELECT gallery_id, token FROM reading_progress WHERE user_id = ?"
    } else {
        "SELECT gallery_id, token FROM reading_progress WHERE user_id = ? AND updated_at < CAST(? AS TIMESTAMPTZ)"
    };
    let mut args = vec![Arg::Blob(uuid_blob(uid))];
    if days != 0 {
        args.push(ts_arg(cutoff));
    }
    let keys: Vec<(i64, String)> = state
        .db
        .fetch_all(select, args)
        .await
        .map_err(|_| ApiError::internal("failed to cleanup reading progress"))?
        .iter()
        .map(|r| (col_i64(r, "gallery_id"), col_str(r, "token")))
        .collect();

    let deleted = if days == 0 {
        state
            .db
            .execute(
                "DELETE FROM reading_progress WHERE user_id = ?",
                vec![Arg::Blob(uuid_blob(uid))],
            )
            .await
    } else {
        state
            .db
            .execute(
                "DELETE FROM reading_progress WHERE user_id = ? AND updated_at < CAST(? AS TIMESTAMPTZ)",
                vec![Arg::Blob(uuid_blob(uid)), ts_arg(cutoff)],
            )
            .await
    }
    .map_err(|_| ApiError::internal("failed to cleanup reading progress"))?
    .rows_affected();

    if !keys.is_empty() {
        record_deletes(&state, uid, super::common::ENTITY_READING_PROGRESS, &keys).await;
    }
    cleanup_gallery_cache(&state).await;
    Ok(json_ok(&json!({"days": days, "deleted": deleted})))
}
