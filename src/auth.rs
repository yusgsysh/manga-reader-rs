//! Multi-user authentication: Argon2id passwords, HS256 access tokens,
//! rotating opaque refresh tokens, WebAuthn passkeys, TOTP two-factor
//! authentication, per-user ExHentai cookie settings and user administration.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Extension, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::any::{AnyArguments, AnyRow};
use sqlx::query::Query as SqlQuery;
use sqlx::{Any, Transaction};
use totp_rs::{Algorithm as TotpAlgorithm, Secret as TotpSecret, TOTP};
use url::Url;
use uuid::Uuid;
use webauthn_rs::prelude::{
    AttestationMetadata, Credential as WebauthnCredential, CredentialID,
    DiscoverableAuthentication, DiscoverableKey, Passkey, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential, Webauthn, WebauthnBuilder,
};

use crate::app::SharedState;
use crate::config::{
    parse_cookie_string, AuthConfig, CookieConfig, ROLE_ADMIN, ROLE_USER, SITE_EHENTAI,
    STATUS_ACTIVE, STATUS_DISABLED,
};
use crate::crypto::{
    constant_time_eq, generate_recovery_codes, hash_password, normalize_recovery_code,
    random_bytes, recovery_code_hash, token_hash, totp_key, verify_password, TokenManager,
};
use crate::db::{
    col_blob, col_bool, col_i64, col_str, col_time, col_uuid, ts_arg, uuid_blob, Arg, Db,
};
use crate::http::{
    append_set_cookie, error_json, json_created, json_ok, make_cookie, parse_json_body,
    request_cookie,
};
use crate::models::{
    AdminUserJson, AdminUserUpdateRequest, CookieSummary, SessionResponse, UserJson,
};
use crate::sql;
use crate::{log_event, logging};

/// Access-token cookie name (also accepted on asset and EventSource requests).
pub const COOKIE_NAME: &str = "manga_reader_auth";
/// Rotating refresh-token cookie name.
pub const REFRESH_COOKIE_NAME: &str = "manga_reader_refresh";
/// Refresh cookie path scope.
pub const REFRESH_COOKIE_PATH: &str = "/api/auth";
/// Short-lived passkey ceremony id cookie.
pub const PASSKEY_COOKIE_NAME: &str = "manga_reader_passkey";

const PASSKEY_CEREMONY_TTL_SECS: i64 = 300;
const MAX_PASSKEYS_PER_USER: usize = 20;
const MAX_PASSKEY_CEREMONIES: usize = 4096;
const PASSKEY_DEFAULT_NAME: &str = "通行密钥";

const MFA_TOKEN_TTL_SECS: i64 = 300;

const LOGIN_RATE: f64 = 1.0;
const LOGIN_BURST: f64 = 30.0;
const TOTP_RATE: f64 = 0.2;
const TOTP_BURST: f64 = 10.0;

const TOTP_PERIOD_SECS: i64 = 30;
const TOTP_SKEW_STEPS: i64 = 1;
const TOTP_DIGITS: usize = 6;
const RECOVERY_CODE_CHARS: usize = 16;

const MAX_PASSKEY_BODY: usize = 64 * 1024;
const MAX_LOGIN_BODY: usize = 16 * 1024;
const MAX_TOTP_BODY: usize = 8 * 1024;
const MAX_COOKIE_BODY: usize = 32 * 1024;
const MAX_ADMIN_BODY: usize = 64 * 1024;
const MAX_RENAME_BODY: usize = 4 * 1024;

/// Routes reachable without a user JWT. This list is intentionally exact: the
/// default-deny middleware below must be updated deliberately when adding a
/// public endpoint.
pub const PUBLIC_APIS: &[&str] = &[
    "/api/auth/login",
    "/api/auth/register",
    "/api/auth/status",
    "/api/auth/refresh",
    "/api/auth/passkey/login/begin",
    "/api/auth/passkey/login/finish",
    "/api/auth/totp/verify",
    "/api/sync/push",
    "/api/sync/events",
];

pub fn is_public_api(path: &str) -> bool {
    PUBLIC_APIS.contains(&path)
}

/// Authenticated identity attached to request extensions by [`auth_middleware`].
#[derive(Debug, Clone)]
pub struct Principal {
    pub id: Uuid,
    pub username: String,
    pub role: String,
    pub token_version: i64,
}

/// Identity carried in a session response.
#[derive(Debug, Clone)]
pub struct SessionUser {
    pub id: Uuid,
    pub username: String,
    pub role: String,
}

/// Freshly issued access/refresh token pair.
#[derive(Debug, Clone)]
pub struct IssuedSession {
    pub user: SessionUser,
    pub access_token: String,
    pub access_expires: DateTime<Utc>,
    pub refresh_token: String,
    pub refresh_expires: DateTime<Utc>,
}

/// Failure modes of refresh-token rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotateError {
    /// Unknown, expired, consumed, revoked or account-mismatched token.
    InvalidRefreshToken,
    /// Storage or signing failure.
    Internal,
}

impl std::fmt::Display for RotateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RotateError::InvalidRefreshToken => f.write_str("invalid refresh token"),
            RotateError::Internal => f.write_str("refresh failed"),
        }
    }
}

impl std::error::Error for RotateError {}

#[derive(Debug, Clone)]
struct Bucket {
    tokens: f64,
    last: Instant,
}

#[derive(Debug, Clone)]
struct UserRecord {
    id: Uuid,
    username: String,
    password_hash: String,
    role: String,
    status: String,
    token_version: i64,
    totp_secret_ciphertext: String,
    totp_enabled: bool,
    totp_confirmed_at: Option<DateTime<Utc>>,
    recovery_code_hashes: Vec<String>,
    recovery_codes_version: i64,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct PasskeyRow {
    id: Uuid,
    user_id: Uuid,
    name: String,
    transports: Vec<String>,
    clone_warning: bool,
    backup_eligible: bool,
    backup_state: bool,
    user_verified: bool,
    sign_count: i64,
    credential_json: Vec<u8>,
    created_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
struct PasskeyJson {
    id: String,
    name: String,
    created_at: String,
    last_used_at: Option<String>,
    transports: Vec<String>,
    backup_eligible: bool,
    backup_state: bool,
    user_verified: bool,
    clone_warning: bool,
}

enum CeremonyState {
    Registration(Box<PasskeyRegistration>),
    Login(Box<DiscoverableAuthentication>),
}

struct PasskeyCeremony {
    wa: Webauthn,
    state: CeremonyState,
    user_id: Option<Uuid>,
    expires_at: DateTime<Utc>,
}

/// Owns JWT verification, login/session endpoints, passkeys, TOTP and the
/// per-IP rate limiters shared by password, passkey and TOTP attempts.
#[derive(Clone)]
pub struct AuthService {
    db: Db,
    cfg: AuthConfig,
    tokens: TokenManager,
    mfa_tokens: TokenManager,
    jwt_secret: String,
    totp_key: [u8; 32],
    rate: Arc<StdMutex<HashMap<String, Bucket>>>,
    setup_mu: Arc<tokio::sync::Mutex<()>>,
    passkeys: Arc<StdMutex<HashMap<String, PasskeyCeremony>>>,
}

impl AuthService {
    pub fn new(db: Db, mut cfg: AuthConfig, jwt_secret: String) -> Self {
        if cfg.jwt_expires_in.is_zero() {
            cfg.jwt_expires_in = Duration::from_secs(15 * 60);
        }
        if cfg.jwt_refresh_expires_in.is_zero() {
            cfg.jwt_refresh_expires_in = Duration::from_secs(30 * 24 * 3600);
        }
        if cfg.webauthn.rp_display_name.is_empty() {
            cfg.webauthn.rp_display_name = "Manga Reader".to_string();
        }
        if cfg.totp_issuer.is_empty() {
            cfg.totp_issuer = "Manga Reader".to_string();
        }
        cfg.jwt_secret = jwt_secret.clone();
        let tokens = TokenManager::new(&jwt_secret, &cfg.jwt_issuer, cfg.jwt_expires_in);
        let issuer = cfg.jwt_issuer.as_str();
        let mfa_issuer = format!("{issuer}/mfa");
        let mfa_tokens = TokenManager::new(
            &jwt_secret,
            &mfa_issuer,
            Duration::from_secs(MFA_TOKEN_TTL_SECS as u64),
        );
        let totp_key = totp_key(&jwt_secret);
        Self {
            db,
            cfg,
            tokens,
            mfa_tokens,
            jwt_secret,
            totp_key,
            rate: Arc::new(StdMutex::new(HashMap::new())),
            setup_mu: Arc::new(tokio::sync::Mutex::new(())),
            passkeys: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn expires_in_seconds(&self) -> i64 {
        self.cfg.expires_in_seconds()
    }

    pub fn refresh_expires_in_seconds(&self) -> i64 {
        self.cfg.refresh_expires_in_seconds()
    }

    /// Resolve the JWT secret: an explicit environment value wins, otherwise
    /// load `app_setting.auth.jwt_secret`, generating and persisting a fresh
    /// 32-byte random secret on first boot. Returns `(secret, generated)`.
    pub async fn resolve_jwt_secret(
        db: &Db,
        env_secret: Option<&str>,
    ) -> Result<(String, bool), String> {
        crate::auth::resolve_jwt_secret(db, env_secret).await
    }

    /// Seed the first administrator from `ADMIN_USERNAME`/`ADMIN_PASSWORD` only
    /// while no account exists.
    pub async fn ensure_admin(&self) -> Result<bool, String> {
        let row = self
            .db
            .fetch_optional(sql::get("auth.count_users"), vec![])
            .await
            .map_err(|e| format!("count users: {e}"))?;
        let count = row.as_ref().map(|r| col_i64(r, "c")).unwrap_or(0);
        if count > 0 {
            return Ok(false);
        }
        if self.cfg.admin_password.is_empty() {
            return Ok(false);
        }
        if self.cfg.admin_username.is_empty() {
            return Err("ADMIN_PASSWORD is set but ADMIN_USERNAME is empty".to_string());
        }
        if self.cfg.admin_password.len() < 8 {
            return Err("ADMIN_PASSWORD must be at least 8 characters".to_string());
        }
        let hash = hash_password(&self.cfg.admin_password)?;
        let id = Uuid::now_v7();
        let now = Utc::now();
        self.db
            .execute(
                sql::get("auth.insert_user"),
                vec![
                    Arg::Blob(uuid_blob(id)),
                    Arg::Text(self.cfg.admin_username.clone()),
                    Arg::Text(hash),
                    Arg::Text(ROLE_ADMIN.to_string()),
                    Arg::Text(STATUS_ACTIVE.to_string()),
                    ts_arg(now),
                    ts_arg(now),
                ],
            )
            .await
            .map_err(|e| format!("create administrator: {e}"))?;
        Ok(true)
    }

    /// Whether at least one account exists.
    pub async fn is_initialized(&self) -> Result<bool, String> {
        let row = self
            .db
            .fetch_optional(sql::get("auth.count_users"), vec![])
            .await
            .map_err(|e| format!("count users: {e}"))?;
        let count = row.as_ref().map(|r| col_i64(r, "c")).unwrap_or(0);
        Ok(count > 0)
    }

    /// Verify a raw access JWT and confirm the live account state still
    /// matches the token's role and revocation generation.
    pub async fn authenticate_token(&self, raw: &str) -> Option<Principal> {
        let claims = self.tokens.parse(raw)?;
        let user = fetch_user_by_id(&self.db, claims.user_id).await.ok()??;
        if user.status != STATUS_ACTIVE
            || user.id != claims.user_id
            || user.role != claims.role
            || user.token_version != claims.token_version
        {
            return None;
        }
        Some(Principal {
            id: user.id,
            username: user.username,
            role: user.role,
            token_version: user.token_version,
        })
    }

    /// Mint an access JWT and persist a new opaque refresh token (hash only).
    pub async fn issue_session(
        &self,
        user_id: Uuid,
        username: &str,
        role: &str,
        token_version: i64,
    ) -> Result<IssuedSession, String> {
        let (access_token, access_expires) =
            self.tokens.issue(user_id, username, role, token_version)?;
        let refresh_token = crate::crypto::new_refresh_token();
        let now = Utc::now();
        let refresh_expires =
            now + chrono::Duration::seconds(self.cfg.refresh_expires_in_seconds());
        self.db
            .execute(
                sql::get("auth.delete_expired_refresh"),
                vec![Arg::Blob(uuid_blob(user_id)), ts_arg(now)],
            )
            .await
            .map_err(|e| format!("clean expired refresh tokens: {e}"))?;
        self.db
            .execute(
                sql::get("auth.insert_refresh"),
                vec![
                    Arg::Blob(uuid_blob(Uuid::now_v7())),
                    Arg::Blob(uuid_blob(user_id)),
                    Arg::Text(token_hash(&refresh_token)),
                    Arg::Int(token_version),
                    ts_arg(refresh_expires),
                    ts_arg(now),
                ],
            )
            .await
            .map_err(|e| format!("store refresh token: {e}"))?;
        Ok(IssuedSession {
            user: SessionUser {
                id: user_id,
                username: username.to_string(),
                role: role.to_string(),
            },
            access_token,
            access_expires,
            refresh_token,
            refresh_expires,
        })
    }

    /// Validate and atomically replace a refresh token. The consuming DELETE
    /// is a compare-and-set inside a transaction, so concurrent replays cannot
    /// both mint a session.
    pub async fn rotate_refresh_token(&self, raw: &str) -> Result<IssuedSession, RotateError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(RotateError::InvalidRefreshToken);
        }
        let hash = token_hash(raw);
        let mut tx = self.db.begin().await.map_err(|_| RotateError::Internal)?;
        let select_sql = self.db.sql(sql::get("auth.find_refresh"));
        let row = bind_query(sqlx::query(&select_sql), vec![Arg::Text(hash.clone())])
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| RotateError::Internal)?;
        let Some(row) = row else {
            return Err(RotateError::InvalidRefreshToken);
        };
        let refresh_id = col_uuid(&row, "id");
        let user_id = col_uuid(&row, "user_id");
        let row_version = col_i64(&row, "token_version");
        let expires = col_time(&row, "expires_at");
        if expires.map(|at| at <= Utc::now()).unwrap_or(true) {
            return Err(RotateError::InvalidRefreshToken);
        }
        let user = tx_fetch_user_by_id(&mut tx, &self.db, user_id)
            .await
            .map_err(|_| RotateError::Internal)?;
        let Some(user) = user else {
            return Err(RotateError::InvalidRefreshToken);
        };
        if user.status != STATUS_ACTIVE || user.token_version != row_version {
            return Err(RotateError::InvalidRefreshToken);
        }
        let (access_token, access_expires) = self
            .tokens
            .issue(user.id, &user.username, &user.role, user.token_version)
            .map_err(|_| RotateError::Internal)?;
        let refresh_token = crate::crypto::new_refresh_token();
        let now = Utc::now();
        let refresh_expires =
            now + chrono::Duration::seconds(self.cfg.refresh_expires_in_seconds());
        let delete_sql = self.db.sql(sql::get("auth.delete_refresh"));
        let deleted = bind_query(
            sqlx::query(&delete_sql),
            vec![Arg::Blob(uuid_blob(refresh_id)), Arg::Text(hash)],
        )
        .execute(&mut *tx)
        .await
        .map_err(|_| RotateError::Internal)?;
        if deleted.rows_affected() != 1 {
            return Err(RotateError::InvalidRefreshToken);
        }
        tx_exec(
            &mut tx,
            &self.db,
            sql::get("auth.insert_refresh"),
            vec![
                Arg::Blob(uuid_blob(Uuid::now_v7())),
                Arg::Blob(uuid_blob(user.id)),
                Arg::Text(token_hash(&refresh_token)),
                Arg::Int(user.token_version),
                ts_arg(refresh_expires),
                ts_arg(now),
            ],
        )
        .await
        .map_err(|_| RotateError::Internal)?;
        tx.commit().await.map_err(|_| RotateError::Internal)?;
        Ok(IssuedSession {
            user: SessionUser {
                id: user.id,
                username: user.username,
                role: user.role,
            },
            access_token,
            access_expires,
            refresh_token,
            refresh_expires,
        })
    }

    fn allow_login(&self, ip: IpAddr) -> bool {
        self.allow_key(&ip.to_string(), LOGIN_RATE, LOGIN_BURST)
    }

    fn allow_totp(&self, ip: IpAddr) -> bool {
        self.allow_key(&format!("totp:{ip}"), TOTP_RATE, TOTP_BURST)
    }

    fn allow_key(&self, key: &str, rate: f64, burst: f64) -> bool {
        let now = Instant::now();
        let mut guard = self
            .rate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() > 4096 {
            guard.retain(|_, bucket| now.duration_since(bucket.last) <= Duration::from_secs(60));
        }
        let bucket = guard.entry(key.to_string()).or_insert_with(|| Bucket {
            tokens: burst,
            last: now,
        });
        let elapsed = now.duration_since(bucket.last).as_secs_f64();
        if elapsed > 0.0 {
            bucket.tokens = (bucket.tokens + elapsed * rate).min(burst);
        }
        bucket.last = now;
        if bucket.tokens < 1.0 {
            return false;
        }
        bucket.tokens -= 1.0;
        true
    }

    fn store_passkey_ceremony(&self, ceremony: PasskeyCeremony) -> Result<String, String> {
        let now = Utc::now();
        let key = URL_SAFE_NO_PAD.encode(random_bytes(32));
        let mut guard = self
            .passkeys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|_, existing| existing.expires_at > now);
        if guard.len() >= MAX_PASSKEY_CEREMONIES {
            return Err("too many passkey ceremonies in progress".to_string());
        }
        guard.insert(key.clone(), ceremony);
        Ok(key)
    }

