//! Online gallery metadata/details/torrents, cached read-through metadata and
//! details, and search/homepage/watched/popular listings.

use std::collections::{HashMap, HashSet};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Extension;
use serde_json::json;
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::gallerycache;
use crate::http::{json_ok, ApiError, ApiResult};
use crate::models::{self, GalleryDetails, GalleryListResponse, SearchResponse};

use super::common::{
    gallery_url, metadata_to_gallery, parse_gallery_path, record_upsert,
    snapshot_from_gallery_meta, upstream_session, ENTITY_GALLERY_CACHE,
};

const MAX_LISTING_PAGE: i64 = 50;

fn query_page(params: &HashMap<String, String>) -> i64 {
    params
        .get("page")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
}

fn parse_optional_int(params: &HashMap<String, String>, key: &str) -> Result<Option<i64>, String> {
    match params.get(key).map(|s| s.as_str()) {
        None | Some("") => Ok(None),
        Some(v) => v
            .parse::<i64>()
            .map(Some)
            .map_err(|_| "invalid".to_string()),
    }
}

fn parse_optional_bool(params: &HashMap<String, String>, key: &str) -> Result<bool, String> {
    match params.get(key).map(|s| s.trim().to_ascii_lowercase()) {
        None => Ok(false),
        Some(v) if v.is_empty() => Ok(false),
        Some(v) if v == "true" || v == "1" => Ok(true),
        Some(v) if v == "false" || v == "0" => Ok(false),
        Some(_) => Err("invalid".to_string()),
    }
}

fn parse_tags_query(raw: &str) -> Vec<String> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut tags = Vec::new();
    for part in raw.split(',') {
        let tag = part.trim();
        if tag.is_empty() || !seen.insert(tag.to_string()) {
            continue;
        }
        tags.push(tag.to_string());
    }
    tags
}

fn parse_search_options(
    params: &HashMap<String, String>,
) -> Result<e_hentai_parser::SearchOptions, String> {
    let tags = parse_tags_query(params.get("tags").map(|s| s.as_str()).unwrap_or(""));
    let min_pages =
        parse_optional_int(params, "min_pages").map_err(|_| "invalid min_pages".to_string())?;
    let max_pages =
        parse_optional_int(params, "max_pages").map_err(|_| "invalid max_pages".to_string())?;
    if let Some(v) = min_pages {
        if v < 0 {
            return Err("min_pages must be >= 0".to_string());
        }
    }
    if let Some(v) = max_pages {
        if v < 0 {
            return Err("max_pages must be >= 0".to_string());
        }
    }
    if let (Some(min), Some(max)) = (min_pages, max_pages) {
        if min > max {
            return Err("min_pages must be <= max_pages".to_string());
        }
    }
    let min_rating =
        parse_optional_int(params, "min_rating").map_err(|_| "invalid min_rating".to_string())?;
    if let Some(v) = min_rating {
        if !matches!(v, 2..=5) {
            return Err("min_rating must be 2, 3, 4, or 5".to_string());
        }
    }
    let has_torrent = parse_optional_bool(params, "has_torrent")
        .map_err(|_| "invalid has_torrent".to_string())?;
    let include_expunged = parse_optional_bool(params, "include_expunged")
        .map_err(|_| "invalid include_expunged".to_string())?;
    let disable_language_filter = parse_optional_bool(params, "disable_language_filter")
        .map_err(|_| "invalid disable_language_filter".to_string())?;
    let disable_uploader_filter = parse_optional_bool(params, "disable_uploader_filter")
        .map_err(|_| "invalid disable_uploader_filter".to_string())?;
    let disable_tag_filter = parse_optional_bool(params, "disable_tag_filter")
        .map_err(|_| "invalid disable_tag_filter".to_string())?;
    Ok(e_hentai_parser::SearchOptions {
        keyword: String::new(),
        categories: Vec::new(),
        tags,
        min_pages,
        max_pages,
        min_rating,
        has_torrent,
        include_expunged,
        disable_language_filter,
        disable_uploader_filter,
        disable_tag_filter,
    })
}

