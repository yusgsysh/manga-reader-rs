//! Environment-backed runtime configuration.

use std::net::IpAddr;
use std::time::Duration;

use ipnet::IpNet;

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub port: String,
    pub database: DatabaseConfig,
    pub image_cache: StorageConfig,
    pub zip_archive: StorageConfig,
    pub log_level: String,
    pub sync: SyncConfig,
    pub dev_tools: bool,
    pub metrics: MetricsConfig,
    pub auth: AuthConfig,
    pub webp_backend: String,
    pub trusted_proxies: Vec<IpNet>,
    pub cors_origins: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DatabaseConfig {
    pub driver: String,
    pub path: String,
    pub dsn: String,
}

impl DatabaseConfig {
    pub fn is_postgres(&self) -> bool {
        matches!(self.driver.as_str(), "postgres" | "postgresql" | "pg")
    }
}

#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    pub jwt_secret: String,
    pub jwt_issuer: String,
    pub jwt_expires_in: Duration,
    pub jwt_refresh_expires_in: Duration,
    pub admin_username: String,
    pub admin_password: String,
    pub cookie_secure: bool,
    pub cookie_secure_auto: bool,
    pub webauthn: WebAuthnConfig,
    pub totp_issuer: String,
}

impl AuthConfig {
    pub fn expires_in_seconds(&self) -> i64 {
        self.jwt_expires_in.as_secs() as i64
    }

    pub fn refresh_expires_in_seconds(&self) -> i64 {
        self.jwt_refresh_expires_in.as_secs() as i64
    }
}

#[derive(Debug, Clone, Default)]
pub struct WebAuthnConfig {
    pub rp_id: String,
    pub rp_display_name: String,
    pub rp_origins: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct MetricsConfig {
    pub enabled: bool,
    pub token: String,
}

#[derive(Debug, Clone, Default)]
pub struct SyncConfig {
    pub enabled: bool,
    pub request_timeout: Duration,
}

#[derive(Debug, Clone, Default)]
pub struct StorageConfig {
    pub enabled: bool,
    pub provider: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub use_ssl: bool,
    pub prefix: String,
    pub concurrency: usize,
    pub part_size: i64,
    pub presign_download: bool,
    pub presign_expiry: Duration,
}

impl StorageConfig {
    pub fn is_configured(&self) -> bool {
        !self.endpoint.is_empty()
            && !self.access_key.is_empty()
            && !self.secret_key.is_empty()
            && !self.bucket.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CookieConfig {
    pub ipb_member_id: String,
    pub ipb_pass_hash: String,
    pub igneous: String,
}

impl CookieConfig {
    pub fn is_valid(&self) -> bool {
        !self.ipb_member_id.is_empty() && !self.ipb_pass_hash.is_empty()
    }

    pub fn merged_with(&self, other: &CookieConfig) -> CookieConfig {
        let mut out = self.clone();
        if !other.ipb_member_id.is_empty() {
            out.ipb_member_id = other.ipb_member_id.clone();
        }
        if !other.ipb_pass_hash.is_empty() {
            out.ipb_pass_hash = other.ipb_pass_hash.clone();
        }
        if !other.igneous.is_empty() {
            out.igneous = other.igneous.clone();
        }
        out
    }

    pub fn encode(&self) -> String {
        let mut parts = Vec::with_capacity(3);
        if !self.ipb_member_id.is_empty() {
            parts.push(format!("ipb_member_id={}", self.ipb_member_id));
        }
        if !self.ipb_pass_hash.is_empty() {
            parts.push(format!("ipb_pass_hash={}", self.ipb_pass_hash));
        }
        if !self.igneous.is_empty() {
            parts.push(format!("igneous={}", self.igneous));
        }
        parts.join("; ")
    }
}

fn get_env(key: &str, default: &str) -> String {
    match std::env::var(key) {
        Ok(v) if !v.is_empty() => v,
        _ => default.to_string(),
    }
}

fn parse_bool_env(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) if !v.is_empty() => match v.to_ascii_lowercase().as_str() {
            "true" | "1" | "t" => true,
            "false" | "0" | "f" => false,
            _ => default,
        },
        _ => default,
    }
}

pub fn parse_go_duration(raw: &str) -> Result<Duration, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty duration".to_string());
    }
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') {
        (-1.0_f64, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (1.0_f64, r)
    } else {
        (1.0_f64, s)
    };
    if rest == "0" {
        return Ok(Duration::ZERO);
    }
    let bytes = rest.as_bytes();
    let mut index = 0usize;
    let mut total_secs = 0.0_f64;
    let mut any = false;
    while index < bytes.len() {
        let num_start = index;
        while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'.') {
            index += 1;
        }
        if num_start == index {
            return Err(format!("invalid duration {raw:?}"));
        }
        let num: f64 = rest[num_start..index]
            .parse()
            .map_err(|_| format!("invalid duration {raw:?}"))?;
        let unit_start = index;
        while index < bytes.len() && !bytes[index].is_ascii_digit() && bytes[index] != b'.' {
            index += 1;
        }
        let unit = &rest[unit_start..index];
        let scale = match unit {
            "ns" => 1e-9,
            "us" | "µs" | "μs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return Err(format!("unknown unit {unit:?} in duration {raw:?}")),
        };
        total_secs += num * scale;
        any = true;
    }
    if !any {
        return Err(format!("invalid duration {raw:?}"));
    }
    let secs = (total_secs * sign).max(0.0);
    Duration::try_from_secs_f64(secs).map_err(|_| format!("invalid duration {raw:?}"))
}