    fn take_passkey_ceremony(&self, key: &str) -> Option<PasskeyCeremony> {
        if key.is_empty() {
            return None;
        }
        let mut guard = self
            .passkeys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ceremony = guard.remove(key)?;
        if Utc::now() > ceremony.expires_at {
            return None;
        }
        Some(ceremony)
    }

    /// Compare a TOTP code against the current step +/- one step tolerance and
    /// atomically persist the matched step. Only a strictly newer step wins.
    async fn consume_totp_step(
        &self,
        user_id: Uuid,
        secret: &str,
        code: &str,
    ) -> Result<bool, String> {
        let Some(step) = match_totp_step(secret, code) else {
            return Ok(false);
        };
        let now = Utc::now();
        let result = self
            .db
            .execute(
                sql::get("auth.update_totp_last_step"),
                vec![
                    Arg::Int(step),
                    ts_arg(now),
                    Arg::Blob(uuid_blob(user_id)),
                    Arg::Int(step),
                ],
            )
            .await
            .map_err(|e| format!("consume totp step: {e}"))?;
        Ok(result.rows_affected() == 1)
    }

    /// Atomically verify and remove one unused recovery code using a
    /// compare-and-swap on `recovery_codes_version`.
    async fn consume_recovery_code(&self, user_id: Uuid, code: &str) -> Result<bool, String> {
        let normalized = normalize_recovery_code(code);
        if normalized.len() != RECOVERY_CODE_CHARS {
            return Ok(false);
        }
        let want = recovery_code_hash(&self.jwt_secret, &normalized);
        for _ in 0..5 {
            let user = fetch_user_by_id(&self.db, user_id)
                .await
                .map_err(|e| format!("read user: {e}"))?
                .ok_or_else(|| "user not found".to_string())?;
            let mut matched: Option<usize> = None;
            for (index, stored) in user.recovery_code_hashes.iter().enumerate() {
                if constant_time_eq(stored.as_bytes(), want.as_bytes()) {
                    matched = Some(index);
                }
            }
            let Some(index) = matched else {
                return Ok(false);
            };
            let mut remaining = user.recovery_code_hashes.clone();
            remaining.remove(index);
            let encoded = recovery_hashes_json(&remaining);
            let now = Utc::now();
            let result = self
                .db
                .execute(
                    sql::get("auth.update_recovery_used"),
                    vec![
                        Arg::Text(encoded),
                        ts_arg(now),
                        Arg::Blob(uuid_blob(user_id)),
                        Arg::Int(user.recovery_codes_version),
                    ],
                )
                .await
                .map_err(|e| format!("consume recovery code: {e}"))?;
            if result.rows_affected() == 1 {
                return Ok(true);
            }
        }
        Err("recovery code contention".to_string())
    }

    /// Verify a TOTP code (with replay protection) or a recovery code.
    async fn consume_second_factor(
        &self,
        user_id: Uuid,
        secret: &str,
        code: &str,
    ) -> Result<Option<&'static str>, String> {
        if self.consume_totp_step(user_id, secret, code).await? {
            return Ok(Some("totp"));
        }
        if self.consume_recovery_code(user_id, code).await? {
            return Ok(Some("recovery_code"));
        }
        Ok(None)
    }
}

/// Resolve the JWT secret: environment wins; otherwise read/persist
/// `app_setting.auth.jwt_secret`.
pub async fn resolve_jwt_secret(
    db: &Db,
    env_secret: Option<&str>,
) -> Result<(String, bool), String> {
    if let Some(secret) = env_secret {
        if !secret.is_empty() {
            return Ok((secret.to_string(), false));
        }
    }
    let row = db
        .fetch_optional(
            sql::get("auth.get_setting"),
            vec![Arg::Text("auth.jwt_secret".to_string())],
        )
        .await
        .map_err(|e| format!("read JWT secret from database: {e}"))?;
    if let Some(row) = &row {
        let value = col_str(row, "value");
        if !value.is_empty() {
            return Ok((value, false));
        }
    }
    let secret = crate::crypto::generate_secret_hex();
    let now = Utc::now();
    match row {
        None => {
            db.execute(
                sql::get("auth.insert_setting"),
                vec![
                    Arg::Text("auth.jwt_secret".to_string()),
                    Arg::Text(secret.clone()),
                    ts_arg(now),
                ],
            )
            .await
            .map_err(|e| format!("persist JWT secret: {e}"))?;
        }
        Some(_) => {
            db.execute(
                sql::get("auth.update_setting"),
                vec![
                    Arg::Text(secret.clone()),
                    ts_arg(now),
                    Arg::Text("auth.jwt_secret".to_string()),
                ],
            )
            .await
            .map_err(|e| format!("persist JWT secret: {e}"))?;
        }
    }
    Ok((secret, true))
}

fn bind_query<'q>(
    mut query: SqlQuery<'q, Any, AnyArguments<'q>>,
    args: Vec<Arg>,
) -> SqlQuery<'q, Any, AnyArguments<'q>> {
    for arg in args {
        query = match arg {
            Arg::Null => query.bind(None::<String>),
            Arg::Int(value) => query.bind(value),
            Arg::Float(value) => query.bind(value),
            Arg::Text(value) => query.bind(value),
            Arg::Bool(value) => query.bind(value),
            Arg::Blob(value) => query.bind(value),
        };
    }
    query
}

async fn tx_exec(
    tx: &mut Transaction<'_, Any>,
    db: &Db,
    query: &str,
    args: Vec<Arg>,
) -> Result<sqlx::any::AnyQueryResult, sqlx::Error> {
    let sql = db.sql(query);
    bind_query(sqlx::query(&sql), args).execute(&mut **tx).await
}

async fn tx_fetch_optional(
    tx: &mut Transaction<'_, Any>,
    db: &Db,
    query: &str,
    args: Vec<Arg>,
) -> Result<Option<AnyRow>, sqlx::Error> {
    let sql = db.sql(query);
    bind_query(sqlx::query(&sql), args)
        .fetch_optional(&mut **tx)
        .await
}

fn parse_recovery_hashes(raw: &str) -> Vec<String> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn recovery_hashes_json(hashes: &[String]) -> String {
    serde_json::to_string(hashes).unwrap_or_else(|_| "[]".to_string())
}

fn user_from_row(row: &AnyRow) -> UserRecord {
    UserRecord {
        id: col_uuid(row, "id"),
        username: col_str(row, "username"),
        password_hash: col_str(row, "password_hash"),
        role: col_str(row, "role"),
        status: col_str(row, "status"),
        token_version: col_i64(row, "token_version"),
        totp_secret_ciphertext: col_str(row, "totp_secret_ciphertext"),
        totp_enabled: col_bool(row, "totp_enabled"),
        totp_confirmed_at: col_time(row, "totp_confirmed_at"),
        recovery_code_hashes: parse_recovery_hashes(&col_str(row, "recovery_code_hashes")),
        recovery_codes_version: col_i64(row, "recovery_codes_version"),
        created_at: db_time_or_epoch(row, "created_at"),
        updated_at: db_time_or_epoch(row, "updated_at"),
    }
}

fn db_time_or_epoch(row: &AnyRow, column: &str) -> DateTime<Utc> {
    col_time(row, column)
        .unwrap_or_else(|| DateTime::<Utc>::from_timestamp(0, 0).unwrap_or_else(Utc::now))
}

async fn fetch_user_by_id(db: &Db, id: Uuid) -> Result<Option<UserRecord>, sqlx::Error> {
    let sql = sql::render(
        "auth.user_by_id",
        &[("columns", sql::get("auth.user_columns"))],
    );
    let row = db
        .fetch_optional(&sql, vec![Arg::Blob(uuid_blob(id))])
        .await?;
    Ok(row.as_ref().map(user_from_row))
}

async fn fetch_active_user_by_username(
    db: &Db,
    username: &str,
) -> Result<Option<UserRecord>, sqlx::Error> {
    let sql = sql::render(
        "auth.user_by_username_status",
        &[("columns", sql::get("auth.user_columns"))],
    );
    let row = db
        .fetch_optional(
            &sql,
            vec![
                Arg::Text(username.to_string()),
                Arg::Text(STATUS_ACTIVE.to_string()),
            ],
        )
        .await?;
    Ok(row.as_ref().map(user_from_row))
}

async fn tx_fetch_user_by_id(
    tx: &mut Transaction<'_, Any>,
    db: &Db,
    id: Uuid,
) -> Result<Option<UserRecord>, sqlx::Error> {
    let sql = sql::render(
        "auth.user_by_id",
        &[("columns", sql::get("auth.user_columns"))],
    );
    let row = tx_fetch_optional(tx, db, &sql, vec![Arg::Blob(uuid_blob(id))]).await?;
    Ok(row.as_ref().map(user_from_row))
}

fn rfc3339(dt: DateTime<Utc>) -> String {
    dt.with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;
type MaybePrincipal = Option<Extension<Principal>>;

const ADMIN_ONLY_APIS: &[&str] = &[
    "/api/sync/config",
    "/api/sync/status",
    "/api/sync/resync",
    "/api/dev/upstream-down",
];

fn request_host(headers: &HeaderMap, uri: &Uri) -> String {
    if let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        if !host.trim().is_empty() {
            return host.trim().to_string();
        }
    }
    uri.authority()
        .map(|a| a.as_str().to_string())
        .unwrap_or_default()
}

