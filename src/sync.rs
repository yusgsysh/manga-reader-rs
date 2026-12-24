//! Bidirectional data sync between instances (typically the desktop app and a
//! self-hosted server).
//!
//! Local mutations are appended to the `sync_change` outbox (see
//! [`SyncService::record_upsert`] / [`SyncService::record_delete`]); the
//! outbox's auto-increment `id` doubles as the replication cursor. Peers
//! exchange changes through `POST /api/sync/push` (push + pull in one round
//! trip) and listen for fresh changes through `GET /api/sync/events` (SSE).
//! Merging is per-row last-write-wins on `updated_at`; deletes travel as LWW
//! guarded tombstones and `gallery_cache` merges winning rows field-wise.
//!
//! Public entry points:
//!   - [`EventHub`]: coalesced local/peer change notifications.
//!   - [`SyncService`]: recording, configuration/state, apply/read helpers,
//!     the outbound sync engine and HTTP handlers.
//!   - [`routes`]: returns the axum routes to merge into the application router.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Router};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sqlx::any::AnyRow;
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::config::{ROLE_ADMIN, STATUS_ACTIVE};
use crate::db::{
    col_bool, col_f64, col_i64, col_json, col_str, col_time, col_uuid, json_arg, opt_ts_arg,
    ts_arg, uuid_blob, Arg, Db,
};
use crate::http::{json_created, json_ok, parse_json_body, ApiError, ApiResult};
use crate::models::{GalleryPageThumb, Tag};

/// Entities replicated by the sync protocol.
pub const ENTITY_READING_PROGRESS: &str = "reading_progress";
pub const ENTITY_BOOKSHELF: &str = "bookshelf";
pub const ENTITY_GALLERY_CACHE: &str = "gallery_cache";

/// Change operations.
pub const OP_UPSERT: &str = "upsert";
pub const OP_DELETE: &str = "delete";

/// Returned by config endpoints in place of a stored secret.
pub const MASK: &str = "********";

const KEY_ENABLED: &str = "client.enabled";
const KEY_SERVER_URL: &str = "client.server_url";
const KEY_TOKEN: &str = "client.token";
const KEY_USER_ID: &str = "client.user_id";
const KEY_CURSOR: &str = "state.cursor";
const KEY_LAST_PUSHED_ID: &str = "state.last_pushed_id";
const KEY_BOOTSTRAPPED: &str = "state.bootstrapped";
const KEY_LAST_SYNC_AT: &str = "state.last_sync_at";
const KEY_LAST_ERROR: &str = "state.last_error";

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(25);
const PUSH_DEBOUNCE: Duration = Duration::from_secs(2);
const POLL_FALLBACK: Duration = Duration::from_secs(60);
const SSE_MAX_BACKOFF: Duration = Duration::from_secs(60);
const PUSH_TIMEOUT_DEFAULT: Duration = Duration::from_secs(30);

const INVALID_RATE: f64 = 1.0;
const INVALID_BURST: f64 = 20.0;

// ---------------------------------------------------------------------------
// Event hub
// ---------------------------------------------------------------------------

/// Distributes coalesced change notifications to local and peer subscribers.
///
/// Local subscribers (frontend SSE) are notified on every mutation, including
/// changes applied from a peer. Peer subscribers (the engine and the host SSE
/// endpoint) are only notified when the local outbox gained entries.
#[derive(Clone)]
pub struct EventHub {
    local: Arc<watch::Sender<u64>>,
    peer: Arc<watch::Sender<u64>>,
    // Keep at least one receiver alive forever so `send_modify` never sees a
    // closed watch channel.
    _local_keep: Arc<watch::Receiver<u64>>,
    _peer_keep: Arc<watch::Receiver<u64>>,
}

impl Default for EventHub {
    fn default() -> Self {
        Self::new()
    }
}

impl EventHub {
    pub fn new() -> Self {
        let (local, local_rx) = watch::channel(0u64);
        let (peer, peer_rx) = watch::channel(0u64);
        Self {
            local: Arc::new(local),
            peer: Arc::new(peer),
            _local_keep: Arc::new(local_rx),
            _peer_keep: Arc::new(peer_rx),
        }
    }

    /// Register a local change subscriber. Notifications are coalesced.
    pub fn subscribe_local(&self) -> watch::Receiver<u64> {
        self.local.subscribe()
    }

    /// Register a peer-facing subscriber. Notifications are coalesced.
    pub fn subscribe_peer(&self) -> watch::Receiver<u64> {
        self.peer.subscribe()
    }

    /// Wake local subscribers (frontend cache refresh).
    pub fn notify_local(&self) {
        self.local.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// Wake peer subscribers (the outbox has entries a peer lacks).
    pub fn notify_peer(&self) {
        self.peer.send_modify(|v| *v = v.wrapping_add(1));
    }
}

// ---------------------------------------------------------------------------
// Wire protocol
// ---------------------------------------------------------------------------

/// Full replicated state of a synced record.
///
/// `current_page`/`progress`/`completed` only carry meaning for
/// `reading_progress`; the `gallery_*`-style fields only carry meaning for
/// `gallery_cache`. Empty/zero/nil values mean "no information" and never
/// clear an existing field on merge. `gallery_id` and `token` are accepted on
/// decode for clients that echo them in row payloads (the Go encoder omits
/// them) and are never emitted by this implementation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gallery_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,

    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub current_page: i64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub progress: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub completed: bool,
    #[serde(default = "default_time", deserialize_with = "de_time_or_default")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "default_time", deserialize_with = "de_time_or_default")]
    pub updated_at: DateTime<Utc>,

    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title_jpn: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thumbnail: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub page_count: i64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub rating: f64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub rating_count: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub uploader: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub posted: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posted_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub translated: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_size: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub favorited: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub expunged: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thumbnails: Vec<GalleryPageThumb>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_fetched_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details_fetched_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages_fetched_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_fetched_at: Option<DateTime<Utc>>,
}

impl Default for Row {
    fn default() -> Self {
        Self {
            gallery_id: None,
            token: None,
            current_page: 0,
            progress: 0.0,
            completed: false,
            created_at: default_time(),
            updated_at: default_time(),
            title: String::new(),
            title_jpn: String::new(),
            category: String::new(),
            thumbnail: String::new(),
            page_count: 0,
            rating: 0.0,
            rating_count: 0,
            uploader: String::new(),
            posted: String::new(),
            posted_at: None,
            language: String::new(),
            translated: false,
            file_size: String::new(),
            favorited: 0,
            expunged: false,
            tags: Vec::new(),
            pages: Vec::new(),
            thumbnails: Vec::new(),
            meta_fetched_at: None,
            details_fetched_at: None,
            pages_fetched_at: None,
            thumbnail_fetched_at: None,
        }
    }
}

/// A single replicated mutation: an upsert carries the row state at send time,
/// a delete carries the tombstone timestamp used for LWW.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Change {
    #[serde(default)]
    pub user_id: Uuid,
    #[serde(default)]
    pub entity: String,
    #[serde(default)]
    pub gallery_id: i64,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<Row>,
}

/// Identifies a synced record by its composite primary key.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Key {
    #[serde(default)]
    pub gallery_id: i64,
    #[serde(default)]
    pub token: String,
}

/// Body of `POST /api/sync/push`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PushRequest {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub request_id: String,
    #[serde(default)]
    pub cursor: i64,
    #[serde(default)]
    pub snapshot: bool,
    #[serde(default)]
    pub changes: Vec<Change>,
}

/// Response of `POST /api/sync/push`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PushResponse {
    #[serde(default)]
    pub cursor: i64,
    #[serde(default)]
    pub changes: Vec<Change>,
    #[serde(default)]
    pub applied: i64,
    #[serde(default)]
    pub skipped: i64,
}

// ---------------------------------------------------------------------------
// Configuration / state types
// ---------------------------------------------------------------------------

/// Client role configuration (this instance as the initiating side).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClientConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub token: String,
    /// Local account this configuration syncs; private rows are filtered to
    /// it and pulled rows are written under it.
    #[serde(default)]
    pub user_id: Uuid,
}

impl ClientConfig {
    /// The engine has enough configuration to run.
    pub fn active(&self) -> bool {
        self.enabled
            && !self.server_url.is_empty()
            && !self.token.is_empty()
            && !self.user_id.is_nil()
    }
}

/// Partial update of the client configuration. `None` leaves a field
/// untouched, an empty token clears it, and [`MASK`] keeps the stored token.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ConfigUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub server_url: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    /// Bound from the verified JWT, never from the request body.
    #[serde(skip)]
    pub user_id: Option<Uuid>,
}

/// Persisted replication bookkeeping.
#[derive(Debug, Clone, Default)]
pub struct EngineState {
    pub cursor: i64,
    pub last_pushed_id: i64,
    pub bootstrapped: bool,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_error: String,
}

#[derive(Debug, Clone, Serialize)]
struct ConfigResponse {
    enabled: bool,
    server_url: String,
    token: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    username: String,
}