fn parse_auth_duration(name: &str, raw: &str) -> Result<Duration, String> {
    let value = raw.trim();
    match parse_go_duration(value) {
        Ok(d) => Ok(d),
        Err(_) => {
            if let Ok(seconds) = value.parse::<i64>() {
                if seconds >= 0 {
                    return Ok(Duration::from_secs(seconds as u64));
                }
            }
            Err(format!(
                "invalid {name} {value:?}: use a duration such as 1h or 30m"
            ))
        }
    }
}

fn load_metrics() -> Result<MetricsConfig, String> {
    let enabled = parse_bool_env("MANGA_READER_METRICS_ENABLED", true);
    let token = get_env("MANGA_READER_METRICS_TOKEN", "").trim().to_string();
    if !token.is_empty() && token.len() < 32 {
        return Err("MANGA_READER_METRICS_TOKEN must be at least 32 characters".to_string());
    }
    Ok(MetricsConfig { enabled, token })
}

fn load_image_cache() -> StorageConfig {
    let mut c = StorageConfig {
        provider: get_env("IMAGE_CACHE_PROVIDER", "minio")
            .trim()
            .to_ascii_lowercase(),
        endpoint: get_env("IMAGE_CACHE_ENDPOINT", ""),
        access_key: get_env("IMAGE_CACHE_ACCESS_KEY", ""),
        secret_key: get_env("IMAGE_CACHE_SECRET_KEY", ""),
        bucket: get_env("IMAGE_CACHE_BUCKET", ""),
        use_ssl: parse_bool_env("IMAGE_CACHE_USE_SSL", false),
        region: get_env("IMAGE_CACHE_REGION", ""),
        ..StorageConfig::default()
    };
    c.enabled = c.is_configured();
    c
}