fn uri_is_https(uri: &Uri) -> bool {
    uri.scheme_str()
        .map(|scheme| scheme.eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}

fn hostname(hostport: &str) -> String {
    let raw = hostport.trim();
    if let Some(rest) = raw.strip_prefix('[') {
        if let Some((host, _)) = rest.split_once(']') {
            return host.to_ascii_lowercase();
        }
    }
    if let Some((host, _port)) = raw.rsplit_once(':') {
        if !host.contains(':') {
            return host.to_ascii_lowercase();
        }
    }
    raw.trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase()
}

fn host_matches_rpid(host: &str, rpid: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let rpid = rpid.to_ascii_lowercase();
    if host == rpid {
        return true;
    }
    host.len() > rpid.len()
        && host.ends_with(&rpid)
        && host.as_bytes()[host.len() - rpid.len() - 1] == b'.'
}

fn request_origin(headers: &HeaderMap, uri: &Uri) -> Result<(String, String, String), String> {
    let mut scheme = if uri_is_https(uri) { "https" } else { "http" };
    if let Some(forwarded) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
    {
        let first = forwarded.split(',').next().unwrap_or("").trim();
        if first.eq_ignore_ascii_case("https") {
            scheme = "https";
        }
    }
    let raw_host = request_host(headers, uri);
    let req_host = hostname(&raw_host);
    let mut raw = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();
    if raw.is_empty() {
        raw = format!("{scheme}://{raw_host}");
    }
    let parsed = Url::parse(&raw).map_err(|_| "invalid request origin".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("invalid request origin".to_string());
    }
    let host_str = parsed.host_str().unwrap_or("");
    if host_str.is_empty() {
        return Err("invalid request origin".to_string());
    }
    let origin_host = host_str
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    let host_authority = if host_str.contains(':') && !host_str.starts_with('[') {
        format!("[{host_str}]")
    } else {
        host_str.to_string()
    };
    let authority = match parsed.port() {
        Some(port) => format!("{host_authority}:{port}"),
        None => host_authority,
    };
    let scheme = parsed.scheme();
    let origin = format!("{scheme}://{authority}");
    Ok((origin, req_host, origin_host))
}

fn new_webauthn(
    state: &SharedState,
    headers: &HeaderMap,
    uri: &Uri,
) -> Result<(Webauthn, String), String> {
    let (origin, req_host, origin_host) = request_origin(headers, uri)?;
    let cfg = &state.auth.cfg.webauthn;
    if !cfg.rp_origins.is_empty() {
        let allowed = cfg
            .rp_origins
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(&origin));
        if !allowed {
            return Err(format!("passkey origin {origin:?} is not allowed"));
        }
    } else if !origin_host.eq_ignore_ascii_case(&req_host) {
        return Err("passkey request origin does not match the server host".to_string());
    }
    let rpid = if cfg.rp_id.is_empty() {
        origin_host.clone()
    } else {
        cfg.rp_id.clone()
    };
    if rpid.is_empty() || !host_matches_rpid(&origin_host, &rpid) {
        return Err("passkey relying party id does not match the request origin".to_string());
    }
    let origin_url = Url::parse(&origin).map_err(|_| "invalid request origin".to_string())?;
    let webauthn = WebauthnBuilder::new(&rpid, &origin_url)
        .map_err(|e| format!("passkey configuration is invalid: {e}"))?
        .rp_name(&cfg.rp_display_name)
        .build()
        .map_err(|e| format!("passkey configuration is invalid: {e}"))?;
    Ok((webauthn, origin))
}

fn token_from_headers(headers: &HeaderMap) -> Option<String> {
    let header = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    if !header.is_empty() {
        let (scheme, value) = header.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("bearer") {
            return None;
        }
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        return Some(value.to_string());
    }
    let cookie = request_cookie(headers, COOKIE_NAME)?;
    let cookie = cookie.trim();
    if cookie.is_empty() {
        return None;
    }
    Some(cookie.to_string())
}

async fn authenticate_request(state: &SharedState, headers: &HeaderMap) -> Option<Principal> {
    let raw = token_from_headers(headers)?;
    state.auth.authenticate_token(&raw).await
}

fn user_json(id: Uuid, username: &str, role: &str) -> UserJson {
    UserJson {
        id: id.to_string(),
        user_id: id.to_string(),
        username: username.to_string(),
        role: role.to_string(),
    }
}

fn session_response(state: &SharedState, tokens: &IssuedSession) -> SessionResponse {
    SessionResponse {
        access_token: tokens.access_token.clone(),
        refresh_token: tokens.refresh_token.clone(),
        token_type: "Bearer".to_string(),
        expires_in: state.auth.expires_in_seconds(),
        refresh_expires_in: state.auth.refresh_expires_in_seconds(),
        user: user_json(tokens.user.id, &tokens.user.username, &tokens.user.role),
    }
}

fn attach_session_cookies(
    resp: &mut Response,
    state: &SharedState,
    headers: &HeaderMap,
    tokens: &IssuedSession,
) {
    let secure = state.cookie_secure(headers, false);
    let access = make_cookie(
        COOKIE_NAME,
        &tokens.access_token,
        "/",
        state.auth.expires_in_seconds(),
        secure,
        Some(tokens.access_expires.timestamp()),
    );
    let refresh = make_cookie(
        REFRESH_COOKIE_NAME,
        &tokens.refresh_token,
        REFRESH_COOKIE_PATH,
        state.auth.refresh_expires_in_seconds(),
        secure,
        Some(tokens.refresh_expires.timestamp()),
    );
    append_set_cookie(resp, access);
    append_set_cookie(resp, refresh);
}

fn clear_access_cookie_value(state: &SharedState, headers: &HeaderMap) -> String {
    make_cookie(
        COOKIE_NAME,
        "",
        "/",
        -1,
        state.cookie_secure(headers, false),
        None,
    )
}

fn attach_clear_session_cookies(resp: &mut Response, state: &SharedState, headers: &HeaderMap) {
    let secure = state.cookie_secure(headers, false);
    append_set_cookie(resp, make_cookie(COOKIE_NAME, "", "/", -1, secure, None));
    append_set_cookie(
        resp,
        make_cookie(
            REFRESH_COOKIE_NAME,
            "",
            REFRESH_COOKIE_PATH,
            -1,
            secure,
            None,
        ),
    );
}

fn attach_passkey_cookie(
    resp: &mut Response,
    state: &SharedState,
    headers: &HeaderMap,
    key: &str,
    expires_at: DateTime<Utc>,
) {
    let cookie = make_cookie(
        PASSKEY_COOKIE_NAME,
        key,
        "/",
        PASSKEY_CEREMONY_TTL_SECS,
        state.cookie_secure(headers, false),
        Some(expires_at.timestamp()),
    );
    append_set_cookie(resp, cookie);
}

fn clear_passkey_cookie_value(state: &SharedState, headers: &HeaderMap) -> String {
    make_cookie(
        PASSKEY_COOKIE_NAME,
        "",
        "/",
        -1,
        state.cookie_secure(headers, false),
        None,
    )
}

fn error_with_retry(status: StatusCode, message: &str, retry_after: &'static str) -> Response {
    let mut resp = error_json(status, message);
    resp.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static(retry_after));
    resp
}

fn client_ip(
    state: &SharedState,
    peer: Option<&Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
) -> IpAddr {
    let addr = peer
        .map(|ext| (ext.0).0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let forwarded = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok());
    state.cfg.client_ip(addr, forwarded)
}

fn origin_authority(origin: &str) -> Option<String> {
    let (scheme, rest) = origin.split_once("://")?;
    if scheme.is_empty() {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    if host.is_empty() {
        return None;
    }
    Some(host.to_string())
}

fn same_origin(origin: &str, host: &str) -> bool {
    origin_authority(origin)
        .map(|authority| authority.eq_ignore_ascii_case(host))
        .unwrap_or(false)
}

fn origin_allowed(state: &SharedState, origin: &str, host: &str) -> bool {
    state
        .cfg
        .cors_origins
        .iter()
        .any(|allowed| allowed == origin)
        || same_origin(origin, host)
}

fn audit_event(action: &str, actor: Uuid, extra: &[(&str, String)]) {
    let mut fields = serde_json::Map::new();
    logging::insert_field(&mut fields, "action", action);
    logging::insert_field(&mut fields, "result", "ok");
    logging::insert_field(&mut fields, "actor_user_id", &actor.to_string());
    for (key, value) in extra {
        logging::insert_field(&mut fields, key, value);
    }
    logging::emit(logging::Level::Info, "security audit", fields);
}

/// Default-deny for `/api/*`: verify a Bearer token (if the Authorization
/// header is present, without cookie fallback) or the HttpOnly auth cookie.
pub async fn auth_middleware(
    State(state): State<SharedState>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    if !path.starts_with("/api/") || is_public_api(&path) {
        return next.run(req).await;
    }
    let headers = req.headers();
    let clear_cookie = clear_access_cookie_value(&state, headers);
    let raw = token_from_headers(headers);
    let principal = match raw {
        Some(raw) => state.auth.authenticate_token(&raw).await,
        None => None,
    };
    let Some(principal) = principal else {
        let mut resp = error_json(StatusCode::UNAUTHORIZED, "unauthorized");
        append_set_cookie(&mut resp, clear_cookie);
        return resp;
    };
    req.extensions_mut().insert(principal);
    next.run(req).await
}

/// Reject state-changing cross-origin / cross-site browser requests.
pub async fn csrf_middleware(
    State(state): State<SharedState>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method();
    if method == Method::GET || method == Method::HEAD || method == Method::OPTIONS {
        return next.run(req).await;
    }
    let headers = req.headers();
    let host = request_host(headers, req.uri());
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !origin.is_empty() {
        if !origin_allowed(&state, origin, &host) {
            return error_json(StatusCode::FORBIDDEN, "cross-origin request rejected");
        }
    } else {
        let site = headers
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !site.is_empty() && site != "same-origin" && site != "none" {
            return error_json(StatusCode::FORBIDDEN, "cross-site request rejected");
        }
    }
    next.run(req).await
}

/// Restrict instance-wide controls to administrators.
pub async fn admin_only_middleware(
    State(_state): State<SharedState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let restricted = ADMIN_ONLY_APIS.contains(&path) || path.starts_with("/api/admin/");
    if !restricted {
        return next.run(req).await;
    }
    let allowed = req
        .extensions()
        .get::<Principal>()
        .map(|principal| principal.role == ROLE_ADMIN)
        .unwrap_or(false);
    if !allowed {
        return error_json(StatusCode::FORBIDDEN, "administrator required");
    }
    next.run(req).await
}

/// Baseline security headers carried over from the removed proxy layer.
pub async fn security_headers_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("SAMEORIGIN"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    resp
}

fn apply_cors_headers(resp: &mut Response, allowed_origin: Option<&str>) {
    let headers = resp.headers_mut();
    if let Some(origin) = allowed_origin {
        if let Ok(value) = HeaderValue::from_str(origin) {
            headers.insert(
                HeaderName::from_static("access-control-allow-origin"),
                value,
            );
            headers.insert(
                HeaderName::from_static("access-control-allow-credentials"),
                HeaderValue::from_static("true"),
            );
            headers.insert(
                HeaderName::from_static("vary"),
                HeaderValue::from_static("Origin"),
            );
        }
    }
    headers.insert(
        HeaderName::from_static("access-control-allow-methods"),
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(
        HeaderName::from_static("access-control-allow-headers"),
        HeaderValue::from_static("Origin, Content-Type, Accept, Authorization"),
    );
}

pub async fn cors_middleware(
    State(state): State<SharedState>,
    req: Request,
    next: Next,
) -> Response {
    let host = request_host(req.headers(), req.uri());
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());
    let allowed_origin = origin.filter(|value| origin_allowed(&state, value, &host));
    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors_headers(&mut resp, allowed_origin.as_deref());
        return resp;
    }
    let mut resp = next.run(req).await;
    apply_cors_headers(&mut resp, allowed_origin.as_deref());
    resp
}

async fn no_store_middleware(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn match_totp_step(secret: &str, code: &str) -> Option<i64> {
    let code = code.trim();
    if code.len() != TOTP_DIGITS || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let totp = totp_for_verification(secret).ok()?;
    let current = Utc::now().timestamp() / TOTP_PERIOD_SECS;
    for delta in -TOTP_SKEW_STEPS..=TOTP_SKEW_STEPS {
        let step = current + delta;
        if step < 0 {
            continue;
        }
        let want = totp.generate((step as u64) * TOTP_PERIOD_SECS as u64);
        if constant_time_eq(want.as_bytes(), code.as_bytes()) {
            return Some(step);
        }
    }
    None
}

fn totp_for_verification(secret_base32: &str) -> Result<TOTP, String> {
    let raw = TotpSecret::Encoded(secret_base32.to_string())
        .to_bytes()
        .map_err(|e| format!("decode totp secret: {e}"))?;
    TOTP::new(
        TotpAlgorithm::SHA1,
        TOTP_DIGITS,
        TOTP_SKEW_STEPS as u8,
        TOTP_PERIOD_SECS as u64,
        raw,
        None,
        String::new(),
    )
    .map_err(|e| format!("configure totp: {e}"))
}

fn seal_totp_secret(key: &[u8; 32], secret: &str) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| format!("aes init: {e}"))?;
    let nonce_bytes = random_bytes(12);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, secret.as_bytes())
        .map_err(|e| format!("aes encrypt: {e}"))?;
    let mut sealed = Vec::with_capacity(12 + ciphertext.len());
    sealed.extend_from_slice(&nonce_bytes);
    sealed.extend_from_slice(&ciphertext);
    Ok(URL_SAFE_NO_PAD.encode(sealed))
}

fn open_totp_secret(key: &[u8; 32], encoded: &str) -> Result<String, String> {
    let raw = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|e| format!("base64 decode: {e}"))?;
    if raw.len() < 12 {
        return Err("totp secret ciphertext is truncated".to_string());
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| format!("aes init: {e}"))?;
    let nonce = Nonce::from_slice(&raw[..12]);
    let plain = cipher
        .decrypt(nonce, &raw[12..])
        .map_err(|e| format!("aes decrypt: {e}"))?;
    String::from_utf8(plain).map_err(|e| format!("totp secret is not UTF-8: {e}"))
}

