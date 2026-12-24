//! Upstream ExHentai/E-Hentai access: validation, error classification,
//! short-lived coalesced fetch cache, SDK-backed scraping and raw image/torrent
//! streaming.
//!
//! The short-lived cache intentionally has only a TTL and an entry cap; there
//! is no application-level memory accounting.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use e_hentai_parser::{
    build_category_filter as sdk_build_category_filter,
    build_search_query as sdk_build_search_query, encode_pairs,
    parse_gallery_url as sdk_parse_gallery_url, parse_my_tags, parse_stars as sdk_parse_stars,
    sanitize_url as sdk_sanitize_url, AuthState, AuthStatus, Error as SdkError, ErrorKind,
    GalleryDetail as SdkGalleryDetail, GalleryPages as SdkGalleryPages,
    GalleryTorrent as SdkGalleryTorrent, ListPage, MyTagsSnapshot as SdkMyTagsSnapshot,
    SearchOptions as SdkSearchOptions, UserTag,
};
use futures_util::future::join_all;
use futures_util::stream::Stream;
use reqwest::header::{HeaderMap, CONTENT_TYPE, LOCATION, REFERER};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use url::Url;

use crate::models::{GalleryPageThumb, ListingNav, ListingResult};
use crate::usercookie::UserSession;

pub const EXHENTAI_URL: &str = "https://exhentai.org";
pub const EHENTAI_URL: &str = "https://e-hentai.org";
pub const SITE_EXHENTAI: &str = "exhentai";
pub const SITE_EHENTAI: &str = "e-hentai";
pub const UPSTREAM_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/139.0.0.0 Safari/537.36";

#[allow(non_upper_case_globals)]
pub const ExhentaiURL: &str = EXHENTAI_URL;
#[allow(non_upper_case_globals)]
pub const EHentaiURL: &str = EHENTAI_URL;
#[allow(non_upper_case_globals)]
pub const SiteExHentai: &str = SITE_EXHENTAI;
#[allow(non_upper_case_globals)]
pub const SiteEHentai: &str = SITE_EHENTAI;

/// Bound for each HTML/JSON document fetch and SDK attempt.
pub const UPSTREAM_DOC_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum HTML/JSON document body accepted from the upstream.
pub const MAX_DOC_BYTES: usize = 16 << 20;
/// Maximum single image response accepted from the upstream.
pub const MAX_IMAGE_BYTES: usize = 30 << 20;
/// Maximum `.torrent` file accepted from the upstream.
pub const MAX_TORRENT_BYTES: usize = 10 << 20;
/// Image-page `nl()` fallback retry count.
pub const MAX_NL_RETRIES: usize = 2;
/// Short-lived shared fetch window.
pub const DEFAULT_FETCH_CACHE_TTL: Duration = Duration::from_secs(10);
/// Entry-count bound for the short-lived fetch cache.
pub const FETCH_CACHE_MAX_ENTRIES: usize = 128;
/// Failed igneous heal cooldown.
pub const IGNEOUS_HEAL_COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// Listing cursor cache lifetime.
pub const LISTING_CURSOR_TTL: Duration = Duration::from_secs(10 * 60);
/// Maximum raw redirect hops.
pub const MAX_REDIRECTS: usize = 10;

const GDATA_API_URL: &str = "https://api.e-hentai.org/api.php";
const SET_USER_TAG_API_URL: &str = "https://s.exhentai.org/api.php";
const MUTATION_SPACING: Duration = Duration::from_millis(150);
const IP_BAN_MARKER: &[u8] = b"This IP address has been temporarily banned";

pub type GalleryDetail = SdkGalleryDetail;
pub type GalleryPages = SdkGalleryPages;
pub type GalleryTorrent = SdkGalleryTorrent;
pub type TorrentInfo = e_hentai_parser::TorrentInfo;
pub type MyTagsSnapshot = SdkMyTagsSnapshot;
pub type SearchOptions = SdkSearchOptions;
pub type ListingNavOptions = e_hentai_parser::ListingNavOptions;

/// Error model preserving upstream classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExError {
    /// A non-200 HTTP response from upstream.
    HttpStatus(u16),
    /// ExHentai rejected the session / returned the empty sad-panda page.
    SadPanda,
    /// Upstream returned its temporary IP-ban marker.
    IPBanned,
    /// Image response exceeded [`MAX_IMAGE_BYTES`].
    ImageTooLarge,
    /// Transport/config/timeout/redirect/access-gate failure.
    RequestFailed(String),
    /// HTML/tokenizer/structure parsing failure.
    ParsingFailed(String),
    /// Explicit API error (for example `setusertag` rejected the request).
    ApiError(String),
    /// Official gdata API returned no metadata entry.
    NoMetadata,
    /// A requested upstream resource was not found.
    NotFound,
}

impl ExError {
    pub fn is_permanent(&self) -> bool {
        match self {
            ExError::IPBanned | ExError::SadPanda | ExError::ImageTooLarge => true,
            ExError::HttpStatus(code) => (400..500).contains(code) && *code != 408,
            _ => false,
        }
    }

    pub fn status_code(&self) -> Option<u16> {
        match self {
            ExError::HttpStatus(code) => Some(*code),
            _ => None,
        }
    }

    pub fn is_sad_panda(&self) -> bool {
        matches!(self, ExError::SadPanda)
    }

    pub fn is_ip_banned(&self) -> bool {
        matches!(self, ExError::IPBanned)
    }

    pub fn is_image_too_large(&self) -> bool {
        matches!(self, ExError::ImageTooLarge)
    }

    pub fn is_request_failed(&self) -> bool {
        matches!(self, ExError::RequestFailed(_))
    }

    pub fn is_parsing_failed(&self) -> bool {
        matches!(self, ExError::ParsingFailed(_))
    }

    pub fn is_api_error(&self) -> bool {
        matches!(self, ExError::ApiError(_))
    }

    pub fn is_no_metadata(&self) -> bool {
        matches!(self, ExError::NoMetadata)
    }

    /// Human-readable, URL-sanitized message.
    pub fn message(&self) -> String {
        self.to_string()
    }
}

impl std::fmt::Display for ExError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExError::HttpStatus(code) => write!(f, "HTTP {code}: non-ok status"),
            ExError::SadPanda => f.write_str(
                "sad panda: ExHentai rejected the session (expired ipb_member_id/ipb_pass_hash, or a blocked outbound IP)",
            ),
            ExError::IPBanned => f.write_str("ip banned"),
            ExError::ImageTooLarge => f.write_str("image too large"),
            ExError::RequestFailed(detail) => write!(f, "request failed: {detail}"),
            ExError::ParsingFailed(detail) => write!(f, "parsing failed: {detail}"),
            ExError::ApiError(detail) => write!(f, "api error: {detail}"),
            ExError::NoMetadata => f.write_str("no metadata returned"),
            ExError::NotFound => f.write_str("not found"),
        }
    }
}

impl std::error::Error for ExError {}

impl From<SdkError> for ExError {
    fn from(err: SdkError) -> Self {
        map_sdk_error("upstream", "", &err)
    }
}

pub fn is_permanent_upstream_error(err: &ExError) -> bool {
    err.is_permanent()
}

pub fn http_status_code(err: &ExError) -> Option<u16> {
    err.status_code()
}

fn lock_unpoison<T>(m: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn sanitize_url(raw: &str) -> String {
    sdk_sanitize_url(raw)
}

/// Site base URL; unknown values fall back to ExHentai.
pub fn site_base_url(site: &str) -> &'static str {
    if site == SITE_EHENTAI {
        EHENTAI_URL
    } else {
        EXHENTAI_URL
    }
}

/// Builds a gallery URL on the given site base.
pub fn gallery_url_at(base: &str, id: &str, token: &str) -> String {
    format!("{base}/g/{id}/{token}/")
}

pub fn build_nl_fallback_url(page_url: &str, onclick: &str) -> String {
    e_hentai_parser::build_nl_fallback_url(page_url, onclick)
}

pub fn page_url_gallery_id(raw_url: &str) -> Option<i64> {
    e_hentai_parser::page_url_gallery_id(raw_url)
}

pub fn parse_stars(stars: &str) -> f64 {
    sdk_parse_stars(stars)
}

pub fn parse_gallery_url(raw: &str) -> (String, String, String) {
    sdk_parse_gallery_url(raw)
}

pub fn build_category_filter(categories: &[String]) -> String {
    sdk_build_category_filter(categories)
}

/// Renders upstream search query parameters.
pub fn build_search_query(
    keyword: &str,
    categories: &[String],
    opts: Option<&SearchOptions>,
) -> e_hentai_parser::Query {
    sdk_build_search_query(keyword, categories, opts)
}

// ---------------------------------------------------------------------------
// URL validation
// ---------------------------------------------------------------------------

fn is_blocked_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
            {
                return true;
            }
            v6.to_ipv4_mapped().map(is_blocked_ip_v4).unwrap_or(false)
        }
    }
}

fn is_blocked_ip_v4(v4: std::net::Ipv4Addr) -> bool {
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
}

pub fn is_blocked_internal_host(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    if host == "localhost" || host == "127.0.0.1" || host == "::1" {
        return true;
    }
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host.as_str());
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        return is_blocked_ip(ip);
    }
    false
}

