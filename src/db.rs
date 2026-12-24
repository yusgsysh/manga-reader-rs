//! Database access layer: runtime SQLx "Any" driver over SQLite/PostgreSQL,
//! idempotent schema migrations compatible with the Ent-generated schema, and
//! small helpers that hide placeholder/cast differences between the dialects.

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use sqlx::any::AnyArguments;
use sqlx::any::{AnyPoolOptions, AnyRow};
use sqlx::query::Query;
use sqlx::{Any, AnyPool, Row};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub enum Arg {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
    Blob(Vec<u8>),
}

pub fn text_arg(s: impl Into<String>) -> Arg {
    Arg::Text(s.into())
}

pub fn opt_text(v: Option<String>) -> Arg {
    match v {
        Some(s) => Arg::Text(s),
        None => Arg::Null,
    }
}

pub fn opt_int(v: Option<i64>) -> Arg {
    match v {
        Some(n) => Arg::Int(n),
        None => Arg::Null,
    }
}

pub fn ts_arg(dt: DateTime<Utc>) -> Arg {
    Arg::Text(format_db_time(dt))
}

pub fn opt_ts_arg(dt: Option<DateTime<Utc>>) -> Arg {
    match dt {
        Some(d) => Arg::Text(format_db_time(d)),
        None => Arg::Null,
    }
}

pub fn json_arg(value: &serde_json::Value) -> Arg {
    Arg::Text(value.to_string())
}

pub fn opt_json_arg(value: Option<&serde_json::Value>) -> Arg {
    match value {
        Some(v) => Arg::Text(v.to_string()),
        None => Arg::Null,
    }
}

pub fn format_db_time(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%d %H:%M:%S%.9f+00:00").to_string()
}

pub fn parse_db_time(raw: &str) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(&s.replace(' ', "T")) {
        return Some(dt.with_timezone(&Utc));
    }
    // PostgreSQL text casts frequently emit "+00" without minutes.
    let mut normalized = s.replace(' ', "T");
    if normalized.ends_with("+00") || normalized.ends_with("-00") {
        normalized.push_str(":00");
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%.f%z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(s, fmt) {
            return Some(dt.with_timezone(&Utc));
        }
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(Utc.from_utc_datetime(&naive));
        }
    }
    None
}

pub fn col_str(row: &AnyRow, name: &str) -> String {
    row.try_get::<String, _>(name).unwrap_or_default()
}

pub fn col_i64(row: &AnyRow, name: &str) -> i64 {
    row.try_get::<i64, _>(name).unwrap_or(0)
}

pub fn col_f64(row: &AnyRow, name: &str) -> f64 {
    row.try_get::<f64, _>(name).unwrap_or(0.0)
}

pub fn col_bool(row: &AnyRow, name: &str) -> bool {
    match row.try_get::<bool, _>(name) {
        Ok(v) => v,
        Err(_) => match row.try_get::<i64, _>(name) {
            Ok(v) => v != 0,
            Err(_) => false,
        },
    }
}

pub fn col_blob(row: &AnyRow, name: &str) -> Vec<u8> {
    row.try_get::<Vec<u8>, _>(name).unwrap_or_default()
}

pub fn col_time(row: &AnyRow, name: &str) -> Option<DateTime<Utc>> {
    let s = col_str(row, name);
    if s.is_empty() {
        return None;
    }
    parse_db_time(&s)
}

pub fn col_json(row: &AnyRow, name: &str) -> serde_json::Value {
    let s = col_str(row, name);
    if s.is_empty() {
        return serde_json::Value::Null;
    }
    serde_json::from_str(&s).unwrap_or(serde_json::Value::Null)
}

pub fn col_uuid(row: &AnyRow, name: &str) -> Uuid {
    let raw = col_blob(row, name);
    if raw.len() == 16 {
        if let Ok(arr) = <[u8; 16]>::try_from(raw.as_slice()) {
            return Uuid::from_bytes(arr);
        }
    }
    if let Ok(s) = row.try_get::<String, _>(name) {
        if let Ok(u) = Uuid::parse_str(&s) {
            return u;
        }
    }
    Uuid::nil()
}