fn truncate_runes(value: &str, limit: usize) -> String {
    if limit == 0 || value.chars().count() <= limit {
        return value.to_string();
    }
    value.chars().take(limit).collect()
}

fn parse_transports(raw: &str) -> Vec<String> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn passkey_from_row(row: &AnyRow) -> PasskeyRow {
    PasskeyRow {
        id: col_uuid(row, "id"),
        user_id: col_uuid(row, "user_id"),
        name: col_str(row, "name"),
        transports: parse_transports(&col_str(row, "transports")),
        clone_warning: col_bool(row, "clone_warning"),
        backup_eligible: col_bool(row, "backup_eligible"),
        backup_state: col_bool(row, "backup_state"),
        user_verified: col_bool(row, "user_verified"),
        sign_count: col_i64(row, "sign_count"),
        credential_json: col_blob(row, "credential_json"),
        created_at: db_time_or_epoch(row, "created_at"),
        last_used_at: col_time(row, "last_used_at"),
    }
}

fn passkey_json(row: &PasskeyRow) -> PasskeyJson {
    PasskeyJson {
        id: row.id.to_string(),
        name: row.name.clone(),
        created_at: rfc3339(row.created_at),
        last_used_at: row.last_used_at.map(rfc3339),
        transports: row.transports.clone(),
        backup_eligible: row.backup_eligible,
        backup_state: row.backup_state,
        user_verified: row.user_verified,
        clone_warning: row.clone_warning,
    }
}

async fn fetch_passkeys_for_user(db: &Db, user_id: Uuid) -> Result<Vec<PasskeyRow>, sqlx::Error> {
    let sql = sql::render(
        "auth.passkeys_by_user",
        &[("columns", sql::get("auth.passkey_columns"))],
    );
    let rows = db
        .fetch_all(&sql, vec![Arg::Blob(uuid_blob(user_id))])
        .await?;
    Ok(rows.iter().map(passkey_from_row).collect())
}

fn parse_passkeys(rows: &[PasskeyRow]) -> Vec<Passkey> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        match serde_json::from_slice::<Passkey>(&row.credential_json) {
            Ok(passkey) => out.push(passkey),
            Err(err) => {
                log_event!(
                    Warn,
                    "skip unreadable passkey record",
                    "passkey_id" => row.id,
                    "error" => err.to_string()
                );
            }
        }
    }
    out
}

fn credential_aaguid(metadata: &AttestationMetadata) -> Vec<u8> {
    match metadata {
        AttestationMetadata::Packed { aaguid } | AttestationMetadata::Tpm { aaguid, .. } => {
            aaguid.as_bytes().to_vec()
        }
        _ => vec![0u8; 16],
    }
}

#[derive(Debug, Default, Deserialize)]
struct LoginBody {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

#[derive(Debug, Default, Deserialize)]
struct RefreshBody {
    #[serde(default)]
    refresh_token: String,
}

pub async fn handle_login(
    State(state): State<SharedState>,
    peer: Peer,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ip = client_ip(&state, peer.as_ref(), &headers);
    if !state.auth.allow_login(ip) {
        return error_with_retry(
            StatusCode::TOO_MANY_REQUESTS,
            "too many login attempts",
            "60",
        );
    }
    let body: LoginBody = match parse_json_body(&body, MAX_LOGIN_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let username = body.username.trim().to_string();
    let log_result = |result: &str| {
        log_event!(
            Info,
            "user login",
            "username" => &username,
            "result" => result
        );
    };
    if username.is_empty() || body.password.is_empty() {
        log_result("failure");
        return error_json(StatusCode::UNAUTHORIZED, "invalid username or password");
    }
    let user = match fetch_active_user_by_username(&state.db, &username).await {
        Ok(user) => user,
        Err(_) => {
            log_result("failure");
            return error_json(StatusCode::INTERNAL_SERVER_ERROR, "login failed");
        }
    };
    let Some(user) = user else {
        let _ = hash_password(&body.password);
        log_result("failure");
        return error_json(StatusCode::UNAUTHORIZED, "invalid username or password");
    };
    if !verify_password(&user.password_hash, &body.password) {
        log_result("failure");
        return error_json(StatusCode::UNAUTHORIZED, "invalid username or password");
    }
    if user.totp_enabled {
        let mfa_token = match state.auth.mfa_tokens.issue(
            user.id,
            &user.username,
            &user.role,
            user.token_version,
        ) {
            Ok((token, _)) => token,
            Err(_) => {
                log_result("failure");
                return error_json(StatusCode::INTERNAL_SERVER_ERROR, "login failed");
            }
        };
        log_result("mfa_required");
        return json_ok(&json!({
            "mfa_required": true,
            "mfa_token": mfa_token,
            "expires_in": MFA_TOKEN_TTL_SECS,
            "method": "totp",
        }));
    }
    let tokens = match state
        .auth
        .issue_session(user.id, &user.username, &user.role, user.token_version)
        .await
    {
        Ok(tokens) => tokens,
        Err(_) => {
            log_result("failure");
            return error_json(StatusCode::INTERNAL_SERVER_ERROR, "login failed");
        }
    };
    let mut resp = json_ok(&session_response(&state, &tokens));
    attach_session_cookies(&mut resp, &state, &headers, &tokens);
    log_result("success");
    resp
}

pub async fn handle_register(
    State(state): State<SharedState>,
    peer: Peer,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ip = client_ip(&state, peer.as_ref(), &headers);
    if !state.auth.allow_login(ip) {
        return error_with_retry(StatusCode::TOO_MANY_REQUESTS, "too many requests", "60");
    }
    let body: LoginBody = match parse_json_body(&body, MAX_LOGIN_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let username = body.username.trim().to_string();
    if username.is_empty() || body.password.len() < 8 {
        return error_json(
            StatusCode::BAD_REQUEST,
            "username and a password of at least 8 characters are required",
        );
    }
    let hash = match hash_password(&body.password) {
        Ok(hash) => hash,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "password hashing failed"),
    };
    let _guard = state.auth.setup_mu.lock().await;
    let initialized = match state.auth.is_initialized().await {
        Ok(value) => value,
        Err(_) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to read auth status",
            )
        }
    };
    if initialized {
        return error_json(StatusCode::CONFLICT, "already initialized");
    }
    let id = Uuid::now_v7();
    let now = Utc::now();
    if let Err(err) = state
        .db
        .execute(
            sql::get("auth.insert_user"),
            vec![
                Arg::Blob(uuid_blob(id)),
                Arg::Text(username.clone()),
                Arg::Text(hash),
                Arg::Text(ROLE_ADMIN.to_string()),
                Arg::Text(STATUS_ACTIVE.to_string()),
                ts_arg(now),
                ts_arg(now),
            ],
        )
        .await
    {
        if Db::is_unique_violation(&err) {
            return error_json(StatusCode::CONFLICT, "username already exists");
        }
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "create administrator failed",
        );
    }
    let tokens = match state.auth.issue_session(id, &username, ROLE_ADMIN, 0).await {
        Ok(tokens) => tokens,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "registration failed"),
    };
    let mut resp = json_ok(&session_response(&state, &tokens));
    attach_session_cookies(&mut resp, &state, &headers, &tokens);
    log_event!(Info, "administrator registered", "username" => &username);
    resp
}

pub async fn handle_status(State(state): State<SharedState>, headers: HeaderMap) -> Response {
    let initialized = match state.auth.is_initialized().await {
        Ok(value) => value,
        Err(_) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to read auth status",
            )
        }
    };
    let mut user: Option<UserJson> = None;
    let mut rotated: Option<IssuedSession> = None;
    let mut clear_cookies = false;
    if let Some(principal) = authenticate_request(&state, &headers).await {
        user = Some(user_json(
            principal.id,
            &principal.username,
            &principal.role,
        ));
    } else {
        let refresh = request_cookie(&headers, REFRESH_COOKIE_NAME).unwrap_or_default();
        let refresh = refresh.trim();
        if !refresh.is_empty() {
            match state.auth.rotate_refresh_token(refresh).await {
                Ok(tokens) => {
                    user = Some(user_json(
                        tokens.user.id,
                        &tokens.user.username,
                        &tokens.user.role,
                    ));
                    rotated = Some(tokens);
                }
                Err(RotateError::InvalidRefreshToken) => {
                    clear_cookies = true;
                }
                Err(RotateError::Internal) => {}
            }
        }
    }
    let mut resp = json_ok(&json!({
        "initialized": initialized,
        "user": user,
    }));
    if let Some(tokens) = &rotated {
        attach_session_cookies(&mut resp, &state, &headers, tokens);
    }
    if clear_cookies {
        attach_clear_session_cookies(&mut resp, &state, &headers);
    }
    resp
}

pub async fn handle_logout(
    State(state): State<SharedState>,
    headers: HeaderMap,
    principal: MaybePrincipal,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let mut tx = match state.db.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "logout failed"),
    };
    if tx_exec(
        &mut tx,
        &state.db,
        sql::get("auth.bump_token_version"),
        vec![ts_arg(Utc::now()), Arg::Blob(uuid_blob(principal.id))],
    )
    .await
    .is_err()
    {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "logout failed");
    }
    if tx_exec(
        &mut tx,
        &state.db,
        sql::get("auth.delete_refresh_user"),
        vec![Arg::Blob(uuid_blob(principal.id))],
    )
    .await
    .is_err()
    {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "logout failed");
    }
    if tx.commit().await.is_err() {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "logout failed");
    }
    let mut resp = json_ok(&json!({"success": true}));
    attach_clear_session_cookies(&mut resp, &state, &headers);
    resp
}

fn refresh_token_from_body(body: &Bytes) -> Option<String> {
    let parsed: RefreshBody = parse_json_body(body, MAX_LOGIN_BODY).ok()?;
    let token = parsed.refresh_token.trim().to_string();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

pub async fn handle_refresh(
    State(state): State<SharedState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let cookie_token = request_cookie(&headers, REFRESH_COOKIE_NAME)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let raw = cookie_token.or_else(|| refresh_token_from_body(&body));
    let Some(raw) = raw else {
        let mut resp = error_json(StatusCode::UNAUTHORIZED, "invalid or expired refresh token");
        attach_clear_session_cookies(&mut resp, &state, &headers);
        return resp;
    };
    match state.auth.rotate_refresh_token(&raw).await {
        Ok(tokens) => {
            let mut resp = json_ok(&session_response(&state, &tokens));
            attach_session_cookies(&mut resp, &state, &headers, &tokens);
            resp
        }
        Err(RotateError::InvalidRefreshToken) => {
            let mut resp = error_json(StatusCode::UNAUTHORIZED, "invalid or expired refresh token");
            attach_clear_session_cookies(&mut resp, &state, &headers);
            resp
        }
        Err(RotateError::Internal) => {
            error_json(StatusCode::INTERNAL_SERVER_ERROR, "refresh failed")
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct PasskeyNameBody {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct PasskeyNameQuery {
    #[serde(default)]
    name: Option<String>,
}

fn passkey_finish_error(status: StatusCode, message: &str, clear_cookie: &str) -> Response {
    let mut resp = error_json(status, message);
    append_set_cookie(&mut resp, clear_cookie.to_string());
    resp
}

pub async fn handle_passkey_list(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let rows = match fetch_passkeys_for_user(&state.db, principal.id).await {
        Ok(rows) => rows,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "list passkeys failed"),
    };
    let passkeys: Vec<PasskeyJson> = rows.iter().map(passkey_json).collect();
    json_ok(&json!({"passkeys": passkeys}))
}

pub async fn handle_passkey_rename(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    Path(id_raw): Path<String>,
    body: Bytes,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let id = match Uuid::parse_str(id_raw.trim()) {
        Ok(id) if !id.is_nil() => id,
        _ => return error_json(StatusCode::BAD_REQUEST, "invalid passkey id"),
    };
    let body: PasskeyNameBody = match parse_json_body(&body, MAX_RENAME_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let name = truncate_runes(body.name.trim(), 64);
    if name.is_empty() {
        return error_json(StatusCode::BAD_REQUEST, "name is required");
    }
    let updated = match state
        .db
        .execute(
            sql::get("auth.rename_passkey"),
            vec![
                Arg::Text(name),
                Arg::Blob(uuid_blob(id)),
                Arg::Blob(uuid_blob(principal.id)),
            ],
        )
        .await
    {
        Ok(result) => result,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "rename passkey failed"),
    };
    if updated.rows_affected() == 0 {
        return error_json(StatusCode::NOT_FOUND, "passkey not found");
    }
    let sql = sql::render(
        "auth.passkey_by_id_user",
        &[("columns", sql::get("auth.passkey_columns"))],
    );
    let row = match state
        .db
        .fetch_optional(
            &sql,
            vec![Arg::Blob(uuid_blob(id)), Arg::Blob(uuid_blob(principal.id))],
        )
        .await
    {
        Ok(Some(row)) => row,
        _ => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "read passkey failed"),
    };
    let passkey = passkey_json(&passkey_from_row(&row));
    json_ok(&json!({"passkey": passkey}))
}

pub async fn handle_passkey_delete(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    Path(id_raw): Path<String>,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let id = match Uuid::parse_str(id_raw.trim()) {
        Ok(id) if !id.is_nil() => id,
        _ => return error_json(StatusCode::BAD_REQUEST, "invalid passkey id"),
    };
    let deleted = match state
        .db
        .execute(
            sql::get("auth.delete_passkey"),
            vec![Arg::Blob(uuid_blob(id)), Arg::Blob(uuid_blob(principal.id))],
        )
        .await
    {
        Ok(result) => result,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "delete passkey failed"),
    };
    if deleted.rows_affected() == 0 {
        return error_json(StatusCode::NOT_FOUND, "passkey not found");
    }
    log_event!(
        Info,
        "passkey deleted",
        "actor_user_id" => principal.id,
        "passkey_id" => id
    );
    json_ok(&json!({"success": true}))
}

pub async fn handle_passkey_register_begin(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    peer: Peer,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let ip = client_ip(&state, peer.as_ref(), &headers);
    if !state.auth.allow_login(ip) {
        return error_with_retry(StatusCode::TOO_MANY_REQUESTS, "too many requests", "60");
    }
    let (webauthn, _origin) = match new_webauthn(&state, &headers, &uri) {
        Ok(value) => value,
        Err(message) => return error_json(StatusCode::BAD_REQUEST, &message),
    };
    if !matches!(fetch_user_by_id(&state.db, principal.id).await, Ok(Some(_))) {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "load passkeys failed");
    }
    let rows = match fetch_passkeys_for_user(&state.db, principal.id).await {
        Ok(rows) => rows,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "load passkeys failed"),
    };
    let passkeys = parse_passkeys(&rows);
    let excludes: Vec<CredentialID> = passkeys.iter().map(|pk| pk.cred_id().clone()).collect();
    let (mut creation, registration) = match webauthn.start_passkey_registration(
        principal.id,
        &principal.username,
        &principal.username,
        Some(excludes),
    ) {
        Ok(value) => value,
        Err(err) => {
            log_event!(
                Warn,
                "passkey registration begin failed",
                "user_id" => principal.id,
                "error" => err.to_string()
            );
            return error_json(
                StatusCode::BAD_REQUEST,
                "passkey registration is not available",
            );
        }
    };
    if let Some(selection) = creation.public_key.authenticator_selection.as_mut() {
        selection.require_resident_key = true;
        selection.resident_key = serde_json::from_str("\"required\"").ok();
    }
    let expires_at = Utc::now() + chrono::Duration::seconds(PASSKEY_CEREMONY_TTL_SECS);
    let ceremony = PasskeyCeremony {
        wa: webauthn,
        state: CeremonyState::Registration(Box::new(registration)),
        user_id: Some(principal.id),
        expires_at,
    };
    let key = match state.auth.store_passkey_ceremony(ceremony) {
        Ok(key) => key,
        Err(message) => return error_json(StatusCode::TOO_MANY_REQUESTS, &message),
    };
    let mut resp = json_ok(&creation);
    attach_passkey_cookie(&mut resp, &state, &headers, &key, expires_at);
    resp
}