fn load_zip_archive() -> Result<StorageConfig, String> {
    let mut c = StorageConfig {
        provider: get_env("ZIP_PROVIDER", "minio").trim().to_ascii_lowercase(),
        endpoint: get_env("ZIP_ENDPOINT", ""),
        access_key: get_env("ZIP_ACCESS_KEY", ""),
        secret_key: get_env("ZIP_SECRET_KEY", ""),
        bucket: get_env("ZIP_BUCKET", ""),
        use_ssl: parse_bool_env("ZIP_USE_SSL", false),
        region: get_env("ZIP_REGION", ""),
        prefix: get_env("ZIP_PREFIX", "archives/"),
        ..StorageConfig::default()
    };
    c.enabled = parse_bool_env("ZIP_ENABLED", false);

    let mut concurrency = 4usize;
    let raw_concurrency = get_env("ZIP_CONCURRENCY", "");
    if !raw_concurrency.trim().is_empty() {
        let n: i64 = raw_concurrency
            .trim()
            .parse()
            .map_err(|_| "ZIP_CONCURRENCY must be an integer between 1 and 64")?;
        if !(1..=64).contains(&n) {
            return Err("ZIP_CONCURRENCY must be an integer between 1 and 64".to_string());
        }
        concurrency = n as usize;
    }
    c.concurrency = concurrency;

    let raw_part = get_env("ZIP_PART_SIZE", "");
    if !raw_part.trim().is_empty() {
        let n: i64 = raw_part
            .trim()
            .parse()
            .map_err(|_| "ZIP_PART_SIZE must be a non-negative integer byte count")?;
        if n < 0 {
            return Err("ZIP_PART_SIZE must be a non-negative integer byte count".to_string());
        }
        if n > 0 && n < 5 * 1024 * 1024 {
            return Err("ZIP_PART_SIZE must be at least 5 MiB (5242880)".to_string());
        }
        c.part_size = n;
    }

    if !c.enabled {
        return Ok(c);
    }
    if !c.is_configured() {
        return Err(
            "ZIP_ENABLED requires ZIP_ENDPOINT, ZIP_ACCESS_KEY, ZIP_SECRET_KEY and ZIP_BUCKET"
                .to_string(),
        );
    }
    c.presign_download = parse_bool_env("ZIP_PRESIGN_DOWNLOAD", false);
    c.presign_expiry = Duration::from_secs(15 * 60);
    let raw_expiry = get_env("ZIP_PRESIGN_EXPIRY", "");
    if !raw_expiry.trim().is_empty() {
        let d = parse_go_duration(raw_expiry.trim())
            .map_err(|_| "ZIP_PRESIGN_EXPIRY must be a duration between 1s and 168h")?;
        if d < Duration::from_secs(1) || d > Duration::from_secs(7 * 24 * 3600) {
            return Err("ZIP_PRESIGN_EXPIRY must be a duration between 1s and 168h".to_string());
        }
        c.presign_expiry = d;
    }
    Ok(c)
}

fn load_webauthn() -> Result<WebAuthnConfig, String> {
    let rp_id = get_env("MANGA_READER_WEBAUTHN_RP_ID", "")
        .trim()
        .to_string();
    let mut rp_display_name = get_env("MANGA_READER_WEBAUTHN_RP_NAME", "Manga Reader")
        .trim()
        .to_string();
    if rp_display_name.is_empty() {
        rp_display_name = "Manga Reader".to_string();
    }
    if !rp_id.is_empty()
        && (rp_id.contains(':')
            || rp_id.contains('/')
            || rp_id.contains('?')
            || rp_id.contains('#')
            || rp_id.contains(' '))
    {
        return Err(
            "MANGA_READER_WEBAUTHN_RP_ID must be a bare domain such as example.com".to_string(),
        );
    }
    let mut origins = Vec::new();
    for raw in get_env("MANGA_READER_WEBAUTHN_RP_ORIGINS", "").split(',') {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let parsed = url::Url::parse(raw).map_err(|_| {
            format!("MANGA_READER_WEBAUTHN_RP_ORIGINS contains an invalid origin {raw:?} (want https://example.com)")
        })?;
        let host = parsed.host_str().unwrap_or("");
        if host.is_empty() || !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!(
                "MANGA_READER_WEBAUTHN_RP_ORIGINS contains an invalid origin {raw:?} (want https://example.com)"
            ));
        }
        if !parsed.path().is_empty() && parsed.path() != "/" {
            return Err(format!(
                "MANGA_READER_WEBAUTHN_RP_ORIGINS must not contain paths: {raw:?}"
            ));
        }
        let mut normalized = format!("{}://{}", parsed.scheme(), parsed.host_str().unwrap_or(""));
        if let Some(port) = parsed.port() {
            normalized.push_str(&format!(":{port}"));
        }
        origins.push(normalized);
    }
    Ok(WebAuthnConfig {
        rp_id,
        rp_display_name,
        rp_origins: origins,
    })
}

