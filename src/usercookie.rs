//! Per-user ExHentai cookie storage and session HTTP clients.
//!
//! Cookie plaintext is sealed with AES-256-GCM using a dedicated key derived
//! from the application JWT secret (`crate::crypto::user_cookie_key`). Every
//! user gets a distinct session/client identity so cached upstream responses
//! can never cross sessions.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use reqwest::header::HeaderMap;
use reqwest::Method;
use serde::Serialize;
use tokio::sync::Mutex as AsyncMutex;
use url::Url;
use uuid::Uuid;

use crate::config::{parse_cookie_string, CookieConfig};
use crate::crypto;
use crate::db::{self, col_blob, col_str, ts_arg, Arg, Db};

/// Missing cookie credentials marker returned by [`Service::client`].
pub const ERR_NOT_CONFIGURED: &str = "exhentai cookie is not configured";

/// Cookie status values stored in `user_setting.cookie_status`.
pub const STATUS_UNSET: &str = "unset";
pub const STATUS_UNVERIFIED: &str = "unverified";
pub const STATUS_VALID: &str = "valid";
pub const STATUS_INVALID: &str = "invalid";

/// Preferred upstream site values.
pub const SITE_EXHENTAI: &str = "exhentai";
pub const SITE_EHENTAI: &str = "e-hentai";

/// Base URLs for the two sites.
pub const EXHENTAI_URL: &str = "https://exhentai.org";
pub const EHENTAI_URL: &str = "https://e-hentai.org";

/// User-Agent shared with the SDK client and raw HTTP requests.
pub const UPSTREAM_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/139.0.0.0 Safari/537.36";

const COOKIE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const COOKIE_READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_JAR_COOKIES: usize = 64;
const SDK_MAX_DOC_BYTES: u64 = 16 * 1024 * 1024;

/// Layout selector cookie understood by E-Hentai and ExHentai list pages.
/// `dm_2` is the extended display mode, the same value the in-page
/// `inline_set=dm_e` selector writes (`Set-Cookie: sl=dm_2`). It overrides
/// the account's saved display mode for anonymous and signed-in sessions.
const LAYOUT_COOKIE_NAME: &str = "sl";
const EXTENDED_LAYOUT_COOKIE_VALUE: &str = "dm_2";

/// Validates and normalizes the preferred site. An omitted value picks
/// e-hentai, which allows anonymous public browsing.
pub fn normalize_site(site: &str) -> Result<&'static str, String> {
    match site.trim().to_ascii_lowercase().as_str() {
        "" | "e-hentai" | "ehentai" | "e_hentai" => Ok(SITE_EHENTAI),
        "exhentai" => Ok(SITE_EXHENTAI),
        _ => Err(format!(
            "site must be {SITE_EXHENTAI:?} or {SITE_EHENTAI:?}"
        )),
    }
}

/// Returns whether an error string is the missing-configuration marker.
pub fn is_not_configured(err: &str) -> bool {
    err == ERR_NOT_CONFIGURED
}

/// Non-secret state of a user's cookie configuration, safe to return to the
/// browser. Neither the cookie nor its ciphertext is included.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Summary {
    pub configured: bool,
    pub status: String,
    pub site: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    pub has_igneous: bool,
}

impl From<Summary> for crate::models::CookieSummary {
    fn from(value: Summary) -> Self {
        Self {
            configured: value.configured,
            status: value.status,
            site: value.site,
            verified_at: value.verified_at,
            updated_at: value.updated_at,
            has_igneous: value.has_igneous,
        }
    }
}

#[derive(Debug, Clone)]
struct StoredCookie {
    value: String,
    expires_at: Option<Instant>,
}

impl StoredCookie {
    fn is_expired(&self, now: Instant) -> bool {
        matches!(self.expires_at, Some(at) if at <= now)
    }
}

/// Per-session cookie state. The jar only ever stores name/value pairs and
/// expiry; values are never written to logs.
#[derive(Debug, Clone, Default)]
pub struct CookieJarState {
    cookies: BTreeMap<String, StoredCookie>,
}

impl CookieJarState {
    const KNOWN: [&'static str; 4] = [
        "ipb_member_id",
        "ipb_pass_hash",
        "igneous",
        LAYOUT_COOKIE_NAME,
    ];