pub async fn handle_passkey_register_finish(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    headers: HeaderMap,
    Query(query): Query<PasskeyNameQuery>,
    body: Bytes,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let clear_cookie = clear_passkey_cookie_value(&state, &headers);
    let cookie_key = request_cookie(&headers, PASSKEY_COOKIE_NAME).unwrap_or_default();
    let ceremony = state.auth.take_passkey_ceremony(cookie_key.trim());
    let Some(ceremony) = ceremony else {
        return passkey_finish_error(
            StatusCode::BAD_REQUEST,
            "passkey ceremony expired, please try again",
            &clear_cookie,
        );
    };
    if ceremony.user_id != Some(principal.id) {
        return passkey_finish_error(
            StatusCode::BAD_REQUEST,
            "passkey ceremony expired, please try again",
            &clear_cookie,
        );
    }
    let CeremonyState::Registration(registration) = ceremony.state else {
        return passkey_finish_error(
            StatusCode::BAD_REQUEST,
            "passkey ceremony expired, please try again",
            &clear_cookie,
        );
    };
    let webauthn = ceremony.wa;
    if !matches!(fetch_user_by_id(&state.db, principal.id).await, Ok(Some(_))) {
        return passkey_finish_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "load passkeys failed",
            &clear_cookie,
        );
    }
    let rows = match fetch_passkeys_for_user(&state.db, principal.id).await {
        Ok(rows) => rows,
        Err(_) => {
            return passkey_finish_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "load passkeys failed",
                &clear_cookie,
            )
        }
    };
    let existing = parse_passkeys(&rows);
    if existing.len() >= MAX_PASSKEYS_PER_USER {
        return passkey_finish_error(
            StatusCode::CONFLICT,
            &format!("at most {MAX_PASSKEYS_PER_USER} passkeys are allowed"),
            &clear_cookie,
        );
    }
    let credential: RegisterPublicKeyCredential = match parse_json_body(&body, MAX_PASSKEY_BODY) {
        Ok(value) => value,
        Err(_) => {
            log_event!(
                Warn,
                "passkey registration failed",
                "user_id" => principal.id,
                "error" => "invalid request body"
            );
            return passkey_finish_error(
                StatusCode::BAD_REQUEST,
                "passkey registration failed",
                &clear_cookie,
            );
        }
    };
    let passkey = match webauthn.finish_passkey_registration(&credential, &registration) {
        Ok(value) => value,
        Err(err) => {
            log_event!(
                Warn,
                "passkey registration failed",
                "user_id" => principal.id,
                "error" => err.to_string()
            );
            return passkey_finish_error(
                StatusCode::BAD_REQUEST,
                "passkey registration failed",
                &clear_cookie,
            );
        }
    };
    let name = {
        let trimmed = truncate_runes(query.name.as_deref().unwrap_or("").trim(), 64);
        if trimmed.is_empty() {
            PASSKEY_DEFAULT_NAME.to_string()
        } else {
            trimmed
        }
    };
    let encoded = match serde_json::to_vec(&passkey) {
        Ok(value) => value,
        Err(_) => {
            return passkey_finish_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store passkey failed",
                &clear_cookie,
            )
        }
    };
    let cred: WebauthnCredential = passkey.clone().into();
    let credential_id = cred.cred_id.to_vec();
    let public_key = serde_json::to_vec(&cred.cred).unwrap_or_default();
    let attestation_format = serde_json::to_value(&cred.attestation_format)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    let attestation_type = if attestation_format.is_empty() || attestation_format == "none" {
        "none".to_string()
    } else {
        "basic_full".to_string()
    };
    let transports: Vec<String> = cred
        .transports
        .as_ref()
        .map(|items| items.iter().map(|item| item.as_ref().to_string()).collect())
        .unwrap_or_default();
    let transports_json = serde_json::to_string(&transports).unwrap_or_else(|_| "[]".to_string());
    let aaguid = credential_aaguid(&cred.attestation.metadata);
    let sign_count = i64::from(cred.counter);
    let backup_eligible = cred.backup_eligible;
    let backup_state = cred.backup_state;
    let user_verified = cred.user_verified;
    let id = Uuid::now_v7();
    let now = Utc::now();
    let inserted = state
        .db
        .execute(
            sql::get("auth.insert_passkey"),
            vec![
                Arg::Blob(uuid_blob(id)),
                Arg::Blob(uuid_blob(principal.id)),
                Arg::Blob(credential_id),
                Arg::Blob(public_key),
                Arg::Text(attestation_type),
                Arg::Text(attestation_format),
                Arg::Text(transports_json),
                Arg::Blob(aaguid),
                Arg::Int(sign_count),
                Arg::Bool(false),
                Arg::Bool(backup_eligible),
                Arg::Bool(backup_state),
                Arg::Bool(true),
                Arg::Bool(user_verified),
                Arg::Text(name.clone()),
                Arg::Blob(encoded),
                ts_arg(now),
            ],
        )
        .await;
    if let Err(err) = inserted {
        if Db::is_unique_violation(&err) {
            return passkey_finish_error(
                StatusCode::CONFLICT,
                "this passkey is already registered",
                &clear_cookie,
            );
        }
        return passkey_finish_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "store passkey failed",
            &clear_cookie,
        );
    }
    log_event!(
        Info,
        "passkey registered",
        "actor_user_id" => principal.id,
        "passkey_id" => id
    );
    let view = PasskeyJson {
        id: id.to_string(),
        name,
        created_at: rfc3339(now),
        last_used_at: None,
        transports,
        backup_eligible,
        backup_state,
        user_verified,
        clone_warning: false,
    };
    let mut resp = json_created(&json!({"passkey": view}));
    append_set_cookie(&mut resp, clear_cookie);
    resp
}

pub async fn handle_passkey_login_begin(
    State(state): State<SharedState>,
    peer: Peer,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let ip = client_ip(&state, peer.as_ref(), &headers);
    if !state.auth.allow_login(ip) {
        return error_with_retry(
            StatusCode::TOO_MANY_REQUESTS,
            "too many login attempts",
            "60",
        );
    }
    let (webauthn, _origin) = match new_webauthn(&state, &headers, &uri) {
        Ok(value) => value,
        Err(message) => return error_json(StatusCode::BAD_REQUEST, &message),
    };
    let (mut challenge, login_state) = match webauthn.start_discoverable_authentication() {
        Ok(value) => value,
        Err(err) => {
            log_event!(
                Warn,
                "passkey login begin failed",
                "error" => err.to_string()
            );
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "passkey login is not available",
            );
        }
    };
    challenge.mediation = None;
    let expires_at = Utc::now() + chrono::Duration::seconds(PASSKEY_CEREMONY_TTL_SECS);
    let ceremony = PasskeyCeremony {
        wa: webauthn,
        state: CeremonyState::Login(Box::new(login_state)),
        user_id: None,
        expires_at,
    };
    let key = match state.auth.store_passkey_ceremony(ceremony) {
        Ok(key) => key,
        Err(message) => return error_json(StatusCode::TOO_MANY_REQUESTS, &message),
    };
    let mut resp = json_ok(&challenge);
    attach_passkey_cookie(&mut resp, &state, &headers, &key, expires_at);
    resp
}

pub async fn handle_passkey_login_finish(
    State(state): State<SharedState>,
    peer: Peer,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ip = client_ip(&state, peer.as_ref(), &headers);
    if !state.auth.allow_login(ip) {
        return error_with_retry(
            StatusCode::TOO_MANY_REQUESTS,
            "too many login attempts",
            "60",
        );
    }
    let clear_cookie = clear_passkey_cookie_value(&state, &headers);
    let cookie_key = request_cookie(&headers, PASSKEY_COOKIE_NAME).unwrap_or_default();
    let ceremony = state.auth.take_passkey_ceremony(cookie_key.trim());
    let Some(ceremony) = ceremony else {
        log_event!(Info, "passkey login failed", "error" => "ceremony missing");
        return passkey_finish_error(
            StatusCode::UNAUTHORIZED,
            "passkey login failed",
            &clear_cookie,
        );
    };
    let CeremonyState::Login(login_state) = ceremony.state else {
        log_event!(Info, "passkey login failed", "error" => "ceremony mismatch");
        return passkey_finish_error(
            StatusCode::UNAUTHORIZED,
            "passkey login failed",
            &clear_cookie,
        );
    };
    let webauthn = ceremony.wa;
    let credential: PublicKeyCredential = match parse_json_body(&body, MAX_PASSKEY_BODY) {
        Ok(value) => value,
        Err(_) => {
            log_event!(Info, "passkey login failed", "error" => "invalid request body");
            return passkey_finish_error(
                StatusCode::UNAUTHORIZED,
                "passkey login failed",
                &clear_cookie,
            );
        }
    };
    let credential_id = credential.get_credential_id().to_vec();
    let sql = sql::render(
        "auth.passkey_by_credential",
        &[("columns", sql::get("auth.passkey_columns"))],
    );
    let row = match state
        .db
        .fetch_optional(&sql, vec![Arg::Blob(credential_id)])
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            log_event!(Info, "passkey login failed", "error" => "credential not found");
            return passkey_finish_error(
                StatusCode::UNAUTHORIZED,
                "passkey login failed",
                &clear_cookie,
            );
        }
        Err(err) => {
            log_event!(Info, "passkey login failed", "error" => err.to_string());
            return passkey_finish_error(
                StatusCode::UNAUTHORIZED,
                "passkey login failed",
                &clear_cookie,
            );
        }
    };
    let matched = passkey_from_row(&row);
    let account = match fetch_user_by_id(&state.db, matched.user_id).await {
        Ok(Some(user)) if user.status == STATUS_ACTIVE => user,
        Ok(_) => {
            return passkey_finish_error(
                StatusCode::UNAUTHORIZED,
                "passkey login failed",
                &clear_cookie,
            )
        }
        Err(_) => {
            return passkey_finish_error(
                StatusCode::UNAUTHORIZED,
                "passkey login failed",
                &clear_cookie,
            )
        }
    };
    if let Some(handle) = credential.get_user_unique_id() {
        if !handle.is_empty() && handle != account.id.as_bytes().as_slice() {
            return passkey_finish_error(
                StatusCode::UNAUTHORIZED,
                "passkey login failed",
                &clear_cookie,
            );
        }
    }
    let rows = match fetch_passkeys_for_user(&state.db, account.id).await {
        Ok(rows) => rows,
        Err(_) => {
            return passkey_finish_error(
                StatusCode::UNAUTHORIZED,
                "passkey login failed",
                &clear_cookie,
            )
        }
    };
    let passkeys = parse_passkeys(&rows);
    let keys: Vec<DiscoverableKey> = passkeys.iter().map(DiscoverableKey::from).collect();
    let auth_result =
        match webauthn.finish_discoverable_authentication(&credential, *login_state, &keys) {
            Ok(result) => result,
            Err(err) => {
                log_event!(Info, "passkey login failed", "error" => err.to_string());
                return passkey_finish_error(
                    StatusCode::UNAUTHORIZED,
                    "passkey login failed",
                    &clear_cookie,
                );
            }
        };
    let mut updated_json = matched.credential_json.clone();
    if let Ok(mut passkey) = serde_json::from_slice::<Passkey>(&matched.credential_json) {
        let _ = passkey.update_credential(&auth_result);
        if let Ok(bytes) = serde_json::to_vec(&passkey) {
            updated_json = bytes;
        }
    }
    let old_count = matched.sign_count.max(0) as u64;
    let new_count = u64::from(auth_result.counter());
    let counter_regressed = new_count <= old_count && (new_count != 0 || old_count != 0);
    let clone_warning = matched.clone_warning || counter_regressed;
    let new_sign_count = if counter_regressed {
        old_count as i64
    } else {
        new_count as i64
    };
    let backup_state = auth_result.backup_state();
    let user_verified = auth_result.user_verified();
    if clone_warning {
        log_event!(
            Warn,
            "passkey signature counter did not advance",
            "passkey_id" => matched.id,
            "user_id" => account.id
        );
    }
    let now = Utc::now();
    if let Err(err) = state
        .db
        .execute(
            sql::get("auth.update_passkey_login"),
            vec![
                Arg::Blob(updated_json),
                Arg::Int(new_sign_count),
                Arg::Bool(clone_warning),
                Arg::Bool(backup_state),
                Arg::Bool(true),
                Arg::Bool(user_verified),
                ts_arg(now),
                Arg::Blob(uuid_blob(matched.id)),
            ],
        )
        .await
    {
        log_event!(
            Warn,
            "update passkey after login failed",
            "passkey_id" => matched.id,
            "error" => err.to_string()
        );
    }
    let tokens = match state
        .auth
        .issue_session(
            account.id,
            &account.username,
            &account.role,
            account.token_version,
        )
        .await
    {
        Ok(tokens) => tokens,
        Err(_) => {
            return passkey_finish_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "login failed",
                &clear_cookie,
            )
        }
    };
    let mut resp = json_ok(&session_response(&state, &tokens));
    append_set_cookie(&mut resp, clear_cookie);
    attach_session_cookies(&mut resp, &state, &headers, &tokens);
    log_event!(
        Info,
        "user login",
        "username" => &account.username,
        "result" => "success",
        "method" => "passkey"
    );
    resp
}

