//! Database access layer: runtime SQLx "Any" driver over SQLite/PostgreSQL,
//! idempotent schema migrations compatible with the Ent-generated schema, and
//! small helpers that hide placeholder/cast differences between the dialects.

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use sqlx::any::AnyArguments;
use sqlx::any::{AnyPoolOptions, AnyRow};
use sqlx::query::Query;
use sqlx::{Any, AnyPool, Row};
use uuid::Uuid;

use crate::sql;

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
                        sql::get("db.pragma_journal_mode"),
                        sql::get("db.pragma_foreign_keys"),
                        sql::get("db.pragma_busy_timeout"),
                        sql::get("db.pragma_synchronous"),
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
        sqlx::query(sql::get("db.ping"))
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    pub async fn migrate(&self) -> Result<(), String> {
        let driver = if self.pg { "postgres" } else { "sqlite" };
        let stmts: Vec<String> = sql::schema(driver);
        for stmt in stmts {
            sqlx::query(&stmt)
                .execute(&self.pool)
                .await
                .map_err(|e| format!("run migrations: {e} ({stmt})"))?;
        }
        // Retired instance-wide sync tables.
        for table in ["node_api_key", "node"] {
            sqlx::query(&sql::render("db.drop_retired_table", &[("table", table)]))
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
            .fetch_all(sql::get("db.cleanup_gallery_cache"), vec![])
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