fn valid_seek(raw: &str) -> bool {
    let parts: Vec<&str> = raw.split('-').collect();
    if parts.is_empty() || parts.len() > 3 {
        return false;
    }
    let first = parts[0];
    if !(2..=4).contains(&first.len()) || !first.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    for part in parts.iter().skip(1) {
        if !(1..=2).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    true
}

fn valid_jump(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let last = bytes[bytes.len() - 1];
    let digits = if last.is_ascii_digit() {
        bytes
    } else if matches!(last, b'd' | b'w' | b'm' | b'y' | b'-') {
        &bytes[..bytes.len() - 1]
    } else {
        return false;
    };
    !digits.is_empty() && digits.iter().all(|b| b.is_ascii_digit())
}

fn parse_nav_options(
    params: &HashMap<String, String>,
) -> Result<Option<e_hentai_parser::ListingNavOptions>, ApiError> {
    let seek = params.get("seek").map(|s| s.trim()).unwrap_or("");
    let jump = params.get("jump").map(|s| s.trim()).unwrap_or("");
    if seek.is_empty() && jump.is_empty() {
        return Ok(None);
    }
    if !seek.is_empty() && !valid_seek(seek) {
        return Err(ApiError::bad_request("invalid seek"));
    }
    if !jump.is_empty() && !valid_jump(jump) {
        return Err(ApiError::bad_request("invalid jump"));
    }
    Ok(Some(e_hentai_parser::ListingNavOptions {
        seek: seek.to_string(),
        jump: jump.to_string(),
    }))
}

pub async fn get_gallery(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let session = upstream_session(&state, principal.id).await?;
    let meta = crate::exhentai::post_gallery_metadata(&session, gallery_id, &token)
        .await
        .map_err(|e| ApiError::bad_gateway(format!("exhentai api failed: {e}")))?;
    Ok(json_ok(&metadata_to_gallery(&meta)))
}

pub async fn gallery_details(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let session = upstream_session(&state, principal.id).await?;
    let url = gallery_url(&session, gallery_id, &token);
    let detail = crate::exhentai::scrape_gallery_details(&session, &url)
        .await
        .map_err(|e| ApiError::bad_gateway(format!("fetch gallery details failed: {e}")))?;
    let out = GalleryDetails::from_sdk(&detail);
    Ok(json_ok(&out))
}

fn no_store(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn cached_gallery(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    match gallerycache::get(&state.db, gallery_id, &token).await {
        Ok(Some(row)) if !row.title.is_empty() => {
            crate::metrics::observe_gallery_cache("gallery", "hit");
            return Ok(no_store(json_ok(&models::gallery_from_cache(&row))));
        }
        Ok(_) => crate::metrics::observe_gallery_cache("gallery", "miss"),
        Err(err) => {
            crate::log_event!(Warn, "gallery cache read failed", "id" => gallery_id, "error" => err);
        }
    }
    let session = upstream_session(&state, principal.id).await?;
    let meta = crate::exhentai::post_gallery_metadata(&session, gallery_id, &token)
        .await
        .map_err(|e| ApiError::bad_gateway(format!("exhentai api failed: {e}")))?;
    let gallery = metadata_to_gallery(&meta);
    let snap = snapshot_from_gallery_meta(&meta);
    if let Err(err) = gallerycache::upsert_meta(&state.db, gallery_id, &token, &snap, false).await {
        crate::log_event!(Warn, "gallery cache meta upsert failed", "id" => gallery_id, "error" => err);
    } else {
        record_upsert(
            &state,
            Uuid::nil(),
            ENTITY_GALLERY_CACHE,
            gallery_id,
            &token,
        )
        .await;
    }
    Ok(no_store(json_ok(&gallery)))
}

pub async fn cached_gallery_details(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    match gallerycache::get(&state.db, gallery_id, &token).await {
        Ok(Some(row)) if !row.title.is_empty() && row.details_fetched_at.is_some() => {
            crate::metrics::observe_gallery_cache("details", "hit");
            return Ok(no_store(json_ok(&models::details_from_cache(&row))));
        }
        Ok(_) => crate::metrics::observe_gallery_cache("details", "miss"),
        Err(err) => {
            crate::log_event!(Warn, "gallery cache read failed", "id" => gallery_id, "error" => err);
        }
    }
    let session = upstream_session(&state, principal.id).await?;
    let url = gallery_url(&session, gallery_id, &token);
    let detail = crate::exhentai::scrape_gallery_details(&session, &url)
        .await
        .map_err(|e| ApiError::bad_gateway(format!("fetch gallery details failed: {e}")))?;
    let out = GalleryDetails::from_sdk(&detail);
    let snap = models::snapshot_from_details(&out);
    if let Err(err) = gallerycache::upsert_meta(&state.db, gallery_id, &token, &snap, true).await {
        crate::log_event!(Warn, "gallery cache details upsert failed", "id" => gallery_id, "error" => err);
    } else {
        record_upsert(
            &state,
            Uuid::nil(),
            ENTITY_GALLERY_CACHE,
            gallery_id,
            &token,
        )
        .await;
    }
    Ok(no_store(json_ok(&out)))
}

pub async fn search(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let mut page = query_page(&params);
    if page < 0 {
        page = 0;
    }
    if page > MAX_LISTING_PAGE {
        return Err(ApiError::bad_request(format!(
            "page too large (max {MAX_LISTING_PAGE})"
        )));
    }
    let keyword = params.get("q").map(|s| s.as_str()).unwrap_or("");
    let categories: Vec<String> = params
        .get("categories")
        .filter(|s| !s.is_empty())
        .map(|s| s.split(',').map(|c| c.to_string()).collect())
        .unwrap_or_default();
    let mut opts = parse_search_options(&params).map_err(ApiError::bad_request)?;
    opts.keyword = keyword.to_string();
    opts.categories = categories.clone();
    let nav_opts = parse_nav_options(&params)?;
    let session = upstream_session(&state, principal.id).await?;
    let (total, results, nav) = crate::exhentai::scrape_search(
        &session,
        session.base_url(),
        keyword,
        &categories,
        page,
        Some(&opts),
        nav_opts.as_ref(),
    )
    .await
    .map_err(|e| ApiError::bad_gateway(format!("search failed: {e}")))?;
    let total_pages = if total > 0 { (total + 24) / 25 } else { 0 };
    let resp = SearchResponse {
        total,
        total_pages,
        page,
        page_size: results.len(),
        results,
        nav,
    };
    Ok(json_ok(&resp))
}

async fn gallery_list_at(
    state: &SharedState,
    user_id: Uuid,
    params: &HashMap<String, String>,
    list_path: &str,
) -> ApiResult {
    let mut page = query_page(params);
    if page < 0 {
        page = 0;
    }
    if page > MAX_LISTING_PAGE {
        return Err(ApiError::bad_request(format!(
            "page too large (max {MAX_LISTING_PAGE})"
        )));
    }
    let mut opts = parse_search_options(params).map_err(ApiError::bad_request)?;
    let categories: Vec<String> = params
        .get("categories")
        .filter(|s| !s.is_empty())
        .map(|s| s.split(',').map(|c| c.to_string()).collect())
        .unwrap_or_default();
    opts.categories = categories.clone();
    let nav_opts = parse_nav_options(params)?;
    let session = upstream_session(state, user_id).await?;
    let list_url = format!("{}{}", session.base_url(), list_path);
    let (results, nav) = crate::exhentai::scrape_gallery_list(
        &session,
        &list_url,
        page,
        &categories,
        Some(&opts),
        nav_opts.as_ref(),
    )
    .await
    .map_err(|e| ApiError::bad_gateway(format!("fetch gallery list failed: {e}")))?;
    let resp = GalleryListResponse {
        page,
        page_size: results.len(),
        results,
        nav,
    };
    Ok(json_ok(&resp))
}

pub async fn galleries(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    gallery_list_at(&state, principal.id, &params, "/").await
}

pub async fn watched(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    gallery_list_at(&state, principal.id, &params, "/watched").await
}

pub async fn popular(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    gallery_list_at(&state, principal.id, &params, "/popular").await
}

fn valid_gtid(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub async fn gallery_torrents(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token)): Path<(String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let session = upstream_session(&state, principal.id).await?;
    let torrents = crate::exhentai::scrape_gallery_torrents(
        &session,
        session.base_url(),
        &gallery_id.to_string(),
        &token,
    )
    .await
    .map_err(|e| ApiError::bad_gateway(format!("fetch gallery torrents failed: {e}")))?;
    Ok(no_store(json_ok(&json!({"torrents": torrents}))))
}

pub async fn gallery_torrent_info(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token, gtid)): Path<(String, String, String)>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let gtid = gtid.trim().trim_matches('/').to_string();
    if !valid_gtid(&gtid) {
        return Err(ApiError::bad_request("invalid torrent id"));
    }
    let session = upstream_session(&state, principal.id).await?;
    let result = crate::exhentai::scrape_gallery_torrent_info(
        &session,
        session.base_url(),
        &gallery_id.to_string(),
        &token,
        &gtid,
    )
    .await
    .map_err(|e| ApiError::bad_gateway(format!("fetch torrent info failed: {e}")))?;
    Ok(no_store(json_ok(&result.info)))
}