#[derive(Debug, Default, Deserialize)]
struct TotpCodeBody {
    #[serde(default)]
    code: String,
}

#[derive(Debug, Default, Deserialize)]
struct TotpPasswordCodeBody {
    #[serde(default)]
    password: String,
    #[serde(default)]
    code: String,
}

#[derive(Debug, Default, Deserialize)]
struct TotpVerifyBody {
    #[serde(default)]
    mfa_token: String,
    #[serde(default)]
    code: String,
}

#[derive(Debug, Serialize)]
struct TotpStatusJson {
    enabled: bool,
    confirmed_at: Option<String>,
    recovery_codes_remaining: usize,
}

pub async fn handle_totp_status(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let user = match fetch_user_by_id(&state.db, principal.id).await {
        Ok(Some(user)) => user,
        _ => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "read totp status failed"),
    };
    let status = TotpStatusJson {
        enabled: user.totp_enabled,
        confirmed_at: user.totp_confirmed_at.map(rfc3339),
        recovery_codes_remaining: user.recovery_code_hashes.len(),
    };
    json_ok(&status)
}

pub async fn handle_totp_setup(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let user = match fetch_user_by_id(&state.db, principal.id).await {
        Ok(Some(user)) => user,
        _ => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "read user failed"),
    };
    if user.totp_enabled {
        return error_json(
            StatusCode::CONFLICT,
            "two-factor authentication is already enabled",
        );
    }
    let issuer = state.auth.cfg.totp_issuer.clone();
    let raw_secret = random_bytes(20);
    let totp = match TOTP::new(
        TotpAlgorithm::SHA1,
        TOTP_DIGITS,
        TOTP_SKEW_STEPS as u8,
        TOTP_PERIOD_SECS as u64,
        raw_secret,
        Some(issuer.clone()),
        user.username.clone(),
    ) {
        Ok(totp) => totp,
        Err(_) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "generate totp secret failed",
            )
        }
    };
    let secret = totp.get_secret_base32();
    let sealed = match seal_totp_secret(&state.auth.totp_key, &secret) {
        Ok(value) => value,
        Err(_) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store totp secret failed",
            )
        }
    };
    let now = Utc::now();
    if state
        .db
        .execute(
            sql::get("auth.reset_totp_setup"),
            vec![
                Arg::Text(sealed),
                Arg::Bool(false),
                Arg::Text("[]".to_string()),
                ts_arg(now),
                Arg::Blob(uuid_blob(principal.id)),
            ],
        )
        .await
        .is_err()
    {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "store totp secret failed",
        );
    }
    let qr_data_url = totp
        .get_qr_base64()
        .map(|encoded| format!("data:image/png;base64,{encoded}"))
        .unwrap_or_default();
    json_ok(&json!({
        "secret": secret,
        "otpauth_url": totp.get_url(),
        "qr_data_url": qr_data_url,
        "issuer": issuer,
        "account_name": user.username,
    }))
}

pub async fn handle_totp_enable(
    State(state): State<SharedState>,
    peer: Peer,
    headers: HeaderMap,
    principal: MaybePrincipal,
    body: Bytes,
) -> Response {
    let ip = client_ip(&state, peer.as_ref(), &headers);
    if !state.auth.allow_totp(ip) {
        return error_with_retry(
            StatusCode::TOO_MANY_REQUESTS,
            "too many verification attempts",
            "30",
        );
    }
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let body: TotpCodeBody = match parse_json_body(&body, MAX_TOTP_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let user = match fetch_user_by_id(&state.db, principal.id).await {
        Ok(Some(user)) => user,
        _ => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "read user failed"),
    };
    if user.totp_enabled {
        return error_json(
            StatusCode::CONFLICT,
            "two-factor authentication is already enabled",
        );
    }
    if user.totp_secret_ciphertext.is_empty() {
        return error_json(StatusCode::BAD_REQUEST, "start totp setup first");
    }
    let secret = match open_totp_secret(&state.auth.totp_key, &user.totp_secret_ciphertext) {
        Ok(value) => value,
        Err(err) => {
            log_event!(
                Error,
                "open totp secret failed",
                "user_id" => user.id,
                "error" => err
            );
            return error_json(StatusCode::INTERNAL_SERVER_ERROR, "read totp secret failed");
        }
    };
    let matched = state
        .auth
        .consume_totp_step(user.id, &secret, &body.code)
        .await
        .unwrap_or(false);
    if !matched {
        return error_json(StatusCode::UNAUTHORIZED, "invalid verification code");
    }
    let (plain, hashes) = generate_recovery_codes(&state.auth.jwt_secret);
    let now = Utc::now();
    if state
        .db
        .execute(
            sql::get("auth.confirm_totp"),
            vec![
                Arg::Bool(true),
                ts_arg(now),
                Arg::Text(recovery_hashes_json(&hashes)),
                ts_arg(now),
                Arg::Blob(uuid_blob(user.id)),
            ],
        )
        .await
        .is_err()
    {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "enable totp failed");
    }
    log_event!(Info, "totp enabled", "actor_user_id" => user.id);
    json_ok(&json!({
        "enabled": true,
        "confirmed_at": rfc3339(now),
        "recovery_codes": plain,
    }))
}

pub async fn handle_totp_disable(
    State(state): State<SharedState>,
    peer: Peer,
    headers: HeaderMap,
    principal: MaybePrincipal,
    body: Bytes,
) -> Response {
    let ip = client_ip(&state, peer.as_ref(), &headers);
    if !state.auth.allow_totp(ip) {
        return error_with_retry(
            StatusCode::TOO_MANY_REQUESTS,
            "too many verification attempts",
            "30",
        );
    }
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let body: TotpPasswordCodeBody = match parse_json_body(&body, MAX_TOTP_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let user = match fetch_user_by_id(&state.db, principal.id).await {
        Ok(Some(user)) => user,
        _ => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "read user failed"),
    };
    if !verify_password(&user.password_hash, &body.password) {
        return error_json(
            StatusCode::UNAUTHORIZED,
            "invalid password or verification code",
        );
    }
    if user.totp_enabled {
        let secret = match open_totp_secret(&state.auth.totp_key, &user.totp_secret_ciphertext) {
            Ok(value) => value,
            Err(_) => {
                return error_json(StatusCode::INTERNAL_SERVER_ERROR, "read totp secret failed")
            }
        };
        let consumed = state
            .auth
            .consume_second_factor(user.id, &secret, &body.code)
            .await;
        if !matches!(consumed, Ok(Some(_))) {
            return error_json(
                StatusCode::UNAUTHORIZED,
                "invalid password or verification code",
            );
        }
    }
    let now = Utc::now();
    if state
        .db
        .execute(
            sql::get("auth.reset_totp_setup"),
            vec![
                Arg::Text(String::new()),
                Arg::Bool(false),
                Arg::Text("[]".to_string()),
                ts_arg(now),
                Arg::Blob(uuid_blob(user.id)),
            ],
        )
        .await
        .is_err()
    {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "disable totp failed");
    }
    log_event!(Info, "totp disabled", "actor_user_id" => user.id);
    json_ok(&json!({"enabled": false}))
}

pub async fn handle_totp_recovery_codes(
    State(state): State<SharedState>,
    peer: Peer,
    headers: HeaderMap,
    principal: MaybePrincipal,
    body: Bytes,
) -> Response {
    let ip = client_ip(&state, peer.as_ref(), &headers);
    if !state.auth.allow_totp(ip) {
        return error_with_retry(
            StatusCode::TOO_MANY_REQUESTS,
            "too many verification attempts",
            "30",
        );
    }
    let Some(Extension(principal)) = principal else {
        return error_json(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let body: TotpPasswordCodeBody = match parse_json_body(&body, MAX_TOTP_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let user = match fetch_user_by_id(&state.db, principal.id).await {
        Ok(Some(user)) => user,
        _ => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "read user failed"),
    };
    if !user.totp_enabled || user.totp_secret_ciphertext.is_empty() {
        return error_json(
            StatusCode::BAD_REQUEST,
            "two-factor authentication is not enabled",
        );
    }
    if !verify_password(&user.password_hash, &body.password) {
        return error_json(
            StatusCode::UNAUTHORIZED,
            "invalid password or verification code",
        );
    }
    let secret = match open_totp_secret(&state.auth.totp_key, &user.totp_secret_ciphertext) {
        Ok(value) => value,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "read totp secret failed"),
    };
    let consumed = state
        .auth
        .consume_second_factor(user.id, &secret, &body.code)
        .await;
    if !matches!(consumed, Ok(Some(_))) {
        return error_json(
            StatusCode::UNAUTHORIZED,
            "invalid password or verification code",
        );
    }
    let (plain, hashes) = generate_recovery_codes(&state.auth.jwt_secret);
    let now = Utc::now();
    if state
        .db
        .execute(
            sql::get("auth.refresh_recovery_codes"),
            vec![
                Arg::Text(recovery_hashes_json(&hashes)),
                ts_arg(now),
                Arg::Blob(uuid_blob(user.id)),
            ],
        )
        .await
        .is_err()
    {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "save recovery codes failed",
        );
    }
    log_event!(
        Info,
        "totp recovery codes regenerated",
        "actor_user_id" => user.id
    );
    json_ok(&json!({"recovery_codes": plain}))
}

pub async fn handle_totp_verify(
    State(state): State<SharedState>,
    peer: Peer,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ip = client_ip(&state, peer.as_ref(), &headers);
    if !state.auth.allow_totp(ip) {
        return error_with_retry(
            StatusCode::TOO_MANY_REQUESTS,
            "too many verification attempts",
            "30",
        );
    }
    let body: TotpVerifyBody = match parse_json_body(&body, MAX_TOTP_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let claims = match state.auth.mfa_tokens.parse(body.mfa_token.trim()) {
        Some(claims) => claims,
        None => {
            return error_json(
                StatusCode::UNAUTHORIZED,
                "invalid or expired verification token",
            )
        }
    };
    let user = match fetch_user_by_id(&state.db, claims.user_id).await {
        Ok(Some(user))
            if user.status == STATUS_ACTIVE
                && user.token_version == claims.token_version
                && user.totp_enabled
                && !user.totp_secret_ciphertext.is_empty() =>
        {
            user
        }
        _ => {
            return error_json(
                StatusCode::UNAUTHORIZED,
                "invalid or expired verification token",
            )
        }
    };
    let secret = match open_totp_secret(&state.auth.totp_key, &user.totp_secret_ciphertext) {
        Ok(value) => value,
        Err(err) => {
            log_event!(
                Error,
                "open totp secret failed",
                "user_id" => user.id,
                "error" => err
            );
            return error_json(StatusCode::UNAUTHORIZED, "verification failed");
        }
    };
    let matched_totp = match state
        .auth
        .consume_totp_step(user.id, &secret, &body.code)
        .await
    {
        Ok(value) => value,
        Err(err) => {
            log_event!(
                Error,
                "consume totp step failed",
                "user_id" => user.id,
                "error" => err
            );
            return error_json(StatusCode::UNAUTHORIZED, "verification failed");
        }
    };
    let method = if matched_totp {
        "totp"
    } else {
        match state.auth.consume_recovery_code(user.id, &body.code).await {
            Ok(true) => "recovery_code",
            Ok(false) => return error_json(StatusCode::UNAUTHORIZED, "invalid verification code"),
            Err(err) => {
                log_event!(
                    Error,
                    "consume recovery code failed",
                    "user_id" => user.id,
                    "error" => err
                );
                return error_json(StatusCode::UNAUTHORIZED, "verification failed");
            }
        }
    };
    let tokens = match state
        .auth
        .issue_session(user.id, &user.username, &user.role, user.token_version)
        .await
    {
        Ok(tokens) => tokens,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "login failed"),
    };
    let mut resp = json_ok(&session_response(&state, &tokens));
    attach_session_cookies(&mut resp, &state, &headers, &tokens);
    log_event!(
        Info,
        "user login",
        "username" => &user.username,
        "result" => "success",
        "method" => method
    );
    resp
}