fn load_auth() -> Result<AuthConfig, String> {
    let secret = get_env("JWT_SECRET", "").trim().to_string();
    let admin_password = get_env("ADMIN_PASSWORD", "");
    if !secret.is_empty() && secret.len() < 32 {
        return Err(
            "JWT_SECRET must be at least 32 bytes of random data (for example: openssl rand -hex 32)"
                .to_string(),
        );
    }
    let issuer = get_env("JWT_ISSUER", "manga-reader").trim().to_string();
    if issuer.is_empty() {
        return Err("JWT_ISSUER must not be empty".to_string());
    }
    let mut expires = Duration::from_secs(15 * 60);
    let raw_expires = get_env("JWT_EXPIRES_IN", "");
    if !raw_expires.trim().is_empty() {
        let parsed = parse_auth_duration("JWT_EXPIRES_IN", raw_expires.trim())?;
        if parsed < Duration::from_secs(60) || parsed > Duration::from_secs(30 * 24 * 3600) {
            return Err("JWT_EXPIRES_IN must be between 1m and 720h".to_string());
        }
        expires = parsed;
    }
    let mut refresh_expires = Duration::from_secs(30 * 24 * 3600);
    let raw_refresh = get_env("JWT_REFRESH_EXPIRES_IN", "");
    if !raw_refresh.trim().is_empty() {
        let parsed = parse_auth_duration("JWT_REFRESH_EXPIRES_IN", raw_refresh.trim())?;
        if parsed < Duration::from_secs(3600) || parsed > Duration::from_secs(365 * 24 * 3600) {
            return Err("JWT_REFRESH_EXPIRES_IN must be between 1h and 8760h".to_string());
        }
        refresh_expires = parsed;
    }
    let username = get_env("ADMIN_USERNAME", "admin").trim().to_string();
    if username.is_empty() {
        return Err("ADMIN_USERNAME must not be empty".to_string());
    }
    let secure_mode = get_env("MANGA_READER_AUTH_COOKIE_SECURE", "auto")
        .trim()
        .to_ascii_lowercase();
    let (cookie_secure, cookie_secure_auto) = match secure_mode.as_str() {
        "" | "auto" => (false, true),
        "true" | "1" | "yes" => (true, false),
        "false" | "0" | "no" => (false, false),
        _ => {
            return Err(
                "invalid MANGA_READER_AUTH_COOKIE_SECURE value (want auto/true/false)".to_string(),
            )
        }
    };
    let totp_issuer = get_env("MANGA_READER_TOTP_ISSUER", "Manga Reader")
        .trim()
        .to_string();
    Ok(AuthConfig {
        jwt_secret: secret,
        jwt_issuer: issuer,
        jwt_expires_in: expires,
        jwt_refresh_expires_in: refresh_expires,
        admin_username: username,
        admin_password,
        cookie_secure,
        cookie_secure_auto,
        webauthn: load_webauthn()?,
        totp_issuer: if totp_issuer.is_empty() {
            "Manga Reader".to_string()
        } else {
            totp_issuer
        },
    })
}

fn parse_trusted_proxies(raw: &str) -> Result<Vec<IpNet>, String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let net: IpNet = part
            .parse()
            .map_err(|_| format!("invalid MANGA_READER_TRUSTED_PROXIES entry {part:?}"))?;
        out.push(net);
    }
    Ok(out)
}

fn split_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