pub fn uuid_blob(id: Uuid) -> Vec<u8> {
    id.as_bytes().to_vec()
}

pub fn bind_args<'q>(
    mut q: Query<'q, Any, AnyArguments<'q>>,
    args: Vec<Arg>,
) -> Query<'q, Any, AnyArguments<'q>> {
    for arg in args {
        q = match arg {
            Arg::Null => q.bind(None::<String>),
            Arg::Int(v) => q.bind(v),
            Arg::Float(v) => q.bind(v),
            Arg::Text(v) => q.bind(v),
            Arg::Bool(v) => q.bind(v),
            Arg::Blob(v) => q.bind(v),
        };
    }
    q
}

#[derive(Clone)]
pub struct Db {
    pub pool: AnyPool,
    pub pg: bool,
}

impl Db {
    pub async fn new(driver: &str, dsn: &str) -> Result<Self, String> {
        // Install drivers exactly once per process.
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(sqlx::any::install_default_drivers);

        let normalized = driver.trim().to_ascii_lowercase();
        let pg = match normalized.as_str() {
            "postgres" | "postgresql" | "pg" => true,
            "" | "sqlite" | "sqlite3" => false,
            other => {
                return Err(format!(
                    "unsupported database driver {other:?}: use sqlite or postgres"
                ))
            }
        };
        let db = if pg {
            Self::connect_postgres(dsn).await?
        } else {
            Self::connect_sqlite(dsn).await?
        };
        db.migrate().await?;
        Ok(db)
    }

    pub async fn connect_sqlite(path: &str) -> Result<Self, String> {
        if let Some(parent) = std::path::Path::new(path).parent() {
            if !parent.as_os_str().is_empty() && parent != std::path::Path::new(".") {
                std::fs::create_dir_all(parent).map_err(|e| format!("create db directory: {e}"))?;
            }
        }
        // SQLx's Any SQLite URL parser accepts mode/cache/immutable/vfs; the
        // journal/synchronous/busy_timeout pragmas are applied on every new
        // connection through after_connect below.
        let url = if path.starts_with("sqlite:") {
            if path.contains('?') {
                format!("{path}&mode=rwc&cache=private")
            } else {
                format!("{path}?mode=rwc&cache=private")
            }
        } else {
            format!("sqlite://{path}?mode=rwc&cache=private")
        };
        let opts = AnyPoolOptions::new().max_connections(1);
        let pool = opts
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    for pragma in [
                        "PRAGMA journal_mode = WAL",
                        "PRAGMA foreign_keys = ON",
                        "PRAGMA busy_timeout = 5000",
                        "PRAGMA synchronous = NORMAL",
                    ] {
                        sqlx::query(pragma).execute(&mut *conn).await?;
                    }
                    Ok(())
                })
            })
            .connect(&url)
            .await
            .map_err(|e| format!("open database: {e}"))?;
        Ok(Self { pool, pg: false })
    }

    pub async fn connect_postgres(dsn: &str) -> Result<Self, String> {
        let opts = AnyPoolOptions::new()
            .max_connections(25)
            .min_connections(0)
            .max_lifetime(std::time::Duration::from_secs(30 * 60));
        let pool = opts
            .connect(dsn)
            .await
            .map_err(|e| format!("open postgres database: {e}"))?;
        Ok(Self { pool, pg: true })
    }

    pub fn sql(&self, query: &str) -> String {
        if self.pg {
            let bytes = query.as_bytes();
            let mut out = String::with_capacity(query.len() + 16);
            let mut n = 0usize;
            for &b in bytes {
                if b == b'?' {
                    n += 1;
                    out.push('$');
                    out.push_str(&n.to_string());
                } else {
                    out.push(b as char);
                }
            }
            out
        } else {
            query
                .replace("CAST(? AS TIMESTAMPTZ)", "?")
                .replace("CAST(? AS JSONB)", "?")
                .replace("CAST(? AS TEXT)", "?")
        }
    }

    pub async fn execute(
        &self,
        query: &str,
        args: Vec<Arg>,
    ) -> Result<sqlx::any::AnyQueryResult, sqlx::Error> {
        let sql = self.sql(query);
        bind_args(sqlx::query(&sql), args).execute(&self.pool).await
    }

    pub async fn fetch_all(&self, query: &str, args: Vec<Arg>) -> Result<Vec<AnyRow>, sqlx::Error> {
        let sql = self.sql(query);
        bind_args(sqlx::query(&sql), args)
            .fetch_all(&self.pool)
            .await
    }

    pub async fn fetch_optional(
        &self,
        query: &str,
        args: Vec<Arg>,
    ) -> Result<Option<AnyRow>, sqlx::Error> {
        let sql = self.sql(query);
        bind_args(sqlx::query(&sql), args)
            .fetch_optional(&self.pool)
            .await
    }

    pub async fn fetch_one(&self, query: &str, args: Vec<Arg>) -> Result<AnyRow, sqlx::Error> {
        let sql = self.sql(query);
        bind_args(sqlx::query(&sql), args)
            .fetch_one(&self.pool)
            .await
    }

    pub async fn ping(&self) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    pub async fn migrate(&self) -> Result<(), String> {
        let stmts: Vec<String> = if self.pg { pg_ddl() } else { sqlite_ddl() };
        for stmt in stmts {
            sqlx::query(&stmt)
                .execute(&self.pool)
                .await
                .map_err(|e| format!("run migrations: {e} ({stmt})"))?;
        }
        // Retired instance-wide sync tables.
        for table in ["node_api_key", "node"] {
            sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
                .execute(&self.pool)
                .await
                .map_err(|e| format!("drop retired table {table}: {e}"))?;
        }
        Ok(())
    }

    pub async fn begin(&self) -> Result<sqlx::Transaction<'_, Any>, sqlx::Error> {
        self.pool.begin().await
    }

    /// Delete gallery_cache rows no longer referenced by any bookshelf or
    /// reading_progress row and return the removed keys.
    pub async fn cleanup_gallery_cache(&self) -> Result<Vec<(i64, String)>, sqlx::Error> {
        let rows = self
            .fetch_all(
                "DELETE FROM gallery_cache WHERE NOT EXISTS (SELECT 1 FROM bookshelf b WHERE b.gallery_id = gallery_cache.gallery_id AND b.token = gallery_cache.token) AND NOT EXISTS (SELECT 1 FROM reading_progress r WHERE r.gallery_id = gallery_cache.gallery_id AND r.token = gallery_cache.token) RETURNING gallery_id, token",
                vec![],
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| (col_i64(&r, "gallery_id"), col_str(&r, "token")))
            .collect())
    }

    /// True when the database error is a unique/constraint violation.
    pub fn is_unique_violation(e: &sqlx::Error) -> bool {
        let s = e.to_string().to_ascii_lowercase();
        s.contains("unique") || s.contains("duplicate key") || s.contains("constraint")
    }
}