#[derive(Debug, Default, Deserialize)]
struct CookieBody {
    #[serde(default)]
    cookie: String,
    #[serde(default)]
    ipb_member_id: String,
    #[serde(default)]
    ipb_pass_hash: String,
    #[serde(default)]
    igneous: String,
    #[serde(default)]
    site: String,
}

impl CookieBody {
    fn config(&self) -> CookieConfig {
        let mut cfg = parse_cookie_string(&self.cookie);
        if !self.ipb_member_id.trim().is_empty() {
            cfg.ipb_member_id = self.ipb_member_id.trim().to_string();
        }
        if !self.ipb_pass_hash.trim().is_empty() {
            cfg.ipb_pass_hash = self.ipb_pass_hash.trim().to_string();
        }
        if !self.igneous.trim().is_empty() {
            cfg.igneous = self.igneous.trim().to_string();
        }
        parse_cookie_string(&cfg.encode())
    }

    fn has_cookie_input(&self) -> bool {
        !self.cookie.trim().is_empty()
            || !self.ipb_member_id.trim().is_empty()
            || !self.ipb_pass_hash.trim().is_empty()
            || !self.igneous.trim().is_empty()
    }
}

fn require_user_id(principal: MaybePrincipal) -> Result<Uuid, Response> {
    match principal {
        Some(Extension(principal)) if !principal.id.is_nil() => Ok(principal.id),
        _ => Err(error_json(
            StatusCode::UNAUTHORIZED,
            "authentication required",
        )),
    }
}

pub async fn handle_cookie_get(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
) -> Response {
    let uid = match require_user_id(principal) {
        Ok(uid) => uid,
        Err(resp) => return resp,
    };
    match state.user_cookies.summary(uid).await {
        Ok(summary) => json_ok(&CookieSummary::from(summary)),
        Err(_) => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "read cookie settings failed",
        ),
    }
}

pub async fn handle_cookie_put(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    body: Bytes,
) -> Response {
    let uid = match require_user_id(principal) {
        Ok(uid) => uid,
        Err(resp) => return resp,
    };
    let mut body: CookieBody = match parse_json_body(&body, MAX_COOKIE_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let mut cfg = body.config();
    if !cfg.is_valid() {
        if body.has_cookie_input() {
            let current = match state.user_cookies.config(uid).await {
                Ok(value) => value,
                Err(_) => {
                    return error_json(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "read cookie settings failed",
                    )
                }
            };
            cfg = current.merged_with(&cfg);
            if cfg.is_valid() && body.site.trim().is_empty() {
                if let Ok(site) = state.user_cookies.site(uid).await {
                    body.site = site;
                }
            }
        }
        if !cfg.is_valid() {
            if !body.has_cookie_input() && !body.site.trim().is_empty() {
                let site = match crate::config::normalize_site(&body.site) {
                    Ok(value) => value,
                    Err(message) => return error_json(StatusCode::BAD_REQUEST, &message),
                };
                let current = match state.user_cookies.summary(uid).await {
                    Ok(value) => value,
                    Err(_) => {
                        return error_json(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "read cookie settings failed",
                        )
                    }
                };
                if current.configured || site == SITE_EHENTAI {
                    if let Err(message) = state.user_cookies.save_site(uid, &site).await {
                        return error_json(StatusCode::BAD_REQUEST, &message);
                    }
                    let updated = match state.user_cookies.summary(uid).await {
                        Ok(value) => value,
                        Err(_) => {
                            return error_json(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                "read cookie settings failed",
                            )
                        }
                    };
                    return json_ok(&CookieSummary::from(updated));
                }
            }
            return error_json(
                StatusCode::BAD_REQUEST,
                "ipb_member_id and ipb_pass_hash are required",
            );
        }
    }
    match state.user_cookies.save_cookie(uid, cfg, &body.site).await {
        Ok(summary) => json_ok(&CookieSummary::from(summary)),
        Err(message) => error_json(StatusCode::BAD_REQUEST, &message),
    }
}

pub async fn handle_cookie_delete(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
) -> Response {
    let uid = match require_user_id(principal) {
        Ok(uid) => uid,
        Err(resp) => return resp,
    };
    if state.user_cookies.clear_cookie(uid).await.is_err() {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "clear cookie failed");
    }
    match state.user_cookies.summary(uid).await {
        Ok(summary) => json_ok(&CookieSummary::from(summary)),
        Err(_) => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "read cookie settings failed",
        ),
    }
}

fn classify_cookie_verify(result: Result<(), crate::exhentai::ExError>) -> (&'static str, bool) {
    match result {
        Ok(()) => (crate::usercookie::STATUS_VALID, true),
        Err(err) => {
            if err.is_sad_panda() {
                return (crate::usercookie::STATUS_INVALID, true);
            }
            if let Some(code) = err.status_code() {
                if (400..500).contains(&code) && code != 408 && code != 429 {
                    return (crate::usercookie::STATUS_INVALID, true);
                }
            }
            ("", false)
        }
    }
}

pub async fn handle_cookie_verify(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
) -> Response {
    let uid = match require_user_id(principal) {
        Ok(uid) => uid,
        Err(resp) => return resp,
    };
    let session = match state.user_cookies.client(uid).await {
        Ok(session) => session,
        Err(err) => {
            if crate::usercookie::is_not_configured(&err) {
                return error_json(
                    StatusCode::PRECONDITION_FAILED,
                    "exhentai cookie is not configured; add it in settings",
                );
            }
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "load exhentai session failed",
            );
        }
    };
    let result = crate::exhentai::verify_session(&session).await;
    let (status, conclusive) = classify_cookie_verify(result);
    if !conclusive {
        return error_json(
            StatusCode::BAD_GATEWAY,
            "cookie verification failed: upstream unavailable",
        );
    }
    if state.user_cookies.set_status(uid, status).await.is_err() {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "record cookie status failed",
        );
    }
    match state.user_cookies.summary(uid).await {
        Ok(summary) => json_ok(&CookieSummary::from(summary)),
        Err(_) => error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "read cookie settings failed",
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
struct AdminCreateBody {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    status: String,
}

#[derive(Debug, Default, Deserialize)]
struct AdminStatusBody {
    #[serde(default)]
    status: String,
}

fn require_admin(principal: MaybePrincipal) -> Result<Principal, Response> {
    match principal {
        Some(Extension(principal)) if principal.role == ROLE_ADMIN => Ok(principal),
        _ => Err(error_json(StatusCode::FORBIDDEN, "administrator required")),
    }
}

fn parse_admin_id(raw: &str) -> Result<Uuid, Response> {
    match Uuid::parse_str(raw.trim()) {
        Ok(id) if !id.is_nil() => Ok(id),
        _ => Err(error_json(StatusCode::BAD_REQUEST, "invalid id")),
    }
}

fn valid_role(value: &str) -> bool {
    value == ROLE_ADMIN || value == ROLE_USER
}

fn valid_user_status(value: &str) -> bool {
    value == STATUS_ACTIVE || value == STATUS_DISABLED
}

fn admin_user_json(user: &UserRecord) -> AdminUserJson {
    AdminUserJson {
        id: user.id.to_string(),
        user_id: user.id.to_string(),
        username: user.username.clone(),
        role: user.role.clone(),
        status: user.status.clone(),
        created_at: rfc3339(user.created_at),
        updated_at: rfc3339(user.updated_at),
    }
}

async fn other_admin_exists(state: &SharedState, except: Uuid) -> bool {
    let row = state
        .db
        .fetch_optional(
            sql::get("auth.count_other_admins"),
            vec![
                Arg::Text(ROLE_ADMIN.to_string()),
                Arg::Text(STATUS_ACTIVE.to_string()),
                Arg::Blob(uuid_blob(except)),
            ],
        )
        .await;
    match row {
        Ok(Some(row)) => col_i64(&row, "c") > 0,
        _ => false,
    }
}

pub async fn handle_admin_user_list(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
) -> Response {
    if let Err(resp) = require_admin(principal) {
        return resp;
    }
    let sql = sql::render(
        "auth.user_list",
        &[("columns", sql::get("auth.user_columns"))],
    );
    let rows = match state.db.fetch_all(&sql, vec![]).await {
        Ok(rows) => rows,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "list users failed"),
    };
    let users: Vec<AdminUserJson> = rows
        .iter()
        .map(|row| admin_user_json(&user_from_row(row)))
        .collect();
    json_ok(&json!({"users": users}))
}

pub async fn handle_admin_user_get(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    Path(id_raw): Path<String>,
) -> Response {
    if let Err(resp) = require_admin(principal) {
        return resp;
    }
    let id = match parse_admin_id(&id_raw) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    match fetch_user_by_id(&state.db, id).await {
        Ok(Some(user)) => json_ok(&admin_user_json(&user)),
        Ok(None) => error_json(StatusCode::NOT_FOUND, "user not found"),
        Err(_) => error_json(StatusCode::INTERNAL_SERVER_ERROR, "read user failed"),
    }
}

pub async fn handle_admin_user_create(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    body: Bytes,
) -> Response {
    let actor = match require_admin(principal) {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    let body: AdminCreateBody = match parse_json_body(&body, MAX_ADMIN_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let username = body.username.trim().to_string();
    if username.is_empty() || body.password.len() < 8 {
        return error_json(
            StatusCode::BAD_REQUEST,
            "username and a password of at least 8 characters are required",
        );
    }
    let role = if body.role.is_empty() {
        ROLE_USER.to_string()
    } else {
        body.role
    };
    if !valid_role(&role) {
        return error_json(StatusCode::BAD_REQUEST, "role must be admin or user");
    }
    let status = if body.status.is_empty() {
        STATUS_ACTIVE.to_string()
    } else {
        body.status
    };
    if !valid_user_status(&status) {
        return error_json(StatusCode::BAD_REQUEST, "status must be active or disabled");
    }
    let hash = match hash_password(&body.password) {
        Ok(hash) => hash,
        Err(_) => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "password hashing failed"),
    };
    let id = Uuid::now_v7();
    let now = Utc::now();
    if let Err(err) = state
        .db
        .execute(
            sql::get("auth.insert_user"),
            vec![
                Arg::Blob(uuid_blob(id)),
                Arg::Text(username.clone()),
                Arg::Text(hash),
                Arg::Text(role.clone()),
                Arg::Text(status.clone()),
                ts_arg(now),
                ts_arg(now),
            ],
        )
        .await
    {
        if Db::is_unique_violation(&err) {
            return error_json(StatusCode::CONFLICT, "username already exists");
        }
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "create user failed");
    }
    audit_event(
        "user.create",
        actor.id,
        &[("target_user_id", id.to_string()), ("role", role.clone())],
    );
    let view = AdminUserJson {
        id: id.to_string(),
        user_id: id.to_string(),
        username,
        role,
        status,
        created_at: rfc3339(now),
        updated_at: rfc3339(now),
    };
    json_created(&view)
}