#[derive(Debug, Clone, Serialize)]
struct StatusResponse {
    enabled: bool,
    configured: bool,
    server_url: String,
    sse_connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_sync_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    last_error: String,
    cursor: i64,
    last_pushed_id: i64,
    pending: i64,
    host_enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UserSyncKeyJson {
    pub id: String,
    pub name: String,
    pub key_prefix: String,
    pub status: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct UserSyncKeyRow {
    id: Uuid,
    name: String,
    key_prefix: String,
    status: String,
    expires_at: Option<DateTime<Utc>>,
    last_used_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    revoked_at: Option<DateTime<Utc>>,
}

impl UserSyncKeyRow {
    fn from_any(row: &AnyRow) -> Self {
        Self {
            id: col_uuid(row, "id"),
            name: col_str(row, "name"),
            key_prefix: col_str(row, "key_prefix"),
            status: col_str(row, "status"),
            expires_at: col_time(row, "expires_at"),
            last_used_at: col_time(row, "last_used_at"),
            created_at: col_time(row, "created_at").unwrap_or_else(default_time),
            revoked_at: col_time(row, "revoked_at"),
        }
    }

    fn to_json(&self) -> UserSyncKeyJson {
        UserSyncKeyJson {
            id: self.id.to_string(),
            name: self.name.clone(),
            key_prefix: self.key_prefix.clone(),
            status: self.status.clone(),
            expires_at: self.expires_at,
            last_used_at: self.last_used_at,
            created_at: self.created_at,
            revoked_at: self.revoked_at,
        }
    }
}

#[derive(Debug, Serialize)]
struct KeysResponse {
    keys: Vec<UserSyncKeyJson>,
}

#[derive(Debug, Serialize)]
struct CreatedKeyResponse {
    key: String,
    api_key: UserSyncKeyJson,
}

#[derive(Debug, Serialize)]
struct DeletedResponse {
    deleted: bool,
}

#[derive(Debug, Serialize)]
struct ResyncResponse {
    ok: bool,
}

// ---------------------------------------------------------------------------
// Sync service
// ---------------------------------------------------------------------------

/// Wires the sync protocol endpoints, change hub, outbox recording, state
/// persistence and the outbound client engine onto a database handle.
pub struct SyncService {
    pub db: Db,
    pub hub: EventHub,
    pub host_enabled: bool,
    pub request_timeout: Duration,

    http: reqwest::Client,
    sse_http: reqwest::Client,
    // Serializes push cycles with a full-resync request.
    push_mu: tokio::sync::Mutex<()>,
    reload_tx: watch::Sender<u64>,
    _reload_keep: watch::Receiver<u64>,
    // Mirrors ClientConfig::active(); the outbox is only written when this
    // instance can actually exchange changes with a peer (unless the inactive
    // outbox guard is disabled).
    client_active: AtomicBool,
    // Local account bound to the client configuration.
    client_user: RwLock<Option<Uuid>>,
    sse_connected: AtomicBool,
    disable_inactive_outbox: AtomicBool,
    rate_limiter: StdMutex<HashMap<String, RateBucket>>,
}

struct RateBucket {
    tokens: f64,
    last: Instant,
}

impl SyncService {
    /// Spawn the outbound sync engine on the current Tokio runtime.
    pub fn spawn_engine(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.clone().run_engine())
    }

    /// Build the sync service. `request_timeout` bounds one push exchange
    /// (zero falls back to 30s, mirroring the Go engine default).
    pub fn new(db: Db, host_enabled: bool, request_timeout: Duration) -> Arc<Self> {
        let timeout = if request_timeout.is_zero() {
            PUSH_TIMEOUT_DEFAULT
        } else {
            request_timeout
        };
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let sse_http = reqwest::Client::builder()
            .connect_timeout(PUSH_TIMEOUT_DEFAULT)
            .timeout(Duration::from_secs(365 * 24 * 3600))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let (reload_tx, reload_keep) = watch::channel(0u64);
        Arc::new(Self {
            db,
            hub: EventHub::new(),
            host_enabled,
            request_timeout: timeout,
            http,
            sse_http,
            push_mu: tokio::sync::Mutex::new(()),
            reload_tx,
            _reload_keep: reload_keep,
            client_active: AtomicBool::new(false),
            client_user: RwLock::new(None),
            sse_connected: AtomicBool::new(false),
            disable_inactive_outbox: AtomicBool::new(false),
            rate_limiter: StdMutex::new(HashMap::new()),
        })
    }

    /// Opt into the production single-instance guard: when this instance is
    /// neither a sync host nor an active sync client, `record_*` calls become
    /// no-ops so the outbox does not grow on every page turn.
    pub fn set_disable_inactive_outbox(&self, disable: bool) {
        self.disable_inactive_outbox
            .store(disable, Ordering::Relaxed);
    }

    /// Whether the engine currently reports a live SSE connection.
    pub fn sse_connected(&self) -> bool {
        self.sse_connected.load(Ordering::Relaxed)
    }

    /// Whether outbox recording is currently enabled.
    pub fn record_enabled(&self) -> bool {
        if self.host_enabled || self.client_active.load(Ordering::Relaxed) {
            return true;
        }
        !self.disable_inactive_outbox.load(Ordering::Relaxed)
    }

    /// Whether a write by `user_id` belongs to the account this instance syncs.
    pub fn should_record(&self, user_id: Uuid) -> bool {
        if self.host_enabled || user_id.is_nil() {
            return true;
        }
        let guard = self.client_user.read().unwrap_or_else(|e| e.into_inner());
        let owner = (*guard).unwrap_or_else(Uuid::nil);
        owner.is_nil() || user_id == owner
    }

    fn notify_reload(&self) {
        self.reload_tx.send_modify(|v| *v = v.wrapping_add(1));
    }

    // -----------------------------------------------------------------------
    // Outbox recording
    // -----------------------------------------------------------------------

    /// Append an upsert outbox entry for a local mutation owned by `user_id`.
    pub async fn record_upsert(
        &self,
        user_id: Uuid,
        entity: &str,
        gallery_id: i64,
        token: &str,
    ) -> Result<(), String> {
        self.record(user_id, entity, OP_UPSERT, gallery_id, token)
            .await
    }

    /// Append a delete tombstone for a local mutation owned by `user_id`.
    pub async fn record_delete(
        &self,
        user_id: Uuid,
        entity: &str,
        gallery_id: i64,
        token: &str,
    ) -> Result<(), String> {
        self.record(user_id, entity, OP_DELETE, gallery_id, token)
            .await
    }

    async fn record(
        &self,
        user_id: Uuid,
        entity: &str,
        op: &str,
        gallery_id: i64,
        token: &str,
    ) -> Result<(), String> {
        if !self.record_enabled() || !self.should_record(user_id) {
            return Ok(());
        }
        let now = Utc::now();
        self.db
            .execute(
                "INSERT INTO sync_change (user_id, entity, gallery_id, token, op, changed_at) VALUES (?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ))",
                vec![
                    Arg::Blob(uuid_blob(user_id)),
                    Arg::Text(entity.to_string()),
                    Arg::Int(gallery_id),
                    Arg::Text(token.to_string()),
                    Arg::Text(op.to_string()),
                    ts_arg(now),
                ],
            )
            .await
            .map_err(|e| format!("record sync change: {e}"))?;
        self.hub.notify_peer();
        self.hub.notify_local();
        Ok(())
    }

    /// Append delete tombstones for a batch of removed records.
    pub async fn record_deletes(
        &self,
        user_id: Uuid,
        entity: &str,
        keys: &[(i64, String)],
    ) -> Result<(), String> {
        if keys.is_empty() || !self.record_enabled() || !self.should_record(user_id) {
            return Ok(());
        }
        let now = Utc::now();
        let mut values = Vec::with_capacity(keys.len());
        let mut args = Vec::with_capacity(keys.len() * 6);
        for (gallery_id, token) in keys {
            values.push("(?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ))");
            args.push(Arg::Blob(uuid_blob(user_id)));
            args.push(Arg::Text(entity.to_string()));
            args.push(Arg::Int(*gallery_id));
            args.push(Arg::Text(token.clone()));
            args.push(Arg::Text(OP_DELETE.to_string()));
            args.push(ts_arg(now));
        }
        let sql = format!(
            "INSERT INTO sync_change (user_id, entity, gallery_id, token, op, changed_at) VALUES {}",
            values.join(", ")
        );
        self.db
            .execute(&sql, args)
            .await
            .map_err(|e| format!("record sync deletes: {e}"))?;
        self.hub.notify_peer();
        self.hub.notify_local();
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Configuration / replication state
    // -----------------------------------------------------------------------

    /// Read the persisted client configuration and update the in-memory
    /// active/owner mirrors.
    pub async fn load_client_config(&self) -> Result<ClientConfig, String> {
        let enabled_raw = get_state(&self.db, KEY_ENABLED).await?.unwrap_or_default();
        let url_raw = get_state(&self.db, KEY_SERVER_URL)
            .await?
            .unwrap_or_default();
        let token_raw = get_state(&self.db, KEY_TOKEN).await?.unwrap_or_default();
        let user_raw = get_state(&self.db, KEY_USER_ID).await?.unwrap_or_default();

        let mut cfg = ClientConfig {
            enabled: parse_go_bool(&enabled_raw),
            server_url: url_raw.trim().trim_end_matches('/').to_string(),
            token: token_raw.trim().to_string(),
            user_id: Uuid::nil(),
        };
        if !user_raw.is_empty() {
            if let Ok(uid) = Uuid::parse_str(&user_raw) {
                cfg.user_id = uid;
            }
        }
        self.client_active.store(cfg.active(), Ordering::Relaxed);
        {
            let mut guard = self.client_user.write().unwrap_or_else(|e| e.into_inner());
            *guard = if cfg.user_id.is_nil() {
                None
            } else {
                Some(cfg.user_id)
            };
        }
        Ok(cfg)
    }

    /// Apply a partial configuration update and report the resulting config.
    pub async fn save_client_config(&self, input: ConfigUpdate) -> Result<ClientConfig, String> {
        let mut current = self.load_client_config().await?;
        let mut peer_changed = false;
        let mut user_changed = false;

        if let Some(enabled) = input.enabled {
            current.enabled = enabled;
        }
        if let Some(ref raw_url) = input.server_url {
            let normalized = raw_url.trim().trim_end_matches('/').to_string();
            if normalized != current.server_url {
                peer_changed = true;
                current.server_url = normalized;
            }
        }
        if let Some(uid) = input.user_id {
            if !uid.is_nil() && uid != current.user_id {
                user_changed = true;
                current.user_id = uid;
            }
        }
        if let Some(ref raw_token) = input.token {
            let t = raw_token.trim();
            if !t.is_empty() && t != MASK {
                current.token = t.to_string();
            } else if t.is_empty() {
                current.token.clear();
            }
            // MASK keeps the stored token unchanged.
        }

        set_state(
            &self.db,
            KEY_ENABLED,
            if current.enabled { "true" } else { "false" },
        )
        .await?;
        set_state(&self.db, KEY_SERVER_URL, &current.server_url).await?;
        set_state(&self.db, KEY_TOKEN, &current.token).await?;
        let user_raw = if current.user_id.is_nil() {
            String::new()
        } else {
            current.user_id.to_string()
        };
        set_state(&self.db, KEY_USER_ID, &user_raw).await?;

        if peer_changed || user_changed {
            self.reset_engine_state().await?;
        }
        if user_changed && !self.host_enabled {
            self.clear_outbox().await?;
        }
        self.client_active
            .store(current.active(), Ordering::Relaxed);
        {
            let mut guard = self.client_user.write().unwrap_or_else(|e| e.into_inner());
            *guard = if current.user_id.is_nil() {
                None
            } else {
                Some(current.user_id)
            };
        }
        self.notify_reload();
        Ok(current)
    }

    async fn reset_engine_state(&self) -> Result<(), String> {
        for key in [
            KEY_CURSOR,
            KEY_LAST_PUSHED_ID,
            KEY_BOOTSTRAPPED,
            KEY_LAST_SYNC_AT,
            KEY_LAST_ERROR,
        ] {
            set_state(&self.db, key, "")
                .await
                .map_err(|e| format!("reset sync state {key:?}: {e}"))?;
        }
        Ok(())
    }

    async fn clear_outbox(&self) -> Result<(), String> {
        self.db
            .execute("DELETE FROM sync_change", vec![])
            .await
            .map(|_| ())
            .map_err(|e| format!("clear sync outbox: {e}"))
    }

    /// Read the persisted replication bookkeeping.
    pub async fn load_engine_state(&self) -> Result<EngineState, String> {
        let cursor_raw = get_state(&self.db, KEY_CURSOR).await?.unwrap_or_default();
        let pushed_raw = get_state(&self.db, KEY_LAST_PUSHED_ID)
            .await?
            .unwrap_or_default();
        let boot_raw = get_state(&self.db, KEY_BOOTSTRAPPED)
            .await?
            .unwrap_or_default();
        let sync_at_raw = get_state(&self.db, KEY_LAST_SYNC_AT)
            .await?
            .unwrap_or_default();
        let last_error = get_state(&self.db, KEY_LAST_ERROR)
            .await?
            .unwrap_or_default();

        let mut st = EngineState {
            cursor: cursor_raw.parse::<i64>().unwrap_or(0),
            last_pushed_id: pushed_raw.parse::<i64>().unwrap_or(0),
            bootstrapped: parse_go_bool(&boot_raw),
            last_sync_at: None,
            last_error,
        };
        if !sync_at_raw.is_empty() {
            st.last_sync_at = crate::db::parse_db_time(&sync_at_raw);
        }
        Ok(st)
    }

    /// Persist replication bookkeeping.
    pub async fn save_engine_state(&self, st: &EngineState) -> Result<(), String> {
        set_state(&self.db, KEY_CURSOR, &st.cursor.to_string()).await?;
        set_state(&self.db, KEY_LAST_PUSHED_ID, &st.last_pushed_id.to_string()).await?;
        set_state(
            &self.db,
            KEY_BOOTSTRAPPED,
            if st.bootstrapped { "true" } else { "false" },
        )
        .await?;
        let sync_at = match &st.last_sync_at {
            Some(dt) => dt.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
            None => String::new(),
        };
        set_state(&self.db, KEY_LAST_SYNC_AT, &sync_at).await?;
        set_state(&self.db, KEY_LAST_ERROR, &st.last_error).await?;
        Ok(())
    }

    /// Clear replication bookkeeping so the next exchange performs a full
    /// bidirectional snapshot, then wake the engine. Serialized against push
    /// cycles with the same lock the engine holds.
    pub async fn request_full_resync(&self) -> Result<(), String> {
        let _guard = self.push_mu.lock().await;
        self.reset_engine_state().await?;
        self.notify_reload();
        Ok(())
    }

    async fn config_owner_name(&self, cfg: &ClientConfig) -> String {
        if cfg.user_id.is_nil() {
            return String::new();
        }
        match self
            .db
            .fetch_optional(
                "SELECT username FROM users WHERE id = ?",
                vec![Arg::Blob(uuid_blob(cfg.user_id))],
            )
            .await
        {
            Ok(Some(row)) => col_str(&row, "username"),
            _ => String::new(),
        }
    }

    async fn build_config_response(&self, cfg: &ClientConfig) -> ConfigResponse {
        let token = if cfg.token.is_empty() {
            String::new()
        } else {
            MASK.to_string()
        };
        ConfigResponse {
            enabled: cfg.enabled,
            server_url: cfg.server_url.clone(),
            token,
            username: self.config_owner_name(cfg).await,
        }
    }

    // -----------------------------------------------------------------------
    // Engine
    // -----------------------------------------------------------------------

    /// Run the sync client engine forever (until the task is aborted or the
    /// reload channel closes). Call via `tokio::spawn(service.clone().run_engine())`.
    pub async fn run_engine(self: Arc<Self>) {
        let mut reload_rx = self.reload_tx.subscribe();
        loop {
            let cfg = match self.load_client_config().await {
                Ok(cfg) => cfg,
                Err(err) => {
                    crate::log_event!(Error, "sync: load config failed", "error" => err.as_str());
                    if !wait_reload(&mut reload_rx).await {
                        return;
                    }
                    continue;
                }
            };
            if !cfg.active() {
                self.sse_connected.store(false, Ordering::Relaxed);
                if !wait_reload(&mut reload_rx).await {
                    return;
                }
                continue;
            }
            self.clone().run_session(cfg, &mut reload_rx).await;
        }
    }

    async fn run_session(self: Arc<Self>, cfg: ClientConfig, reload_rx: &mut watch::Receiver<u64>) {
        let (events_tx, mut events_rx) = mpsc::channel::<()>(1);
        let sse_handle = tokio::spawn(self.clone().sse_loop(cfg.clone(), events_tx));
        let mut peer_rx = self.hub.subscribe_peer();

        // Catch up immediately after coming online (or after a config change).
        self.push_cycle(&cfg).await;

        let mut poll = tokio::time::interval(POLL_FALLBACK);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        poll.tick().await; // consume the immediate first tick

        #[derive(Clone, Copy)]
        enum Trigger {
            Reload,
            Events,
            EventsClosed,
            Peer,
            PeerClosed,
            Poll,
        }

        loop {
            let trigger = tokio::select! {
                res = reload_rx.changed() => {
                    let _ = res;
                    Trigger::Reload
                }
                res = peer_rx.changed() => {
                    if res.is_ok() {
                        Trigger::Peer
                    } else {
                        Trigger::PeerClosed
                    }
                }
                msg = events_rx.recv() => {
                    if msg.is_some() {
                        Trigger::Events
                    } else {
                        Trigger::EventsClosed
                    }
                }
                _ = poll.tick() => Trigger::Poll,
            };
            match trigger {
                Trigger::Reload | Trigger::PeerClosed | Trigger::EventsClosed => break,
                Trigger::Events | Trigger::Poll => self.push_cycle(&cfg).await,
                Trigger::Peer => {
                    if !self.debounce(&mut peer_rx, reload_rx).await {
                        break;
                    }
                    self.push_cycle(&cfg).await;
                }
            }
        }
        self.sse_connected.store(false, Ordering::Relaxed);
        sse_handle.abort();
    }

    /// Wait out a burst of peer notifications, returning false when a reload
    /// interrupts the wait.
    async fn debounce(
        &self,
        peer_rx: &mut watch::Receiver<u64>,
        reload_rx: &mut watch::Receiver<u64>,
    ) -> bool {
        enum Decision {
            Reload,
            Peer,
            Closed,
            Deadline,
        }
        let mut deadline = tokio::time::Instant::now() + PUSH_DEBOUNCE;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let decision = tokio::select! {
                res = reload_rx.changed() => {
                    let _ = res;
                    Decision::Reload
                }
                res = peer_rx.changed() => {
                    if res.is_ok() {
                        Decision::Peer
                    } else {
                        Decision::Closed
                    }
                }
                _ = tokio::time::sleep(remaining) => Decision::Deadline,
            };
            match decision {
                Decision::Reload | Decision::Closed => return false,
                Decision::Peer => {
                    deadline = tokio::time::Instant::now() + PUSH_DEBOUNCE;
                }
                Decision::Deadline => return true,
            }
        }
    }

    async fn sse_loop(self: Arc<Self>, cfg: ClientConfig, events: mpsc::Sender<()>) {
        let mut backoff = Duration::from_secs(1);
        loop {
            let connected = self.sse_session(&cfg, &events).await;
            self.sse_connected.store(false, Ordering::Relaxed);
            if connected {
                backoff = Duration::from_secs(1);
            }
            tokio::time::sleep(backoff).await;
            if backoff < SSE_MAX_BACKOFF {
                backoff = backoff.saturating_mul(2).min(SSE_MAX_BACKOFF);
            }
        }
    }

    /// Run one SSE subscription until it drops. Reports whether the connection
    /// was established (HTTP 200).
    async fn sse_session(&self, cfg: &ClientConfig, events: &mpsc::Sender<()>) -> bool {
        let raw_url = format!("{}/api/sync/events", cfg.server_url);
        let parsed = match url::Url::parse(&raw_url) {
            Ok(u) => u,
            Err(_) => return false,
        };
        let resp = self
            .sse_http
            .get(parsed)
            .header("Authorization", format!("Bearer {}", cfg.token))
            .header("Accept", "text/event-stream")
            .send()
            .await;
        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                let msg = redact_url_password(&e.to_string());
                crate::log_event!(Debug, "sync: sse connect failed", "error" => msg.as_str());
                return false;
            }
        };
        let status = resp.status();
        if status != reqwest::StatusCode::OK {
            let body = resp.text().await.unwrap_or_default();
            let trimmed: String = body.trim().chars().take(4096).collect();
            crate::log_event!(
                Debug,
                "sync: sse rejected",
                "status" => status.as_u16(),
                "body" => trimmed.as_str()
            );
            return false;
        }