    fn fixed_value(name: &str) -> Option<&'static str> {
        (name == LAYOUT_COOKIE_NAME).then_some(EXTENDED_LAYOUT_COOKIE_VALUE)
    }

    fn from_config(cfg: &CookieConfig) -> Self {
        let mut state = Self::default();
        state.set("ipb_member_id", &cfg.ipb_member_id, None);
        state.set("ipb_pass_hash", &cfg.ipb_pass_hash, None);
        state.set("igneous", &cfg.igneous, None);
        state.set(LAYOUT_COOKIE_NAME, EXTENDED_LAYOUT_COOKIE_VALUE, None);
        state
    }

    fn prune(&mut self, now: Instant) {
        self.cookies.retain(|_, c| !c.is_expired(now));
    }

    fn set(&mut self, name: &str, value: &str, expires_at: Option<Instant>) {
        let name = name.trim();
        if name.is_empty() || !valid_cookie_name(name) {
            return;
        }
        let fixed = Self::fixed_value(name);
        let value = match fixed {
            Some(value) => value.to_string(),
            None => {
                let value = normalize_cookie_value(value);
                if value.is_empty() {
                    self.cookies.remove(name);
                    return;
                }
                value
            }
        };
        let now = Instant::now();
        self.prune(now);
        if !self.cookies.contains_key(name) && self.cookies.len() >= MAX_JAR_COOKIES {
            // Prefer dropping an arbitrary non-seeded cookie; keep the
            // session and fixed layout cookies when possible.
            let victim = self
                .cookies
                .keys()
                .find(|k| !Self::KNOWN.contains(&k.as_str()))
                .cloned();
            if let Some(victim) = victim {
                self.cookies.remove(&victim);
            } else {
                return;
            }
        }
        self.cookies.insert(
            name.to_string(),
            StoredCookie {
                value,
                expires_at: if fixed.is_some() { None } else { expires_at },
            },
        );
    }

    fn remove(&mut self, name: &str) -> bool {
        if Self::fixed_value(name).is_some() {
            return false;
        }
        self.cookies.remove(name).is_some()
    }

    fn update_from_set_cookie(&mut self, raw: &str, now: Instant) {
        let mut parts = raw.split(';');
        let Some(first) = parts.next() else {
            return;
        };
        let Some((name, value)) = first.split_once('=') else {
            return;
        };
        let name = name.trim();
        if name.is_empty() || !valid_cookie_name(name) || Self::fixed_value(name).is_some() {
            return;
        }
        let value = normalize_cookie_value(value);
        let mut expires_at: Option<Instant> = None;
        let mut max_age_seen = false;
        let mut expired = false;
        for attr in parts {
            let attr = attr.trim();
            if attr.is_empty() {
                continue;
            }
            let Some((key, val)) = attr.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim();
            if key.eq_ignore_ascii_case("max-age") {
                max_age_seen = true;
                match val.parse::<i64>() {
                    Ok(secs) if secs > 0 => {
                        let dur = Duration::from_secs(secs.min(60 * 60 * 24 * 365) as u64);
                        expires_at = Some(now + dur);
                        expired = false;
                    }
                    Ok(_) => {
                        expires_at = None;
                        expired = true;
                    }
                    Err(_) => {}
                }
            } else if key.eq_ignore_ascii_case("expires") && !max_age_seen {
                if let Ok(dt) = DateTime::parse_from_rfc2822(val) {
                    let dt = dt.with_timezone(&Utc);
                    let now_wall = Utc::now();
                    if dt <= now_wall {
                        expires_at = None;
                        expired = true;
                    } else if let Ok(dur) = (dt - now_wall).to_std() {
                        expires_at = Some(now + dur);
                        expired = false;
                    }
                }
            }
        }
        if expired || value.is_empty() {
            self.cookies.remove(name);
            return;
        }
        self.cookies
            .insert(name.to_string(), StoredCookie { value, expires_at });
    }

    fn header_value(&self, now: Instant) -> Option<String> {
        let mut parts: Vec<String> = Vec::with_capacity(self.cookies.len());
        let mut seen: Vec<&str> = Vec::new();
        for name in Self::KNOWN {
            if let Some(c) = self.cookies.get(name) {
                if !c.is_expired(now) && !c.value.is_empty() {
                    parts.push(format!("{name}={}", c.value));
                }
                seen.push(name);
            }
        }
        for (name, c) in &self.cookies {
            if seen.contains(&name.as_str()) || c.is_expired(now) || c.value.is_empty() {
                continue;
            }
            parts.push(format!("{name}={}", c.value));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("; "))
        }
    }

    fn has_igneous(&self, now: Instant) -> bool {
        self.cookies
            .get("igneous")
            .map(|c| !c.value.is_empty() && !c.is_expired(now))
            .unwrap_or(false)
    }

    fn pairs(&self, now: Instant) -> Vec<(String, String)> {
        let mut out = Vec::with_capacity(self.cookies.len());
        for (name, c) in &self.cookies {
            if !c.is_expired(now) && !c.value.is_empty() {
                out.push((name.clone(), c.value.clone()));
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
struct JarSnapshot {
    header: Option<String>,
    has_igneous: bool,
}

fn snapshot_of(state: &CookieJarState) -> JarSnapshot {
    let now = Instant::now();
    JarSnapshot {
        header: state.header_value(now),
        has_igneous: state.has_igneous(now),
    }
}

fn valid_cookie_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn normalize_cookie_value(raw: &str) -> String {
    let mut value = raw.trim();
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        if (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
        {
            value = value[1..value.len() - 1].trim();
        }
    }
    value.to_string()
}

static CLIENT_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_client_id() -> String {
    format!("c{}", CLIENT_ID_COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// A per-user HTTP session. Cloning shares the client, cookie jar and stable
/// cache identity.
#[derive(Clone)]
pub struct UserSession {
    client_id: Arc<str>,
    site: Arc<str>,
    base_url: &'static str,
    http: reqwest::Client,
    jar: Arc<AsyncMutex<CookieJarState>>,
    snapshot: Arc<StdMutex<JarSnapshot>>,
}

impl std::fmt::Debug for UserSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserSession")
            .field("client_id", &self.client_id)
            .field("site", &self.site)
            .field("base_url", &self.base_url)
            .finish()
    }
}

fn target_host_allows_cookies(target: &str) -> bool {
    let Ok(url) = url::Url::parse(target) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == "e-hentai.org"
        || host.ends_with(".e-hentai.org")
        || host == "exhentai.org"
        || host.ends_with(".exhentai.org")
}

impl UserSession {
    fn new(site: &str, cfg: &CookieConfig) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(COOKIE_CONNECT_TIMEOUT)
            .read_timeout(COOKIE_READ_TIMEOUT)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(10)
            .build()
            .map_err(|e| format!("build exhentai HTTP client: {e}"))?;
        let state = CookieJarState::from_config(cfg);
        let snap = snapshot_of(&state);
        let base_url = if site == SITE_EHENTAI {
            EHENTAI_URL
        } else {
            EXHENTAI_URL
        };
        Ok(Self {
            client_id: Arc::from(next_client_id()),
            site: Arc::from(site),
            base_url,
            http,
            jar: Arc::new(AsyncMutex::new(state)),
            snapshot: Arc::new(StdMutex::new(snap)),
        })
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn site(&self) -> &str {
        &self.site
    }

    pub fn base_url(&self) -> &'static str {
        self.base_url
    }

    pub fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    fn update_snapshot(&self, state: &CookieJarState) {
        let snap = snapshot_of(state);
        let mut guard = self
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = snap;
    }

    /// Returns the current `Cookie` header value, if any. Synchronous reads
    /// use the snapshot maintained by every jar mutation.
    pub fn cookie_header(&self) -> Option<String> {
        self.snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .header
            .clone()
    }

    pub async fn cookie_header_async(&self) -> Option<String> {
        let state = self.jar.lock().await;
        state.header_value(Instant::now())
    }

    pub fn has_igneous(&self) -> bool {
        self.snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .has_igneous
    }

    /// Stores cookies from response `Set-Cookie` headers and returns the jar's
    /// updated header state.
    pub async fn absorb_response_headers(&self, headers: &HeaderMap) {
        let now = Instant::now();
        let mut state = self.jar.lock().await;
        for value in headers.get_all(reqwest::header::SET_COOKIE) {
            if let Ok(raw) = value.to_str() {
                state.update_from_set_cookie(raw, now);
            }
        }
        state.prune(now);
        self.update_snapshot(&state);
    }

    /// Expires the igneous cookie if present. Reports whether one was present
    /// so callers only retry a heal when there was something to drop.
    pub async fn drop_igneous(&self) -> bool {
        let mut state = self.jar.lock().await;
        state.prune(Instant::now());
        let present = state.remove("igneous");
        self.update_snapshot(&state);
        present
    }

    /// Builds a fresh SDK cookie jar from the current session cookies.
    pub async fn sdk_jar(&self) -> e_hentai_parser::CookieJar {
        let jar = e_hentai_parser::CookieJar::new();
        let state = self.jar.lock().await;
        let now = Instant::now();
        for (name, value) in state.pairs(now) {
            jar.set(name, value);
        }
        jar
    }

    /// Copies cookies learned by an SDK client back into the shared jar.
    pub async fn sync_sdk_cookies(&self, jar: &e_hentai_parser::CookieJar) {
        let header = jar.header_value();
        if header.trim().is_empty() {
            return;
        }
        let now = Instant::now();
        let mut updates: Vec<(String, String)> = Vec::new();
        for part in header.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some((name, value)) = part.split_once('=') {
                updates.push((name.trim().to_string(), value.trim().to_string()));
            }
        }
        if updates.is_empty() {
            return;
        }
        let mut state = self.jar.lock().await;
        state.prune(now);
        for (name, value) in updates {
            state.set(&name, &value, None);
        }
        self.update_snapshot(&state);
    }

    /// Builds the SDK configuration for a request target. The jar is supplied
    /// by the caller so it can be recovered after the blocking call.
    pub fn sdk_config(
        &self,
        target: &str,
        jar: e_hentai_parser::CookieJar,
    ) -> Result<e_hentai_parser::Config, String> {
        use e_hentai_parser::{Config, Site};

        let mut site = if self.site() == SITE_EHENTAI {
            Site::EHentai
        } else {
            Site::ExHentai
        };
        let mut base_url: Option<Url> = None;
        if let Ok(mut u) = Url::parse(target) {
            if let Some(host) = u.host_str() {
                let host = host.to_ascii_lowercase();
                if host == "e-hentai.org" {
                    site = Site::EHentai;
                } else if host == "exhentai.org" {
                    site = Site::ExHentai;
                } else if !host.is_empty() && matches!(u.scheme(), "http" | "https") {
                    let _ = u.set_username("");
                    let _ = u.set_password(None);
                    u.set_path("/");
                    u.set_query(None);
                    u.set_fragment(None);
                    base_url = Some(u);
                }
            }
        }

        let check_redirect: e_hentai_parser::RedirectCallback =
            Arc::new(|url: &Url, _via: &[Url]| {
                crate::exhentai::validate_upstream_url(url.as_str()).map_err(|msg| {
                    e_hentai_parser::Error::new(e_hentai_parser::ErrorKind::InvalidUrl, msg)
                })
            });
        let cfg = Config {
            site,
            base_url,
            proxy: None,
            cookie: String::new(),
            cookie_jar: Some(jar),
            user_agent: UPSTREAM_USER_AGENT.to_string(),
            timeout: Duration::from_secs(15),
            max_retries: -1,
            retry_delay: Duration::ZERO,
            request_interval: Duration::ZERO,
            max_response_bytes: SDK_MAX_DOC_BYTES,
            check_redirect: Some(check_redirect),
        };
        Ok(cfg)
    }

    /// Constructs an SDK client inside `spawn_blocking`. The SDK's blocking
    /// reqwest client must never be built or used directly on an async worker.
    pub async fn sdk_client(&self, target: &str) -> Result<e_hentai_parser::Client, String> {
        let jar = self.sdk_jar().await;
        let cfg = self.sdk_config(target, jar)?;
        tokio::task::spawn_blocking(move || {
            e_hentai_parser::new_client(cfg).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| format!("sdk client task failed: {e}"))?
    }

    /// Builds a raw async request with the shared browser headers and cookie
    /// header. Redirect policy remains the caller's responsibility.
    pub async fn build_request(
        &self,
        method: Method,
        target: &str,
    ) -> Result<reqwest::RequestBuilder, String> {
        let mut req = self
            .http
            .request(method, target)
            .header(reqwest::header::USER_AGENT, UPSTREAM_USER_AGENT)
            .header(
                reqwest::header::REFERER,
                format!("{}/", self.base_url.trim_end_matches('/')),
            )
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9");
        let cookie = if target_host_allows_cookies(target) {
            self.cookie_header()
        } else {
            None
        };
        if let Some(cookie) = cookie {
            req = req.header(reqwest::header::COOKIE, cookie);
        }
        Ok(req)
    }

    /// Convenience wrapper for one raw request without redirect handling.
    pub async fn request(&self, method: Method, target: &str) -> Result<reqwest::Response, String> {
        let req = self.build_request(method, target).await?;
        req.send().await.map_err(|e| {
            if e.is_timeout() {
                "request timed out".to_string()
            } else if e.is_connect() {
                "request failed: connection error".to_string()
            } else {
                "request failed".to_string()
            }
        })
    }

    /// Visits the account home page so the upstream can issue session-scoped
    /// settings cookies such as `sk`. They stay only in this in-memory jar
    /// (never persisted or exposed) and are forwarded on later requests.
    pub async fn warm_session_cookies(&self) -> Result<(), String> {
        // ExHentai has no `/home.php`; the E-Hentai account page accepts the
        // shared session cookies and issues the settings-key cookie.
        let target = format!("{EHENTAI_URL}/home.php");
        let response = self.request(Method::GET, &target).await?;
        self.absorb_response_headers(response.headers()).await;
        Ok(())
    }
}

#[derive(Clone)]
struct CachedSession {
    session: UserSession,
    sealed: String,
    site: String,
}

/// Owns encrypted per-user cookie rows and cached per-user sessions.
pub struct Service {
    db: Db,
    key: [u8; 32],
    clients: StdMutex<std::collections::HashMap<Uuid, CachedSession>>,
}

impl Service {
    pub fn new(db: Db, jwt_secret: &str) -> Self {
        Self {
            db,
            key: crypto::user_cookie_key(jwt_secret),
            clients: StdMutex::new(std::collections::HashMap::new()),
        }
    }

    fn cached(&self, user_id: Uuid, sealed: &str, site: &str) -> Option<UserSession> {
        let guard = self
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(&user_id)
            .filter(|c| c.sealed.as_str() == sealed && c.site.as_str() == site)
            .map(|c| c.session.clone())
    }

    fn cache(&self, user_id: Uuid, session: UserSession, sealed: String, site: String) {
        let mut guard = self
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(
            user_id,
            CachedSession {
                session,
                sealed,
                site,
            },
        );
    }

    /// Returns the user's session client. Users with no cookie browse e-hentai
    /// anonymously; exhentai requires a configured cookie.
    pub async fn client(&self, user_id: Uuid) -> Result<UserSession, String> {
        let row = self.setting(user_id).await?;
        let mut sealed = String::new();
        let mut site = SITE_EHENTAI.to_string();
        if let Some(row) = &row {
            sealed = row.cookie_ciphertext.clone();
            if !row.site.is_empty() {
                site = row.site.clone();
            }
        }

        if let Some(cached) = self.cached(user_id, &sealed, &site) {
            return Ok(cached);
        }

        let session = if sealed.is_empty() {
            if site != SITE_EHENTAI {
                return Err(ERR_NOT_CONFIGURED.to_string());
            }
            UserSession::new(SITE_EHENTAI, &CookieConfig::default())?
        } else {
            let plain = self
                .open(&sealed)
                .map_err(|e| format!("decrypt exhentai cookie: {e}"))?;
            let cfg = parse_cookie_string(&plain);
            if !cfg.is_valid() {
                return Err(ERR_NOT_CONFIGURED.to_string());
            }
            let session = UserSession::new(&site, &cfg)?;
            let _ = session.warm_session_cookies().await;
            session
        };
        self.cache(user_id, session.clone(), sealed, site);
        Ok(session)
    }

    /// Returns the user's stored cookie decrypted in memory. Callers must not
    /// log or echo the result.
    pub async fn config(&self, user_id: Uuid) -> Result<CookieConfig, String> {
        let row = self.setting(user_id).await?;
        let Some(row) = row else {
            return Ok(CookieConfig::default());
        };
        if row.cookie_ciphertext.is_empty() {
            return Ok(CookieConfig::default());
        }
        let plain = self
            .open(&row.cookie_ciphertext)
            .map_err(|e| format!("decrypt exhentai cookie: {e}"))?;
        Ok(parse_cookie_string(&plain))
    }

    /// Returns the preferred upstream site, defaulting to e-hentai.
    pub async fn site(&self, user_id: Uuid) -> Result<String, String> {
        let row = self.setting(user_id).await?;
        Ok(match row {
            Some(row) if !row.site.is_empty() => row.site,
            _ => SITE_EHENTAI.to_string(),
        })
    }

    /// Reads the non-secret cookie summary.
    pub async fn summary(&self, user_id: Uuid) -> Result<Summary, String> {
        let row = self.setting(user_id).await?;
        let Some(row) = row else {
            return Ok(Summary {
                configured: false,
                status: STATUS_UNSET.to_string(),
                site: SITE_EHENTAI.to_string(),
                verified_at: None,
                updated_at: None,
                has_igneous: false,
            });
        };
        let mut summary = Summary {
            configured: !row.cookie_ciphertext.is_empty(),
            status: if row.cookie_status.is_empty() {
                STATUS_UNSET.to_string()
            } else {
                row.cookie_status.clone()
            },
            site: if row.site.is_empty() {
                SITE_EHENTAI.to_string()
            } else {
                row.site.clone()
            },
            verified_at: row.cookie_verified_at,
            updated_at: row.updated_at,
            has_igneous: false,
        };
        if !row.cookie_ciphertext.is_empty() {
            if let Ok(plain) = self.open(&row.cookie_ciphertext) {
                let cfg = parse_cookie_string(&plain);
                summary.has_igneous = !cfg.igneous.is_empty();
            }
        }
        Ok(summary)
    }

    /// Validates, encrypts and stores a cookie for one user.
    pub async fn save_cookie(
        &self,
        user_id: Uuid,
        cookie: CookieConfig,
        site: &str,
    ) -> Result<Summary, String> {
        if !cookie.is_valid() {
            return Err("ipb_member_id and ipb_pass_hash are required".to_string());
        }
        let normalized = normalize_site(site)?;
        let sealed = self.seal(&cookie.encode())?;
        let row = self.setting(user_id).await?;
        let now = Utc::now();
        if row.is_none() {
            self.db
                .execute(
                    "INSERT INTO user_setting (user_id, cookie_ciphertext, cookie_status, cookie_verified_at, site, preferences, created_at, updated_at) VALUES (?, ?, ?, NULL, ?, NULL, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
                    vec![
                        Arg::Blob(db::uuid_blob(user_id)),
                        Arg::Text(sealed),
                        Arg::Text(STATUS_UNVERIFIED.to_string()),
                        Arg::Text(normalized.to_string()),
                        db::ts_arg(now),
                        db::ts_arg(now),
                    ],
                )
                .await
                .map_err(|e| format!("save exhentai cookie: {e}"))?;
        } else {
            self.db
                .execute(
                    "UPDATE user_setting SET cookie_ciphertext = ?, cookie_status = ?, cookie_verified_at = NULL, site = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?",
                    vec![
                        Arg::Text(sealed),
                        Arg::Text(STATUS_UNVERIFIED.to_string()),
                        Arg::Text(normalized.to_string()),
                        db::ts_arg(now),
                        Arg::Blob(db::uuid_blob(user_id)),
                    ],
                )
                .await
                .map_err(|e| format!("save exhentai cookie: {e}"))?;
        }
        self.invalidate(user_id);
        self.summary(user_id).await
    }

    /// Rewrites legacy encrypted session cookies without ignored fields such
    /// as `sk` and `uconfig`. Returns how many rows were updated.
    pub async fn scrub_legacy_cookies(&self) -> Result<usize, String> {
        let rows = self
            .db
            .fetch_all(
                "SELECT user_id, cookie_ciphertext FROM user_setting WHERE cookie_ciphertext <> ''",
                vec![],
            )
            .await
            .map_err(|e| format!("list stored cookies: {e}"))?;
        let mut updated = 0usize;
        for row in rows {
            let sealed = col_str(&row, "cookie_ciphertext");
            let Ok(plain) = self.open(&sealed) else {
                continue;
            };
            let cfg = parse_cookie_string(&plain);
            if !cfg.is_valid() {
                continue;
            }
            let normalized = cfg.encode();
            if normalized == plain {
                continue;
            }
            let sealed_new = self.seal(&normalized)?;
            let now = Utc::now();
            self.db
                .execute(
                    "UPDATE user_setting SET cookie_ciphertext = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?",
                    vec![
                        Arg::Text(sealed_new),
                        ts_arg(now),
                        Arg::Blob(col_blob(&row, "user_id")),
                    ],
                )
                .await
                .map_err(|e| format!("scrub stored cookie: {e}"))?;
            updated += 1;
        }
        Ok(updated)
    }

    /// Removes stored credentials and the cached session.
    pub async fn clear_cookie(&self, user_id: Uuid) -> Result<(), String> {
        let now = Utc::now();
        self.db
            .execute(
                "UPDATE user_setting SET cookie_ciphertext = ?, cookie_status = ?, cookie_verified_at = NULL, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?",
                vec![
                    Arg::Text(String::new()),
                    Arg::Text(STATUS_UNSET.to_string()),
                    db::ts_arg(now),
                    Arg::Blob(db::uuid_blob(user_id)),
                ],
            )
            .await
            .map_err(|e| format!("clear exhentai cookie: {e}"))?;
        self.invalidate(user_id);
        Ok(())
    }

    /// Records the outcome of a verification attempt.
    pub async fn set_status(&self, user_id: Uuid, status: &str) -> Result<(), String> {
        let now = Utc::now();
        self.db
            .execute(
                "UPDATE user_setting SET cookie_status = ?, cookie_verified_at = CAST(? AS TIMESTAMPTZ), updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?",
                vec![
                    Arg::Text(status.to_string()),
                    db::ts_arg(now),
                    db::ts_arg(now),
                    Arg::Blob(db::uuid_blob(user_id)),
                ],
            )
            .await
            .map_err(|e| format!("update exhentai cookie status: {e}"))?;
        Ok(())
    }

    /// Returns the stored personal preference document.
    pub async fn preferences(&self, user_id: Uuid) -> Result<serde_json::Value, String> {
        let row = self.setting(user_id).await?;
        match row {
            Some(row) => {
                let value = row.preferences;
                if value.is_null() {
                    Ok(serde_json::json!({}))
                } else {
                    Ok(value)
                }
            }
            None => Ok(serde_json::json!({})),
        }
    }

    /// Replaces the preference document for one user.
    pub async fn save_preferences(
        &self,
        user_id: Uuid,
        prefs: serde_json::Value,
    ) -> Result<(), String> {
        let prefs = if prefs.is_null() {
            serde_json::json!({})
        } else {
            prefs
        };
        let encoded = prefs.to_string();
        let row = self.setting(user_id).await?;
        let now = Utc::now();
        if row.is_none() {
            self.db
                .execute(
                    "INSERT INTO user_setting (user_id, cookie_ciphertext, cookie_status, cookie_verified_at, site, preferences, created_at, updated_at) VALUES (?, '', ?, NULL, ?, CAST(? AS JSONB), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
                    vec![
                        Arg::Blob(db::uuid_blob(user_id)),
                        Arg::Text(STATUS_UNSET.to_string()),
                        Arg::Text(SITE_EHENTAI.to_string()),
                        Arg::Text(encoded),
                        db::ts_arg(now),
                        db::ts_arg(now),
                    ],
                )
                .await
                .map_err(|e| format!("save preferences: {e}"))?;
        } else {
            self.db
                .execute(
                    "UPDATE user_setting SET preferences = CAST(? AS JSONB), updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?",
                    vec![
                        Arg::Text(encoded),
                        db::ts_arg(now),
                        Arg::Blob(db::uuid_blob(user_id)),
                    ],
                )
                .await
                .map_err(|e| format!("save preferences: {e}"))?;
        }
        Ok(())
    }

    /// Updates only the preferred upstream site.
    pub async fn save_site(&self, user_id: Uuid, site: &str) -> Result<String, String> {
        let normalized = normalize_site(site)?;
        let row = self.setting(user_id).await?;
        let now = Utc::now();
        if row.is_none() {
            self.db
                .execute(
                    "INSERT INTO user_setting (user_id, cookie_ciphertext, cookie_status, cookie_verified_at, site, preferences, created_at, updated_at) VALUES (?, '', ?, NULL, ?, NULL, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
                    vec![
                        Arg::Blob(db::uuid_blob(user_id)),
                        Arg::Text(STATUS_UNSET.to_string()),
                        Arg::Text(normalized.to_string()),
                        db::ts_arg(now),
                        db::ts_arg(now),
                    ],
                )
                .await
                .map_err(|e| format!("save site preference: {e}"))?;
        } else {
            self.db
                .execute(
                    "UPDATE user_setting SET site = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?",
                    vec![
                        Arg::Text(normalized.to_string()),
                        db::ts_arg(now),
                        Arg::Blob(db::uuid_blob(user_id)),
                    ],
                )
                .await
                .map_err(|e| format!("save site preference: {e}"))?;
        }
        self.invalidate(user_id);
        Ok(normalized.to_string())
    }

    /// Drops a cached session and releases its upstream fetch cache and retry
    /// gate.
    pub fn invalidate(&self, user_id: Uuid) {
        let old = {
            let mut guard = self
                .clients
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&user_id)
        };
        if let Some(old) = old {
            crate::exhentai::release_client(old.session.client_id());
        }
    }

    fn seal(&self, plain: &str) -> Result<String, String> {
        crypto::seal(&self.key, plain.as_bytes())
    }

    fn open(&self, encoded: &str) -> Result<String, String> {
        let raw = crypto::open(&self.key, encoded)?;
        String::from_utf8(raw).map_err(|e| format!("cookie payload is not UTF-8: {e}"))
    }

    async fn setting(&self, user_id: Uuid) -> Result<Option<SettingRow>, String> {
        let row = self
            .db
            .fetch_optional(
                "SELECT cookie_ciphertext, cookie_status, CAST(cookie_verified_at AS TEXT) AS cookie_verified_at, site, CAST(preferences AS TEXT) AS preferences, CAST(updated_at AS TEXT) AS updated_at FROM user_setting WHERE user_id = ?",
                vec![Arg::Blob(db::uuid_blob(user_id))],
            )
            .await
            .map_err(|e| format!("read user settings: {e}"))?;
        Ok(row.map(|row| SettingRow {
            cookie_ciphertext: db::col_str(&row, "cookie_ciphertext"),
            cookie_status: db::col_str(&row, "cookie_status"),
            cookie_verified_at: db::col_time(&row, "cookie_verified_at"),
            site: db::col_str(&row, "site"),
            preferences: db::col_json(&row, "preferences"),
            updated_at: db::col_time(&row, "updated_at"),
        }))
    }
}

struct SettingRow {
    cookie_ciphertext: String,
    cookie_status: String,
    cookie_verified_at: Option<DateTime<Utc>>,
    site: String,
    preferences: serde_json::Value,
    updated_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jar_pins_extended_layout_cookie() {
        let mut state = CookieJarState::from_config(&CookieConfig::default());
        let now = Instant::now();
        assert_eq!(state.header_value(now).as_deref(), Some("sl=dm_2"));

        state.update_from_set_cookie("sl=dm_1; Max-Age=3600", now);
        state.set("sl", "dm_0", Some(now + Duration::from_secs(3600)));
        assert!(!state.remove("sl"));
        assert_eq!(state.header_value(now).as_deref(), Some("sl=dm_2"));
        assert_eq!(
            state.pairs(now),
            vec![("sl".to_string(), "dm_2".to_string())]
        );
    }

    #[test]
    fn jar_keeps_layout_cookie_with_user_cookie() {
        let cfg = CookieConfig {
            ipb_member_id: "1".into(),
            ipb_pass_hash: "x".into(),
            ..CookieConfig::default()
        };
        let state = CookieJarState::from_config(&cfg);
        let now = Instant::now();
        let header = state.header_value(now).expect("cookie header");
        assert!(header.contains("ipb_member_id=1"));
        assert!(header.contains("ipb_pass_hash=x"));
        assert!(header.contains("sl=dm_2"));
        assert!(!header.contains("sk="));
        assert!(!header.contains("uconfig="));
    }

    #[test]
    fn jar_ignores_user_sk_but_keeps_server_issued_settings_cookies() {
        let raw = "ipb_member_id=1; ipb_pass_hash=x; sk=secret; uconfig=xr_1280";
        let mut state = CookieJarState::from_config(&parse_cookie_string(raw));
        let now = Instant::now();
        let header = state.header_value(now).expect("cookie header");
        assert!(header.contains("ipb_member_id=1"));
        assert!(header.contains("sl=dm_2"));
        assert!(!header.contains("sk="));
        assert!(!header.contains("uconfig="));

        state.set("uconfig", "from-sdk", None);
        state.update_from_set_cookie("sk=fresh; Max-Age=3600", now);
        let header = state.header_value(now).expect("cookie header");
        assert!(header.contains("sk=fresh"));
        assert!(header.contains("uconfig=from-sdk"));
        assert!(state.remove("uconfig"));
    }
}