impl Config {
    pub fn load() -> Result<Config, String> {
        let mut db_dsn = get_env("MANGA_READER_DB_DSN", "");
        if db_dsn.is_empty() {
            db_dsn = get_env("DATABASE_URL", "");
        }
        let mut sync = SyncConfig {
            enabled: parse_bool_env("MANGA_READER_SYNC_ENABLED", true),
            request_timeout: Duration::from_secs(30),
        };
        let raw_timeout = get_env("MANGA_READER_SYNC_REQUEST_TIMEOUT", "");
        if !raw_timeout.trim().is_empty() {
            let d = parse_go_duration(raw_timeout.trim()).map_err(|_| {
                "MANGA_READER_SYNC_REQUEST_TIMEOUT must be a duration between 1s and 5m"
            })?;
            if d < Duration::from_secs(1) || d > Duration::from_secs(5 * 60) {
                return Err(
                    "MANGA_READER_SYNC_REQUEST_TIMEOUT must be a duration between 1s and 5m"
                        .to_string(),
                );
            }
            sync.request_timeout = d;
        }
        let mut cors_origins = split_csv(&get_env("MANGA_READER_CORS_ORIGINS", ""));
        cors_origins.push("http://localhost:5173".to_string());
        cors_origins.push("http://127.0.0.1:5173".to_string());

        let cfg = Config {
            port: get_env("EHENTAI_PORT", "127.0.0.1:8080"),
            database: DatabaseConfig {
                driver: get_env("MANGA_READER_DB_DRIVER", "sqlite")
                    .trim()
                    .to_ascii_lowercase(),
                path: get_env("MANGA_READER_DB_PATH", "data/manga-reader.db"),
                dsn: db_dsn,
            },
            image_cache: load_image_cache(),
            zip_archive: load_zip_archive()?,
            log_level: get_env("LOG_LEVEL", "warn"),
            sync,
            dev_tools: parse_bool_env("MANGA_READER_DEV_TOOLS", false),
            metrics: load_metrics()?,
            auth: load_auth()?,
            webp_backend: get_env("WEBP_BACKEND", "auto"),
            trusted_proxies: parse_trusted_proxies(&get_env("MANGA_READER_TRUSTED_PROXIES", ""))?,
            cors_origins,
        };
        match cfg.database.driver.as_str() {
            "postgres" | "postgresql" | "pg" => {
                if cfg.database.dsn.is_empty() {
                    return Err(
                        "missing postgres DSN: set MANGA_READER_DB_DSN or DATABASE_URL".to_string(),
                    );
                }
            }
            "" | "sqlite" => {}
            other => {
                return Err(format!(
                    "unsupported MANGA_READER_DB_DRIVER {other:?}: use sqlite or postgres"
                ));
            }
        }
        Ok(cfg)
    }

    pub fn client_ip(&self, peer: IpAddr, forwarded_for: Option<&str>) -> IpAddr {
        if self.trusted_proxies.iter().any(|net| net.contains(&peer)) {
            if let Some(raw) = forwarded_for {
                if let Some(first) = raw.split(',').next() {
                    if let Ok(ip) = first.trim().parse::<IpAddr>() {
                        return ip;
                    }
                }
            }
        }
        peer
    }
}

pub fn normalize_cookie_value(value: &str) -> String {
    let mut v = value.trim();
    loop {
        let before = v;
        v = v.trim();
        while let Some(stripped) = v.strip_suffix(';').or_else(|| v.strip_suffix(',')) {
            v = stripped.trim_end();
        }
        let bytes = v.as_bytes();
        if bytes.len() >= 2
            && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
                || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
        {
            v = v[1..v.len() - 1].trim();
        }
        if v == before {
            break;
        }
    }
    v.to_string()
}

/// Parses browser cookie fields accepted by the application. User-supplied
/// `sk` and `uconfig` are deliberately ignored: list layout is pinned through
/// the session jar's `sl` cookie, tag preferences are maintained separately,
/// and upstream-issued settings cookies are re-acquired per session.
pub fn parse_cookie_string(raw: &str) -> CookieConfig {
    let mut cfg = CookieConfig::default();
    for pair in raw.split(';') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = normalize_cookie_value(value);
        match key {
            "ipb_member_id" => cfg.ipb_member_id = value,
            "ipb_pass_hash" => cfg.ipb_pass_hash = value,
            "igneous" => cfg.igneous = value,
            _ => {}
        }
    }
    cfg
}

pub const SITE_EXHENTAI: &str = "exhentai";
pub const SITE_EHENTAI: &str = "e-hentai";

pub fn normalize_site(site: &str) -> Result<String, String> {
    match site.trim().to_ascii_lowercase().as_str() {
        "" | "e-hentai" | "ehentai" | "e_hentai" => Ok(SITE_EHENTAI.to_string()),
        "exhentai" => Ok(SITE_EXHENTAI.to_string()),
        _ => Err(format!(
            "site must be {SITE_EXHENTAI:?} or {SITE_EHENTAI:?}"
        )),
    }
}

pub const ROLE_ADMIN: &str = "admin";
pub const ROLE_USER: &str = "user";
pub const STATUS_ACTIVE: &str = "active";
pub const STATUS_DISABLED: &str = "disabled";