pub fn sqlite_ddl() -> Vec<String> {
    vec![
        "CREATE TABLE IF NOT EXISTS `app_setting` (`key` text NOT NULL, `value` text NOT NULL DEFAULT '', `updated_at` datetime NOT NULL, PRIMARY KEY (`key`))".into(),
        "CREATE TABLE IF NOT EXISTS `bookshelf` (`id` blob NOT NULL, `user_id` blob NOT NULL, `gallery_id` integer NOT NULL, `token` text NOT NULL, `created_at` datetime NOT NULL, `updated_at` datetime NOT NULL, PRIMARY KEY (`id`))".into(),
        "CREATE INDEX IF NOT EXISTS `bookshelf_user_id_updated_at` ON `bookshelf` (`user_id`, `updated_at`)".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS `bookshelf_user_id_gallery_id_token` ON `bookshelf` (`user_id`, `gallery_id`, `token`)".into(),
        "CREATE TABLE IF NOT EXISTS `gallery_cache` (`gallery_id` integer NOT NULL, `token` text NOT NULL, `created_at` datetime NOT NULL, `title` text NOT NULL DEFAULT '', `title_jpn` text NOT NULL DEFAULT '', `category` text NOT NULL DEFAULT '', `thumbnail` text NOT NULL DEFAULT '', `page_count` integer NOT NULL DEFAULT 0, `rating` real NOT NULL DEFAULT 0, `rating_count` integer NOT NULL DEFAULT 0, `uploader` text NOT NULL DEFAULT '', `posted` text NOT NULL DEFAULT '', `posted_at` datetime NULL, `language` text NOT NULL DEFAULT '', `translated` boolean NOT NULL DEFAULT false, `file_size` text NOT NULL DEFAULT '', `favorited` integer NOT NULL DEFAULT 0, `expunged` boolean NOT NULL DEFAULT false, `tags` json NULL, `pages` json NULL, `thumbnails` json NULL, `meta_fetched_at` datetime NULL, `details_fetched_at` datetime NULL, `pages_fetched_at` datetime NULL, `thumbnail_fetched_at` datetime NULL, `updated_at` datetime NOT NULL, PRIMARY KEY (`gallery_id`, `token`))".into(),
        "CREATE TABLE IF NOT EXISTS `passkey` (`id` blob NOT NULL, `user_id` blob NOT NULL, `credential_id` blob NOT NULL, `public_key` blob NOT NULL, `attestation_type` text NOT NULL DEFAULT '', `attestation_format` text NOT NULL DEFAULT '', `transports` json NULL, `aaguid` blob NULL, `sign_count` integer NOT NULL DEFAULT 0, `clone_warning` boolean NOT NULL DEFAULT false, `backup_eligible` boolean NOT NULL DEFAULT false, `backup_state` boolean NOT NULL DEFAULT false, `user_present` boolean NOT NULL DEFAULT false, `user_verified` boolean NOT NULL DEFAULT false, `name` text NOT NULL DEFAULT '', `credential_json` blob NOT NULL, `created_at` datetime NOT NULL, `last_used_at` datetime NULL, PRIMARY KEY (`id`))".into(),
        "CREATE INDEX IF NOT EXISTS `passkey_user_id` ON `passkey` (`user_id`)".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS `passkey_credential_id_key` ON `passkey` (`credential_id`)".into(),
        "CREATE TABLE IF NOT EXISTS `prefill_job` (`job_id` blob NOT NULL, `user_id` blob NOT NULL, `gallery_id` integer NULL, `token` text NOT NULL DEFAULT '', `title` text NOT NULL DEFAULT '', `urls` json NOT NULL, `status` text NOT NULL DEFAULT 'queued', `total` integer NOT NULL DEFAULT 0, `failed_count` integer NOT NULL DEFAULT 0, `errors` json NULL, `archive_key` text NULL, `archive_size` integer NULL, `archive_etag` text NULL, `created_at` datetime NOT NULL, `updated_at` datetime NOT NULL, `finished_at` datetime NULL, PRIMARY KEY (`job_id`))".into(),
        "CREATE INDEX IF NOT EXISTS `prefilljob_user_id_status_created_at` ON `prefill_job` (`user_id`, `status`, `created_at`)".into(),
        "CREATE INDEX IF NOT EXISTS `prefilljob_user_id_gallery_id_token` ON `prefill_job` (`user_id`, `gallery_id`, `token`)".into(),
        "CREATE TABLE IF NOT EXISTS `reading_progress` (`id` blob NOT NULL, `user_id` blob NOT NULL, `gallery_id` integer NOT NULL, `token` text NOT NULL, `current_page` integer NOT NULL DEFAULT 0, `progress` real NOT NULL DEFAULT 0, `completed` boolean NOT NULL DEFAULT false, `created_at` datetime NOT NULL, `updated_at` datetime NOT NULL, PRIMARY KEY (`id`))".into(),
        "CREATE INDEX IF NOT EXISTS `readingprogress_user_id_updated_at` ON `reading_progress` (`user_id`, `updated_at`)".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS `readingprogress_user_id_gallery_id_token` ON `reading_progress` (`user_id`, `gallery_id`, `token`)".into(),
        "CREATE TABLE IF NOT EXISTS `refresh_token` (`id` blob NOT NULL, `user_id` blob NOT NULL, `token_hash` text NOT NULL, `token_version` integer NOT NULL DEFAULT 0, `expires_at` datetime NOT NULL, `created_at` datetime NOT NULL, PRIMARY KEY (`id`))".into(),
        "CREATE INDEX IF NOT EXISTS `refreshtoken_user_id` ON `refresh_token` (`user_id`)".into(),
        "CREATE INDEX IF NOT EXISTS `refreshtoken_expires_at` ON `refresh_token` (`expires_at`)".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS `refreshtoken_token_hash_key` ON `refresh_token` (`token_hash`)".into(),
        "CREATE TABLE IF NOT EXISTS `sync_change` (`id` integer PRIMARY KEY AUTOINCREMENT, `user_id` blob NOT NULL, `entity` text NOT NULL, `gallery_id` integer NOT NULL, `token` text NOT NULL, `op` text NOT NULL DEFAULT 'upsert', `changed_at` datetime NOT NULL)".into(),
        "CREATE INDEX IF NOT EXISTS `syncchange_user_id_entity_gallery_id_token` ON `sync_change` (`user_id`, `entity`, `gallery_id`, `token`)".into(),
        "CREATE TABLE IF NOT EXISTS `sync_state` (`key` text NOT NULL, `value` text NOT NULL DEFAULT '', `updated_at` datetime NOT NULL, PRIMARY KEY (`key`))".into(),
        "CREATE TABLE IF NOT EXISTS `tag_preference` (`user_id` blob NOT NULL, `action` text NOT NULL, `weight` integer NOT NULL DEFAULT 10, `created_at` datetime NOT NULL, `updated_at` datetime NOT NULL, `tag` text NOT NULL, PRIMARY KEY (`user_id`, `tag`))".into(),
        "CREATE TABLE IF NOT EXISTS `tag_sync_baseline` (`user_id` blob NOT NULL, `action` text NOT NULL, `weight` integer NOT NULL DEFAULT 10, `created_at` datetime NOT NULL, `updated_at` datetime NOT NULL, `tag` text NOT NULL, PRIMARY KEY (`user_id`, `tag`))".into(),
        "CREATE TABLE IF NOT EXISTS `users` (`id` blob NOT NULL, `username` text NOT NULL, `password_hash` text NOT NULL, `role` text NOT NULL DEFAULT 'user', `status` text NOT NULL DEFAULT 'active', `token_version` integer NOT NULL DEFAULT 0, `totp_secret_ciphertext` text NOT NULL DEFAULT '', `totp_enabled` boolean NOT NULL DEFAULT false, `totp_confirmed_at` datetime NULL, `totp_last_step` integer NOT NULL DEFAULT 0, `recovery_code_hashes` json NULL, `recovery_codes_version` integer NOT NULL DEFAULT 0, `created_at` datetime NOT NULL, `updated_at` datetime NOT NULL, PRIMARY KEY (`id`))".into(),
        "CREATE INDEX IF NOT EXISTS `user_role` ON `users` (`role`)".into(),
        "CREATE INDEX IF NOT EXISTS `user_status` ON `users` (`status`)".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS `users_username_key` ON `users` (`username`)".into(),
        "CREATE TABLE IF NOT EXISTS `user_setting` (`user_id` blob NOT NULL, `cookie_ciphertext` text NOT NULL DEFAULT '', `cookie_status` text NOT NULL DEFAULT 'unset', `cookie_verified_at` datetime NULL, `site` text NOT NULL DEFAULT 'e-hentai', `preferences` json NULL, `created_at` datetime NOT NULL, `updated_at` datetime NOT NULL, PRIMARY KEY (`user_id`))".into(),
        "CREATE TABLE IF NOT EXISTS `user_sync_key` (`id` blob NOT NULL, `user_id` blob NOT NULL, `name` text NOT NULL DEFAULT '', `key_hash` text NOT NULL, `key_prefix` text NOT NULL, `status` text NOT NULL DEFAULT 'active', `expires_at` datetime NULL, `last_used_at` datetime NULL, `created_at` datetime NOT NULL, `revoked_at` datetime NULL, PRIMARY KEY (`id`))".into(),
        "CREATE INDEX IF NOT EXISTS `usersynckey_user_id_status` ON `user_sync_key` (`user_id`, `status`)".into(),
        "CREATE INDEX IF NOT EXISTS `usersynckey_key_prefix` ON `user_sync_key` (`key_prefix`)".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS `usersynckey_key_hash_key` ON `user_sync_key` (`key_hash`)".into(),
    ]
}

