//! Wire and persistence data structures shared by handlers and services.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub fn map_category(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "doujinshi" => "doujinshi",
        "manga" => "manga",
        "artist cg" => "artistcg",
        "game cg" => "gamecg",
        "western" => "western",
        "image set" => "image-set",
        "cosplay" => "cosplay",
        "asian porn" => "asianporn",
        "non-h" => "non-h",
        "miscellaneous" => "misc",
        _ => "other",
    }
    .to_string()
}

pub fn map_category_value(raw: &str) -> String {
    map_category(raw)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Tag {
    pub namespace: String,
    pub name: String,
}

pub fn parse_tags(raw: &[String]) -> Vec<Tag> {
    let mut tags = Vec::with_capacity(raw.len());
    for item in raw {
        if let Some((ns, name)) = item.split_once(':') {
            tags.push(Tag {
                namespace: ns.to_string(),
                name: name.to_string(),
            });
        } else if !item.is_empty() {
            tags.push(Tag {
                namespace: String::new(),
                name: item.clone(),
            });
        }
    }
    tags
}

pub fn tags_from_items(items: &[e_hentai_parser::TagItem]) -> Vec<Tag> {
    items
        .iter()
        .map(|t| Tag {
            namespace: t.namespace.clone(),
            name: t.name.clone(),
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct GalleryPageThumb {
    pub sprite_url: String,
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

impl From<&e_hentai_parser::GalleryPageThumb> for GalleryPageThumb {
    fn from(t: &e_hentai_parser::GalleryPageThumb) -> Self {
        Self {
            sprite_url: t.sprite_url.clone(),
            x: t.x,
            y: t.y,
            width: t.width,
            height: t.height,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct GalleryPageRef {
    pub page_url: String,
    pub index: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ListingNav {
    pub prev: String,
    pub next: String,
    pub min_date: String,
    pub max_date: String,
    pub range_min: i64,
    pub range_max: i64,
    pub range_span: i64,
}

impl From<&e_hentai_parser::ListingNav> for ListingNav {
    fn from(n: &e_hentai_parser::ListingNav) -> Self {
        Self {
            prev: n.prev.clone(),
            next: n.next.clone(),
            min_date: n.min_date.clone(),
            max_date: n.max_date.clone(),
            range_min: n.range_min,
            range_max: n.range_max,
            range_span: n.range_span,
        }
    }
}

/// Live gallery API response (`/api/gallery/:id/:token`).
#[derive(Debug, Clone, Serialize, Default)]
pub struct Gallery {
    pub id: i64,
    pub token: String,
    pub title: String,
    pub title_jpn: String,
    pub category: String,
    pub thumbnail: String,
    pub page_count: i64,
    pub rating: f64,
    pub rating_count: i64,
    pub uploader: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posted_at: Option<DateTime<Utc>>,
    pub tags: Vec<Tag>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub file_size: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub expunged: bool,
}

/// Scraped details response (`/api/gallery/:id/:token/details`).
#[derive(Debug, Clone, Serialize, Default)]
pub struct GalleryDetails {
    pub id: i64,
    pub token: String,
    pub domain: String,
    pub title: String,
    pub title_jpn: String,
    pub cover: String,
    pub category: String,
    pub uploader: String,
    pub posted: String,
    pub parent: i64,
    pub visible: String,
    pub language: String,
    pub translated: bool,
    pub file_size: String,
    pub page_count: i64,
    pub favorited: i64,
    pub rating_count: i64,
    pub rating: f64,
    pub tags: Vec<Tag>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub torrent_count: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ListingResult {
    pub id: i64,
    pub token: String,
    pub title: String,
    pub category: String,
    pub cover: String,
    pub posted: String,
    pub rating: f64,
    pub url: String,
    pub tags: Vec<String>,
    pub uploader: String,
    pub pages: i64,
    pub domain: String,
}

impl From<&e_hentai_parser::SearchResult> for ListingResult {
    fn from(r: &e_hentai_parser::SearchResult) -> Self {
        Self {
            id: r.gallery_id,
            token: r.token.clone(),
            title: r.title.clone(),
            category: map_category(&r.cat),
            cover: r.cover.clone(),
            posted: r.posted.clone(),
            rating: r.rating,
            url: r.url.clone(),
            tags: r.tags.clone(),
            uploader: r.uploader.clone(),
            pages: r.pages,
            domain: r.domain.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SearchResponse {
    pub total: i64,
    pub total_pages: i64,
    pub page: i64,
    pub page_size: usize,
    pub results: Vec<ListingResult>,
    pub nav: ListingNav,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct GalleryListResponse {
    pub page: i64,
    pub page_size: usize,
    pub results: Vec<ListingResult>,
    pub nav: ListingNav,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct GallerySnapshot {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub title_jpn: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub thumbnail: String,
    #[serde(default)]
    pub page_count: i64,
    #[serde(default)]
    pub rating: f64,
    #[serde(default)]
    pub rating_count: i64,
    #[serde(default)]
    pub uploader: String,
    #[serde(default)]
    pub posted: String,
    #[serde(default)]
    pub posted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub translated: bool,
    #[serde(default)]
    pub file_size: String,
    #[serde(default)]
    pub favorited: i64,
    #[serde(default)]
    pub expunged: bool,
    #[serde(default)]
    pub tags: Vec<Tag>,
}

#[derive(Debug, Clone, Default)]
pub struct GalleryCacheRow {
    pub gallery_id: i64,
    pub token: String,
    pub created_at: Option<DateTime<Utc>>,
    pub title: String,
    pub title_jpn: String,
    pub category: String,
    pub thumbnail: String,
    pub page_count: i64,
    pub rating: f64,
    pub rating_count: i64,
    pub uploader: String,
    pub posted: String,
    pub posted_at: Option<DateTime<Utc>>,
    pub language: String,
    pub translated: bool,
    pub file_size: String,
    pub favorited: i64,
    pub expunged: bool,
    pub tags: Vec<Tag>,
    pub pages: Vec<String>,
    pub thumbnails: Vec<GalleryPageThumb>,
    pub meta_fetched_at: Option<DateTime<Utc>>,
    pub details_fetched_at: Option<DateTime<Utc>>,
    pub pages_fetched_at: Option<DateTime<Utc>>,
    pub thumbnail_fetched_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReadingProgress {
    pub gallery_id: i64,
    pub token: String,
    pub current_page: i64,
    pub progress: f64,
    pub completed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct BookshelfItem {
    pub id: i64,
    pub token: String,
    pub title: String,
    pub title_jpn: String,
    pub category: String,
    pub thumbnail: String,
    pub pages: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reading: Option<ReadingProgress>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Paginated<T> {
    pub page: i64,
    pub page_size: usize,
    pub total: i64,
    pub total_pages: i64,
    pub results: Vec<T>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct BookshelfStatus {
    pub in_bookshelf: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct BookshelfMutation {
    pub success: bool,
    pub in_bookshelf: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub offline: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct UpdateProgressRequest {
    #[serde(default)]
    pub current_page: i64,
    #[serde(default)]
    pub progress: f64,
    #[serde(default)]
    pub completed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PrefillItemError {
    pub index: i64,
    pub url: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct TagPreference {
    pub tag: String,
    pub action: String,
    pub weight: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TagSettingsResponse {
    pub tags: Vec<TagPreference>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TagSyncConflict {
    pub tag: String,
    pub local: Option<TagPreference>,
    pub remote: Option<TagPreference>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TagSyncFailure {
    pub tag: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TagSyncResult {
    pub added: i64,
    pub updated: i64,
    pub deleted: i64,
    pub pulled: i64,
    pub unchanged: i64,
    pub pending_deletes: Vec<String>,
    pub conflicts: Vec<TagSyncConflict>,
    pub failed: Vec<TagSyncFailure>,
    pub tags: Vec<TagPreference>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserJson {
    pub id: String,
    pub user_id: String,
    pub username: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    pub expires_in: i64,
    pub refresh_expires_in: i64,
    pub user: UserJson,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdminUserJson {
    pub id: String,
    pub user_id: String,
    pub username: String,
    pub role: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AdminUserCreateRequest {
    pub username: String,
    pub password: String,
    pub role: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AdminUserUpdateRequest {
    pub username: Option<String>,
    pub password: Option<String>,
    pub role: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CookieSummary {
    pub configured: bool,
    pub status: String,
    pub site: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    pub has_igneous: bool,
    pub has_sk: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PrefillJobJson {
    pub id: String,
    pub gallery_id: Option<i64>,
    pub token: String,
    pub title: String,
    pub status: String,
    pub total: i64,
    pub progress: Option<PrefillProgressJson>,
    pub failed_count: i64,
    pub errors: Vec<PrefillItemError>,
    pub archive_ready: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct PrefillProgressJson {
    pub done: i64,
    pub cached: i64,
    pub fetched: i64,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SyncKeyJson {
    pub id: String,
    pub name: String,
    pub key_prefix: String,
    pub status: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
}

/// Official ExHentai gdata metadata row.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GalleryMetadata {
    #[serde(default)]
    pub gid: i64,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub archiver_key: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub title_jpn: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub thumb: String,
    #[serde(default)]
    pub uploader: String,
    #[serde(default)]
    pub posted: String,
    #[serde(default)]
    pub filecount: String,
    #[serde(default)]
    pub filesize: i64,
    #[serde(default)]
    pub expunged: bool,
    #[serde(default)]
    pub rating: String,
    #[serde(default)]
    pub torrentcount: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub parent_gid: String,
    #[serde(default)]
    pub parent_key: String,
    #[serde(default)]
    pub first_gid: String,
    #[serde(default)]
    pub first_key: String,
    #[serde(default)]
    pub error: String,
}

impl GalleryMetadata {
    pub fn to_gallery(&self) -> Gallery {
        let rating = self.rating.parse::<f64>().unwrap_or(0.0);
        let page_count = self.filecount.parse::<i64>().unwrap_or(0);
        let posted_at = if self.posted.is_empty() {
            None
        } else {
            self.posted
                .parse::<i64>()
                .ok()
                .and_then(|ts| chrono::DateTime::<Utc>::from_timestamp(ts, 0))
        };
        Gallery {
            id: self.gid,
            token: self.token.clone(),
            title: self.title.clone(),
            title_jpn: self.title_jpn.clone(),
            category: map_category(&self.category),
            thumbnail: self.thumb.clone(),
            page_count,
            rating,
            rating_count: 0,
            uploader: self.uploader.clone(),
            posted_at,
            tags: parse_tags(&self.tags),
            file_size: String::new(),
            expunged: self.expunged,
        }
    }
}

pub fn snapshot_from_gallery(g: &Gallery) -> GallerySnapshot {
    GallerySnapshot {
        title: g.title.clone(),
        title_jpn: g.title_jpn.clone(),
        category: g.category.clone(),
        thumbnail: g.thumbnail.clone(),
        page_count: g.page_count,
        rating: g.rating,
        rating_count: g.rating_count,
        uploader: g.uploader.clone(),
        posted: String::new(),
        posted_at: g.posted_at,
        language: String::new(),
        translated: false,
        file_size: g.file_size.clone(),
        favorited: 0,
        expunged: g.expunged,
        tags: g.tags.clone(),
    }
}

pub fn gallery_from_cache(row: &GalleryCacheRow) -> Gallery {
    Gallery {
        id: row.gallery_id,
        token: row.token.clone(),
        title: row.title.clone(),
        title_jpn: row.title_jpn.clone(),
        category: row.category.clone(),
        thumbnail: row.thumbnail.clone(),
        page_count: row.page_count,
        rating: row.rating,
        rating_count: row.rating_count,
        uploader: row.uploader.clone(),
        posted_at: row.posted_at,
        tags: row.tags.clone(),
        file_size: row.file_size.clone(),
        expunged: row.expunged,
    }
}

pub fn details_from_cache(row: &GalleryCacheRow) -> GalleryDetails {
    GalleryDetails {
        id: row.gallery_id,
        token: row.token.clone(),
        domain: String::new(),
        title: row.title.clone(),
        title_jpn: row.title_jpn.clone(),
        cover: row.thumbnail.clone(),
        category: row.category.clone(),
        uploader: row.uploader.clone(),
        posted: row.posted.clone(),
        parent: 0,
        visible: String::new(),
        language: row.language.clone(),
        translated: row.translated,
        file_size: row.file_size.clone(),
        page_count: row.page_count,
        favorited: row.favorited,
        rating_count: row.rating_count,
        rating: row.rating,
        tags: row.tags.clone(),
        torrent_count: None,
    }
}

impl GalleryDetails {
    pub fn from_sdk(d: &e_hentai_parser::GalleryDetail) -> Self {
        Self {
            id: d.gallery_id,
            token: d.token.clone(),
            domain: d.domain.clone(),
            title: d.title.clone(),
            title_jpn: d.title_jpn.clone(),
            cover: d.cover.clone(),
            category: map_category(&d.cat),
            uploader: d.uploader.clone(),
            posted: d.posted.clone(),
            parent: d.parent,
            visible: d.visible.clone(),
            language: d.language.clone(),
            translated: d.translated.eq_ignore_ascii_case("TR"),
            file_size: d.file_size.clone(),
            page_count: d.length,
            favorited: d.favorited,
            rating_count: d.rating_count,
            rating: d.rating,
            tags: tags_from_items(&d.tags),
            torrent_count: Some(d.torrent_count),
        }
    }
}

pub fn snapshot_from_details(d: &GalleryDetails) -> GallerySnapshot {
    GallerySnapshot {
        title: d.title.clone(),
        title_jpn: d.title_jpn.clone(),
        category: d.category.clone(),
        thumbnail: d.cover.clone(),
        page_count: d.page_count,
        rating: d.rating,
        rating_count: d.rating_count,
        uploader: d.uploader.clone(),
        posted: d.posted.clone(),
        posted_at: None,
        language: d.language.clone(),
        translated: d.translated,
        file_size: d.file_size.clone(),
        favorited: d.favorited,
        expunged: false,
        tags: d.tags.clone(),
    }
}