        self.sse_connected.store(true, Ordering::Relaxed);
        // A successful connection is itself a catch-up trigger.
        let _ = events.try_send(());

        let mut stream = resp.bytes_stream();
        let mut buf = String::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(bytes) => {
                    buf.push_str(&String::from_utf8_lossy(&bytes));
                    if buf.len() > 1_048_576 {
                        // Bound an unterminated line; keep the tail.
                        let keep_from = buf.len().saturating_sub(65_536);
                        let boundary = buf
                            .char_indices()
                            .find(|(i, _)| *i >= keep_from)
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        buf.drain(..boundary);
                    }
                    while let Some(pos) = buf.find('\n') {
                        let line: String = buf[..pos].trim_end_matches('\r').to_string();
                        buf.drain(..=pos);
                        if line.starts_with("data:") {
                            let _ = events.try_send(());
                        }
                    }
                }
                Err(e) => {
                    let msg = redact_url_password(&e.to_string());
                    crate::log_event!(Debug, "sync: sse read failed", "error" => msg.as_str());
                    break;
                }
            }
        }
        true
    }

    /// Build the changes to send and the outbox watermark they were built
    /// from (the new `last_pushed_id`).
    pub async fn build_push_changes(
        &self,
        owner: Uuid,
        st: &EngineState,
    ) -> Result<(Vec<Change>, i64), String> {
        if !st.bootstrapped {
            bootstrap_changes(&self.db, owner).await
        } else {
            read_changes_since(&self.db, st.last_pushed_id, owner).await
        }
    }

    /// Send one push request to the configured server. Error strings redact
    /// URL credentials because they are logged and persisted as `last_error`.
    pub async fn send_push(
        &self,
        cfg: &ClientConfig,
        req: &PushRequest,
    ) -> Result<PushResponse, String> {
        let body = serde_json::to_vec(req).map_err(|e| format!("encode push request: {e}"))?;
        let raw_url = format!("{}/api/sync/push", cfg.server_url);
        let parsed_url = url::Url::parse(&raw_url)
            .map_err(|_| "build push request: invalid server url".to_string())?;
        let resp = self
            .http
            .post(parsed_url)
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {}", cfg.token))
            .body(body)
            .send()
            .await
            .map_err(|e| {
                format!(
                    "push request failed: {}",
                    redact_url_password(&e.to_string())
                )
            })?;
        let status = resp.status();
        let data = resp.bytes().await.map_err(|e| {
            format!(
                "read push response: {}",
                redact_url_password(&e.to_string())
            )
        })?;
        if status != reqwest::StatusCode::OK {
            let msg = String::from_utf8_lossy(&data);
            return Err(format!(
                "push rejected ({}): {}",
                status.as_u16(),
                msg.trim()
            ));
        }
        serde_json::from_slice::<PushResponse>(&data)
            .map_err(|e| format!("decode push response: {e}"))
    }

    /// Exchange changes with the server: push everything beyond
    /// `last_pushed_id`, then apply the server's response.
    pub async fn push_cycle(&self, cfg: &ClientConfig) {
        let _guard = self.push_mu.lock().await;

        let st = match self.load_engine_state().await {
            Ok(st) => st,
            Err(e) => {
                self.sync_set_error(format!("load state: {e}")).await;
                return;
            }
        };
        let (changes, watermark) = match self.build_push_changes(cfg.user_id, &st).await {
            Ok(v) => v,
            Err(e) => {
                self.sync_set_error(format!("build changes: {e}")).await;
                return;
            }
        };
        let req = PushRequest {
            request_id: String::new(),
            cursor: st.cursor,
            snapshot: !st.bootstrapped,
            changes,
        };
        let resp = match self.send_push(cfg, &req).await {
            Ok(r) => r,
            Err(e) => {
                self.sync_set_error(e).await;
                return;
            }
        };

        if !resp.changes.is_empty() {
            match apply_changes(&self.db, &resp.changes, cfg.user_id).await {
                Ok((applied, _skipped)) => {
                    if applied > 0 {
                        self.hub.notify_local();
                    }
                }
                Err(e) => {
                    self.sync_set_error(format!("apply: {e}")).await;
                    return;
                }
            }
        }

        let next = EngineState {
            cursor: resp.cursor,
            last_pushed_id: watermark,
            bootstrapped: true,
            last_sync_at: Some(Utc::now()),
            last_error: String::new(),
        };
        if let Err(e) = self.save_engine_state(&next).await {
            self.sync_set_error(format!("save state: {e}")).await;
            return;
        }
        if let Err(e) = prune_outbox(&self.db, watermark, cfg.user_id, true).await {
            crate::log_event!(Warn, "sync: prune local outbox failed", "error" => e.as_str());
        }
    }

    async fn sync_set_error(&self, msg: String) {
        crate::log_event!(Warn, "sync: cycle failed", "error" => msg.as_str());
        let mut st = match self.load_engine_state().await {
            Ok(st) => st,
            Err(_) => return,
        };
        if st.last_error == msg {
            return;
        }
        st.last_error = msg;
        let _ = self.save_engine_state(&st).await;
    }

    // -----------------------------------------------------------------------
    // Sync-key authentication helpers
    // -----------------------------------------------------------------------

    fn reject_sync_key(&self, headers: &HeaderMap, remote: &str, reason: &str) -> ApiError {
        if !self.allow_invalid_attempt(remote) {
            return ApiError::too_many("too many invalid api keys");
        }
        crate::log_event!(
            Warn,
            "sync key rejected",
            "request_id" => request_id_from_headers(headers),
            "reason" => reason,
            "remote" => remote
        );
        ApiError::unauthorized("unauthorized")
    }

    fn allow_invalid_attempt(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut map = self.rate_limiter.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 4096 {
            map.retain(|_, b| now.duration_since(b.last) <= Duration::from_secs(60));
        }
        let bucket = map.entry(key.to_string()).or_insert_with(|| RateBucket {
            tokens: INVALID_BURST,
            last: now,
        });
        let elapsed = now.duration_since(bucket.last).as_secs_f64();
        if elapsed > 0.0 {
            bucket.tokens = (bucket.tokens + elapsed * INVALID_RATE).min(INVALID_BURST);
        }
        bucket.last = now;
        if bucket.tokens < 1.0 {
            return false;
        }
        bucket.tokens -= 1.0;
        true
    }
}