fn parse_https_url(raw_url: &str, missing_message: &str) -> Result<Url, String> {
    if raw_url.is_empty() {
        return Err(missing_message.to_string());
    }
    let u = Url::parse(raw_url).map_err(|_| "invalid url".to_string())?;
    if u.scheme() != "https" {
        return Err(format!("unsupported URL scheme: {}", u.scheme()));
    }
    let host = u.host_str().unwrap_or("");
    if host.is_empty() {
        return Err("invalid url: missing host".to_string());
    }
    if is_blocked_internal_host(host) {
        return Err("unsupported URL: internal address not allowed".to_string());
    }
    Ok(u)
}

pub fn validate_thumbnail_url(raw_url: &str) -> Result<(), String> {
    let u = parse_https_url(raw_url, "missing url parameter")?;
    let host = u.host_str().unwrap_or("");
    match host {
        "s.exhentai.org" | "ehgt.org" | "ul.e-hentai.org" => Ok(()),
        _ => Err("unsupported URL: domain not allowed".to_string()),
    }
}

pub fn validate_page_url(raw_url: &str) -> Result<(), String> {
    let u = parse_https_url(raw_url, "missing url parameter")?;
    let host = u.host_str().unwrap_or("");
    if host == "exhentai.org" || host == "e-hentai.org" {
        Ok(())
    } else {
        Err("unsupported URL: domain not allowed".to_string())
    }
}

pub fn validate_page_thumbnail_url(raw_url: &str) -> Result<(), String> {
    let u = parse_https_url(raw_url, "missing url parameter")?;
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    for allowed in ["hath.network", "e-hentai.org", "exhentai.org", "ehgt.org"] {
        if host == allowed || host.ends_with(&format!(".{allowed}")) {
            return Ok(());
        }
    }
    Err("unsupported URL: domain not allowed".to_string())
}

pub fn validate_upstream_url(raw_url: &str) -> Result<(), String> {
    let u = parse_https_url(raw_url, "missing url")?;
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    for allowed in ["exhentai.org", "e-hentai.org", "ehgt.org", "hath.network"] {
        if host == allowed || host.ends_with(&format!(".{allowed}")) {
            return Ok(());
        }
    }
    Err("unsupported URL: domain not allowed".to_string())
}

fn is_torrent_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "exhentai.org" || host == "e-hentai.org"
}