pub fn pg_ddl() -> Vec<String> {
    vec![
        "CREATE TABLE IF NOT EXISTS \"app_setting\" (\"key\" TEXT NOT NULL, \"value\" TEXT NOT NULL DEFAULT '', \"updated_at\" TIMESTAMPTZ NOT NULL, PRIMARY KEY (\"key\"))".into(),
        "CREATE TABLE IF NOT EXISTS \"bookshelf\" (\"id\" BYTEA NOT NULL, \"user_id\" BYTEA NOT NULL, \"gallery_id\" BIGINT NOT NULL, \"token\" TEXT NOT NULL, \"created_at\" TIMESTAMPTZ NOT NULL, \"updated_at\" TIMESTAMPTZ NOT NULL, PRIMARY KEY (\"id\"))".into(),
        "CREATE INDEX IF NOT EXISTS \"bookshelf_user_id_updated_at\" ON \"bookshelf\" (\"user_id\", \"updated_at\")".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS \"bookshelf_user_id_gallery_id_token\" ON \"bookshelf\" (\"user_id\", \"gallery_id\", \"token\")".into(),
        "CREATE TABLE IF NOT EXISTS \"gallery_cache\" (\"gallery_id\" BIGINT NOT NULL, \"token\" TEXT NOT NULL, \"created_at\" TIMESTAMPTZ NOT NULL, \"title\" TEXT NOT NULL DEFAULT '', \"title_jpn\" TEXT NOT NULL DEFAULT '', \"category\" TEXT NOT NULL DEFAULT '', \"thumbnail\" TEXT NOT NULL DEFAULT '', \"page_count\" BIGINT NOT NULL DEFAULT 0, \"rating\" DOUBLE PRECISION NOT NULL DEFAULT 0, \"rating_count\" BIGINT NOT NULL DEFAULT 0, \"uploader\" TEXT NOT NULL DEFAULT '', \"posted\" TEXT NOT NULL DEFAULT '', \"posted_at\" TIMESTAMPTZ NULL, \"language\" TEXT NOT NULL DEFAULT '', \"translated\" BOOLEAN NOT NULL DEFAULT false, \"file_size\" TEXT NOT NULL DEFAULT '', \"favorited\" BIGINT NOT NULL DEFAULT 0, \"expunged\" BOOLEAN NOT NULL DEFAULT false, \"tags\" JSONB NULL, \"pages\" JSONB NULL, \"thumbnails\" JSONB NULL, \"meta_fetched_at\" TIMESTAMPTZ NULL, \"details_fetched_at\" TIMESTAMPTZ NULL, \"pages_fetched_at\" TIMESTAMPTZ NULL, \"thumbnail_fetched_at\" TIMESTAMPTZ NULL, \"updated_at\" TIMESTAMPTZ NOT NULL, PRIMARY KEY (\"gallery_id\", \"token\"))".into(),
        "CREATE TABLE IF NOT EXISTS \"passkey\" (\"id\" BYTEA NOT NULL, \"user_id\" BYTEA NOT NULL, \"credential_id\" BYTEA NOT NULL, \"public_key\" BYTEA NOT NULL, \"attestation_type\" TEXT NOT NULL DEFAULT '', \"attestation_format\" TEXT NOT NULL DEFAULT '', \"transports\" JSONB NULL, \"aaguid\" BYTEA NULL, \"sign_count\" BIGINT NOT NULL DEFAULT 0, \"clone_warning\" BOOLEAN NOT NULL DEFAULT false, \"backup_eligible\" BOOLEAN NOT NULL DEFAULT false, \"backup_state\" BOOLEAN NOT NULL DEFAULT false, \"user_present\" BOOLEAN NOT NULL DEFAULT false, \"user_verified\" BOOLEAN NOT NULL DEFAULT false, \"name\" TEXT NOT NULL DEFAULT '', \"credential_json\" BYTEA NOT NULL, \"created_at\" TIMESTAMPTZ NOT NULL, \"last_used_at\" TIMESTAMPTZ NULL, PRIMARY KEY (\"id\"))".into(),
        "CREATE INDEX IF NOT EXISTS \"passkey_user_id\" ON \"passkey\" (\"user_id\")".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS \"passkey_credential_id_key\" ON \"passkey\" (\"credential_id\")".into(),
        "CREATE TABLE IF NOT EXISTS \"prefill_job\" (\"job_id\" BYTEA NOT NULL, \"user_id\" BYTEA NOT NULL, \"gallery_id\" BIGINT NULL, \"token\" TEXT NOT NULL DEFAULT '', \"title\" TEXT NOT NULL DEFAULT '', \"urls\" JSONB NOT NULL, \"status\" TEXT NOT NULL DEFAULT 'queued', \"total\" BIGINT NOT NULL DEFAULT 0, \"failed_count\" BIGINT NOT NULL DEFAULT 0, \"errors\" JSONB NULL, \"archive_key\" TEXT NULL, \"archive_size\" BIGINT NULL, \"archive_etag\" TEXT NULL, \"created_at\" TIMESTAMPTZ NOT NULL, \"updated_at\" TIMESTAMPTZ NOT NULL, \"finished_at\" TIMESTAMPTZ NULL, PRIMARY KEY (\"job_id\"))".into(),
        "CREATE INDEX IF NOT EXISTS \"prefilljob_user_id_status_created_at\" ON \"prefill_job\" (\"user_id\", \"status\", \"created_at\")".into(),
        "CREATE INDEX IF NOT EXISTS \"prefilljob_user_id_gallery_id_token\" ON \"prefill_job\" (\"user_id\", \"gallery_id\", \"token\")".into(),
        "CREATE TABLE IF NOT EXISTS \"reading_progress\" (\"id\" BYTEA NOT NULL, \"user_id\" BYTEA NOT NULL, \"gallery_id\" BIGINT NOT NULL, \"token\" TEXT NOT NULL, \"current_page\" BIGINT NOT NULL DEFAULT 0, \"progress\" DOUBLE PRECISION NOT NULL DEFAULT 0, \"completed\" BOOLEAN NOT NULL DEFAULT false, \"created_at\" TIMESTAMPTZ NOT NULL, \"updated_at\" TIMESTAMPTZ NOT NULL, PRIMARY KEY (\"id\"))".into(),
        "CREATE INDEX IF NOT EXISTS \"readingprogress_user_id_updated_at\" ON \"reading_progress\" (\"user_id\", \"updated_at\")".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS \"readingprogress_user_id_gallery_id_token\" ON \"reading_progress\" (\"user_id\", \"gallery_id\", \"token\")".into(),
        "CREATE TABLE IF NOT EXISTS \"refresh_token\" (\"id\" BYTEA NOT NULL, \"user_id\" BYTEA NOT NULL, \"token_hash\" TEXT NOT NULL, \"token_version\" BIGINT NOT NULL DEFAULT 0, \"expires_at\" TIMESTAMPTZ NOT NULL, \"created_at\" TIMESTAMPTZ NOT NULL, PRIMARY KEY (\"id\"))".into(),
        "CREATE INDEX IF NOT EXISTS \"refreshtoken_user_id\" ON \"refresh_token\" (\"user_id\")".into(),
        "CREATE INDEX IF NOT EXISTS \"refreshtoken_expires_at\" ON \"refresh_token\" (\"expires_at\")".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS \"refreshtoken_token_hash_key\" ON \"refresh_token\" (\"token_hash\")".into(),
        "CREATE TABLE IF NOT EXISTS \"sync_change\" (\"id\" BIGSERIAL PRIMARY KEY, \"user_id\" BYTEA NOT NULL, \"entity\" TEXT NOT NULL, \"gallery_id\" BIGINT NOT NULL, \"token\" TEXT NOT NULL, \"op\" TEXT NOT NULL DEFAULT 'upsert', \"changed_at\" TIMESTAMPTZ NOT NULL)".into(),
        "CREATE INDEX IF NOT EXISTS \"syncchange_user_id_entity_gallery_id_token\" ON \"sync_change\" (\"user_id\", \"entity\", \"gallery_id\", \"token\")".into(),
        "CREATE TABLE IF NOT EXISTS \"sync_state\" (\"key\" TEXT NOT NULL, \"value\" TEXT NOT NULL DEFAULT '', \"updated_at\" TIMESTAMPTZ NOT NULL, PRIMARY KEY (\"key\"))".into(),
        "CREATE TABLE IF NOT EXISTS \"tag_preference\" (\"user_id\" BYTEA NOT NULL, \"action\" TEXT NOT NULL, \"weight\" BIGINT NOT NULL DEFAULT 10, \"created_at\" TIMESTAMPTZ NOT NULL, \"updated_at\" TIMESTAMPTZ NOT NULL, \"tag\" TEXT NOT NULL, PRIMARY KEY (\"user_id\", \"tag\"))".into(),
        "CREATE TABLE IF NOT EXISTS \"tag_sync_baseline\" (\"user_id\" BYTEA NOT NULL, \"action\" TEXT NOT NULL, \"weight\" BIGINT NOT NULL DEFAULT 10, \"created_at\" TIMESTAMPTZ NOT NULL, \"updated_at\" TIMESTAMPTZ NOT NULL, \"tag\" TEXT NOT NULL, PRIMARY KEY (\"user_id\", \"tag\"))".into(),
        "CREATE TABLE IF NOT EXISTS \"users\" (\"id\" BYTEA NOT NULL, \"username\" TEXT NOT NULL, \"password_hash\" TEXT NOT NULL, \"role\" TEXT NOT NULL DEFAULT 'user', \"status\" TEXT NOT NULL DEFAULT 'active', \"token_version\" BIGINT NOT NULL DEFAULT 0, \"totp_secret_ciphertext\" TEXT NOT NULL DEFAULT '', \"totp_enabled\" BOOLEAN NOT NULL DEFAULT false, \"totp_confirmed_at\" TIMESTAMPTZ NULL, \"totp_last_step\" BIGINT NOT NULL DEFAULT 0, \"recovery_code_hashes\" JSONB NULL, \"recovery_codes_version\" BIGINT NOT NULL DEFAULT 0, \"created_at\" TIMESTAMPTZ NOT NULL, \"updated_at\" TIMESTAMPTZ NOT NULL, PRIMARY KEY (\"id\"))".into(),
        "CREATE INDEX IF NOT EXISTS \"user_role\" ON \"users\" (\"role\")".into(),
        "CREATE INDEX IF NOT EXISTS \"user_status\" ON \"users\" (\"status\")".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS \"users_username_key\" ON \"users\" (\"username\")".into(),
        "CREATE TABLE IF NOT EXISTS \"user_setting\" (\"user_id\" BYTEA NOT NULL, \"cookie_ciphertext\" TEXT NOT NULL DEFAULT '', \"cookie_status\" TEXT NOT NULL DEFAULT 'unset', \"cookie_verified_at\" TIMESTAMPTZ NULL, \"site\" TEXT NOT NULL DEFAULT 'e-hentai', \"preferences\" JSONB NULL, \"created_at\" TIMESTAMPTZ NOT NULL, \"updated_at\" TIMESTAMPTZ NOT NULL, PRIMARY KEY (\"user_id\"))".into(),
        "CREATE TABLE IF NOT EXISTS \"user_sync_key\" (\"id\" BYTEA NOT NULL, \"user_id\" BYTEA NOT NULL, \"name\" TEXT NOT NULL DEFAULT '', \"key_hash\" TEXT NOT NULL, \"key_prefix\" TEXT NOT NULL, \"status\" TEXT NOT NULL DEFAULT 'active', \"expires_at\" TIMESTAMPTZ NULL, \"last_used_at\" TIMESTAMPTZ NULL, \"created_at\" TIMESTAMPTZ NOT NULL, \"revoked_at\" TIMESTAMPTZ NULL, PRIMARY KEY (\"id\"))".into(),
        "CREATE INDEX IF NOT EXISTS \"usersynckey_user_id_status\" ON \"user_sync_key\" (\"user_id\", \"status\")".into(),
        "CREATE INDEX IF NOT EXISTS \"usersynckey_key_prefix\" ON \"user_sync_key\" (\"key_prefix\")".into(),
        "CREATE UNIQUE INDEX IF NOT EXISTS \"usersynckey_key_hash_key\" ON \"user_sync_key\" (\"key_hash\")".into(),
    ]
}