// ---------------------------------------------------------------------------
// Recording error helper
// ---------------------------------------------------------------------------

/// Log a failed outbox append with context; handlers use it so a lost
/// notification is visible without failing the user operation.
pub fn log_record_error<E: std::fmt::Display>(err: E, entity: &str, gallery_id: i64, token: &str) {
    let msg = err.to_string();
    if !msg.is_empty() {
        crate::log_event!(
            Warn,
            "sync record failed",
            "entity" => entity,
            "id" => gallery_id,
            "token" => token,
            "error" => msg.as_str()
        );
    }
}

// ---------------------------------------------------------------------------
// State storage helpers
// ---------------------------------------------------------------------------

async fn get_state(db: &Db, key: &str) -> Result<Option<String>, String> {
    let row = db
        .fetch_optional(
            "SELECT \"value\" FROM sync_state WHERE \"key\" = ?",
            vec![Arg::Text(key.to_string())],
        )
        .await
        .map_err(|e| format!("read sync state {key:?}: {e}"))?;
    Ok(row.map(|r| col_str(&r, "value")))
}

async fn set_state(db: &Db, key: &str, value: &str) -> Result<(), String> {
    let existing = db
        .fetch_optional(
            "SELECT \"value\" FROM sync_state WHERE \"key\" = ?",
            vec![Arg::Text(key.to_string())],
        )
        .await
        .map_err(|e| format!("read sync state {key:?}: {e}"))?;
    match existing {
        None => {
            db.execute(
                "INSERT INTO sync_state (\"key\", \"value\", updated_at) VALUES (?, ?, CAST(? AS TIMESTAMPTZ))",
                vec![
                    Arg::Text(key.to_string()),
                    Arg::Text(value.to_string()),
                    ts_arg(Utc::now()),
                ],
            )
            .await
            .map_err(|e| format!("write sync state {key:?}: {e}"))?;
        }
        Some(row) => {
            if col_str(&row, "value") == value {
                return Ok(());
            }
            db.execute(
                "UPDATE sync_state SET \"value\" = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE \"key\" = ?",
                vec![
                    Arg::Text(value.to_string()),
                    ts_arg(Utc::now()),
                    Arg::Text(key.to_string()),
                ],
            )
            .await
            .map_err(|e| format!("write sync state {key:?}: {e}"))?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Apply remote changes (LWW merge)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ChangeKey {
    user_id: Uuid,
    entity: String,
    gallery_id: i64,
    token: String,
}

fn change_key_of(ch: &Change) -> ChangeKey {
    ChangeKey {
        user_id: ch.user_id,
        entity: ch.entity.clone(),
        gallery_id: ch.gallery_id,
        token: ch.token.clone(),
    }
}

fn clamp_future_timestamp(t: &DateTime<Utc>) -> DateTime<Utc> {
    let limit = Utc::now() + ChronoDuration::seconds(1);
    if t > &limit {
        limit
    } else {
        *t
    }
}

async fn pending_tombstones(db: &Db) -> Result<HashMap<ChangeKey, DateTime<Utc>>, String> {
    let rows = db
        .fetch_all(
            "SELECT user_id, entity, gallery_id, token, op, CAST(changed_at AS TEXT) AS changed_at FROM sync_change ORDER BY id ASC",
            vec![],
        )
        .await
        .map_err(|e| format!("read pending tombstones: {e}"))?;
    let mut tombstones: HashMap<ChangeKey, DateTime<Utc>> = HashMap::new();
    for row in &rows {
        let k = ChangeKey {
            user_id: col_uuid(row, "user_id"),
            entity: col_str(row, "entity"),
            gallery_id: col_i64(row, "gallery_id"),
            token: col_str(row, "token"),
        };
        if col_str(row, "op") == OP_DELETE {
            let changed_at = col_time(row, "changed_at").unwrap_or_else(default_time);
            tombstones.insert(k, changed_at);
        } else {
            tombstones.remove(&k);
        }
    }
    Ok(tombstones)
}

/// Merge peer changes into the local database with per-row last-write-wins on
/// `updated_at`. `owner` is the local account private rows are written under;
/// `gallery_cache` rows stay ownerless and global. Applied changes do not
/// re-enter the outbox; callers notify the hub when `applied > 0`.
///
/// Returns `(applied, skipped)`. Invalid rows are counted as skipped rather
/// than aborting the batch.
pub async fn apply_changes(db: &Db, changes: &[Change], owner: Uuid) -> Result<(i64, i64), String> {
    let tombstones = pending_tombstones(db).await?;
    let mut applied = 0i64;
    let mut skipped = 0i64;
    for original in changes {
        let mut ch = original.clone();
        if ch.entity != ENTITY_GALLERY_CACHE {
            if owner.is_nil() {
                crate::log_event!(
                    Warn,
                    "skipping unowned sync change",
                    "entity" => ch.entity.as_str(),
                    "gallery_id" => ch.gallery_id,
                    "token" => ch.token.as_str()
                );
                skipped += 1;
                continue;
            }
            ch.user_id = owner;
        }
        // A pending local deletion outranks an older incoming row.
        if ch.op == OP_UPSERT {
            if let Some(ref row) = ch.row {
                if let Some(deleted_at) = tombstones.get(&change_key_of(&ch)) {
                    let updated_at = clamp_future_timestamp(&row.updated_at);
                    if deleted_at > &updated_at {
                        skipped += 1;
                        continue;
                    }
                }
            }
        }
        match apply_change(db, ch).await {
            Ok(true) => applied += 1,
            Ok(false) => skipped += 1,
            Err(e) => return Err(e),
        }
    }
    Ok((applied, skipped))
}

async fn apply_change(db: &Db, mut ch: Change) -> Result<bool, String> {
    // Clamp peer timestamps so a clock far in the future cannot win every
    // future LWW comparison.
    if let Some(ref mut row) = ch.row {
        let updated = clamp_future_timestamp(&row.updated_at);
        row.updated_at = updated;
        let created = clamp_future_timestamp(&row.created_at);
        row.created_at = created;
    }
    if let Some(ref deleted_at) = ch.deleted_at {
        let clamped = clamp_future_timestamp(deleted_at);
        ch.deleted_at = Some(clamped);
    }
    match ch.entity.as_str() {
        ENTITY_READING_PROGRESS => apply_reading_progress(db, ch).await,
        ENTITY_BOOKSHELF => apply_bookshelf(db, ch).await,
        ENTITY_GALLERY_CACHE => apply_gallery_cache(db, ch).await,
        // Unknown entities are skipped, not fatal: a newer peer may replicate
        // tables this instance does not know about yet.
        _ => Ok(false),
    }
}

fn valid_progress_row(row: &Row) -> bool {
    row.current_page >= 0 && !row.progress.is_nan() && row.progress >= 0.0 && row.progress <= 1.0
}

async fn apply_reading_progress(db: &Db, ch: Change) -> Result<bool, String> {
    let is_delete = ch.op == OP_DELETE;
    if !is_delete {
        match ch.row {
            Some(ref row) => {
                if !valid_progress_row(row) {
                    crate::log_event!(
                        Warn,
                        "skipping invalid sync change",
                        "entity" => ch.entity.as_str(),
                        "gallery_id" => ch.gallery_id,
                        "token" => ch.token.as_str(),
                        "error" => "reading progress validation failed"
                    );
                    return Ok(false);
                }
            }
            None => return Ok(false),
        }
    }

    let existing = db
        .fetch_optional(
            "SELECT CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE user_id = ? AND gallery_id = ? AND token = ? LIMIT 1",
            vec![
                Arg::Blob(uuid_blob(ch.user_id)),
                Arg::Int(ch.gallery_id),
                Arg::Text(ch.token.clone()),
            ],
        )
        .await
        .map_err(|e| format!("read reading progress: {e}"))?;

    let existing_updated = existing
        .as_ref()
        .and_then(|r| col_time(r, "updated_at"))
        .unwrap_or_else(default_time);

    if is_delete {
        if existing.is_none() {
            return Ok(false);
        }
        let Some(deleted_at) = ch.deleted_at.as_ref() else {
            return Ok(false);
        };
        if !deleted_at.gt(&existing_updated) {
            return Ok(false);
        }
        db.execute(
            "DELETE FROM reading_progress WHERE user_id = ? AND gallery_id = ? AND token = ?",
            vec![
                Arg::Blob(uuid_blob(ch.user_id)),
                Arg::Int(ch.gallery_id),
                Arg::Text(ch.token.clone()),
            ],
        )
        .await
        .map_err(|e| format!("delete reading progress: {e}"))?;
        return Ok(true);
    }

    let row = match ch.row {
        Some(ref r) => r,
        None => return Ok(false),
    };
    if existing.is_none() {
        db.execute(
            "INSERT INTO reading_progress (id, user_id, gallery_id, token, current_page, progress, completed, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
            vec![
                Arg::Blob(uuid_blob(Uuid::now_v7())),
                Arg::Blob(uuid_blob(ch.user_id)),
                Arg::Int(ch.gallery_id),
                Arg::Text(ch.token.clone()),
                Arg::Int(row.current_page),
                Arg::Float(row.progress),
                Arg::Bool(row.completed),
                ts_arg(row.created_at),
                ts_arg(row.updated_at),
            ],
        )
        .await
        .map_err(|e| format!("create reading progress: {e}"))?;
        return Ok(true);
    }
    if !row.updated_at.gt(&existing_updated) {
        return Ok(false);
    }
    db.execute(
        "UPDATE reading_progress SET current_page = ?, progress = ?, completed = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ? AND gallery_id = ? AND token = ?",
        vec![
            Arg::Int(row.current_page),
            Arg::Float(row.progress),
            Arg::Bool(row.completed),
            ts_arg(row.updated_at),
            Arg::Blob(uuid_blob(ch.user_id)),
            Arg::Int(ch.gallery_id),
            Arg::Text(ch.token.clone()),
        ],
    )
    .await
    .map_err(|e| format!("update reading progress: {e}"))?;
    Ok(true)
}

async fn apply_bookshelf(db: &Db, ch: Change) -> Result<bool, String> {
    let existing = db
        .fetch_optional(
            "SELECT CAST(updated_at AS TEXT) AS updated_at FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ? LIMIT 1",
            vec![
                Arg::Blob(uuid_blob(ch.user_id)),
                Arg::Int(ch.gallery_id),
                Arg::Text(ch.token.clone()),
            ],
        )
        .await
        .map_err(|e| format!("read bookshelf: {e}"))?;

    let existing_updated = existing
        .as_ref()
        .and_then(|r| col_time(r, "updated_at"))
        .unwrap_or_else(default_time);

    if ch.op == OP_DELETE {
        if existing.is_none() {
            return Ok(false);
        }
        let Some(deleted_at) = ch.deleted_at.as_ref() else {
            return Ok(false);
        };
        if !deleted_at.gt(&existing_updated) {
            return Ok(false);
        }
        db.execute(
            "DELETE FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ?",
            vec![
                Arg::Blob(uuid_blob(ch.user_id)),
                Arg::Int(ch.gallery_id),
                Arg::Text(ch.token.clone()),
            ],
        )
        .await
        .map_err(|e| format!("delete bookshelf: {e}"))?;
        return Ok(true);
    }

    let row = match ch.row {
        Some(ref r) => r,
        None => return Ok(false),
    };
    if existing.is_none() {
        db.execute(
            "INSERT INTO bookshelf (id, user_id, gallery_id, token, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
            vec![
                Arg::Blob(uuid_blob(Uuid::now_v7())),
                Arg::Blob(uuid_blob(ch.user_id)),
                Arg::Int(ch.gallery_id),
                Arg::Text(ch.token.clone()),
                ts_arg(row.created_at),
                ts_arg(row.updated_at),
            ],
        )
        .await
        .map_err(|e| format!("create bookshelf: {e}"))?;
        return Ok(true);
    }
    if !row.updated_at.gt(&existing_updated) {
        return Ok(false);
    }
    db.execute(
        "UPDATE bookshelf SET updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ? AND gallery_id = ? AND token = ?",
        vec![
            ts_arg(row.updated_at),
            Arg::Blob(uuid_blob(ch.user_id)),
            Arg::Int(ch.gallery_id),
            Arg::Text(ch.token.clone()),
        ],
    )
    .await
    .map_err(|e| format!("update bookshelf: {e}"))?;
    Ok(true)
}

async fn apply_gallery_cache(db: &Db, ch: Change) -> Result<bool, String> {
    let existing = db
        .fetch_optional(
            "SELECT CAST(updated_at AS TEXT) AS updated_at FROM gallery_cache WHERE gallery_id = ? AND token = ? LIMIT 1",
            vec![Arg::Int(ch.gallery_id), Arg::Text(ch.token.clone())],
        )
        .await
        .map_err(|e| format!("read gallery cache: {e}"))?;

    let existing_updated = existing
        .as_ref()
        .and_then(|r| col_time(r, "updated_at"))
        .unwrap_or_else(default_time);

    if ch.op == OP_DELETE {
        if existing.is_none() {
            return Ok(false);
        }
        let Some(deleted_at) = ch.deleted_at.as_ref() else {
            return Ok(false);
        };
        if !deleted_at.gt(&existing_updated) {
            return Ok(false);
        }
        db.execute(
            "DELETE FROM gallery_cache WHERE gallery_id = ? AND token = ?",
            vec![Arg::Int(ch.gallery_id), Arg::Text(ch.token.clone())],
        )
        .await
        .map_err(|e| format!("delete gallery cache: {e}"))?;
        return Ok(true);
    }

    let row = match ch.row {
        Some(ref r) => r,
        None => return Ok(false),
    };

    if existing.is_none() {
        let tags_json = serde_json::to_value(&row.tags).unwrap_or_else(|_| serde_json::json!([]));
        let pages_json = serde_json::to_value(&row.pages).unwrap_or_else(|_| serde_json::json!([]));
        let thumbs_json =
            serde_json::to_value(&row.thumbnails).unwrap_or_else(|_| serde_json::json!([]));
        db.execute(
            "INSERT INTO gallery_cache (gallery_id, token, created_at, title, title_jpn, category, thumbnail, page_count, rating, rating_count, uploader, posted, posted_at, language, translated, file_size, favorited, expunged, tags, pages, thumbnails, meta_fetched_at, details_fetched_at, pages_fetched_at, thumbnail_fetched_at, updated_at) VALUES (?, ?, CAST(? AS TIMESTAMPTZ), ?, ?, ?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), ?, ?, ?, ?, ?, CAST(? AS JSONB), CAST(? AS JSONB), CAST(? AS JSONB), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
            vec![
                Arg::Int(ch.gallery_id),
                Arg::Text(ch.token.clone()),
                ts_arg(row.created_at),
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
                json_arg(&tags_json),
                json_arg(&pages_json),
                json_arg(&thumbs_json),
                opt_ts_arg(row.meta_fetched_at),
                opt_ts_arg(row.details_fetched_at),
                opt_ts_arg(row.pages_fetched_at),
                opt_ts_arg(row.thumbnail_fetched_at),
                ts_arg(row.updated_at),
            ],
        )
        .await
        .map_err(|e| format!("create gallery cache: {e}"))?;
        return Ok(true);
    }

    if !row.updated_at.gt(&existing_updated) {
        return Ok(false);
    }

    // Winning row merges field-wise: empty/zero/nil incoming values never
    // blank a field already stored.
    let mut sets: Vec<String> = vec!["updated_at = CAST(? AS TIMESTAMPTZ)".to_string()];
    let mut args: Vec<Arg> = vec![ts_arg(row.updated_at)];
    if !row.title.is_empty() {
        sets.push("title = ?".to_string());
        args.push(Arg::Text(row.title.clone()));
    }
    if !row.title_jpn.is_empty() {
        sets.push("title_jpn = ?".to_string());
        args.push(Arg::Text(row.title_jpn.clone()));
    }
    if !row.category.is_empty() {
        sets.push("category = ?".to_string());
        args.push(Arg::Text(row.category.clone()));
    }
    if !row.thumbnail.is_empty() {
        sets.push("thumbnail = ?".to_string());
        args.push(Arg::Text(row.thumbnail.clone()));
    }
    if row.page_count != 0 {
        sets.push("page_count = ?".to_string());
        args.push(Arg::Int(row.page_count));
    }
    if row.rating != 0.0 {
        sets.push("rating = ?".to_string());
        args.push(Arg::Float(row.rating));
    }
    if row.rating_count != 0 {
        sets.push("rating_count = ?".to_string());
        args.push(Arg::Int(row.rating_count));
    }
    if !row.uploader.is_empty() {
        sets.push("uploader = ?".to_string());
        args.push(Arg::Text(row.uploader.clone()));
    }
    if !row.posted.is_empty() {
        sets.push("posted = ?".to_string());
        args.push(Arg::Text(row.posted.clone()));
    }
    if let Some(ref posted_at) = row.posted_at {
        sets.push("posted_at = CAST(? AS TIMESTAMPTZ)".to_string());
        args.push(ts_arg(*posted_at));
    }
    if !row.language.is_empty() {
        sets.push("language = ?".to_string());
        args.push(Arg::Text(row.language.clone()));
    }
    if row.translated {
        sets.push("translated = ?".to_string());
        args.push(Arg::Bool(true));
    }
    if !row.file_size.is_empty() {
        sets.push("file_size = ?".to_string());
        args.push(Arg::Text(row.file_size.clone()));
    }
    if row.favorited != 0 {
        sets.push("favorited = ?".to_string());
        args.push(Arg::Int(row.favorited));
    }
    if row.expunged {
        sets.push("expunged = ?".to_string());
        args.push(Arg::Bool(true));
    }
    if !row.tags.is_empty() {
        sets.push("tags = CAST(? AS JSONB)".to_string());
        let v = serde_json::to_value(&row.tags).unwrap_or_else(|_| serde_json::json!([]));
        args.push(json_arg(&v));
    }
    if !row.pages.is_empty() {
        sets.push("pages = CAST(? AS JSONB)".to_string());
        let v = serde_json::to_value(&row.pages).unwrap_or_else(|_| serde_json::json!([]));
        args.push(json_arg(&v));
    }
    if !row.thumbnails.is_empty() {
        sets.push("thumbnails = CAST(? AS JSONB)".to_string());
        let v = serde_json::to_value(&row.thumbnails).unwrap_or_else(|_| serde_json::json!([]));
        args.push(json_arg(&v));
    }
    if let Some(ref t) = row.meta_fetched_at {
        sets.push("meta_fetched_at = CAST(? AS TIMESTAMPTZ)".to_string());
        args.push(ts_arg(*t));
    }
    if let Some(ref t) = row.details_fetched_at {
        sets.push("details_fetched_at = CAST(? AS TIMESTAMPTZ)".to_string());
        args.push(ts_arg(*t));
    }
    if let Some(ref t) = row.pages_fetched_at {
        sets.push("pages_fetched_at = CAST(? AS TIMESTAMPTZ)".to_string());
        args.push(ts_arg(*t));
    }
    if let Some(ref t) = row.thumbnail_fetched_at {
        sets.push("thumbnail_fetched_at = CAST(? AS TIMESTAMPTZ)".to_string());
        args.push(ts_arg(*t));
    }
    args.push(Arg::Int(ch.gallery_id));
    args.push(Arg::Text(ch.token.clone()));
    let sql = format!(
        "UPDATE gallery_cache SET {} WHERE gallery_id = ? AND token = ?",
        sets.join(", ")
    );
    db.execute(&sql, args)
        .await
        .map_err(|e| format!("update gallery cache: {e}"))?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Snapshot export, delta reads, outbox pruning
// ---------------------------------------------------------------------------

const GALLERY_CACHE_SELECT_COLS: &str = "gallery_id, token, CAST(created_at AS TEXT) AS created_at, title, title_jpn, category, thumbnail, page_count, rating, rating_count, uploader, posted, CAST(posted_at AS TEXT) AS posted_at, language, CASE WHEN translated THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS translated, file_size, favorited, CASE WHEN expunged THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS expunged, COALESCE(CAST(tags AS TEXT), '') AS tags, COALESCE(CAST(pages AS TEXT), '') AS pages, COALESCE(CAST(thumbnails AS TEXT), '') AS thumbnails, CAST(meta_fetched_at AS TEXT) AS meta_fetched_at, CAST(details_fetched_at AS TEXT) AS details_fetched_at, CAST(pages_fetched_at AS TEXT) AS pages_fetched_at, CAST(thumbnail_fetched_at AS TEXT) AS thumbnail_fetched_at, CAST(updated_at AS TEXT) AS updated_at";

fn wire_row_from_gallery_row(row: &AnyRow) -> Row {
    let tags: Vec<Tag> = serde_json::from_value(col_json(row, "tags")).unwrap_or_default();
    let pages: Vec<String> = serde_json::from_value(col_json(row, "pages")).unwrap_or_default();
    let thumbs: Vec<GalleryPageThumb> =
        serde_json::from_value(col_json(row, "thumbnails")).unwrap_or_default();
    Row {
        gallery_id: None,
        token: None,
        current_page: 0,
        progress: 0.0,
        completed: false,
        created_at: col_time(row, "created_at").unwrap_or_else(default_time),
        updated_at: col_time(row, "updated_at").unwrap_or_else(default_time),
        title: col_str(row, "title"),
        title_jpn: col_str(row, "title_jpn"),
        category: col_str(row, "category"),
        thumbnail: col_str(row, "thumbnail"),
        page_count: col_i64(row, "page_count"),
        rating: col_f64(row, "rating"),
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
    }
}

/// Export one account's private rows plus the shared gallery cache as upsert
/// changes (bootstrap transfer).
pub async fn export_snapshot(db: &Db, owner: Uuid) -> Result<Vec<Change>, String> {
    let progress_rows = db
        .fetch_all(
            "SELECT user_id, gallery_id, token, current_page, progress, CASE WHEN completed THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS completed, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE user_id = ? ORDER BY gallery_id, token",
            vec![Arg::Blob(uuid_blob(owner))],
        )
        .await
        .map_err(|e| format!("export reading progress: {e}"))?;
    let bookshelf_rows = db
        .fetch_all(
            "SELECT user_id, gallery_id, token, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM bookshelf WHERE user_id = ? ORDER BY gallery_id, token",
            vec![Arg::Blob(uuid_blob(owner))],
        )
        .await
        .map_err(|e| format!("export bookshelf: {e}"))?;
    let cache_sql =
        format!("SELECT {GALLERY_CACHE_SELECT_COLS} FROM gallery_cache ORDER BY gallery_id, token");
    let cache_rows = db
        .fetch_all(&cache_sql, vec![])
        .await
        .map_err(|e| format!("export gallery cache: {e}"))?;

    let mut changes =
        Vec::with_capacity(progress_rows.len() + bookshelf_rows.len() + cache_rows.len());
    for row in &progress_rows {
        changes.push(Change {
            user_id: col_uuid(row, "user_id"),
            entity: ENTITY_READING_PROGRESS.to_string(),
            gallery_id: col_i64(row, "gallery_id"),
            token: col_str(row, "token"),
            op: OP_UPSERT.to_string(),
            deleted_at: None,
            row: Some(Row {
                current_page: col_i64(row, "current_page"),
                progress: col_f64(row, "progress"),
                completed: col_bool(row, "completed"),
                created_at: col_time(row, "created_at").unwrap_or_else(default_time),
                updated_at: col_time(row, "updated_at").unwrap_or_else(default_time),
                ..Row::default()
            }),
        });
    }
    for row in &bookshelf_rows {
        changes.push(Change {
            user_id: col_uuid(row, "user_id"),
            entity: ENTITY_BOOKSHELF.to_string(),
            gallery_id: col_i64(row, "gallery_id"),
            token: col_str(row, "token"),
            op: OP_UPSERT.to_string(),
            deleted_at: None,
            row: Some(Row {
                created_at: col_time(row, "created_at").unwrap_or_else(default_time),
                updated_at: col_time(row, "updated_at").unwrap_or_else(default_time),
                ..Row::default()
            }),
        });
    }
    for row in &cache_rows {
        changes.push(Change {
            user_id: Uuid::nil(),
            entity: ENTITY_GALLERY_CACHE.to_string(),
            gallery_id: col_i64(row, "gallery_id"),
            token: col_str(row, "token"),
            op: OP_UPSERT.to_string(),
            deleted_at: None,
            row: Some(wire_row_from_gallery_row(row)),
        });
    }
    Ok(changes)
}

/// Current instance-wide outbox maximum (0 when empty).
pub async fn max_outbox_id(db: &Db) -> Result<i64, String> {
    let row = db
        .fetch_one(
            "SELECT COALESCE(MAX(id), 0) AS max_id FROM sync_change",
            vec![],
        )
        .await
        .map_err(|e| format!("read outbox max id: {e}"))?;
    Ok(col_i64(&row, "max_id"))
}

#[derive(Debug, Clone)]
struct OutboxEntry {
    user_id: Uuid,
    entity: String,
    gallery_id: i64,
    token: String,
    op: String,
    changed_at: DateTime<Utc>,
}

async fn fetch_rows(db: &Db, keys: &[ChangeKey]) -> Result<HashMap<ChangeKey, Row>, String> {
    let mut out: HashMap<ChangeKey, Row> = HashMap::new();

    let progress_keys: Vec<ChangeKey> = keys
        .iter()
        .filter(|k| k.entity == ENTITY_READING_PROGRESS)
        .cloned()
        .collect();
    if !progress_keys.is_empty() {
        let wanted: HashSet<ChangeKey> = progress_keys.iter().cloned().collect();
        let mut users: Vec<Uuid> = Vec::new();
        let mut seen_users: HashSet<Uuid> = HashSet::new();
        let mut ids: Vec<i64> = Vec::new();
        let mut seen_ids: HashSet<i64> = HashSet::new();
        for k in &progress_keys {
            if seen_users.insert(k.user_id) {
                users.push(k.user_id);
            }
            if seen_ids.insert(k.gallery_id) {
                ids.push(k.gallery_id);
            }
        }
        let user_ph = vec!["?"; users.len()].join(", ");
        let id_ph = vec!["?"; ids.len()].join(", ");
        let mut args: Vec<Arg> = Vec::with_capacity(users.len() + ids.len());
        for u in &users {
            args.push(Arg::Blob(uuid_blob(*u)));
        }
        for id in &ids {
            args.push(Arg::Int(*id));
        }
        let sql = format!(
            "SELECT user_id, gallery_id, token, current_page, progress, CASE WHEN completed THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS completed, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE user_id IN ({user_ph}) AND gallery_id IN ({id_ph})"
        );
        let rows = db
            .fetch_all(&sql, args)
            .await
            .map_err(|e| format!("fetch reading progress: {e}"))?;
        for r in &rows {
            let k = ChangeKey {
                user_id: col_uuid(r, "user_id"),
                entity: ENTITY_READING_PROGRESS.to_string(),
                gallery_id: col_i64(r, "gallery_id"),
                token: col_str(r, "token"),
            };
            if !wanted.contains(&k) {
                continue;
            }
            out.insert(
                k,
                Row {
                    current_page: col_i64(r, "current_page"),
                    progress: col_f64(r, "progress"),
                    completed: col_bool(r, "completed"),
                    created_at: col_time(r, "created_at").unwrap_or_else(default_time),
                    updated_at: col_time(r, "updated_at").unwrap_or_else(default_time),
                    ..Row::default()
                },
            );
        }
    }

    let bookshelf_keys: Vec<ChangeKey> = keys
        .iter()
        .filter(|k| k.entity == ENTITY_BOOKSHELF)
        .cloned()
        .collect();
    if !bookshelf_keys.is_empty() {
        let wanted: HashSet<ChangeKey> = bookshelf_keys.iter().cloned().collect();
        let mut users: Vec<Uuid> = Vec::new();
        let mut seen_users: HashSet<Uuid> = HashSet::new();
        let mut ids: Vec<i64> = Vec::new();
        let mut seen_ids: HashSet<i64> = HashSet::new();
        for k in &bookshelf_keys {
            if seen_users.insert(k.user_id) {
                users.push(k.user_id);
            }
            if seen_ids.insert(k.gallery_id) {
                ids.push(k.gallery_id);
            }
        }
        let user_ph = vec!["?"; users.len()].join(", ");
        let id_ph = vec!["?"; ids.len()].join(", ");
        let mut args: Vec<Arg> = Vec::with_capacity(users.len() + ids.len());
        for u in &users {
            args.push(Arg::Blob(uuid_blob(*u)));
        }
        for id in &ids {
            args.push(Arg::Int(*id));
        }
        let sql = format!(
            "SELECT user_id, gallery_id, token, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM bookshelf WHERE user_id IN ({user_ph}) AND gallery_id IN ({id_ph})"
        );
        let rows = db
            .fetch_all(&sql, args)
            .await
            .map_err(|e| format!("fetch bookshelf: {e}"))?;
        for r in &rows {
            let k = ChangeKey {
                user_id: col_uuid(r, "user_id"),
                entity: ENTITY_BOOKSHELF.to_string(),
                gallery_id: col_i64(r, "gallery_id"),
                token: col_str(r, "token"),
            };
            if !wanted.contains(&k) {
                continue;
            }
            out.insert(
                k,
                Row {
                    created_at: col_time(r, "created_at").unwrap_or_else(default_time),
                    updated_at: col_time(r, "updated_at").unwrap_or_else(default_time),
                    ..Row::default()
                },
            );
        }
    }

    let cache_keys: Vec<ChangeKey> = keys
        .iter()
        .filter(|k| k.entity == ENTITY_GALLERY_CACHE)
        .cloned()
        .collect();
    if !cache_keys.is_empty() {
        let mut wanted: HashMap<(i64, String), Vec<ChangeKey>> = HashMap::new();
        let mut ids: Vec<i64> = Vec::new();
        let mut seen_ids: HashSet<i64> = HashSet::new();
        for k in &cache_keys {
            wanted
                .entry((k.gallery_id, k.token.clone()))
                .or_default()
                .push(k.clone());
            if seen_ids.insert(k.gallery_id) {
                ids.push(k.gallery_id);
            }
        }
        let id_ph = vec!["?"; ids.len()].join(", ");
        let args: Vec<Arg> = ids.iter().map(|id| Arg::Int(*id)).collect();
        let sql = format!(
            "SELECT {GALLERY_CACHE_SELECT_COLS} FROM gallery_cache WHERE gallery_id IN ({id_ph})"
        );
        let rows = db
            .fetch_all(&sql, args)
            .await
            .map_err(|e| format!("fetch gallery cache: {e}"))?;
        for r in &rows {
            let gid = col_i64(r, "gallery_id");
            let token = col_str(r, "token");
            if let Some(keys_for_ref) = wanted.get(&(gid, token)) {
                let row = wire_row_from_gallery_row(r);
                for k in keys_for_ref {
                    out.insert(k.clone(), row.clone());
                }
            }
        }
    }

    Ok(out)
}

/// Convert outbox entries with `id > cursor` into wire changes. Upserts are
/// resolved against the current rows (coalescing rapid updates); entries whose
/// row vanished are downgraded to tombstones. Returns the changes and the
/// current outbox maximum.
pub async fn read_changes_since(
    db: &Db,
    cursor: i64,
    owner: Uuid,
) -> Result<(Vec<Change>, i64), String> {
    let max_id = max_outbox_id(db).await?;
    let rows = db
        .fetch_all(
            "SELECT user_id, entity, gallery_id, token, op, CAST(changed_at AS TEXT) AS changed_at FROM sync_change WHERE id > ? AND (user_id = ? OR user_id = ?) ORDER BY id ASC",
            vec![
                Arg::Int(cursor),
                Arg::Blob(uuid_blob(owner)),
                Arg::Blob(uuid_blob(Uuid::nil())),
            ],
        )
        .await
        .map_err(|e| format!("read outbox: {e}"))?;
    if rows.is_empty() {
        return Ok((Vec::new(), max_id));
    }

    // Coalesce per record: the last entry wins.
    let mut latest: HashMap<ChangeKey, OutboxEntry> = HashMap::with_capacity(rows.len());
    let mut order: Vec<ChangeKey> = Vec::new();
    for row in &rows {
        let entry = OutboxEntry {
            user_id: col_uuid(row, "user_id"),
            entity: col_str(row, "entity"),
            gallery_id: col_i64(row, "gallery_id"),
            token: col_str(row, "token"),
            op: col_str(row, "op"),
            changed_at: col_time(row, "changed_at").unwrap_or_else(default_time),
        };
        let k = ChangeKey {
            user_id: entry.user_id,
            entity: entry.entity.clone(),
            gallery_id: entry.gallery_id,
            token: entry.token.clone(),
        };
        if !latest.contains_key(&k) {
            order.push(k.clone());
        }
        latest.insert(k, entry);
    }

    let current_rows = fetch_rows(db, &order).await?;
    let mut changes = Vec::with_capacity(order.len());
    for k in &order {
        let entry = &latest[k];
        if entry.op == OP_DELETE {
            changes.push(Change {
                user_id: entry.user_id,
                entity: entry.entity.clone(),
                gallery_id: entry.gallery_id,
                token: entry.token.clone(),
                op: OP_DELETE.to_string(),
                deleted_at: Some(entry.changed_at),
                row: None,
            });
            continue;
        }
        match current_rows.get(k) {
            Some(row) => changes.push(Change {
                user_id: entry.user_id,
                entity: entry.entity.clone(),
                gallery_id: entry.gallery_id,
                token: entry.token.clone(),
                op: OP_UPSERT.to_string(),
                deleted_at: None,
                row: Some(row.clone()),
            }),
            None => changes.push(Change {
                user_id: entry.user_id,
                entity: entry.entity.clone(),
                gallery_id: entry.gallery_id,
                token: entry.token.clone(),
                op: OP_DELETE.to_string(),
                deleted_at: Some(entry.changed_at),
                row: None,
            }),
        }
    }
    Ok((changes, max_id))
}

/// Return everything a peer needs on the first exchange of a sync epoch: the
/// full live snapshot plus outbox tombstones not superseded by a live row.
/// The watermark is read before the export so rows written during collection
/// keep a higher outbox id and are pushed next cycle.
pub async fn bootstrap_changes(db: &Db, owner: Uuid) -> Result<(Vec<Change>, i64), String> {
    let watermark = max_outbox_id(db).await?;
    let mut changes = export_snapshot(db, owner).await?;
    let (deltas, _) = read_changes_since(db, 0, owner).await?;

    let live: HashSet<ChangeKey> = changes.iter().map(change_key_of).collect();
    for ch in deltas {
        if ch.op != OP_DELETE {
            continue;
        }
        if live.contains(&change_key_of(&ch)) {
            // The row exists again; replaying an older tombstone would erase it.
            continue;
        }
        changes.push(ch);
    }
    Ok((changes, watermark))
}

/// Prune acknowledged outbox entries up to `cursor`. The shared
/// `gallery_cache` stream (`user_id = nil`) is only pruned when `prune_shared`
/// is true (reserved for administrator/instance-wide exchanges).
pub async fn prune_outbox(
    db: &Db,
    cursor: i64,
    owner: Uuid,
    prune_shared: bool,
) -> Result<(), String> {
    if cursor <= 0 {
        return Ok(());
    }
    if prune_shared {
        db.execute(
            "DELETE FROM sync_change WHERE id <= ? AND (user_id = ? OR user_id = ?)",
            vec![
                Arg::Int(cursor),
                Arg::Blob(uuid_blob(owner)),
                Arg::Blob(uuid_blob(Uuid::nil())),
            ],
        )
        .await
        .map_err(|e| format!("prune outbox: {e}"))?;
    } else {
        db.execute(
            "DELETE FROM sync_change WHERE id <= ? AND user_id = ?",
            vec![Arg::Int(cursor), Arg::Blob(uuid_blob(owner))],
        )
        .await
        .map_err(|e| format!("prune outbox: {e}"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Time / encoding helpers
// ---------------------------------------------------------------------------

fn default_time() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(0, 0).unwrap_or_else(Utc::now)
}

fn de_time_or_default<'de, D>(deserializer: D) -> Result<DateTime<Utc>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<DateTime<Utc>>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_else(default_time))
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

fn parse_go_bool(raw: &str) -> bool {
    matches!(raw, "1" | "t" | "T" | "TRUE" | "true" | "True")
}

fn has_http_scheme(u: &str) -> bool {
    u.starts_with("http://") || u.starts_with("https://")
}

fn request_id_from_headers(headers: &HeaderMap) -> String {
    headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
        .unwrap_or_default()
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, value) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return None;
    }
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    Some(value.to_string())
}

fn rate_limit_key(headers: &HeaderMap) -> String {
    if let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        if let Some(first) = v.split(',').next() {
            let t = first.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    if let Some(v) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
        let t = v.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    "remote".to_string()
}

/// Remove `user:password@` userinfo from URLs embedded in an error message
/// (reqwest errors include the request URL; it may carry credentials).
fn redact_url_password(msg: &str) -> String {
    let bytes = msg.as_bytes();
    let mut out = String::with_capacity(msg.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"://") {
            out.push_str("://");
            i += 3;
            let rest = &msg[i..];
            let end = rest
                .find(|c: char| {
                    c == '/'
                        || c == '?'
                        || c == '#'
                        || c == ')'
                        || c == ','
                        || c == '"'
                        || c.is_whitespace()
                })
                .unwrap_or(rest.len());
            let authority = &rest[..end];
            if let Some(at) = authority.rfind('@') {
                out.push_str("***@");
                out.push_str(&authority[at + 1..]);
            } else {
                out.push_str(authority);
            }
            i += end;
        } else {
            let ch = msg[i..].chars().next().unwrap_or('\u{fffd}');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_blank_body(body: &[u8]) -> bool {
    body.iter().all(|b| b.is_ascii_whitespace())
}

// ---------------------------------------------------------------------------
// Sync key authentication
// ---------------------------------------------------------------------------

struct SyncIdentity {
    user_id: Uuid,
    role: String,
}

async fn authenticate_sync_key(
    svc: &SyncService,
    headers: &HeaderMap,
) -> Result<SyncIdentity, ApiError> {
    let remote = rate_limit_key(headers);
    let raw = match bearer_token(headers) {
        Some(t) => t,
        None => return Err(svc.reject_sync_key(headers, &remote, "missing bearer key")),
    };
    let prefix: String = raw.chars().take(12).collect();
    let hash = crate::crypto::token_hash(&raw);

    let rows = svc
        .db
        .fetch_all(
            "SELECT id, user_id, key_hash, CAST(expires_at AS TEXT) AS expires_at FROM user_sync_key WHERE key_prefix = ? AND status = ?",
            vec![Arg::Text(prefix), Arg::Text(STATUS_ACTIVE.to_string())],
        )
        .await
        .map_err(|_| svc.reject_sync_key(headers, &remote, "key lookup failed"))?;

    let mut matched: Option<(Uuid, Uuid, Option<DateTime<Utc>>)> = None;
    for row in &rows {
        let stored_hash = col_str(row, "key_hash");
        if crate::crypto::constant_time_eq(stored_hash.as_bytes(), hash.as_bytes()) {
            matched = Some((
                col_uuid(row, "id"),
                col_uuid(row, "user_id"),
                col_time(row, "expires_at"),
            ));
            break;
        }
    }
    let (key_id, user_id, expires_at) = match matched {
        Some(m) => m,
        None => return Err(svc.reject_sync_key(headers, &remote, "key not found")),
    };
    let now = Utc::now();
    if let Some(expires_at) = expires_at {
        if !expires_at.gt(&now) {
            return Err(svc.reject_sync_key(headers, &remote, "key expired"));
        }
    }

    let user = svc
        .db
        .fetch_optional(
            "SELECT role, username, status FROM users WHERE id = ?",
            vec![Arg::Blob(uuid_blob(user_id))],
        )
        .await
        .map_err(|_| svc.reject_sync_key(headers, &remote, "user disabled or missing"))?;
    let user = match user {
        Some(u) => u,
        None => return Err(svc.reject_sync_key(headers, &remote, "user disabled or missing")),
    };
    if col_str(&user, "status") != STATUS_ACTIVE {
        return Err(svc.reject_sync_key(headers, &remote, "user disabled or missing"));
    }

    // Best-effort usage bookkeeping; auth already succeeded.
    let _ = svc
        .db
        .execute(
            "UPDATE user_sync_key SET last_used_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?",
            vec![ts_arg(now), Arg::Blob(uuid_blob(key_id))],
        )
        .await;

    Ok(SyncIdentity {
        user_id,
        role: col_str(&user, "role"),
    })
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

fn sse_response(rx: mpsc::Receiver<Result<Event, Infallible>>) -> Response {
    let stream = ReceiverStream::new(rx);
    let mut resp = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(HEARTBEAT_INTERVAL).text("ping"))
        .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp.headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    resp.headers_mut().insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    resp
}

/// Local change notifications for frontends (JWT protected by the app
/// router). Sends an initial `data: {}` and one on every coalesced change.
async fn handle_local_events(State(state): State<SharedState>) -> Response {
    let mut rx = state.sync.hub.subscribe_local();
    let (tx, out_rx) = mpsc::channel::<Result<Event, Infallible>>(16);
    let _ = tx.try_send(Ok(Event::default().data("{}")));
    tokio::spawn(async move {
        loop {
            if rx.changed().await.is_err() {
                break;
            }
            if tx.send(Ok(Event::default().data("{}"))).await.is_err() {
                break;
            }
        }
    });
    sse_response(out_rx)
}

/// Host-side peer event stream. Sends the current outbox cursor immediately
/// and again whenever the outbox gains entries.
async fn handle_peer_events(State(state): State<SharedState>, headers: HeaderMap) -> ApiResult {
    if !state.cfg.sync.enabled {
        return Err(ApiError::not_found("not found"));
    }
    let identity = authenticate_sync_key(&state.sync, &headers).await?;
    crate::log_event!(
        Info,
        "sync events connected",
        "request_id" => request_id_from_headers(&headers),
        "user_id" => identity.user_id.to_string()
    );

    let mut rx = state.sync.hub.subscribe_peer();
    let svc = state.sync.clone();
    let (tx, out_rx) = mpsc::channel::<Result<Event, Infallible>>(16);
    if let Ok(cursor) = max_outbox_id(&svc.db).await {
        let payload = serde_json::json!({ "cursor": cursor }).to_string();
        let _ = tx.try_send(Ok(Event::default().data(payload)));
    }
    tokio::spawn(async move {
        loop {
            if rx.changed().await.is_err() {
                break;
            }
            match max_outbox_id(&svc.db).await {
                Ok(cursor) => {
                    let payload = serde_json::json!({ "cursor": cursor }).to_string();
                    if tx.send(Ok(Event::default().data(payload))).await.is_err() {
                        break;
                    }
                }
                Err(_) => continue,
            }
        }
    });
    Ok(sse_response(out_rx))
}

async fn handle_push(
    State(state): State<SharedState>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    if !state.cfg.sync.enabled {
        return Err(ApiError::not_found("not found"));
    }
    let identity = authenticate_sync_key(&state.sync, &headers).await?;
    let req: PushRequest = parse_json_body(&body, 16 << 20)?;
    let changes_in = req.changes.len();

    let owner = identity.user_id;
    let mut rejected_shared = 0i64;
    let incoming: Vec<Change> = if identity.role == ROLE_ADMIN {
        req.changes
    } else {
        let mut filtered = Vec::new();
        for ch in req.changes {
            if ch.entity == ENTITY_GALLERY_CACHE {
                rejected_shared += 1;
            } else {
                filtered.push(ch);
            }
        }
        filtered
    };

    let (applied, mut skipped) = apply_changes(&state.db, &incoming, owner)
        .await
        .map_err(|e| {
            crate::log_event!(Error, "apply sync changes failed", "error" => e.as_str());
            ApiError::internal("apply changes failed")
        })?;
    skipped += rejected_shared;
    if applied > 0 {
        state.sync.hub.notify_local();
    }

    let (changes, cursor) = if req.snapshot && req.cursor == 0 {
        bootstrap_changes(&state.db, owner).await
    } else {
        read_changes_since(&state.db, req.cursor, owner).await
    }
    .map_err(|e| {
        crate::log_event!(Error, "collect sync changes failed", "error" => e.as_str());
        ApiError::internal("collect changes failed")
    })?;

    // Only prune when the cursor is plausible for this outbox; a cursor above
    // the outbox max means the host was reset or the client is stale.
    if req.cursor > 0 && req.cursor <= cursor {
        if let Err(e) =
            prune_outbox(&state.db, req.cursor, owner, identity.role == ROLE_ADMIN).await
        {
            crate::log_event!(Warn, "prune sync outbox failed", "error" => e.as_str());
        }
    }

    crate::log_event!(
        Info,
        "sync push",
        "request_id" => request_id_from_headers(&headers),
        "user_id" => owner.to_string(),
        "applied" => applied,
        "skipped" => skipped,
        "changes_in" => changes_in,
        "changes_out" => changes.len(),
        "sync_request_id" => req.request_id.as_str(),
        "result" => "ok"
    );
    Ok(json_ok(&PushResponse {
        cursor,
        changes,
        applied,
        skipped,
    }))
}

async fn handle_config_get(State(state): State<SharedState>) -> ApiResult {
    let cfg = state
        .sync
        .load_client_config()
        .await
        .map_err(|_| ApiError::internal("read sync config failed"))?;
    let resp = state.sync.build_config_response(&cfg).await;
    Ok(json_ok(&resp))
}

async fn handle_config_put(
    State(state): State<SharedState>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> ApiResult {
    if body.len() > 64 << 10 {
        return Err(ApiError::bad_request("invalid request body"));
    }
    let mut input: ConfigUpdate = parse_json_body(&body, 64 << 10)?;
    if let Some(ref u) = input.server_url {
        if !u.is_empty() && !has_http_scheme(u) {
            return Err(ApiError::bad_request(
                "server_url must start with http:// or https://",
            ));
        }
    }
    // Bind the configuration to the verified JWT account, never the body.
    if let Some(Extension(principal)) = principal {
        if !principal.id.is_nil() {
            input.user_id = Some(principal.id);
        }
    }
    let cfg = state.sync.save_client_config(input).await.map_err(|e| {
        crate::log_event!(Error, "save sync config failed", "error" => e.as_str());
        ApiError::internal("save sync config failed")
    })?;
    let resp = state.sync.build_config_response(&cfg).await;
    Ok(json_ok(&resp))
}

async fn handle_status(State(state): State<SharedState>) -> ApiResult {
    let cfg = state
        .sync
        .load_client_config()
        .await
        .map_err(|_| ApiError::internal("read sync status failed"))?;
    let st = state
        .sync
        .load_engine_state()
        .await
        .map_err(|_| ApiError::internal("read sync status failed"))?;

    let mut pending = 0i64;
    if cfg.active() {
        let count_row = if cfg.user_id.is_nil() {
            state
                .db
                .fetch_one(
                    "SELECT COUNT(*) AS n FROM sync_change WHERE id > ?",
                    vec![Arg::Int(st.last_pushed_id)],
                )
                .await
        } else {
            state
                .db
                .fetch_one(
                    "SELECT COUNT(*) AS n FROM sync_change WHERE id > ? AND (user_id = ? OR user_id = ?)",
                    vec![
                        Arg::Int(st.last_pushed_id),
                        Arg::Blob(uuid_blob(cfg.user_id)),
                        Arg::Blob(uuid_blob(Uuid::nil())),
                    ],
                )
                .await
        }
        .map_err(|_| ApiError::internal("count pending changes failed"))?;
        pending = col_i64(&count_row, "n");
    }

    Ok(json_ok(&StatusResponse {
        enabled: cfg.enabled,
        configured: cfg.active(),
        server_url: cfg.server_url.clone(),
        sse_connected: state.sync.sse_connected(),
        last_sync_at: st.last_sync_at,
        last_error: st.last_error.clone(),
        cursor: st.cursor,
        last_pushed_id: st.last_pushed_id,
        pending,
        host_enabled: state.sync.host_enabled,
    }))
}

async fn handle_resync(State(state): State<SharedState>, headers: HeaderMap) -> ApiResult {
    let cfg = state
        .sync
        .load_client_config()
        .await
        .map_err(|_| ApiError::internal("read sync config failed"))?;
    if !cfg.active() {
        return Err(ApiError::conflict("sync is not configured"));
    }
    state.sync.request_full_resync().await.map_err(|e| {
        crate::log_event!(Error, "sync: full resync failed", "error" => e.as_str());
        ApiError::internal("reset sync state failed")
    })?;
    crate::log_event!(
        Info,
        "sync: full resync requested",
        "request_id" => request_id_from_headers(&headers)
    );
    Ok(json_ok(&ResyncResponse { ok: true }))
}

fn require_host(state: &SharedState) -> Result<(), ApiError> {
    if !state.sync.host_enabled {
        return Err(ApiError::conflict("sync host is not enabled"));
    }
    Ok(())
}

fn principal_id(principal: Option<Extension<Principal>>) -> Result<Uuid, ApiError> {
    match principal {
        Some(Extension(p)) if !p.id.is_nil() => Ok(p.id),
        _ => Err(ApiError::unauthorized("unauthorized")),
    }
}

async fn handle_user_key_list(
    State(state): State<SharedState>,
    principal: Option<Extension<Principal>>,
) -> ApiResult {
    require_host(&state)?;
    let uid = principal_id(principal)?;
    let rows = state
        .db
        .fetch_all(
            "SELECT id, name, key_prefix, status, CAST(expires_at AS TEXT) AS expires_at, CAST(last_used_at AS TEXT) AS last_used_at, CAST(created_at AS TEXT) AS created_at, CAST(revoked_at AS TEXT) AS revoked_at FROM user_sync_key WHERE user_id = ? ORDER BY created_at DESC",
            vec![Arg::Blob(uuid_blob(uid))],
        )
        .await
        .map_err(|_| ApiError::internal("list sync keys failed"))?;
    let keys: Vec<UserSyncKeyJson> = rows
        .iter()
        .map(|r| UserSyncKeyRow::from_any(r).to_json())
        .collect();
    Ok(json_ok(&KeysResponse { keys }))
}

#[derive(Debug, Default, Deserialize)]
struct CreateKeyBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    expires_in_days: Option<i64>,
    #[serde(default)]
    expires_at: Option<String>,
}

fn sync_key_expiry(
    now: DateTime<Utc>,
    days: Option<i64>,
    at: Option<&str>,
) -> Result<Option<DateTime<Utc>>, String> {
    if let Some(days) = days {
        if !(1..=3650).contains(&days) {
            return Err("expires_in_days must be between 1 and 3650".to_string());
        }
        return Ok(Some(now + ChronoDuration::days(days)));
    }
    if let Some(raw) = at {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let parsed = DateTime::parse_from_rfc3339(trimmed)
                .map_err(|_| "expires_at must be an RFC 3339 timestamp".to_string())?;
            if !parsed.with_timezone(&Utc).gt(&now) {
                return Err("expires_at must be in the future".to_string());
            }
            return Ok(Some(parsed.with_timezone(&Utc)));
        }
    }
    Ok(None)
}

async fn handle_user_key_create(
    State(state): State<SharedState>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    require_host(&state)?;
    let uid = principal_id(principal)?;

    let input: CreateKeyBody = if is_blank_body(&body) {
        CreateKeyBody::default()
    } else {
        parse_json_body(&body, 64 << 10)
            .map_err(|_| ApiError::bad_request("invalid request body"))?
    };
    let name = input.name.trim().to_string();
    if name.chars().count() > 100 {
        return Err(ApiError::bad_request("name is too long"));
    }
    let now = Utc::now();
    let expires_at = sync_key_expiry(now, input.expires_in_days, input.expires_at.as_deref())
        .map_err(ApiError::bad_request)?;
    let (plaintext, hash, prefix) = crate::crypto::generate_sync_key();
    let id = Uuid::now_v7();
    state
        .db
        .execute(
            "INSERT INTO user_sync_key (id, user_id, name, key_hash, key_prefix, status, expires_at, last_used_at, created_at, revoked_at) VALUES (?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
            vec![
                Arg::Blob(uuid_blob(id)),
                Arg::Blob(uuid_blob(uid)),
                Arg::Text(name.clone()),
                Arg::Text(hash),
                Arg::Text(prefix.clone()),
                Arg::Text(STATUS_ACTIVE.to_string()),
                opt_ts_arg(expires_at),
                Arg::Null,
                ts_arg(now),
                Arg::Null,
            ],
        )
        .await
        .map_err(|_| ApiError::internal("create sync key failed"))?;

    let row = UserSyncKeyRow {
        id,
        name,
        key_prefix: prefix,
        status: STATUS_ACTIVE.to_string(),
        expires_at,
        last_used_at: None,
        created_at: now,
        revoked_at: None,
    };
    crate::log_event!(
        Info,
        "security audit",
        "action" => "sync_key.create",
        "request_id" => request_id_from_headers(&headers),
        "actor_user_id" => uid.to_string(),
        "key_id" => id.to_string(),
        "result" => "ok"
    );
    Ok(json_created(&CreatedKeyResponse {
        key: plaintext,
        api_key: row.to_json(),
    }))
}

async fn handle_user_key_rotate(
    State(state): State<SharedState>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    require_host(&state)?;
    let uid = principal_id(principal)?;
    let key_id = Uuid::parse_str(id.trim()).map_err(|_| ApiError::bad_request("invalid key id"))?;

    let old = state
        .db
        .fetch_optional(
            "SELECT name, CAST(expires_at AS TEXT) AS expires_at FROM user_sync_key WHERE id = ? AND user_id = ? LIMIT 1",
            vec![Arg::Blob(uuid_blob(key_id)), Arg::Blob(uuid_blob(uid))],
        )
        .await
        .map_err(|_| ApiError::internal("read sync key failed"))?;
    let old = match old {
        Some(r) => r,
        None => return Err(ApiError::not_found("sync key not found")),
    };
    let old_name = col_str(&old, "name");
    let old_expires = col_time(&old, "expires_at");

    let (plaintext, hash, prefix) = crate::crypto::generate_sync_key();
    let now = Utc::now();
    let expires_at = match old_expires {
        Some(t) if t.gt(&now) => Some(t),
        _ => None,
    };
    let new_id = Uuid::now_v7();

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|_| ApiError::internal("rotate sync key failed"))?;
    let insert_sql = state.db.sql(
        "INSERT INTO user_sync_key (id, user_id, name, key_hash, key_prefix, status, expires_at, last_used_at, created_at, revoked_at) VALUES (?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
    );
    let insert_args = vec![
        Arg::Blob(uuid_blob(new_id)),
        Arg::Blob(uuid_blob(uid)),
        Arg::Text(old_name.clone()),
        Arg::Text(hash),
        Arg::Text(prefix.clone()),
        Arg::Text(STATUS_ACTIVE.to_string()),
        opt_ts_arg(expires_at),
        Arg::Null,
        ts_arg(now),
        Arg::Null,
    ];
    if let Err(e) = crate::db::bind_args(sqlx::query(&insert_sql), insert_args)
        .execute(&mut *tx)
        .await
    {
        let _ = tx.rollback().await;
        crate::log_event!(Warn, "rotate sync key insert failed", "error" => e.to_string());
        return Err(ApiError::internal("rotate sync key failed"));
    }
    let delete_sql = state
        .db
        .sql("DELETE FROM user_sync_key WHERE id = ? AND user_id = ?");
    if let Err(e) = crate::db::bind_args(
        sqlx::query(&delete_sql),
        vec![Arg::Blob(uuid_blob(key_id)), Arg::Blob(uuid_blob(uid))],
    )
    .execute(&mut *tx)
    .await
    {
        let _ = tx.rollback().await;
        crate::log_event!(Warn, "rotate sync key delete failed", "error" => e.to_string());
        return Err(ApiError::internal("rotate sync key failed"));
    }
    if let Err(e) = tx.commit().await {
        crate::log_event!(Warn, "rotate sync key commit failed", "error" => e.to_string());
        return Err(ApiError::internal("rotate sync key failed"));
    }

    let row = UserSyncKeyRow {
        id: new_id,
        name: old_name,
        key_prefix: prefix,
        status: STATUS_ACTIVE.to_string(),
        expires_at,
        last_used_at: None,
        created_at: now,
        revoked_at: None,
    };
    crate::log_event!(
        Info,
        "security audit",
        "action" => "sync_key.rotate",
        "request_id" => request_id_from_headers(&headers),
        "actor_user_id" => uid.to_string(),
        "old_key_id" => key_id.to_string(),
        "new_key_id" => new_id.to_string(),
        "result" => "ok"
    );
    Ok(json_ok(&CreatedKeyResponse {
        key: plaintext,
        api_key: row.to_json(),
    }))
}

async fn handle_user_key_delete(
    State(state): State<SharedState>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    require_host(&state)?;
    let uid = principal_id(principal)?;
    let key_id = Uuid::parse_str(id.trim()).map_err(|_| ApiError::bad_request("invalid key id"))?;
    let result = state
        .db
        .execute(
            "DELETE FROM user_sync_key WHERE id = ? AND user_id = ?",
            vec![Arg::Blob(uuid_blob(key_id)), Arg::Blob(uuid_blob(uid))],
        )
        .await
        .map_err(|_| ApiError::internal("delete sync key failed"))?;
    if result.rows_affected() == 0 {
        return Err(ApiError::not_found("sync key not found"));
    }
    crate::log_event!(
        Info,
        "security audit",
        "action" => "sync_key.delete",
        "request_id" => request_id_from_headers(&headers),
        "actor_user_id" => uid.to_string(),
        "key_id" => key_id.to_string(),
        "result" => "ok"
    );
    Ok(json_ok(&DeletedResponse { deleted: true }))
}

// ---------------------------------------------------------------------------
// Engine wait helper
// ---------------------------------------------------------------------------

async fn wait_reload(reload_rx: &mut watch::Receiver<u64>) -> bool {
    reload_rx.changed().await.is_ok()
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// Return all sync routes to merge into the application router.
///
/// Host endpoints check `cfg.sync.enabled` themselves (returning 404 when the
/// host is disabled) and evaluate `Authorization: Bearer <user sync key>`
/// directly so they never accept a JWT. The route layer raises the body limit
/// above the push endpoint's 16 MiB cap so the handler can produce its exact
/// `413 {"error":"request body too large"}` response.
pub fn routes() -> Router<SharedState> {
    build_routes()
}

/// Alias for [`routes`].
pub fn sync_routes() -> Router<SharedState> {
    build_routes()
}

fn build_routes() -> Router<SharedState> {
    Router::new()
        .route("/api/events/changes", get(handle_local_events))
        .route(
            "/api/sync/config",
            get(handle_config_get).put(handle_config_put),
        )
        .route("/api/sync/status", get(handle_status))
        .route("/api/sync/resync", post(handle_resync))
        .route(
            "/api/sync/keys",
            get(handle_user_key_list).post(handle_user_key_create),
        )
        .route("/api/sync/keys/{id}/rotate", post(handle_user_key_rotate))
        .route("/api/sync/keys/{id}", delete(handle_user_key_delete))
        .route("/api/sync/push", post(handle_push))
        .route("/api/sync/events", get(handle_peer_events))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
}