// ---------------------------------------------------------------------------
// Page classification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageClass {
    Ok,
    SadPanda,
    IPBanned,
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn find_ascii_case_insensitive(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() || needle.len() > haystack.len() - from {
        return None;
    }
    let first = needle[0].to_ascii_lowercase();
    let mut i = from;
    while i + needle.len() <= haystack.len() {
        if haystack[i].to_ascii_lowercase() == first
            && haystack[i..i + needle.len()]
                .iter()
                .zip(needle.iter())
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub fn classify_page(data: &[u8]) -> PageClass {
    let mut has_text = false;
    let mut in_body = false;
    let mut raw_tag: Option<&'static str> = None;
    let mut ip_banned = false;
    let mut i = 0usize;

    while i < data.len() {
        if let Some(tag) = raw_tag {
            let closing = format!("</{tag}");
            let Some(found) = find_ascii_case_insensitive(data, closing.as_bytes(), i) else {
                if found_text(data, i, data.len()) {
                    has_text = true;
                }
                break;
            };
            if found_text(data, i, found) {
                has_text = true;
            }
            let end = data[found..]
                .iter()
                .position(|&b| b == b'>')
                .map(|p| found + p + 1)
                .unwrap_or(data.len());
            raw_tag = None;
            i = end;
            continue;
        }

        if data[i] == b'<' {
            if data[i..].starts_with(b"<!--") {
                if let Some(end) = find_subslice(data, b"-->", i + 4) {
                    i = end + 3;
                } else {
                    break;
                }
                continue;
            }
            if data[i..].starts_with(b"<!") || data[i..].starts_with(b"<?") {
                if let Some(end) = data[i..].iter().position(|&b| b == b'>') {
                    i = i + end + 1;
                } else {
                    break;
                }
                continue;
            }
            let mut j = i + 1;
            let is_end = j < data.len() && data[j] == b'/';
            if is_end {
                j += 1;
            }
            while j < data.len() && data[j].is_ascii_whitespace() {
                j += 1;
            }
            let name_start = j;
            while j < data.len()
                && !data[j].is_ascii_whitespace()
                && data[j] != b'>'
                && data[j] != b'/'
            {
                j += 1;
            }
            let name = &data[name_start..j];
            let tag_end = data[j..]
                .iter()
                .position(|&b| b == b'>')
                .map(|p| j + p + 1)
                .unwrap_or(data.len());
            let lower = tag_name_lower(name);
            if is_end {
                if lower == "body" {
                    in_body = false;
                }
            } else if lower == "body" {
                in_body = true;
            }
            if lower == "script" {
                raw_tag = Some("script");
            } else if lower == "style" {
                raw_tag = Some("style");
            }
            i = tag_end;
            continue;
        }

        let next = data[i..]
            .iter()
            .position(|&b| b == b'<')
            .map(|p| i + p)
            .unwrap_or(data.len());
        let text = &data[i..next];
        if !text.is_empty() {
            has_text = true;
            if in_body && contains_bytes(text, IP_BAN_MARKER) {
                ip_banned = true;
            }
        }
        i = next;
    }

    if !has_text {
        PageClass::SadPanda
    } else if ip_banned {
        PageClass::IPBanned
    } else {
        PageClass::Ok
    }
}

fn found_text(_data: &[u8], start: usize, end: usize) -> bool {
    end > start
}

fn find_subslice(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > haystack.len() || needle.len() > haystack.len() - from {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

fn tag_name_lower(raw: &[u8]) -> String {
    raw.iter().map(|b| b.to_ascii_lowercase() as char).collect()
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

fn map_sdk_error(op: &str, target: &str, err: &SdkError) -> ExError {
    let safe_target = if target.is_empty() {
        String::new()
    } else {
        sanitize_url(target)
    };
    let context = if safe_target.is_empty() {
        op.to_string()
    } else {
        format!("{op} ({safe_target})")
    };

    if err.is(ErrorKind::HttpStatus) {
        if let Some(code) = err.status_code() {
            return ExError::HttpStatus(code);
        }
    }
    if err.is(ErrorKind::IpBanned) {
        return ExError::IPBanned;
    }
    if err.is(ErrorKind::PermissionDenied) {
        return ExError::HttpStatus(403);
    }
    if err.is(ErrorKind::RateLimited) {
        return ExError::HttpStatus(429);
    }
    if err.is(ErrorKind::AccessBlocked) {
        return ExError::RequestFailed(format!("{context}: {}", err.message()));
    }
    if err.is(ErrorKind::NotAuthenticated) || err.is(ErrorKind::SessionExpired) {
        return ExError::SadPanda;
    }
    if err.is(ErrorKind::GalleryUnavailable) {
        return ExError::HttpStatus(404);
    }
    if err.is(ErrorKind::TooManyRedirects)
        || err.is(ErrorKind::CrossOriginRedirect)
        || err.is(ErrorKind::ResponseTooLarge)
        || err.is(ErrorKind::InvalidUrl)
        || err.is(ErrorKind::InvalidArgument)
        || err.is(ErrorKind::InvalidConfig)
    {
        return ExError::RequestFailed(format!("{context}: {}", err.message()));
    }
    if err.is(ErrorKind::Parse)
        || err.is(ErrorKind::EmptyInput)
        || err.is(ErrorKind::NoResultsTable)
        || err.is(ErrorKind::UnexpectedPage)
        || err.is(ErrorKind::MissingCredentials)
    {
        return ExError::ParsingFailed(format!("{context}: {}", err.message()));
    }
    if err.is(ErrorKind::Timeout) || err.is(ErrorKind::Network) || err.is(ErrorKind::Cancelled) {
        return ExError::RequestFailed(format!("{context}: {}", err.message()));
    }
    if let Some(code) = err.status_code() {
        return ExError::HttpStatus(code);
    }
    ExError::RequestFailed(format!("{context}: {}", err.message()))
}

#[derive(Debug)]
struct SdkOpError {
    error: ExError,
    unexpected_page: bool,
}

impl SdkOpError {
    fn from_sdk(op: &str, target: &str, err: &SdkError) -> Self {
        Self {
            error: map_sdk_error(op, target, err),
            unexpected_page: err.is(ErrorKind::UnexpectedPage),
        }
    }

    fn direct(error: ExError) -> Self {
        Self {
            error,
            unexpected_page: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Fetch cache (TTL + entry cap + singleflight only)
// ---------------------------------------------------------------------------

type CachedValue = Arc<dyn Any + Send + Sync>;
type FlightResult = Result<CachedValue, ExError>;

struct FetchEntry {
    value: CachedValue,
    expires: Instant,
}

static FETCH_CACHE: LazyLock<StdMutex<HashMap<String, FetchEntry>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));
static FETCH_IN_FLIGHT: LazyLock<StdMutex<HashMap<String, watch::Sender<Option<FlightResult>>>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

fn fetch_key(session: &UserSession, mode: &str, target: &str) -> String {
    format!("{}|{}|{}", session.client_id(), mode, target)
}

fn get_fetch_entry(key: &str) -> Option<CachedValue> {
    let mut cache = lock_unpoison(&FETCH_CACHE);
    let now = Instant::now();
    match cache.get(key) {
        Some(entry) if now <= entry.expires => Some(entry.value.clone()),
        Some(_) => {
            cache.remove(key);
            None
        }
        None => None,
    }
}

fn set_fetch_entry(key: String, value: CachedValue) {
    let mut cache = lock_unpoison(&FETCH_CACHE);
    let now = Instant::now();
    cache.retain(|_, entry| now <= entry.expires);
    cache.remove(&key);
    while cache.len() >= FETCH_CACHE_MAX_ENTRIES {
        let Some(victim) = cache.keys().next().cloned() else {
            break;
        };
        cache.remove(&victim);
    }
    cache.insert(
        key,
        FetchEntry {
            value,
            expires: now + DEFAULT_FETCH_CACHE_TTL,
        },
    );
}

fn remove_in_flight(key: &str) {
    let mut flights = lock_unpoison(&FETCH_IN_FLIGHT);
    flights.remove(key);
}

async fn await_flight(
    mut rx: watch::Receiver<Option<FlightResult>>,
) -> Result<CachedValue, ExError> {
    loop {
        let current: Option<FlightResult> = (*rx.borrow_and_update()).clone();
        if let Some(result) = current {
            return result;
        }
        if rx.changed().await.is_err() {
            return Err(ExError::RequestFailed(
                "shared upstream fetch was cancelled".to_string(),
            ));
        }
    }
}

async fn fetch_once_conditional<T, F, Fut>(key: String, fetch: F) -> Result<T, ExError>
where
    T: Clone + Send + Sync + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<(T, bool), ExError>> + Send + 'static,
{
    if let Some(value) = get_fetch_entry(&key) {
        return downcast_value::<T>(value);
    }

    let (tx, rx, leader) = {
        let mut flights = lock_unpoison(&FETCH_IN_FLIGHT);
        if let Some(sender) = flights.get(&key) {
            (None, sender.subscribe(), false)
        } else {
            let (tx, rx) = watch::channel::<Option<FlightResult>>(None);
            flights.insert(key.clone(), tx.clone());
            (Some(tx), rx, true)
        }
    };

    if !leader {
        let value = await_flight(rx).await?;
        return downcast_value::<T>(value);
    }

    let leader_tx = tx.expect("leader has sender");
    let task_key = key.clone();
    tokio::spawn(async move {
        let result = match tokio::time::timeout(UPSTREAM_DOC_TIMEOUT, fetch()).await {
            Ok(Ok((value, cacheable))) => {
                let arc: CachedValue = Arc::new(value);
                if cacheable {
                    set_fetch_entry(task_key.clone(), arc.clone());
                }
                Ok(arc)
            }
            Ok(Err(err)) => Err(err),
            Err(_) => Err(ExError::RequestFailed(
                "upstream fetch timed out".to_string(),
            )),
        };
        leader_tx.send_replace(Some(result));
        remove_in_flight(&task_key);
    });

    let value = await_flight(rx).await?;
    downcast_value::<T>(value)
}

async fn fetch_once<T, F, Fut>(key: String, fetch: F) -> Result<T, ExError>
where
    T: Clone + Send + Sync + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, ExError>> + Send + 'static,
{
    let future = fetch();
    fetch_once_conditional(key, move || async move {
        let value = future.await?;
        Ok((value, true))
    })
    .await
}

fn downcast_value<T: Clone + 'static>(value: CachedValue) -> Result<T, ExError> {
    value
        .downcast_ref::<T>()
        .cloned()
        .ok_or_else(|| ExError::RequestFailed("unexpected fetch cache value".to_string()))
}

/// Clears every short-lived cached upstream value.
pub fn clear_fetch_cache() {
    lock_unpoison(&FETCH_CACHE).clear();
}

pub fn fetch_cache_entry_count() -> usize {
    lock_unpoison(&FETCH_CACHE).len()
}

/// Drops cache entries and the heal gate belonging to one session identity.
pub fn release_client(client_id: &str) {
    let prefix = format!("{client_id}|");
    {
        let mut cache = lock_unpoison(&FETCH_CACHE);
        cache.retain(|key, _| !key.starts_with(&prefix));
    }
    let mut gates = lock_unpoison(&HEAL_GATES);
    gates.remove(client_id);
}

// ---------------------------------------------------------------------------
// Igneous heal-once gate
// ---------------------------------------------------------------------------

static HEAL_GATES: LazyLock<StdMutex<HashMap<String, Instant>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

fn heal_gate_allow(client_id: &str) -> bool {
    let gates = lock_unpoison(&HEAL_GATES);
    match gates.get(client_id) {
        Some(blocked_until) => Instant::now() >= *blocked_until,
        None => true,
    }
}

fn heal_gate_record(client_id: &str, ok: bool) {
    let mut gates = lock_unpoison(&HEAL_GATES);
    if ok {
        gates.remove(client_id);
    } else {
        gates.insert(
            client_id.to_string(),
            Instant::now() + IGNEOUS_HEAL_COOLDOWN,
        );
    }
}

pub fn clear_heal_gates() {
    lock_unpoison(&HEAL_GATES).clear();
}

pub fn reset_for_tests() {
    clear_fetch_cache();
    clear_heal_gates();
    clear_listing_cursors();
}

fn log_igneous_heal(target: &str) {
    let safe = sanitize_url(target);
    crate::log_event!(
        Warn,
        "exhentai rejected the igneous cookie; retrying without it",
        "url" => safe,
        "hint" => "the user should re-save the cookie in settings to stop the extra round trip"
    );
}

// ---------------------------------------------------------------------------
// SDK invocation
// ---------------------------------------------------------------------------

async fn sdk_attempt<T, F>(
    session: &UserSession,
    target: &str,
    call: Arc<F>,
) -> Result<Result<T, SdkError>, ExError>
where
    T: Send + 'static,
    F: Fn(&e_hentai_parser::Client) -> Result<T, SdkError> + Send + Sync + 'static,
{
    let jar = session.sdk_jar().await;
    let cfg = session
        .sdk_config(target, jar.clone())
        .map_err(ExError::RequestFailed)?;
    let joined = tokio::task::spawn_blocking(move || {
        let result = match e_hentai_parser::new_client(cfg) {
            Ok(client) => call(&client),
            Err(err) => Err(err),
        };
        (result, jar)
    })
    .await
    .map_err(|e| ExError::RequestFailed(format!("sdk task failed: {e}")))?;
    let (result, after_jar) = joined;
    session.sync_sdk_cookies(&after_jar).await;
    Ok(result)
}

async fn sdk_do_detailed<T, F>(
    session: &UserSession,
    target: &str,
    op: &str,
    call: F,
) -> Result<T, SdkOpError>
where
    T: Send + 'static,
    F: Fn(&e_hentai_parser::Client) -> Result<T, SdkError> + Send + Sync + 'static,
{
    let call = Arc::new(call);
    let first = sdk_attempt(session, target, call.clone())
        .await
        .map_err(SdkOpError::direct)?;
    let first_err = match first {
        Ok(value) => return Ok(value),
        Err(err) => err,
    };
    let mapped = SdkOpError::from_sdk(op, target, &first_err);
    if !matches!(&mapped.error, ExError::SadPanda) {
        return Err(mapped);
    }

    let client_id = session.client_id().to_string();
    if !heal_gate_allow(&client_id) || !session.drop_igneous().await {
        return Err(mapped);
    }
    log_igneous_heal(target);

    match sdk_attempt(session, target, call).await {
        Ok(Ok(value)) => {
            heal_gate_record(&client_id, true);
            Ok(value)
        }
        Ok(Err(second_err)) => {
            heal_gate_record(&client_id, false);
            Err(SdkOpError::from_sdk(op, target, &second_err))
        }
        Err(err) => {
            heal_gate_record(&client_id, false);
            Err(SdkOpError::direct(err))
        }
    }
}

async fn sdk_do<T, F>(session: &UserSession, target: &str, op: &str, call: F) -> Result<T, ExError>
where
    T: Send + 'static,
    F: Fn(&e_hentai_parser::Client) -> Result<T, SdkError> + Send + Sync + 'static,
{
    sdk_do_detailed(session, target, op, call)
        .await
        .map_err(|detail| detail.error)
}

// ---------------------------------------------------------------------------
// Raw HTTP helpers
// ---------------------------------------------------------------------------

fn is_redirect_status(code: u16) -> bool {
    matches!(code, 301 | 302 | 303 | 307 | 308)
}

fn request_failed_text(message: impl Into<String>) -> ExError {
    ExError::RequestFailed(message.into())
}

fn reqwest_failure(err: &reqwest::Error) -> ExError {
    if err.is_timeout() {
        ExError::RequestFailed("upstream request timed out".to_string())
    } else if err.is_connect() {
        ExError::RequestFailed("upstream connection failed".to_string())
    } else if err.is_redirect() {
        ExError::RequestFailed("upstream redirect failed".to_string())
    } else {
        ExError::RequestFailed("upstream transport error".to_string())
    }
}

struct RawResponse {
    status: StatusCode,
    #[allow(dead_code)]
    headers: HeaderMap,
    body: Vec<u8>,
    #[allow(dead_code)]
    final_url: Url,
}

async fn raw_request_follow(
    session: &UserSession,
    method: Method,
    target: &str,
    mut body: Option<Vec<u8>>,
    mut content_type: Option<&str>,
    timeout: Duration,
) -> Result<(reqwest::Response, Url), ExError> {
    let mut current = Url::parse(target).map_err(|_| request_failed_text("invalid URL"))?;
    let mut method = method;
    let mut referer: Option<String> = None;
    let mut hops = 0usize;

    loop {
        let current_string = current.to_string();
        validate_upstream_url(&current_string).map_err(request_failed_text)?;
        if !current.username().is_empty() || current.password().is_some() {
            return Err(request_failed_text("URL must not contain userinfo"));
        }

        let mut builder = session
            .build_request(method.clone(), &current_string)
            .await
            .map_err(request_failed_text)?;
        if let Some(referer) = &referer {
            builder = builder.header(REFERER, referer.as_str());
        }
        if let Some(body_bytes) = &body {
            builder = builder
                .header(
                    CONTENT_TYPE,
                    content_type.unwrap_or("application/x-www-form-urlencoded"),
                )
                .body(body_bytes.clone());
        }

        let resp = match tokio::time::timeout(timeout, builder.send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => return Err(reqwest_failure(&err)),
            Err(_) => return Err(request_failed_text("upstream request timed out")),
        };
        session.absorb_response_headers(resp.headers()).await;

        let status = resp.status();
        if is_redirect_status(status.as_u16()) {
            let location = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            if let Some(location) = location {
                if !location.trim().is_empty() {
                    if hops >= MAX_REDIRECTS {
                        return Err(request_failed_text(format!(
                            "stopped after {MAX_REDIRECTS} redirects"
                        )));
                    }
                    let next = current
                        .join(location.trim())
                        .map_err(|_| request_failed_text("invalid redirect target"))?;
                    validate_upstream_url(next.as_str()).map_err(request_failed_text)?;
                    if !next.username().is_empty() || next.password().is_some() {
                        return Err(request_failed_text("invalid redirect target"));
                    }
                    let code = status.as_u16();
                    if code == 303 || ((code == 301 || code == 302) && method == Method::POST) {
                        method = Method::GET;
                        body = None;
                        content_type = None;
                    }
                    referer = Some(current_string);
                    current = next;
                    hops += 1;
                    continue;
                }
            }
        }
        return Ok((resp, current));
    }
}

async fn read_body_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, ExError> {
    let mut out = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(request_failed_text("upstream response timed out"));
        }
        let chunk = match tokio::time::timeout(remaining, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => break,
            Ok(Err(err)) => return Err(reqwest_failure(&err)),
            Err(_) => return Err(request_failed_text("upstream response timed out")),
        };
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(request_failed_text(format!(
                "upstream response exceeds {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn raw_fetch_bytes(
    session: &UserSession,
    method: Method,
    target: &str,
    body: Option<Vec<u8>>,
    content_type: Option<&str>,
    timeout: Duration,
    max_bytes: usize,
) -> Result<RawResponse, ExError> {
    let started = Instant::now();
    let (resp, final_url) =
        raw_request_follow(session, method, target, body, content_type, timeout).await?;
    let status = resp.status();
    let headers = resp.headers().clone();
    let deadline = started + timeout;
    let body = read_body_limited(resp, max_bytes, deadline).await?;
    Ok(RawResponse {
        status,
        headers,
        body,
        final_url,
    })
}

async fn raw_open_stream(
    session: &UserSession,
    target: &str,
    timeout: Duration,
) -> Result<(reqwest::Response, Url), ExError> {
    raw_request_follow(session, Method::GET, target, None, None, timeout).await
}

// ---------------------------------------------------------------------------
// Raw document page fetch with igneous heal
// ---------------------------------------------------------------------------

async fn do_page_once(
    session: &UserSession,
    method: Method,
    target: &str,
    body: Option<Vec<u8>>,
    content_type: Option<&str>,
) -> Result<Vec<u8>, ExError> {
    let raw = raw_fetch_bytes(
        session,
        method,
        target,
        body,
        content_type,
        UPSTREAM_DOC_TIMEOUT,
        MAX_DOC_BYTES,
    )
    .await?;
    if raw.status != StatusCode::OK {
        return Err(ExError::HttpStatus(raw.status.as_u16()));
    }
    match classify_page(&raw.body) {
        PageClass::SadPanda => Err(ExError::SadPanda),
        PageClass::IPBanned => Err(ExError::IPBanned),
        PageClass::Ok => Ok(raw.body),
    }
}

async fn do_page_with_heal(
    session: &UserSession,
    method: Method,
    target: &str,
    body: Option<Vec<u8>>,
    content_type: Option<&str>,
) -> Result<Vec<u8>, ExError> {
    let first = do_page_once(session, method.clone(), target, body.clone(), content_type).await;
    let err = match first {
        Ok(data) => return Ok(data),
        Err(err) => err,
    };
    if !matches!(&err, ExError::SadPanda) {
        return Err(err);
    }
    let client_id = session.client_id().to_string();
    if !heal_gate_allow(&client_id) || !session.drop_igneous().await {
        return Err(err);
    }
    log_igneous_heal(target);
    let second = do_page_once(session, method, target, body, content_type).await;
    heal_gate_record(&client_id, second.is_ok());
    second
}

// ---------------------------------------------------------------------------
// Metadata API (gdata)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct GalleryMetadata {
    pub gid: i64,
    pub token: String,
    pub archiver_key: String,
    pub title: String,
    pub title_jpn: String,
    pub category: String,
    pub thumb: String,
    pub uploader: String,
    pub posted: String,
    pub filecount: String,
    pub filesize: i64,
    pub expunged: bool,
    pub rating: String,
    pub torrentcount: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tags: Vec<String>,
    pub parent_gid: String,
    pub parent_key: String,
    pub first_gid: String,
    pub first_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Deserialize, Default)]
struct GdataResponse {
    #[serde(default)]
    gmetadata: Option<Vec<GalleryMetadata>>,
}

async fn post_gallery_metadata_request(
    session: &UserSession,
    gid: i64,
    token: &str,
) -> Result<GalleryMetadata, ExError> {
    let body_value = serde_json::json!({
        "method": "gdata",
        "gidlist": [[gid, token]],
        "namespace": 1,
    });
    let body = serde_json::to_vec(&body_value)
        .map_err(|e| request_failed_text(format!("encode gdata request: {e}")))?;
    let raw = raw_fetch_bytes(
        session,
        Method::POST,
        GDATA_API_URL,
        Some(body),
        Some("application/json"),
        UPSTREAM_DOC_TIMEOUT,
        MAX_DOC_BYTES,
    )
    .await?;
    if raw.status != StatusCode::OK {
        return Err(ExError::HttpStatus(raw.status.as_u16()));
    }
    let parsed: GdataResponse = serde_json::from_slice(&raw.body)
        .map_err(|e| ExError::ParsingFailed(format!("gdata response: {e}")))?;
    let Some(mut list) = parsed.gmetadata else {
        return Err(ExError::NoMetadata);
    };
    if list.is_empty() {
        return Err(ExError::NoMetadata);
    }
    let meta = list.remove(0);
    if !meta.error.is_empty() {
        return Err(ExError::ApiError(meta.error));
    }
    Ok(meta)
}

/// Fetches official API gallery metadata, sharing concurrent/recent lookups.
pub async fn fetch_gallery_metadata(
    session: &UserSession,
    gid: i64,
    token: &str,
) -> Result<GalleryMetadata, ExError> {
    let key = fetch_key(session, "GDATA", &format!("{gid}:{token}"));
    let session = session.clone();
    let token = token.to_string();
    fetch_once(key, move || async move {
        post_gallery_metadata_request(&session, gid, &token).await
    })
    .await
}

pub async fn post_gallery_metadata(
    session: &UserSession,
    gid: i64,
    token: &str,
) -> Result<GalleryMetadata, ExError> {
    fetch_gallery_metadata(session, gid, token).await
}

// ---------------------------------------------------------------------------
// Gallery details, pages and streaming walk
// ---------------------------------------------------------------------------

pub async fn scrape_gallery_details(
    session: &UserSession,
    gallery_url: &str,
) -> Result<GalleryDetail, ExError> {
    let key = fetch_key(session, "DETAIL", gallery_url);
    let session = session.clone();
    let gallery_url = gallery_url.to_string();
    fetch_once(key, move || async move {
        let call_url = gallery_url.clone();
        let detail = sdk_do(&session, &gallery_url, "gallery detail", move |client| {
            client.get_gallery(&call_url)
        })
        .await?;
        Ok(detail)
    })
    .await
}

async fn fetch_gallery_pages_uncached(
    session: &UserSession,
    target: &str,
) -> Result<GalleryPages, ExError> {
    let call_target = target.to_string();
    sdk_do(session, target, "gallery pages", move |client| {
        client.get_gallery_pages(&call_target)
    })
    .await
}

pub async fn fetch_gallery_pages(
    session: &UserSession,
    gallery_url: &str,
) -> Result<GalleryPages, ExError> {
    let key = fetch_key(session, "PAGES", gallery_url);
    let session = session.clone();
    let gallery_url = gallery_url.to_string();
    fetch_once(key, move || async move {
        fetch_gallery_pages_uncached(&session, &gallery_url).await
    })
    .await
}

/// Fetches a page-list document directly, bypassing shared fetch caches.
pub async fn get_gallery_pages_direct(
    session: &UserSession,
    gallery_url: &str,
) -> Result<GalleryPages, ExError> {
    fetch_gallery_pages_uncached(session, gallery_url).await
}

pub async fn scrape_gallery_pages(
    session: &UserSession,
    gallery_url: &str,
) -> Result<GalleryPages, ExError> {
    fetch_gallery_pages(session, gallery_url).await
}

pub async fn scrape_gallery_total(
    session: &UserSession,
    gallery_url: &str,
) -> Result<i64, ExError> {
    let pages = fetch_gallery_pages(session, gallery_url).await?;
    if pages.total <= 0 {
        return Err(ExError::ParsingFailed(
            "cannot determine gallery total: \".gpc\" counter missing or invalid".to_string(),
        ));
    }
    Ok(pages.total)
}

pub fn gallery_pages_walk_budget(total: i64) -> Duration {
    let millis = 30_000i64.saturating_add(total.max(0).saturating_mul(500));
    Duration::from_millis(millis.clamp(60_000, 600_000) as u64)
}

#[derive(Debug, Clone, Serialize)]
pub struct PageBatch {
    pub total: i64,
    pub page_urls: Vec<String>,
    pub thumbnails: Vec<GalleryPageThumb>,
}

fn convert_thumbnails(thumbs: &[e_hentai_parser::GalleryPageThumb]) -> Vec<GalleryPageThumb> {
    thumbs.iter().map(GalleryPageThumb::from).collect()
}

/// Walks every thumbnail page for a gallery, emitting batches in page order.
///
/// `emit` is awaited before the next batch. Errors returned by `emit` abort the
/// walk and are returned unchanged. The returned value is `Ok(())` only for a
/// verifiably complete list (received count equals the `.gpc` total).
pub async fn walk_gallery_pages<F, Fut>(
    session: &UserSession,
    gallery_url: &str,
    mut emit: F,
) -> Result<(), ExError>
where
    F: FnMut(PageBatch) -> Fut,
    Fut: Future<Output = Result<(), ExError>>,
{
    let first = fetch_gallery_pages(session, gallery_url).await?;
    let total = first.total;
    if total <= 0 {
        return Err(ExError::ParsingFailed(
            "cannot determine gallery total: \".gpc\" counter missing or invalid".to_string(),
        ));
    }
    if first.page_urls.is_empty() {
        return Err(ExError::ParsingFailed(
            "cannot determine gallery total: no page links in the gallery document".to_string(),
        ));
    }
    emit(PageBatch {
        total,
        page_urls: first.page_urls.clone(),
        thumbnails: convert_thumbnails(&first.thumbnails),
    })
    .await?;
    let mut received = first.page_urls.len() as i64;
    let per_page = first.page_urls.len() as i64;
    let budget = gallery_pages_walk_budget(total);
    let deadline = tokio::time::Instant::now() + budget;
    let gallery_base = Url::parse(gallery_url)
        .map_err(|_| ExError::RequestFailed("invalid gallery URL".to_string()))?;

    let walk_result = tokio::time::timeout_at(deadline, async {
        let mut p = 1i64;
        while received < total {
            let pages_left = (total - received + per_page - 1) / per_page;
            let window = std::cmp::min(4, pages_left.max(1)) as usize;
            let mut futures = Vec::with_capacity(window);
            for j in 0..window {
                let mut u = gallery_base.clone();
                u.set_query(Some(&format!("p={}", p + j as i64)));
                let page_url = u.to_string();
                let session = session.clone();
                futures.push(async move { fetch_gallery_pages(&session, &page_url).await });
            }
            let pages = join_all(futures).await;
            for (j, page_res) in pages.into_iter().enumerate() {
                let page = page_res?;
                if received >= total {
                    break;
                }
                if page.page_urls.is_empty() {
                    return Err(ExError::ParsingFailed(format!(
                        "incomplete page list: thumbnail page {} is empty, got {} of {} pages",
                        p + j as i64,
                        received,
                        total
                    )));
                }
                let count = page.page_urls.len() as i64;
                emit(PageBatch {
                    total,
                    page_urls: page.page_urls,
                    thumbnails: convert_thumbnails(&page.thumbnails),
                })
                .await?;
                received += count;
            }
            p += window as i64;
        }
        if received != total {
            return Err(ExError::ParsingFailed(format!(
                "incomplete page list: got {} pages, want {}",
                received, total
            )));
        }
        Ok(())
    })
    .await;

    match walk_result {
        Ok(result) => result,
        Err(_) => Err(ExError::RequestFailed(
            "gallery pages walk timed out".to_string(),
        )),
    }
}

/// Streams page batches through an mpsc channel, preserving page order.
pub async fn stream_gallery_pages(
    session: &UserSession,
    gallery_url: &str,
    tx: mpsc::Sender<PageBatch>,
) -> Result<(), ExError> {
    walk_gallery_pages(session, gallery_url, move |batch| {
        let tx = tx.clone();
        async move {
            tx.send(batch).await.map_err(|_| {
                ExError::RequestFailed("gallery pages stream receiver closed".to_string())
            })
        }
    })
    .await
}

/// Fetches the sprite thumbnail geometry for one page index, without walking
/// the whole gallery.
pub async fn scrape_gallery_page_thumb(
    session: &UserSession,
    gallery_url: &str,
    index: i64,
) -> Result<(GalleryPageThumb, bool), ExError> {
    if index < 0 {
        return Ok((GalleryPageThumb::default(), false));
    }
    let first = get_gallery_pages_direct(session, gallery_url).await?;
    if first.total > 0 && index >= first.total {
        return Ok((GalleryPageThumb::default(), false));
    }
    let per_page = first.page_urls.len() as i64;
    if per_page == 0 {
        return Ok((GalleryPageThumb::default(), false));
    }
    if index < per_page {
        let idx = index as usize;
        if let Some(thumb) = first.thumbnails.get(idx) {
            if !thumb.sprite_url.is_empty() {
                return Ok((GalleryPageThumb::from(thumb), true));
            }
        }
        return Ok((GalleryPageThumb::default(), false));
    }
    let mut u = Url::parse(gallery_url)
        .map_err(|_| ExError::RequestFailed("invalid gallery URL".to_string()))?;
    u.set_query(Some(&format!("p={}", index / per_page)));
    let batch = get_gallery_pages_direct(session, u.as_str()).await?;
    let idx = (index % per_page) as usize;
    if let Some(thumb) = batch.thumbnails.get(idx) {
        if !thumb.sprite_url.is_empty() {
            return Ok((GalleryPageThumb::from(thumb), true));
        }
    }
    Ok((GalleryPageThumb::default(), false))
}

// ---------------------------------------------------------------------------
// Listings and search
// ---------------------------------------------------------------------------

struct CursorEntry {
    url: String,
    expires: Instant,
}

static LISTING_CURSORS: LazyLock<StdMutex<HashMap<String, CursorEntry>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

const LISTING_WALK_BUDGET: Duration = Duration::from_secs(90);

fn listing_cursor_key(first_url: &str, page: i64) -> String {
    format!("{first_url}\0{page}")
}

fn get_listing_cursor(first_url: &str, page: i64) -> Option<String> {
    let key = listing_cursor_key(first_url, page);
    let mut cursors = lock_unpoison(&LISTING_CURSORS);
    match cursors.get(&key) {
        Some(entry) if Instant::now() <= entry.expires => Some(entry.url.clone()),
        Some(_) => {
            cursors.remove(&key);
            None
        }
        None => None,
    }
}

fn set_listing_cursor(first_url: &str, page: i64, url: &str) {
    if url.is_empty() {
        return;
    }
    let mut cursors = lock_unpoison(&LISTING_CURSORS);
    if cursors.len() > 2000 {
        cursors.clear();
    }
    cursors.insert(
        listing_cursor_key(first_url, page),
        CursorEntry {
            url: url.to_string(),
            expires: Instant::now() + LISTING_CURSOR_TTL,
        },
    );
}

pub fn clear_listing_cursors() {
    lock_unpoison(&LISTING_CURSORS).clear();
}

enum ListingFetchError {
    NoNextPage,
    Ex(ExError),
}

async fn fetch_list_page(
    session: &UserSession,
    target: &str,
    search: bool,
) -> Result<ListPage, ExError> {
    let mode: &'static str = if search { "SEARCH" } else { "LISTING" };
    let op: &'static str = if search { "search" } else { "gallery listing" };
    let key = fetch_key(session, mode, target);
    let session = session.clone();
    let target_owned = target.to_string();
    fetch_once(key, move || async move {
        let call_target = target_owned.clone();
        let detailed = sdk_do_detailed(&session, &target_owned, op, move |client| {
            if search {
                client.get_search_page(&call_target)
            } else {
                client.get_listing_page(&call_target)
            }
        })
        .await;
        match detailed {
            Ok(page) => Ok(page),
            Err(detail) if detail.unexpected_page => Ok(ListPage::default()),
            Err(detail) => Err(detail.error),
        }
    })
    .await
}

async fn fetch_listing_page(
    session: &UserSession,
    first_url: &str,
    page: i64,
    search: bool,
) -> Result<ListPage, ListingFetchError> {
    if page <= 0 {
        let p = fetch_list_page(session, first_url, search)
            .await
            .map_err(ListingFetchError::Ex)?;
        set_listing_cursor(first_url, 1, &p.next_url);
        return Ok(p);
    }

    if let Some(next) = get_listing_cursor(first_url, page) {
        let p = fetch_list_page(session, &next, search)
            .await
            .map_err(ListingFetchError::Ex)?;
        set_listing_cursor(first_url, page + 1, &p.next_url);
        return Ok(p);
    }

    let deadline = Instant::now() + LISTING_WALK_BUDGET;
    let mut p = fetch_list_page(session, first_url, search)
        .await
        .map_err(ListingFetchError::Ex)?;
    set_listing_cursor(first_url, 1, &p.next_url);
    for i in 1..=page {
        if Instant::now() > deadline {
            return Err(ListingFetchError::Ex(ExError::RequestFailed(format!(
                "listing walk exceeded 90s budget at page {i}"
            ))));
        }
        let next = get_listing_cursor(first_url, i).ok_or(ListingFetchError::NoNextPage)?;
        p = fetch_list_page(session, &next, search)
            .await
            .map_err(ListingFetchError::Ex)?;
        set_listing_cursor(first_url, i + 1, &p.next_url);
    }
    Ok(p)
}

fn set_query_param(pairs: &mut Vec<(String, String)>, key: &str, value: &str) {
    pairs.retain(|(k, _)| k != key);
    pairs.push((key.to_string(), value.to_string()));
}

fn apply_nav_options(pairs: &mut Vec<(String, String)>, nav: Option<&ListingNavOptions>) {
    if let Some(nav) = nav {
        if !nav.seek.is_empty() {
            set_query_param(pairs, "seek", &nav.seek);
        }
        if !nav.jump.is_empty() {
            set_query_param(pairs, "jump", &nav.jump);
        }
    }
}

#[allow(dead_code)]
fn query_to_string(query: &e_hentai_parser::Query) -> String {
    let pairs: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    encode_pairs(&pairs)
}

pub async fn scrape_gallery_list(
    session: &UserSession,
    list_url: &str,
    page: i64,
    categories: &[String],
    opts: Option<&SearchOptions>,
    nav_opts: Option<&ListingNavOptions>,
) -> Result<(Vec<ListingResult>, ListingNav), ExError> {
    let mut u = Url::parse(list_url)
        .map_err(|_| ExError::RequestFailed("invalid listing URL".to_string()))?;
    let mut pairs: Vec<(String, String)> = u
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if let Some(opts) = opts {
        let params = build_search_query("", categories, Some(opts));
        for (k, v) in params.iter() {
            set_query_param(&mut pairs, k, v);
        }
    }
    apply_nav_options(&mut pairs, nav_opts);
    if pairs.is_empty() {
        u.set_query(None);
    } else {
        u.set_query(Some(&encode_pairs(&pairs)));
    }

    let p = match fetch_listing_page(session, u.as_str(), page, false).await {
        Ok(p) => p,
        Err(ListingFetchError::NoNextPage) => return Ok((Vec::new(), ListingNav::default())),
        Err(ListingFetchError::Ex(err)) => return Err(err),
    };
    if !p.results_found {
        return Ok((Vec::new(), ListingNav::from(&p.nav)));
    }
    let results: Vec<ListingResult> = p.results.iter().map(ListingResult::from).collect();
    Ok((results, ListingNav::from(&p.nav)))
}

pub async fn scrape_search(
    session: &UserSession,
    site_url: &str,
    keyword: &str,
    categories: &[String],
    page: i64,
    opts: Option<&SearchOptions>,
    nav_opts: Option<&ListingNavOptions>,
) -> Result<(i64, Vec<ListingResult>, ListingNav), ExError> {
    let mut u = Url::parse(site_url)
        .map_err(|_| ExError::RequestFailed("invalid search URL".to_string()))?;
    let query = build_search_query(keyword, categories, opts);
    let mut pairs: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    apply_nav_options(&mut pairs, nav_opts);
    if pairs.is_empty() {
        u.set_query(None);
    } else {
        u.set_query(Some(&encode_pairs(&pairs)));
    }
    let first_url = u.to_string();

    let p = match fetch_listing_page(session, &first_url, page, true).await {
        Ok(p) => p,
        Err(ListingFetchError::NoNextPage) => {
            if page == 0 {
                return Ok((0, Vec::new(), ListingNav::default()));
            }
            let first_page = fetch_list_page(session, &first_url, true).await?;
            if !first_page.search_total_ok || first_page.search_total == 0 {
                return Ok((0, Vec::new(), ListingNav::default()));
            }
            return Ok((first_page.search_total, Vec::new(), ListingNav::default()));
        }
        Err(ListingFetchError::Ex(err)) => return Err(err),
    };

    if !p.no_hits.is_empty() {
        return Ok((0, Vec::new(), ListingNav::default()));
    }

    let mut total = p.search_total;
    let mut total_ok = p.search_total_ok;
    if !total_ok && page > 0 {
        if let Ok(first_page) = fetch_list_page(session, &first_url, true).await {
            total = first_page.search_total;
            total_ok = first_page.search_total_ok;
        }
    }
    if !total_ok {
        return Err(ExError::ParsingFailed(
            "could not parse result count".to_string(),
        ));
    }
    if total == 0 {
        return Ok((0, Vec::new(), ListingNav::default()));
    }
    if !p.results_found {
        return Err(ExError::ParsingFailed("empty results table".to_string()));
    }
    let results: Vec<ListingResult> = p.results.iter().map(ListingResult::from).collect();
    Ok((total, results, ListingNav::from(&p.nav)))
}

// ---------------------------------------------------------------------------
// Torrents
// ---------------------------------------------------------------------------

pub async fn fetch_torrents(
    session: &UserSession,
    gallery_url: &str,
) -> Result<Vec<GalleryTorrent>, ExError> {
    let key = fetch_key(session, "TORRENTS", gallery_url);
    let session = session.clone();
    let gallery_url = gallery_url.to_string();
    fetch_once(key, move || async move {
        let call_url = gallery_url.clone();
        sdk_do(&session, &gallery_url, "gallery torrents", move |client| {
            client.get_torrents(&call_url)
        })
        .await
    })
    .await
}

pub async fn scrape_gallery_torrents(
    session: &UserSession,
    base: &str,
    id: &str,
    token: &str,
) -> Result<Vec<GalleryTorrent>, ExError> {
    let gallery_url = gallery_url_at(base, id, token);
    fetch_torrents(session, &gallery_url).await
}

pub async fn fetch_torrent_info(
    session: &UserSession,
    gallery_url: &str,
    gtid: &str,
) -> Result<TorrentInfo, ExError> {
    let cache_target = format!("{gallery_url}\n{gtid}");
    let key = fetch_key(session, "TORRENTINFO", &cache_target);
    let session = session.clone();
    let gallery_url = gallery_url.to_string();
    let gtid = gtid.to_string();
    fetch_once(key, move || async move {
        let call_url = gallery_url.clone();
        let call_gtid = gtid.clone();
        sdk_do(
            &session,
            &gallery_url,
            "gallery torrent info",
            move |client| client.get_torrent_info(&call_url, &call_gtid),
        )
        .await
    })
    .await
}

pub async fn scrape_gallery_torrent_info(
    session: &UserSession,
    base: &str,
    id: &str,
    token: &str,
    gtid: &str,
) -> Result<TorrentInfo, ExError> {
    let gallery_url = gallery_url_at(base, id, token);
    fetch_torrent_info(session, &gallery_url, gtid).await
}

pub async fn download_torrent(session: &UserSession, raw_url: &str) -> Result<Vec<u8>, ExError> {
    let u = Url::parse(raw_url)
        .map_err(|_| ExError::RequestFailed("invalid torrent URL".to_string()))?;
    let host = u.host_str().unwrap_or("");
    if u.scheme() != "https" || !is_torrent_host(host) {
        return Err(ExError::RequestFailed(format!(
            "refusing to fetch torrent from {:?}",
            host
        )));
    }
    let raw = raw_fetch_bytes(
        session,
        Method::GET,
        raw_url,
        None,
        None,
        UPSTREAM_DOC_TIMEOUT,
        MAX_TORRENT_BYTES,
    )
    .await?;
    if raw.status != StatusCode::OK {
        return Err(ExError::RequestFailed(format!(
            "torrent fetch failed with status {}",
            raw.status.as_u16()
        )));
    }
    if raw.body.len() > MAX_TORRENT_BYTES {
        return Err(ExError::RequestFailed(format!(
            "torrent exceeds {MAX_TORRENT_BYTES} bytes"
        )));
    }
    Ok(raw.body)
}

pub async fn fetch_torrent(session: &UserSession, raw_url: &str) -> Result<Vec<u8>, ExError> {
    download_torrent(session, raw_url).await
}

pub fn torrent_filename(name: &str, gtid: &str) -> String {
    let mut cleaned = name.trim().to_string();
    if let Some(stripped) = cleaned.strip_suffix(".torrent") {
        cleaned = stripped.to_string();
    }
    let mut out = String::with_capacity(cleaned.len());
    for ch in cleaned.chars() {
        match ch {
            '/' | '\\' | '"' | '\r' | '\n' | '\t' => out.push('_'),
            _ => out.push(ch),
        }
    }
    if out.is_empty() {
        out = format!("torrent-{gtid}");
    }
    out.push_str(".torrent");
    out
}

// ---------------------------------------------------------------------------
// My Tags
// ---------------------------------------------------------------------------

pub fn my_tags_url(tagset_id: i64) -> String {
    if tagset_id > 1 {
        format!("{EXHENTAI_URL}/mytags?tagset={tagset_id}")
    } else {
        format!("{EXHENTAI_URL}/mytags")
    }
}

pub async fn fetch_my_tags(session: &UserSession) -> Result<MyTagsSnapshot, ExError> {
    let target = my_tags_url(0);
    sdk_do(session, &target, "my tags", |client| client.get_my_tags()).await
}

pub async fn pause_mutations() {
    tokio::time::sleep(MUTATION_SPACING).await;
}

fn encode_form_pairs(pairs: &[(String, String)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        serializer.append_pair(k, v);
    }
    serializer.finish()
}

fn sort_form_pairs(mut pairs: Vec<(String, String)>) -> Vec<(String, String)> {
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs
}

fn snapshot_tags_or_empty(data: &[u8]) -> Vec<UserTag> {
    parse_my_tags(data)
        .map(|snapshot| snapshot.tags)
        .unwrap_or_default()
}

pub async fn add_user_tag_form(
    session: &UserSession,
    snapshot: &MyTagsSnapshot,
    tag: &UserTag,
) -> Result<(), ExError> {
    let mut pairs = vec![
        ("usertag_action".to_string(), "add".to_string()),
        ("tagname_new".to_string(), tag.tag.clone()),
        ("tagcolor_new".to_string(), tag.color.clone()),
        ("tagweight_new".to_string(), tag.weight.to_string()),
    ];
    if tag.watch {
        pairs.push(("tagwatch_new".to_string(), "on".to_string()));
    }
    if tag.hide {
        pairs.push(("taghide_new".to_string(), "on".to_string()));
    }
    let form = encode_form_pairs(&sort_form_pairs(pairs));
    let target = my_tags_url(snapshot.tagset_id);
    let data = do_page_with_heal(
        session,
        Method::POST,
        &target,
        Some(form.into_bytes()),
        Some("application/x-www-form-urlencoded"),
    )
    .await?;
    let normalized = tag.tag.to_lowercase();
    for row in snapshot_tags_or_empty(&data) {
        if row.tag.to_lowercase() == normalized {
            return Ok(());
        }
    }
    Err(ExError::ApiError(format!(
        "added tag {:?} not present in response",
        tag.tag
    )))
}

#[derive(Serialize)]
struct SetUserTagRequest<'a> {
    method: &'static str,
    apiuid: i64,
    apikey: &'a str,
    tagid: i64,
    tagwatch: i32,
    taghide: i32,
    tagcolor: &'a str,
    tagweight: String,
}

#[derive(Deserialize, Default)]
struct SetUserTagResponse {
    #[serde(default)]
    tagid: Option<i64>,
    #[serde(default)]
    error: String,
    #[serde(default)]
    login: bool,
}

fn bool_i32(value: bool) -> i32 {
    if value {
        1
    } else {
        0
    }
}

pub async fn set_user_tag(
    session: &UserSession,
    snapshot: &MyTagsSnapshot,
    tag: &UserTag,
) -> Result<(), ExError> {
    let req_body = SetUserTagRequest {
        method: "setusertag",
        apiuid: snapshot.api_uid,
        apikey: &snapshot.api_key,
        tagid: tag.tag_id,
        tagwatch: bool_i32(tag.watch),
        taghide: bool_i32(tag.hide),
        tagcolor: &tag.color,
        tagweight: tag.weight.to_string(),
    };
    let body = serde_json::to_vec(&req_body)
        .map_err(|e| ExError::RequestFailed(format!("encode setusertag request: {e}")))?;
    let raw = raw_fetch_bytes(
        session,
        Method::POST,
        SET_USER_TAG_API_URL,
        Some(body),
        Some("application/json"),
        UPSTREAM_DOC_TIMEOUT,
        MAX_DOC_BYTES,
    )
    .await?;
    if raw.status != StatusCode::OK {
        return Err(ExError::HttpStatus(raw.status.as_u16()));
    }
    let parsed: SetUserTagResponse = serde_json::from_slice(&raw.body)
        .map_err(|e| ExError::ParsingFailed(format!("setusertag response: {e}")))?;
    if parsed.login {
        return Err(ExError::ApiError(
            "setusertag requires login (check cookies)".to_string(),
        ));
    }
    if !parsed.error.is_empty() {
        return Err(ExError::ApiError(parsed.error));
    }
    if parsed.tagid != Some(tag.tag_id) {
        return Err(ExError::ApiError(format!(
            "setusertag returned unexpected tagid for {}",
            tag.tag_id
        )));
    }
    Ok(())
}

pub async fn delete_user_tags_form(
    session: &UserSession,
    snapshot: &MyTagsSnapshot,
    ids: &[i64],
) -> Result<(), ExError> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut pairs = vec![
        ("usertag_action".to_string(), "mass".to_string()),
        ("usertag_target".to_string(), "0".to_string()),
    ];
    for id in ids {
        pairs.push(("modify_usertags[]".to_string(), id.to_string()));
    }
    let form = encode_form_pairs(&sort_form_pairs(pairs));
    let target = my_tags_url(snapshot.tagset_id);
    let data = do_page_with_heal(
        session,
        Method::POST,
        &target,
        Some(form.into_bytes()),
        Some("application/x-www-form-urlencoded"),
    )
    .await?;
    let present: HashSet<i64> = snapshot_tags_or_empty(&data)
        .into_iter()
        .map(|row| row.tag_id)
        .collect();
    for id in ids {
        if present.contains(id) {
            return Err(ExError::ApiError(format!(
                "tag {id} still present after mass delete"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Image pages and image downloads
// ---------------------------------------------------------------------------

pub async fn fetch_page_image_url(
    session: &UserSession,
    page_url: &str,
) -> Result<(String, String), ExError> {
    let call_url = page_url.to_string();
    let image = sdk_do(session, page_url, "page image", move |client| {
        client.get_image(&call_url)
    })
    .await?;
    Ok((image.image_url, image.nl_fallback_url))
}

pub async fn scrape_page_image_url(
    session: &UserSession,
    page_url: &str,
) -> Result<(String, String), ExError> {
    fetch_page_image_url(session, page_url).await
}

/// Opens an upstream image response, following validated redirects and
/// rejecting oversized content. The returned response body has not been read.
pub async fn open_image_download(
    session: &UserSession,
    image_url: &str,
) -> Result<reqwest::Response, ExError> {
    let (resp, _final_url) = raw_open_stream(session, image_url, UPSTREAM_DOC_TIMEOUT).await?;
    let status = resp.status();
    if status != StatusCode::OK {
        return Err(ExError::HttpStatus(status.as_u16()));
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_IMAGE_BYTES as u64 {
            return Err(ExError::ImageTooLarge);
        }
    }
    Ok(resp)
}

/// A bounded streaming image response. The initial probe has already enforced
/// the content-type policy and proves the body is not empty before response
/// headers are committed.
pub struct ImageStream {
    pub content_type: String,
    pub size: i64,
    response: reqwest::Response,
    prefix: Vec<u8>,
    prefix_pos: usize,
    total_read: usize,
}

impl std::fmt::Debug for ImageStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageStream")
            .field("content_type", &self.content_type)
            .field("size", &self.size)
            .finish()
    }
}

impl ImageStream {
    /// Returns the next chunk of image bytes, or `None` at EOF.
    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, ExError> {
        if self.prefix_pos < self.prefix.len() {
            let chunk = Bytes::copy_from_slice(&self.prefix[self.prefix_pos..]);
            self.prefix_pos = self.prefix.len();
            return Ok(Some(chunk));
        }
        loop {
            match tokio::time::timeout(Duration::from_secs(30), self.response.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    if self.total_read.saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                        return Err(ExError::ImageTooLarge);
                    }
                    self.total_read += chunk.len();
                    return Ok(Some(chunk));
                }
                Ok(Ok(None)) => return Ok(None),
                Ok(Err(err)) => return Err(reqwest_failure(&err)),
                Err(_) => return Err(request_failed_text("image stream timed out")),
            }
        }
    }

    /// Reads the complete image into memory under the image size cap.
    pub async fn collect(self) -> Result<(Vec<u8>, String), ExError> {
        let content_type = self.content_type.clone();
        let mut stream = self;
        let mut out = Vec::new();
        while let Some(chunk) = stream.next_chunk().await? {
            if out.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                return Err(ExError::ImageTooLarge);
            }
            out.extend_from_slice(&chunk);
        }
        Ok((out, content_type))
    }

    /// Converts the response into a chunk stream suitable for an HTTP body.
    pub fn into_stream(self) -> impl Stream<Item = Result<Bytes, ExError>> + Send {
        futures_util::stream::unfold(Some(self), |state| async move {
            let mut stream = state?;
            match stream.next_chunk().await {
                Ok(Some(chunk)) => Some((Ok(chunk), Some(stream))),
                Ok(None) => None,
                Err(err) => Some((Err(err), None)),
            }
        })
    }
}

pub async fn open_image_stream(
    session: &UserSession,
    image_url: &str,
) -> Result<ImageStream, ExError> {
    let mut resp = open_image_download(session, image_url).await?;
    let content_length = resp.content_length();
    let mut probe = Vec::new();
    while probe.len() < 512 {
        match tokio::time::timeout(Duration::from_secs(30), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                if chunk.is_empty() {
                    continue;
                }
                probe.extend_from_slice(&chunk);
                if probe.len() > MAX_IMAGE_BYTES {
                    return Err(ExError::ImageTooLarge);
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(err)) => return Err(reqwest_failure(&err)),
            Err(_) => return Err(request_failed_text("image read timed out")),
        }
    }
    if probe.is_empty() {
        return Err(request_failed_text("empty image body from upstream"));
    }
    let header_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let sniff_len = probe.len().min(512);
    let content_type = safe_image_content_type(&header_type, &probe[..sniff_len])
        .map_err(ExError::RequestFailed)?;
    let size = content_length.map(|len| len as i64).unwrap_or(-1);
    let total_read = probe.len();
    Ok(ImageStream {
        content_type,
        size,
        response: resp,
        prefix: probe,
        prefix_pos: 0,
        total_read,
    })
}

pub async fn download_image_bytes(
    session: &UserSession,
    image_url: &str,
) -> Result<(Vec<u8>, String), ExError> {
    open_image_stream(session, image_url).await?.collect().await
}

pub async fn proxy_image(
    session: &UserSession,
    image_url: &str,
) -> Result<(Vec<u8>, String), ExError> {
    download_image_bytes(session, image_url).await
}

pub async fn fetch_page_image(
    session: &UserSession,
    page_url: &str,
) -> Result<(Vec<u8>, String), ExError> {
    let (mut img_url, mut fallback_url) = fetch_page_image_url(session, page_url).await?;
    match download_image_bytes(session, &img_url).await {
        Ok(result) => Ok(result),
        Err(first_err) => {
            if fallback_url.is_empty() {
                return Err(first_err);
            }
            let mut last_err = first_err;
            for _ in 0..MAX_NL_RETRIES {
                match fetch_page_image_url(session, &fallback_url).await {
                    Ok((next_img, next_fallback)) => {
                        img_url = next_img;
                        fallback_url = next_fallback;
                    }
                    Err(err) => {
                        last_err = err;
                        break;
                    }
                }
                match download_image_bytes(session, &img_url).await {
                    Ok(result) => return Ok(result),
                    Err(err) => last_err = err,
                }
            }
            Err(last_err)
        }
    }
}

pub async fn fetch_page_image_stream(
    session: &UserSession,
    page_url: &str,
) -> Result<ImageStream, ExError> {
    let (mut img_url, mut fallback_url) = fetch_page_image_url(session, page_url).await?;
    match open_image_stream(session, &img_url).await {
        Ok(stream) => Ok(stream),
        Err(first_err) => {
            if fallback_url.is_empty() {
                return Err(first_err);
            }
            let mut last_err = first_err;
            for _ in 0..MAX_NL_RETRIES {
                match fetch_page_image_url(session, &fallback_url).await {
                    Ok((next_img, next_fallback)) => {
                        img_url = next_img;
                        fallback_url = next_fallback;
                    }
                    Err(err) => {
                        last_err = err;
                        break;
                    }
                }
                match open_image_stream(session, &img_url).await {
                    Ok(stream) => return Ok(stream),
                    Err(err) => last_err = err,
                }
            }
            Err(last_err)
        }
    }
}

// ---------------------------------------------------------------------------
// Safe image content types
// ---------------------------------------------------------------------------

pub fn is_dangerous_content_type(media_type: &str) -> bool {
    let base = media_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "text/html"
            | "application/xhtml+xml"
            | "image/svg+xml"
            | "application/javascript"
            | "text/javascript"
            | "application/xml"
            | "text/xml"
    )
}

fn sniff_content_type(sniff: &[u8]) -> String {
    if sniff.is_empty() {
        return "text/plain; charset=utf-8".to_string();
    }
    if sniff.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png".to_string();
    }
    if sniff.len() >= 3 && sniff[0] == 0xFF && sniff[1] == 0xD8 && sniff[2] == 0xFF {
        return "image/jpeg".to_string();
    }
    if sniff.starts_with(b"GIF87a") || sniff.starts_with(b"GIF89a") {
        return "image/gif".to_string();
    }
    if sniff.len() >= 12 && sniff.starts_with(b"RIFF") && &sniff[8..12] == b"WEBP".as_slice() {
        return "image/webp".to_string();
    }
    if sniff.starts_with(b"BM") {
        return "image/bmp".to_string();
    }
    if sniff.len() >= 12 && &sniff[4..8] == b"ftyp".as_slice() {
        let brand = &sniff[8..12];
        if brand == b"avif".as_slice() || brand == b"avis".as_slice() {
            return "image/avif".to_string();
        }
        if brand == b"heic".as_slice() || brand == b"heix".as_slice() || brand == b"mif1".as_slice()
        {
            return "image/heic".to_string();
        }
        return "video/mp4".to_string();
    }

    let mut start = 0usize;
    while start < sniff.len() && sniff[start].is_ascii_whitespace() {
        start += 1;
    }
    let head = &sniff[start..];
    let lower: Vec<u8> = head
        .iter()
        .take(512)
        .map(|b| b.to_ascii_lowercase())
        .collect();
    if lower.starts_with(b"<!doctype html")
        || lower.starts_with(b"<html")
        || lower.starts_with(b"<head")
        || lower.starts_with(b"<script")
        || lower.starts_with(b"<body")
    {
        return "text/html; charset=utf-8".to_string();
    }
    if lower.starts_with(b"<?xml") {
        if lower.windows(4).any(|w| w == b"<svg".as_slice()) {
            return "image/svg+xml".to_string();
        }
        return "text/xml; charset=utf-8".to_string();
    }
    if lower.starts_with(b"<svg") {
        return "image/svg+xml".to_string();
    }
    if lower.starts_with(b"%pdf-") {
        return "application/pdf".to_string();
    }
    "application/octet-stream".to_string()
}

pub fn safe_image_content_type(upstream: &str, sniff: &[u8]) -> Result<String, String> {
    let media_type = upstream
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let detected = sniff_content_type(sniff);
    let detected_base = detected
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if is_dangerous_content_type(&media_type) || is_dangerous_content_type(&detected_base) {
        return Err(format!(
            "upstream returned non-image content type {upstream:?}"
        ));
    }
    if media_type.starts_with("image/") {
        return Ok(upstream.to_string());
    }
    if detected_base.starts_with("image/") {
        return Ok(detected);
    }
    Err(format!(
        "upstream returned non-image content type {upstream:?}"
    ))
}

// ---------------------------------------------------------------------------
// Session verification
// ---------------------------------------------------------------------------

fn auth_status_to_sdk_error(status: &AuthStatus) -> SdkError {
    match status.state {
        AuthState::Authenticated => SdkError::new(ErrorKind::Parse, "authenticated"),
        AuthState::IpBanned => SdkError::new(ErrorKind::IpBanned, "ip banned"),
        AuthState::SessionExpired | AuthState::NotLoggedIn => SdkError::with_kinds(
            vec![ErrorKind::SessionExpired, ErrorKind::NotAuthenticated],
            "session rejected",
        ),
        AuthState::PermissionDenied => {
            let code = status.status_code.unwrap_or(403);
            SdkError::new(ErrorKind::HttpStatus, format!("HTTP {code}")).with_status(code)
        }
        AuthState::RateLimited => {
            let code = status.status_code.unwrap_or(429);
            SdkError::new(ErrorKind::HttpStatus, format!("HTTP {code}")).with_status(code)
        }
        AuthState::AccessBlocked => SdkError::new(
            ErrorKind::AccessBlocked,
            format!("session verification blocked: {}", status.reason),
        ),
        AuthState::Unknown => {
            if status.reason.is_empty() {
                SdkError::new(ErrorKind::Network, "session verification inconclusive")
            } else {
                SdkError::new(
                    ErrorKind::Network,
                    format!("session verification inconclusive: {}", status.reason),
                )
            }
        }
    }
}

/// Verifies the session against the real `/mytags` page.
pub async fn verify_session(session: &UserSession) -> Result<(), ExError> {
    let target = my_tags_url(0);
    sdk_do(session, &target, "verify session", |client| {
        let status = client.check_auth()?;
        if status.authenticated {
            Ok(())
        } else {
            Err(auth_status_to_sdk_error(&status))
        }
    })
    .await
}