pub async fn handle_admin_user_update(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    Path(id_raw): Path<String>,
    body: Bytes,
) -> Response {
    let actor = match require_admin(principal) {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    let _guard = state.admin_mu.lock().await;
    let id = match parse_admin_id(&id_raw) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let body: AdminUserUpdateRequest = match parse_json_body(&body, MAX_ADMIN_BODY) {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    let existing = match fetch_user_by_id(&state.db, id).await {
        Ok(Some(user)) => user,
        _ => return error_json(StatusCode::NOT_FOUND, "user not found"),
    };
    let mut new_username: Option<String> = None;
    let mut new_password_hash: Option<String> = None;
    let mut new_role: Option<String> = None;
    let mut new_status: Option<String> = None;
    let mut revoke = false;
    if let Some(raw) = body.username {
        let name = raw.trim().to_string();
        if name.is_empty() {
            return error_json(StatusCode::BAD_REQUEST, "username must not be empty");
        }
        new_username = Some(name);
    }
    if let Some(password) = body.password {
        if password.len() < 8 {
            return error_json(
                StatusCode::BAD_REQUEST,
                "password must be at least 8 characters",
            );
        }
        let hash = match hash_password(&password) {
            Ok(hash) => hash,
            Err(_) => {
                return error_json(StatusCode::INTERNAL_SERVER_ERROR, "password hashing failed")
            }
        };
        new_password_hash = Some(hash);
        revoke = true;
    }
    if let Some(role) = body.role {
        if !valid_role(&role) {
            return error_json(StatusCode::BAD_REQUEST, "role must be admin or user");
        }
        if existing.role == ROLE_ADMIN
            && role != ROLE_ADMIN
            && !other_admin_exists(&state, existing.id).await
        {
            return error_json(
                StatusCode::CONFLICT,
                "the last administrator cannot be demoted",
            );
        }
        new_role = Some(role);
        revoke = true;
    }
    if let Some(status) = body.status {
        if !valid_user_status(&status) {
            return error_json(StatusCode::BAD_REQUEST, "status must be active or disabled");
        }
        if existing.role == ROLE_ADMIN
            && status == STATUS_DISABLED
            && !other_admin_exists(&state, existing.id).await
        {
            return error_json(
                StatusCode::CONFLICT,
                "the last administrator cannot be disabled",
            );
        }
        if status == STATUS_DISABLED {
            revoke = true;
        }
        new_status = Some(status);
    }
    let mut sets: Vec<&str> = Vec::new();
    let mut args: Vec<Arg> = Vec::new();
    if let Some(username) = new_username {
        sets.push(sql::get("auth.user_set_username"));
        args.push(Arg::Text(username));
    }
    if let Some(hash) = new_password_hash {
        sets.push(sql::get("auth.user_set_password_hash"));
        args.push(Arg::Text(hash));
    }
    if let Some(role) = new_role {
        sets.push(sql::get("auth.user_set_role"));
        args.push(Arg::Text(role));
    }
    if let Some(status) = new_status {
        sets.push(sql::get("auth.user_set_status"));
        args.push(Arg::Text(status));
    }
    if revoke {
        sets.push(sql::get("auth.user_set_token_version"));
    }
    sets.push(sql::get("auth.user_set_updated_at"));
    args.push(ts_arg(Utc::now()));
    args.push(Arg::Blob(uuid_blob(id)));
    let updates = sets.join(", ");
    let sql = sql::render("auth.update_user", &[("sets", &updates)]);
    if let Err(err) = state.db.execute(&sql, args).await {
        if Db::is_unique_violation(&err) {
            return error_json(StatusCode::CONFLICT, "username already exists");
        }
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "update user failed");
    }
    let updated = match fetch_user_by_id(&state.db, id).await {
        Ok(Some(user)) => user,
        _ => return error_json(StatusCode::INTERNAL_SERVER_ERROR, "update user failed"),
    };
    audit_event(
        "user.update",
        actor.id,
        &[
            ("target_user_id", updated.id.to_string()),
            ("role", updated.role.clone()),
            ("status", updated.status.clone()),
        ],
    );
    json_ok(&admin_user_json(&updated))
}

pub async fn handle_admin_user_status(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    Path(id_raw): Path<String>,
    body: Bytes,
) -> Response {
    let actor = match require_admin(principal) {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    let _guard = state.admin_mu.lock().await;
    let id = match parse_admin_id(&id_raw) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let body: AdminStatusBody = match parse_json_body(&body, MAX_TOTP_BODY) {
        Ok(value) => value,
        Err(_) => return error_json(StatusCode::BAD_REQUEST, "status must be active or disabled"),
    };
    if !valid_user_status(&body.status) {
        return error_json(StatusCode::BAD_REQUEST, "status must be active or disabled");
    }
    let existing = match fetch_user_by_id(&state.db, id).await {
        Ok(Some(user)) => user,
        _ => return error_json(StatusCode::NOT_FOUND, "user not found"),
    };
    if existing.role == ROLE_ADMIN
        && body.status == STATUS_DISABLED
        && !other_admin_exists(&state, existing.id).await
    {
        return error_json(
            StatusCode::CONFLICT,
            "the last administrator cannot be disabled",
        );
    }
    let sql = if body.status == STATUS_DISABLED {
        sql::get("auth.disable_user_status")
    } else {
        sql::get("auth.enable_user_status")
    };
    if state
        .db
        .execute(
            sql,
            vec![
                Arg::Text(body.status.clone()),
                ts_arg(Utc::now()),
                Arg::Blob(uuid_blob(id)),
            ],
        )
        .await
        .is_err()
    {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "update user status failed",
        );
    }
    let updated = match fetch_user_by_id(&state.db, id).await {
        Ok(Some(user)) => user,
        _ => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "update user status failed",
            )
        }
    };
    audit_event(
        "user.status",
        actor.id,
        &[
            ("target_user_id", updated.id.to_string()),
            ("role", updated.role.clone()),
            ("status", updated.status.clone()),
        ],
    );
    json_ok(&admin_user_json(&updated))
}

async fn delete_user_data(db: &Db, uid: Uuid) -> Result<(), String> {
    let mut tx = db
        .begin()
        .await
        .map_err(|_| "delete user failed".to_string())?;
    let tables = [
        "bookshelf",
        "reading_progress",
        "passkey",
        "refresh_token",
        "prefill_job",
        "tag_preference",
        "tag_sync_baseline",
        "sync_change",
        "user_sync_key",
    ];
    for table in tables {
        let sql = sql::render("auth.delete_user_table", &[("table", table)]);
        tx_exec(&mut tx, db, &sql, vec![Arg::Blob(uuid_blob(uid))])
            .await
            .map_err(|_| "delete user data failed".to_string())?;
    }
    tx_exec(
        &mut tx,
        db,
        sql::get("auth.delete_user_setting"),
        vec![Arg::Blob(uuid_blob(uid))],
    )
    .await
    .map_err(|_| "delete user settings failed".to_string())?;
    let deleted = tx_exec(
        &mut tx,
        db,
        sql::get("auth.delete_user"),
        vec![Arg::Blob(uuid_blob(uid))],
    )
    .await
    .map_err(|_| "delete user failed".to_string())?;
    if deleted.rows_affected() == 0 {
        return Err("delete user failed".to_string());
    }
    tx.commit()
        .await
        .map_err(|_| "delete user failed".to_string())?;
    Ok(())
}

pub async fn handle_admin_user_delete(
    State(state): State<SharedState>,
    principal: MaybePrincipal,
    Path(id_raw): Path<String>,
) -> Response {
    let actor = match require_admin(principal) {
        Ok(actor) => actor,
        Err(resp) => return resp,
    };
    let _guard = state.admin_mu.lock().await;
    let id = match parse_admin_id(&id_raw) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if actor.id == id {
        return error_json(StatusCode::CONFLICT, "you cannot delete your own account");
    }
    let existing = match fetch_user_by_id(&state.db, id).await {
        Ok(Some(user)) => user,
        _ => return error_json(StatusCode::NOT_FOUND, "user not found"),
    };
    if existing.role == ROLE_ADMIN && !other_admin_exists(&state, existing.id).await {
        return error_json(
            StatusCode::CONFLICT,
            "the last administrator cannot be deleted",
        );
    }
    if let Err(message) = delete_user_data(&state.db, id).await {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, &message);
    }
    audit_event(
        "user.delete",
        actor.id,
        &[("target_user_id", id.to_string())],
    );
    let _ = state.db.cleanup_gallery_cache().await;
    json_ok(&json!({"deleted": true}))
}

/// Router for every `/api/auth/*`, `/api/settings/*` and `/api/admin/*`
/// endpoint defined by this module. Auth, CSRF and admin middleware are applied
/// globally by the server, so they are not attached here.
pub fn auth_routes() -> Router<SharedState> {
    Router::new()
        .route("/api/auth/login", post(handle_login))
        .route("/api/auth/register", post(handle_register))
        .route("/api/auth/status", get(handle_status))
        .route("/api/auth/logout", post(handle_logout))
        .route("/api/auth/refresh", post(handle_refresh))
        .route(
            "/api/auth/passkey/login/begin",
            post(handle_passkey_login_begin),
        )
        .route(
            "/api/auth/passkey/login/finish",
            post(handle_passkey_login_finish),
        )
        .route("/api/auth/passkeys", get(handle_passkey_list))
        .route(
            "/api/auth/passkeys/register/begin",
            post(handle_passkey_register_begin),
        )
        .route(
            "/api/auth/passkeys/register/finish",
            post(handle_passkey_register_finish),
        )
        .route(
            "/api/auth/passkeys/{id}",
            patch(handle_passkey_rename).delete(handle_passkey_delete),
        )
        .route("/api/auth/totp/verify", post(handle_totp_verify))
        .route("/api/auth/totp", get(handle_totp_status))
        .route("/api/auth/totp/setup", post(handle_totp_setup))
        .route("/api/auth/totp/enable", post(handle_totp_enable))
        .route("/api/auth/totp/disable", post(handle_totp_disable))
        .route(
            "/api/auth/totp/recovery-codes",
            post(handle_totp_recovery_codes),
        )
        .route(
            "/api/settings/cookie",
            get(handle_cookie_get)
                .put(handle_cookie_put)
                .delete(handle_cookie_delete),
        )
        .route("/api/settings/cookie/verify", post(handle_cookie_verify))
        .route(
            "/api/admin/users",
            get(handle_admin_user_list).post(handle_admin_user_create),
        )
        .route(
            "/api/admin/users/{id}",
            get(handle_admin_user_get)
                .put(handle_admin_user_update)
                .delete(handle_admin_user_delete),
        )
        .route(
            "/api/admin/users/{id}/status",
            patch(handle_admin_user_status),
        )
        .layer(axum::middleware::from_fn(no_store_middleware))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_api_surface_is_exact() {
        assert_eq!(PUBLIC_APIS.len(), 9);
        for route in [
            "/api/auth/login",
            "/api/auth/register",
            "/api/auth/status",
            "/api/auth/refresh",
            "/api/auth/passkey/login/begin",
            "/api/auth/passkey/login/finish",
            "/api/auth/totp/verify",
            "/api/sync/push",
            "/api/sync/events",
        ] {
            assert!(is_public_api(route));
        }
        assert!(!is_public_api("/api/bookshelf"));
        assert!(!is_public_api("/api/admin/users"));
    }

    #[test]
    fn rpid_domain_rules() {
        assert!(host_matches_rpid("example.com", "example.com"));
        assert!(host_matches_rpid("app.example.com", "example.com"));
        assert!(!host_matches_rpid("badexample.com", "example.com"));
        assert!(!host_matches_rpid("example.com", "app.example.com"));
    }

    #[test]
    fn origin_authority_matching() {
        assert_eq!(
            origin_authority("https://example.com:8443/path"),
            Some("example.com:8443".to_string())
        );
        assert!(same_origin("https://Example.com", "example.com"));
        assert!(same_origin("http://localhost:5173", "localhost:5173"));
        assert!(!same_origin("https://evil.example", "example.com"));
        assert!(!same_origin("not a url", "example.com"));
    }

    #[test]
    fn rune_truncation() {
        assert_eq!(truncate_runes("设设设", 2), "设设");
        assert_eq!(truncate_runes("abc", 10), "abc");
    }

    #[test]
    fn totp_secret_seal_roundtrip() {
        let key = totp_key("0123456789abcdef0123456789abcdef");
        let sealed = seal_totp_secret(&key, "JBSWY3DPEHPK3PXP").expect("seal");
        assert!(!sealed.contains('+'));
        assert!(!sealed.contains('/'));
        assert_eq!(
            open_totp_secret(&key, &sealed).expect("open"),
            "JBSWY3DPEHPK3PXP"
        );
    }

    async fn temp_auth_db(label: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("manga-auth-{label}-{}.db", uuid::Uuid::now_v7()));
        let path_str = path.to_string_lossy().to_string();
        let db = Db::new("sqlite", &path_str).await.expect("open sqlite");
        (db, path)
    }

    async fn seed_user(db: &Db, id: uuid::Uuid, username: &str) {
        let now = Utc::now();
        db.execute(
            sql::get("auth.insert_user"),
            vec![
                Arg::Blob(uuid_blob(id)),
                Arg::Text(username.to_string()),
                Arg::Text("hash".to_string()),
                Arg::Text("user".to_string()),
                Arg::Text(STATUS_ACTIVE.to_string()),
                ts_arg(now),
                ts_arg(now),
            ],
        )
        .await
        .expect("insert user");
    }

    #[tokio::test]
    async fn totp_code_cannot_be_replayed() {
        let (db, path) = temp_auth_db("totp-replay").await;
        let secret = "0123456789abcdef0123456789abcdef";
        let service = AuthService::new(db.clone(), AuthConfig::default(), secret.to_string());
        let user_id = uuid::Uuid::now_v7();
        seed_user(&db, user_id, "totp-user").await;
        let totp_secret = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
        let step = Utc::now().timestamp() / TOTP_PERIOD_SECS;
        let code = totp_for_verification(totp_secret)
            .expect("totp")
            .generate((step as u64) * TOTP_PERIOD_SECS as u64);
        assert!(service
            .consume_totp_step(user_id, totp_secret, &code)
            .await
            .expect("first verification"));
        assert!(
            !service
                .consume_totp_step(user_id, totp_secret, &code)
                .await
                .expect("replay check"),
            "the same TOTP code must not verify twice"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn recovery_code_is_single_use_across_connections() {
        let (db1, path) = temp_auth_db("recovery-race").await;
        let path_str = path.to_string_lossy().to_string();
        let db2 = Db::new("sqlite", &path_str).await.expect("second sqlite");
        let secret = "0123456789abcdef0123456789abcdef";
        let service1 = AuthService::new(db1.clone(), AuthConfig::default(), secret.to_string());
        let service2 = AuthService::new(db2.clone(), AuthConfig::default(), secret.to_string());
        let user_id = uuid::Uuid::now_v7();
        seed_user(&db1, user_id, "recovery-user").await;
        let code = "ABCD-EFGH-JKLM-NPQR";
        let hashes = recovery_hashes_json(&[recovery_code_hash(secret, code)]);
        db1.execute(
            "UPDATE users SET recovery_code_hashes = CAST(? AS JSONB), recovery_codes_version = 0 WHERE id = ?",
            vec![
                Arg::Text(hashes),
                Arg::Blob(uuid_blob(user_id)),
            ],
        )
        .await
        .expect("seed recovery codes");
        let (first, second) = tokio::join!(
            service1.consume_recovery_code(user_id, code),
            service2.consume_recovery_code(user_id, code),
        );
        let first = first.expect("first result");
        let second = second.expect("second result");
        assert_eq!(
            u8::from(first) + u8::from(second),
            1,
            "exactly one connection may consume the recovery code"
        );
        let row = db1
            .fetch_one(
                "SELECT COALESCE(CAST(recovery_code_hashes AS TEXT), '') AS hashes FROM users WHERE id = ?",
                vec![Arg::Blob(uuid_blob(user_id))],
            )
            .await
            .expect("read hashes");
        assert_eq!(col_str(&row, "hashes"), "[]");
        let _ = std::fs::remove_file(&path);
    }
}