fn percent_encode_path_segment(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        let b = *byte;
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub async fn gallery_torrent_download(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path((id, token, gtid)): Path<(String, String, String)>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let (gallery_id, token) = parse_gallery_path(&id, &token)?;
    let gtid = gtid.trim().trim_matches('/').to_string();
    if !valid_gtid(&gtid) {
        return Err(ApiError::bad_request("invalid torrent id"));
    }
    let id_param = gallery_id.to_string();
    let session = upstream_session(&state, principal.id).await?;
    let base = session.base_url();
    let torrents = crate::exhentai::scrape_gallery_torrents(&session, base, &id_param, &token)
        .await
        .map_err(|e| ApiError::bad_gateway(format!("fetch gallery torrents failed: {e}")))?;
    let Some(torrent) = torrents.iter().find(|t| t.gtid == gtid) else {
        return Err(ApiError::not_found("torrent not found"));
    };
    let mut raw_url = torrent.download_url.clone();
    if params.get("variant").map(|s| s.as_str()) == Some("personalized") {
        let info =
            crate::exhentai::scrape_gallery_torrent_info(&session, base, &id_param, &token, &gtid)
                .await
                .map_err(|e| ApiError::bad_gateway(format!("fetch torrent info failed: {e}")))?;
        if info.personalized_url.is_empty() {
            return Err(ApiError::not_found("personalized torrent not available"));
        }
        raw_url = info.personalized_url;
    }
    if raw_url.is_empty() {
        return Err(ApiError::bad_gateway("torrent download link missing"));
    }
    let data = crate::exhentai::download_torrent(&session, &raw_url)
        .await
        .map_err(|e| ApiError::bad_gateway(format!("download torrent failed: {e}")))?;
    let filename = crate::exhentai::torrent_filename(&torrent.name, &gtid);
    let ascii = format!("torrent-{gtid}.torrent");
    let disposition = format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii,
        percent_encode_path_segment(&filename)
    );
    let mut resp = Response::new(Body::from(data));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-bittorrent"),
    );
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}
