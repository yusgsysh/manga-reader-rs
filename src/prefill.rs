//! Prefill jobs: background page-image caching and ZIP archive generation.
//!
//! The manager mirrors the Go `prefillManager`: one persistent worker processes
//! jobs strictly serially (oldest queued first), one page at a time. Progress is
//! kept in memory per running job and never persisted; terminal state and the
//! bounded error list are written to `prefill_job`.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use bytes::Bytes;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures_util::{FutureExt, StreamExt};
use sqlx::any::AnyRow;
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex, Notify};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

use crate::app::SharedState;
use crate::auth::Principal;
use crate::config::Config;
use crate::db::{
    col_i64, col_json, col_str, col_time, col_uuid, json_arg, ts_arg, uuid_blob, Arg, Db,
};
use crate::http::{json, json_ok, parse_json_body, ApiError, ApiResult};
use crate::imagecache::{self, MinioCache};
use crate::models::{PrefillItemError, PrefillJobJson, PrefillProgressJson};
use crate::sql;
use crate::storage::{self, ObjectInfo, ObjectStorage};

pub const PREFILL_STATUS_QUEUED: &str = "queued";
pub const PREFILL_STATUS_RUNNING: &str = "running";
pub const PREFILL_STATUS_COMPLETED: &str = "completed";
pub const PREFILL_STATUS_CANCELLED: &str = "cancelled";
pub const PREFILL_STATUS_FAILED: &str = "failed";

pub const PREFILL_MAX_URIS: usize = 2000;
pub const PREFILL_MAX_ERRORS: usize = 20;
pub const PREFILL_LIST_LIMIT: i64 = 200;

const PREFILL_PAGE_TIMEOUT: Duration = Duration::from_secs(90);
const PREFILL_FLIGHT_TIMEOUT: Duration = Duration::from_secs(60);
const PREFILL_CONSECUTIVE_FAIL_LIMIT: i64 = 10;
const PREFILL_START_BODY_LIMIT: usize = 4 << 20;
const PREFILL_JOB_ID_ERR: &str = "invalid job id";

/// Cache-Control stored alongside cached page images (private, immutable, 1y).
const PAGE_IMAGE_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";

#[derive(Debug, Clone)]
struct PrefillRow {
    id: Uuid,
    user_id: Uuid,
    gallery_id: Option<i64>,
    token: String,
    title: String,
    urls: Vec<String>,
    status: String,
    total: i64,
    failed_count: i64,
    errors: Vec<PrefillItemError>,
    archive_key: Option<String>,
    #[allow(dead_code)]
    archive_size: Option<i64>,
    #[allow(dead_code)]
    archive_etag: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
}

fn col_opt_i64(row: &AnyRow, name: &str) -> Option<i64> {
    let value = col_i64(row, name);
    if value != 0 {
        Some(value)
    } else {
        None
    }
}

fn col_opt_str(row: &AnyRow, name: &str) -> Option<String> {
    let value = col_str(row, name);
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn row_to_prefill(row: &AnyRow) -> PrefillRow {
    let urls: Vec<String> = serde_json::from_value(col_json(row, "urls")).unwrap_or_default();
    let errors: Vec<PrefillItemError> =
        serde_json::from_value(col_json(row, "errors")).unwrap_or_default();
    PrefillRow {
        id: col_uuid(row, "job_id"),
        user_id: col_uuid(row, "user_id"),
        gallery_id: col_opt_i64(row, "gallery_id"),
        token: col_str(row, "token"),
        title: col_str(row, "title"),
        urls,
        status: col_str(row, "status"),
        total: col_i64(row, "total"),
        failed_count: col_i64(row, "failed_count"),
        errors,
        archive_key: col_opt_str(row, "archive_key"),
        archive_size: col_opt_i64(row, "archive_size"),
        archive_etag: col_opt_str(row, "archive_etag"),
        created_at: col_time(row, "created_at").unwrap_or_else(Utc::now),
        updated_at: col_time(row, "updated_at").unwrap_or_else(Utc::now),
        finished_at: col_time(row, "finished_at"),
    }
}

#[derive(Debug, Clone)]
struct RunSnapshot {
    done: i64,
    cached: i64,
    fetched: i64,
    failed: i64,
    errs: Vec<PrefillItemError>,
}

struct RunControl {
    tx: watch::Sender<bool>,
}

impl RunControl {
    fn new() -> Self {
        let (tx, _) = watch::channel(false);
        Self { tx }
    }

    fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

struct RunState {
    control: Arc<RunControl>,
    done: i64,
    cached: i64,
    fetched: i64,
    failed: i64,
    errs: Vec<PrefillItemError>,
}

#[derive(Debug, Clone)]
struct ImageResult {
    data: Bytes,
    content_type: String,
    cache_hit: bool,
    stored: bool,
}

/// Background prefill manager. Shared via `Arc`; the single worker is spawned
/// lazily by [`PrefillManager::ensure_started`] or [`PrefillManager::resume`].
pub struct PrefillManager {
    db: Db,
    cfg: Config,
    image_cache: Option<MinioCache>,
    archive: Option<ObjectStorage>,
    user_cookies: Arc<crate::usercookie::Service>,
    runs: std::sync::Mutex<HashMap<Uuid, RunState>>,
    wake: Notify,
    stop_notify: Notify,
    started: AtomicBool,
    stopped: AtomicBool,
    recovered: AtomicBool,
    recover_mu: AsyncMutex<()>,
    flights: std::sync::Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl PrefillManager {
    /// Build the manager. Accepts either a `Service` or an `Arc<Service>`.
    pub fn new<U: Into<Arc<crate::usercookie::Service>>>(
        db: Db,
        cfg: Config,
        image_cache: Option<MinioCache>,
        archive: Option<ObjectStorage>,
        user_cookies: U,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            cfg,
            image_cache,
            archive,
            user_cookies: user_cookies.into(),
            runs: std::sync::Mutex::new(HashMap::new()),
            wake: Notify::new(),
            stop_notify: Notify::new(),
            started: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            recovered: AtomicBool::new(false),
            recover_mu: AsyncMutex::new(()),
            flights: std::sync::Mutex::new(HashMap::new()),
        })
    }

    pub fn has_storage(&self) -> bool {
        self.image_cache.is_some() || self.archive.is_some()
    }

    pub fn signal(&self) {
        self.wake.notify_one();
    }

    /// Start the single worker (once) and re-queue jobs interrupted by a
    /// previous shutdown. Safe to call from any prefill request/startup path.
    pub async fn ensure_started(self: &Arc<Self>) {
        if !self.started.swap(true, Ordering::SeqCst) {
            let this = self.clone();
            tokio::spawn(async move {
                this.worker().await;
            });
        }
        if self.recovered.load(Ordering::SeqCst) {
            return;
        }
        let _guard = self.recover_mu.lock().await;
        if self.recovered.load(Ordering::SeqCst) {
            return;
        }
        self.recover_pending().await;
        self.recovered.store(true, Ordering::SeqCst);
        self.signal();
    }

    /// Startup entry point: ensure the worker is running and interrupted jobs
    /// are re-queued.
    pub async fn resume(self: &Arc<Self>) {
        self.ensure_started().await;
        self.signal();
    }

    /// Cancel all active runs and stop the worker loop.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        {
            let runs = self
                .runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for run in runs.values() {
                run.control.cancel();
            }
        }
        self.stop_notify.notify_waiters();
        self.wake.notify_one();
    }

    fn snapshot_runs(&self) -> HashMap<Uuid, RunSnapshot> {
        let runs = self
            .runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        runs.iter()
            .map(|(id, run)| {
                (
                    *id,
                    RunSnapshot {
                        done: run.done,
                        cached: run.cached,
                        fetched: run.fetched,
                        failed: run.failed,
                        errs: run.errs.clone(),
                    },
                )
            })
            .collect()
    }

    async fn recover_pending(&self) {
        if self.image_cache.is_none() && self.archive.is_none() {
            crate::log_event!(
                Warn,
                "prefill recover without storage; jobs will fail on pickup"
            );
        }
        let mut last_err = String::new();
        for attempt in 0..3 {
            let result = self
                .db
                .execute(
                    sql::get("prefill.requeue_running"),
                    vec![
                        Arg::Text(PREFILL_STATUS_QUEUED.to_string()),
                        ts_arg(Utc::now()),
                        Arg::Text(PREFILL_STATUS_RUNNING.to_string()),
                    ],
                )
                .await;
            match result {
                Ok(done) => {
                    let n = done.rows_affected();
                    if n > 0 {
                        crate::log_event!(
                            Info,
                            "prefill re-queued interrupted jobs",
                            "count" => n
                        );
                    }
                    self.signal();
                    return;
                }
                Err(err) => {
                    last_err = err.to_string();
                    crate::log_event!(
                        Warn,
                        "prefill recover attempt failed",
                        "attempt" => attempt + 1,
                        "error" => last_err.clone()
                    );
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        crate::log_event!(
            Error,
            "prefill recover failed after retries",
            "error" => last_err
        );
    }

    async fn worker(self: Arc<Self>) {
        let mut ticker = tokio::time::interval(Duration::from_secs(30));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick fires immediately; the Go ticker waits one period.
        ticker.tick().await;
        loop {
            if self.stopped.load(Ordering::SeqCst) {
                break;
            }
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = ticker.tick() => {}
                _ = self.stop_notify.notified() => {}
            }
            if self.stopped.load(Ordering::SeqCst) {
                break;
            }
            self.drain().await;
        }
    }

    async fn drain(self: &Arc<Self>) {
        loop {
            let Some((id, user_id)) = self.next_queued().await else {
                return;
            };
            self.run_job(id, user_id).await;
        }
    }

    /// Claim the oldest queued job by atomically flipping it to running.
    async fn next_queued(&self) -> Option<(Uuid, Uuid)> {
        loop {
            let sql = sql::render(
                "prefill.next_queued",
                &[("columns", sql::get("prefill.select_columns"))],
            );
            let row = match self
                .db
                .fetch_optional(&sql, vec![Arg::Text(PREFILL_STATUS_QUEUED.to_string())])
                .await
            {
                Ok(Some(row)) => row,
                Ok(None) => return None,
                Err(err) => {
                    crate::log_event!(
                        Error,
                        "prefill queue query failed",
                        "error" => err.to_string()
                    );
                    return None;
                }
            };
            let job_id = col_uuid(&row, "job_id");
            let user_id = col_uuid(&row, "user_id");
            let mut last_err = String::new();
            for attempt in 0..3 {
                let result = self
                    .db
                    .execute(
                        sql::get("prefill.claim_queued"),
                        vec![
                            Arg::Text(PREFILL_STATUS_RUNNING.to_string()),
                            ts_arg(Utc::now()),
                            Arg::Blob(uuid_blob(job_id)),
                            Arg::Blob(uuid_blob(user_id)),
                            Arg::Text(PREFILL_STATUS_QUEUED.to_string()),
                        ],
                    )
                    .await;
                match result {
                    Ok(done) => {
                        if done.rows_affected() == 0 {
                            break; // cancelled between query and claim
                        }
                        return Some((job_id, user_id));
                    }
                    Err(err) => {
                        last_err = err.to_string();
                        crate::log_event!(
                            Warn,
                            "prefill claim attempt failed",
                            "attempt" => attempt + 1,
                            "job_id" => job_id.to_string(),
                            "error" => last_err.clone()
                        );
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            crate::log_event!(
                Error,
                "prefill claim failed after retries",
                "job_id" => job_id.to_string(),
                "error" => last_err
            );
        }
    }

    async fn run_job(self: &Arc<Self>, id: Uuid, user_id: Uuid) {
        if self.image_cache.is_none() && self.archive.is_none() {
            self.finish_prefill_job(
                id,
                None,
                PREFILL_STATUS_FAILED,
                0,
                vec![PrefillItemError {
                    index: 0,
                    url: String::new(),
                    error: "no storage configured".to_string(),
                }],
                None,
            )
            .await;
            return;
        }

        let control = Arc::new(RunControl::new());
        {
            let mut runs = self
                .runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            runs.insert(
                id,
                RunState {
                    control: control.clone(),
                    done: 0,
                    cached: 0,
                    fetched: 0,
                    failed: 0,
                    errs: Vec::new(),
                },
            );
        }

        let result = AssertUnwindSafe(self.run_job_inner(id, user_id, control.clone()))
            .catch_unwind()
            .await;

        control.cancel();
        {
            let mut runs = self
                .runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            runs.remove(&id);
        }

        if let Err(panic) = result {
            let msg = if let Some(s) = panic.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = panic.downcast_ref::<String>() {
                s.clone()
            } else {
                "panic".to_string()
            };
            crate::log_event!(
                Error,
                "prefill job panic",
                "job_id" => id.to_string(),
                "panic" => msg
            );
            self.finish_prefill_job(
                id,
                Some(user_id),
                PREFILL_STATUS_FAILED,
                0,
                Vec::new(),
                None,
            )
            .await;
        }
    }

    async fn run_job_inner(self: &Arc<Self>, id: Uuid, user_id: Uuid, control: Arc<RunControl>) {
        let row = match self.get_job(user_id, id).await {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(err) => {
                crate::log_event!(
                    Error,
                    "prefill load failed",
                    "job_id" => id.to_string(),
                    "error" => err.to_string()
                );
                self.finish_prefill_job(
                    id,
                    Some(user_id),
                    PREFILL_STATUS_FAILED,
                    0,
                    vec![PrefillItemError {
                        index: 0,
                        url: String::new(),
                        error: format!("load failed: {err}"),
                    }],
                    None,
                )
                .await;
                return;
            }
        };
        if row.status != PREFILL_STATUS_RUNNING {
            return;
        }
        crate::log_event!(
            Info,
            "prefill job started",
            "job_id" => id.to_string(),
            "pages" => row.urls.len()
        );

        if self.image_cache.is_some() {
            let status = self
                .process_pages(id, row.user_id, &control, &row.urls)
                .await;
            if status != PREFILL_STATUS_COMPLETED {
                self.finish_with_run(id, row.user_id, status, None).await;
                return;
            }
            let all_failed = {
                let runs = self
                    .runs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                runs.get(&id)
                    .map(|run| run.failed >= row.urls.len() as i64)
                    .unwrap_or(false)
            };
            if !row.urls.is_empty() && all_failed {
                self.finish_with_run(id, row.user_id, PREFILL_STATUS_FAILED, None)
                    .await;
                return;
            }
        }

        let mut archive_info: Option<ObjectInfo> = None;
        if self.archive.is_some() {
            match self.build_archive(&row, control.clone()).await {
                Ok(info) => archive_info = Some(info),
                Err(archive_err) => {
                    if self.image_cache.is_none() {
                        {
                            let mut runs = self
                                .runs
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if let Some(run) = runs.get_mut(&id) {
                                run.failed += 1;
                                if run.errs.len() < PREFILL_MAX_ERRORS {
                                    run.errs.push(PrefillItemError {
                                        index: 0,
                                        url: String::new(),
                                        error: archive_err,
                                    });
                                }
                            }
                        }
                        self.finish_with_run(id, row.user_id, PREFILL_STATUS_FAILED, None)
                            .await;
                        return;
                    }
                    crate::log_event!(
                        Error,
                        "prefill archive build failed",
                        "job_id" => id.to_string(),
                        "error" => archive_err
                    );
                }
            }
        }

        self.finish_with_run(
            id,
            row.user_id,
            PREFILL_STATUS_COMPLETED,
            archive_info.as_ref(),
        )
        .await;
        crate::log_event!(
            Info,
            "prefill job finished",
            "job_id" => id.to_string(),
            "status" => PREFILL_STATUS_COMPLETED
        );
    }

    async fn process_pages(
        &self,
        id: Uuid,
        user_id: Uuid,
        control: &RunControl,
        urls: &[String],
    ) -> &'static str {
        let mut consecutive_fails: i64 = 0;
        for (i, page_url) in urls.iter().enumerate() {
            if control.is_cancelled() {
                return PREFILL_STATUS_CANCELLED;
            }
            let key = page_cache_key(page_url);
            let page_future = self.load_or_fetch_image(user_id, &key, page_url);
            let res = tokio::select! {
                _ = control.cancelled() => return PREFILL_STATUS_CANCELLED,
                r = tokio::time::timeout(PREFILL_PAGE_TIMEOUT, page_future) => {
                    match r {
                        Ok(value) => value,
                        Err(_) => Err("context deadline exceeded".to_string()),
                    }
                }
            };
            if control.is_cancelled() {
                return PREFILL_STATUS_CANCELLED;
            }
            let mut hit_limit = false;
            {
                let mut runs = self
                    .runs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let run = match runs.get_mut(&id) {
                    Some(run) => run,
                    None => return PREFILL_STATUS_CANCELLED,
                };
                match res {
                    Err(err) => {
                        run.done += 1;
                        run.failed += 1;
                        consecutive_fails += 1;
                        if run.errs.len() < PREFILL_MAX_ERRORS {
                            run.errs.push(PrefillItemError {
                                index: i as i64,
                                url: page_url.clone(),
                                error: err,
                            });
                        }
                        if consecutive_fails >= PREFILL_CONSECUTIVE_FAIL_LIMIT {
                            hit_limit = true;
                        }
                    }
                    Ok(image) => {
                        if image.cache_hit {
                            run.done += 1;
                            run.cached += 1;
                            consecutive_fails = 0;
                        } else if image.stored {
                            run.done += 1;
                            run.fetched += 1;
                            consecutive_fails = 0;
                        } else {
                            run.done += 1;
                            run.failed += 1;
                            consecutive_fails += 1;
                            if run.errs.len() < PREFILL_MAX_ERRORS {
                                run.errs.push(PrefillItemError {
                                    index: i as i64,
                                    url: page_url.clone(),
                                    error: "cache store failed".to_string(),
                                });
                            }
                            if consecutive_fails >= PREFILL_CONSECUTIVE_FAIL_LIMIT {
                                hit_limit = true;
                            }
                        }
                    }
                }
            }
            if hit_limit {
                return PREFILL_STATUS_FAILED;
            }
        }
        PREFILL_STATUS_COMPLETED
    }

    async fn finish_with_run(
        &self,
        id: Uuid,
        user_id: Uuid,
        status: &str,
        archive_info: Option<&ObjectInfo>,
    ) {
        let (failed, errs) = {
            let runs = self
                .runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            runs.get(&id)
                .map(|run| (run.failed, run.errs.clone()))
                .unwrap_or((0, Vec::new()))
        };
        self.finish_prefill_job(id, Some(user_id), status, failed, errs, archive_info)
            .await;
    }

    async fn finish_prefill_job(
        &self,
        id: Uuid,
        user_id: Option<Uuid>,
        status: &str,
        failed: i64,
        errs: Vec<PrefillItemError>,
        archive_info: Option<&ObjectInfo>,
    ) {
        let errs_value = serde_json::to_value(&errs).unwrap_or_else(|_| serde_json::json!([]));
        let now = Utc::now();
        let enforce_user = matches!(user_id, Some(uid) if !uid.is_nil());
        let mut last_err = String::new();
        for attempt in 0..3 {
            let mut sets = vec![
                sql::get("prefill.set_status"),
                sql::get("prefill.set_failed_count"),
                sql::get("prefill.set_errors"),
                sql::get("prefill.set_finished_at"),
                sql::get("prefill.set_updated_at"),
            ];
            let mut args = vec![
                Arg::Text(status.to_string()),
                Arg::Int(failed),
                json_arg(&errs_value),
                ts_arg(now),
                ts_arg(now),
            ];
            if let Some(info) = archive_info {
                sets.push(sql::get("prefill.set_archive_key"));
                sets.push(sql::get("prefill.set_archive_size"));
                sets.push(sql::get("prefill.set_archive_etag"));
                args.push(Arg::Text(info.key.clone()));
                args.push(Arg::Int(info.size));
                args.push(Arg::Text(info.e_tag.clone()));
            }
            let mut where_sql = sql::render(
                "prefill.where_finish",
                &[
                    ("queued", PREFILL_STATUS_QUEUED),
                    ("running", PREFILL_STATUS_RUNNING),
                ],
            );
            args.push(Arg::Blob(uuid_blob(id)));
            if enforce_user {
                where_sql.push_str(sql::get("prefill.where_and_user"));
                args.push(Arg::Blob(uuid_blob(user_id.unwrap())));
            }
            let sets_sql = sets.join(", ");
            let sql = sql::render(
                "prefill.update_job",
                &[("sets", &sets_sql), ("where", &where_sql)],
            );
            match self.db.execute(&sql, args).await {
                Ok(done) => {
                    if done.rows_affected() == 0 {
                        crate::log_event!(
                            Info,
                            "prefill job terminal state already set",
                            "job_id" => id.to_string()
                        );
                    }
                    return;
                }
                Err(err) => {
                    last_err = err.to_string();
                    crate::log_event!(
                        Warn,
                        "prefill finish attempt failed",
                        "attempt" => attempt + 1,
                        "job_id" => id.to_string(),
                        "error" => last_err.clone()
                    );
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        crate::log_event!(
            Error,
            "prefill finish failed after retries",
            "job_id" => id.to_string(),
            "error" => last_err
        );
    }

    fn cancel_run(&self, id: Uuid) -> bool {
        let runs = self
            .runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(run) = runs.get(&id) {
            run.control.cancel();
            true
        } else {
            false
        }
    }

    fn record_archive_success(&self, id: Uuid, archive_only: bool) {
        if !archive_only {
            return;
        }
        let mut runs = self
            .runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(run) = runs.get_mut(&id) {
            run.done += 1;
            run.fetched += 1;
        }
    }

    fn record_archive_missing(
        &self,
        id: Uuid,
        archive_only: bool,
        index: usize,
        page_url: &str,
        err: &str,
    ) {
        let mut runs = self
            .runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(run) = runs.get_mut(&id) {
            run.failed += 1;
            if archive_only {
                run.done += 1;
            }
            if run.errs.len() < PREFILL_MAX_ERRORS {
                run.errs.push(PrefillItemError {
                    index: index as i64,
                    url: page_url.to_string(),
                    error: err.to_string(),
                });
            }
        }
    }

    async fn get_job(&self, user_id: Uuid, id: Uuid) -> Result<Option<PrefillRow>, sqlx::Error> {
        let sql = sql::render(
            "prefill.get_job",
            &[("columns", sql::get("prefill.select_columns"))],
        );
        let row = self
            .db
            .fetch_optional(
                &sql,
                vec![Arg::Blob(uuid_blob(id)), Arg::Blob(uuid_blob(user_id))],
            )
            .await?;
        Ok(row.as_ref().map(row_to_prefill))
    }

    async fn user_session(&self, user_id: Uuid) -> Result<crate::usercookie::UserSession, String> {
        self.user_cookies.client(user_id).await
    }

    async fn fetch_upstream_image(
        &self,
        session: &crate::usercookie::UserSession,
        page_url: &str,
    ) -> Result<(Vec<u8>, String), String> {
        crate::exhentai::fetch_page_image(session, page_url)
            .await
            .map_err(|err| err.to_string())
    }

    async fn acquire_flight(
        &self,
        flight_key: &str,
    ) -> (Arc<AsyncMutex<()>>, tokio::sync::OwnedMutexGuard<()>) {
        let lock = {
            let mut map = self
                .flights
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.entry(flight_key.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        let guard = lock.clone().lock_owned().await;
        (lock, guard)
    }

    fn release_flight(&self, flight_key: &str, lock: Arc<AsyncMutex<()>>) {
        let mut map = self
            .flights
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let remove = map
            .get(flight_key)
            .map(|current| Arc::ptr_eq(current, &lock) && Arc::strong_count(&lock) <= 2)
            .unwrap_or(false);
        if remove {
            map.remove(flight_key);
        }
    }

    async fn load_or_fetch_image(
        &self,
        user_id: Uuid,
        key: &str,
        page_url: &str,
    ) -> Result<ImageResult, String> {
        // Match Go: the upstream session is resolved even for a cache hit so a
        // missing cookie is reported consistently.
        let session = self.user_session(user_id).await?;
        let Some(cache) = self.image_cache.as_ref() else {
            let (data, content_type) = self.fetch_upstream_image(&session, page_url).await?;
            return Ok(ImageResult {
                data: Bytes::from(data),
                content_type,
                cache_hit: false,
                stored: false,
            });
        };
        let flight_key = format!("{user_id}|{key}");
        let (lock, guard) = self.acquire_flight(&flight_key).await;
        let result = match tokio::time::timeout(PREFILL_FLIGHT_TIMEOUT, async {
            match cache.get(key).await {
                Ok((data, content_type)) => Ok(ImageResult {
                    data: Bytes::from(data),
                    content_type,
                    cache_hit: true,
                    stored: true,
                }),
                Err(get_err) if imagecache::is_not_found(&get_err) => {
                    let (data, content_type) =
                        self.fetch_upstream_image(&session, page_url).await?;
                    let stored = match cache
                        .put(key, data.clone(), &content_type, PAGE_IMAGE_CACHE_CONTROL)
                        .await
                    {
                        Ok(()) => true,
                        Err(put_err) => {
                            crate::log_event!(
                                Error,
                                "cached-image store failed",
                                "key" => log_key_prefix(key),
                                "error" => put_err
                            );
                            false
                        }
                    };
                    Ok(ImageResult {
                        data: Bytes::from(data),
                        content_type,
                        cache_hit: false,
                        stored,
                    })
                }
                Err(get_err) => Err(get_err),
            }
        })
        .await
        {
            Ok(result) => result,
            Err(_) => Err("context deadline exceeded".to_string()),
        };
        drop(guard);
        self.release_flight(&flight_key, lock);
        result
    }

    /// Fetch one page's raw image bytes and content type, through the cache
    /// when enabled and straight from upstream otherwise.
    async fn fetch_page(&self, user_id: Uuid, page_url: &str) -> Result<(Bytes, String), String> {
        if self.image_cache.is_some() {
            let key = page_cache_key(page_url);
            let result = self.load_or_fetch_image(user_id, &key, page_url).await?;
            return Ok((result.data, result.content_type));
        }
        let session = self.user_session(user_id).await?;
        let (data, content_type) = self.fetch_upstream_image(&session, page_url).await?;
        Ok((Bytes::from(data), content_type))
    }

    async fn fetch_page_timeout(
        &self,
        user_id: Uuid,
        page_url: &str,
    ) -> Result<(Bytes, String), String> {
        match tokio::time::timeout(PREFILL_PAGE_TIMEOUT, self.fetch_page(user_id, page_url)).await {
            Ok(result) => result,
            Err(_) => Err("context deadline exceeded".to_string()),
        }
    }

    async fn build_archive(
        self: &Arc<Self>,
        row: &PrefillRow,
        control: Arc<RunControl>,
    ) -> Result<ObjectInfo, String> {
        let storage = self
            .archive
            .as_ref()
            .ok_or_else(|| "archive is not configured".to_string())?
            .clone();
        let key = prefill_archive_key(row.user_id, row.id, &row.title);
        let archive_only = self.image_cache.is_none();
        if control.is_cancelled() {
            return Err("context canceled".to_string());
        }

        let fetch_manager = self.clone();
        let fetch_control = control.clone();
        let fetch_user = row.user_id;
        let fetch_job = row.id;
        let fetch = move |page_url: String| {
            let manager = fetch_manager.clone();
            let ctl = fetch_control.clone();
            async move {
                let outcome = tokio::select! {
                    _ = ctl.cancelled() => return Err("context canceled".to_string()),
                    result = manager.fetch_page_timeout(fetch_user, &page_url) => result,
                };
                match outcome {
                    Ok((data, content_type)) => {
                        manager.record_archive_success(fetch_job, archive_only);
                        Ok(crate::archive::FetchedPage::new(
                            data.to_vec(),
                            content_type,
                        ))
                    }
                    Err(err) => Err(err),
                }
            }
        };

        let missing_manager = self.clone();
        let missing_job = row.id;
        let on_missing: crate::archive::MissingCallback =
            Arc::new(move |index: usize, page_url: &str, err: &str| {
                missing_manager.record_archive_missing(
                    missing_job,
                    archive_only,
                    index,
                    page_url,
                    err,
                );
            });
        let name_entry: crate::archive::NameEntryFn =
            Arc::new(|index: usize, page_url: &str, content_type: &str| {
                format!(
                    "{:03}{}",
                    index + 1,
                    crate::archive::ext_for_content_type(content_type, page_url)
                )
            });
        let opts = crate::archive::Options {
            concurrency: self.cfg.zip_archive.concurrency.max(1),
            name_entry: Some(name_entry),
            missing_name: "_missing.txt".to_string(),
            on_missing: Some(on_missing),
        };
        let (info, result) =
            crate::archive::build_and_upload(&storage, &key, &row.urls, &fetch, &opts).await?;
        if control.is_cancelled() {
            let _ = storage.delete(&key).await;
            return Err("context canceled".to_string());
        }
        if !row.urls.is_empty() && result.missing >= row.urls.len() {
            let _ = storage.delete(&key).await;
            return Err(format!("all {} pages failed to fetch", row.urls.len()));
        }
        crate::log_event!(
            Info,
            "prefill archive stored",
            "job_id" => row.id.to_string(),
            "key" => key,
            "size" => info.size,
            "missing" => result.missing
        );
        Ok(info)
    }
}

fn page_cache_key(page_url: &str) -> String {
    imagecache::cache_key(imagecache::IMAGE_CACHE_PREFIX, page_url)
}

fn log_key_prefix(key: &str) -> String {
    key.chars().take(16).collect()
}

fn prefill_job_json(row: &PrefillRow, runs: &HashMap<Uuid, RunSnapshot>) -> PrefillJobJson {
    let mut progress: Option<PrefillProgressJson> = None;
    let mut failed_count = row.failed_count;
    let mut errors = row.errors.clone();
    if let Some(snap) = runs.get(&row.id) {
        if row.status == PREFILL_STATUS_RUNNING {
            progress = Some(PrefillProgressJson {
                done: snap.done,
                cached: snap.cached,
                fetched: snap.fetched,
            });
            failed_count = snap.failed;
            errors = snap.errs.clone();
        }
    }
    PrefillJobJson {
        id: row.id.to_string(),
        gallery_id: row.gallery_id,
        token: row.token.clone(),
        title: row.title.clone(),
        status: row.status.clone(),
        total: row.total,
        progress,
        failed_count,
        errors,
        archive_ready: row.archive_key.is_some(),
        created_at: row.created_at,
        updated_at: row.updated_at,
        finished_at: row.finished_at,
    }
}

fn parse_job_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw.trim()).map_err(|_| ApiError::bad_request(PREFILL_JOB_ID_ERR))
}

// ==================== ZIP writer ====================

const ZIP_LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const ZIP_CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const ZIP_END_OF_CENTRAL_DIR_SIG: u32 = 0x0605_4b50;
const ZIP_DOS_DATE_1980_01_01: u16 = 0x0021;
const ZIP_DOS_TIME: u16 = 0;

struct ZipCentralRecord {
    name: String,
    crc: u32,
    size: u32,
    offset: u32,
}

struct ZipEncoder {
    offset: u64,
    records: Vec<ZipCentralRecord>,
}

impl ZipEncoder {
    fn new() -> Self {
        Self {
            offset: 0,
            records: Vec::new(),
        }
    }

    /// Build a stored (uncompressed) local file header and return it with the
    /// untouched payload. The caller sends both to the output stream.
    fn entry(&mut self, name: &str, data: &Bytes) -> Result<(Bytes, Bytes), String> {
        let name_bytes = name.as_bytes();
        if name_bytes.len() > u16::MAX as usize {
            return Err("zip entry name too long".to_string());
        }
        let size = u32::try_from(data.len()).map_err(|_| "zip entry too large".to_string())?;
        let offset = u32::try_from(self.offset).map_err(|_| "zip archive too large".to_string())?;
        let crc = crc32fast::hash(data);
        let mut header = Vec::with_capacity(30 + name_bytes.len());
        header.extend_from_slice(&ZIP_LOCAL_FILE_HEADER_SIG.to_le_bytes());
        header.extend_from_slice(&20u16.to_le_bytes()); // version needed
        header.extend_from_slice(&0u16.to_le_bytes()); // flags
        header.extend_from_slice(&0u16.to_le_bytes()); // method: store
        header.extend_from_slice(&ZIP_DOS_TIME.to_le_bytes());
        header.extend_from_slice(&ZIP_DOS_DATE_1980_01_01.to_le_bytes());
        header.extend_from_slice(&crc.to_le_bytes());
        header.extend_from_slice(&size.to_le_bytes());
        header.extend_from_slice(&size.to_le_bytes());
        header.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // extra length
        header.extend_from_slice(name_bytes);

        self.offset = self
            .offset
            .saturating_add(header.len() as u64)
            .saturating_add(data.len() as u64);
        self.records.push(ZipCentralRecord {
            name: name.to_string(),
            crc,
            size,
            offset,
        });
        Ok((Bytes::from(header), data.clone()))
    }

    fn finish(&self) -> Result<Bytes, String> {
        let entry_count =
            u16::try_from(self.records.len()).map_err(|_| "too many zip entries".to_string())?;
        let central_offset =
            u32::try_from(self.offset).map_err(|_| "zip archive too large".to_string())?;
        let mut central = Vec::new();
        for record in &self.records {
            let name_bytes = record.name.as_bytes();
            central.extend_from_slice(&ZIP_CENTRAL_DIR_SIG.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&20u16.to_le_bytes()); // version needed
            central.extend_from_slice(&0u16.to_le_bytes()); // flags
            central.extend_from_slice(&0u16.to_le_bytes()); // method: store
            central.extend_from_slice(&ZIP_DOS_TIME.to_le_bytes());
            central.extend_from_slice(&ZIP_DOS_DATE_1980_01_01.to_le_bytes());
            central.extend_from_slice(&record.crc.to_le_bytes());
            central.extend_from_slice(&record.size.to_le_bytes());
            central.extend_from_slice(&record.size.to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra length
            central.extend_from_slice(&0u16.to_le_bytes()); // comment length
            central.extend_from_slice(&0u16.to_le_bytes()); // disk number start
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            central.extend_from_slice(&record.offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let central_size = u32::try_from(central.len())
            .map_err(|_| "zip central directory too large".to_string())?;
        let mut out = central;
        out.extend_from_slice(&ZIP_END_OF_CENTRAL_DIR_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number
        out.extend_from_slice(&0u16.to_le_bytes()); // central dir disk
        out.extend_from_slice(&entry_count.to_le_bytes());
        out.extend_from_slice(&entry_count.to_le_bytes());
        out.extend_from_slice(&central_size.to_le_bytes());
        out.extend_from_slice(&central_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment length
        Ok(Bytes::from(out))
    }
}

async fn send_zip_entry(
    tx: &mpsc::Sender<Result<Bytes, String>>,
    zip: &mut ZipEncoder,
    name: &str,
    data: Bytes,
) -> bool {
    match zip.entry(name, &data) {
        Ok((header, payload)) => {
            if tx.send(Ok(header)).await.is_err() {
                return false;
            }
            if !payload.is_empty() && tx.send(Ok(payload)).await.is_err() {
                return false;
            }
            true
        }
        Err(err) => {
            let _ = tx.send(Err(err)).await;
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn zip_http_producer(
    manager: Arc<PrefillManager>,
    user_id: Uuid,
    urls: Vec<String>,
    first_index: usize,
    first_data: Bytes,
    first_content_type: String,
    initial_missing: Vec<String>,
    tx: mpsc::Sender<Result<Bytes, String>>,
) {
    let mut zip = ZipEncoder::new();
    let first_url = match urls.get(first_index) {
        Some(url) => url,
        None => return,
    };
    let first_name = format!(
        "{:03}{}",
        first_index + 1,
        prefill_image_ext(&first_content_type, first_url)
    );
    if !send_zip_entry(&tx, &mut zip, &first_name, first_data).await {
        return;
    }
    let mut missing = initial_missing;
    for (i, page_url) in urls.iter().enumerate().skip(first_index + 1) {
        let outcome = tokio::select! {
            _ = tx.closed() => return,
            outcome = manager.fetch_page_timeout(user_id, page_url) => outcome,
        };
        match outcome {
            Ok((data, content_type)) => {
                let name = format!("{:03}{}", i + 1, prefill_image_ext(&content_type, page_url));
                if !send_zip_entry(&tx, &mut zip, &name, data).await {
                    return;
                }
            }
            Err(err) => {
                crate::log_event!(
                    Error,
                    "prefill zip fetch failed",
                    "index" => i,
                    "error" => err.clone()
                );
                missing.push(format!("{}: {}", i + 1, err));
            }
        }
    }
    if !missing.is_empty() {
        let manifest = Bytes::from(missing.join("\n"));
        if !send_zip_entry(&tx, &mut zip, "_missing.txt", manifest).await {
            return;
        }
    }
    match zip.finish() {
        Ok(tail) => {
            let _ = tx.send(Ok(tail)).await;
        }
        Err(err) => {
            let _ = tx.send(Err(err)).await;
        }
    }
}

// ==================== Helpers ====================

pub fn prefill_image_ext(content_type: &str, page_url: &str) -> String {
    crate::archive::ext_for_content_type(content_type, page_url).to_string()
}

/// Names a stored ZIP archive object: `user/job/<sanitized title>.zip`.
pub fn prefill_archive_key(user_id: Uuid, job_id: Uuid, title: &str) -> String {
    format!("{user_id}/{job_id}/{}.zip", prefill_zip_filename(title))
}

/// Sanitize a job title for use as a filename (also safe as a single key path
/// segment). Mirrors the frontend's sanitizeFilename.
pub fn prefill_zip_filename(title: &str) -> String {
    let mut mapped = String::with_capacity(title.len());
    for ch in title.chars() {
        let code = ch as u32;
        if ch == '"'
            || ch == '\\'
            || matches!(ch, '<' | '>' | ':' | '|' | '?' | '*' | '/')
            || code < 0x20
            || code == 0x7f
        {
            mapped.push(' ');
        } else {
            mapped.push(ch);
        }
    }
    let collapsed = mapped.split_whitespace().collect::<Vec<&str>>().join(" ");
    let limited: String = collapsed.chars().take(100).collect();
    let name = limited.trim().to_string();
    if name.is_empty() {
        "download".to_string()
    } else {
        name
    }
}

pub fn zip_content_disposition(name: &str) -> String {
    format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_fallback(name),
        rfc5987_escape(name)
    )
}

pub fn ascii_fallback(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        let code = ch as u32;
        if (0x20..0x7f).contains(&code) && ch != '"' && ch != '\\' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "download".to_string()
    } else {
        out
    }
}

pub fn rfc5987_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if is_attr_char(byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn is_attr_char(byte: u8) -> bool {
    if byte.is_ascii_alphanumeric() {
        return true;
    }
    matches!(
        byte,
        b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
    )
}

fn apply_zip_headers(headers: &mut HeaderMap, name: &str) {
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(value) = HeaderValue::from_str(&zip_content_disposition(name)) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

// ==================== Handlers ====================

#[derive(Debug, Default, serde::Deserialize)]
struct PrefillStartRequest {
    #[serde(default)]
    gallery_id: Option<i64>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    urls: Option<Vec<String>>,
}

pub async fn prefill_start(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    req: Request,
) -> ApiResult {
    let body = req.into_body();
    let raw = axum::body::to_bytes(body, PREFILL_START_BODY_LIMIT)
        .await
        .map_err(|_| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"))?;
    let req: PrefillStartRequest = parse_json_body(&raw, PREFILL_START_BODY_LIMIT)?;

    let urls = req.urls.unwrap_or_default();
    if urls.is_empty() {
        return Err(ApiError::bad_request("urls must not be empty"));
    }
    if urls.len() > PREFILL_MAX_URIS {
        return Err(ApiError::bad_request(format!(
            "too many urls (max {PREFILL_MAX_URIS})"
        )));
    }
    for page_url in &urls {
        crate::exhentai::validate_page_url(page_url).map_err(ApiError::bad_request)?;
    }
    if !state.prefill.has_storage() {
        return Err(ApiError::service_unavailable("no storage configured"));
    }
    state.prefill.ensure_started().await;

    let uid = principal.id;
    let gallery_id = req.gallery_id.unwrap_or(0);
    let token = req.token.unwrap_or_default();
    let title = req.title.unwrap_or_default();

    if gallery_id != 0 && !token.is_empty() {
        let sql = sql::render(
            "prefill.find_active",
            &[("columns", sql::get("prefill.select_columns"))],
        );
        let existing = state
            .prefill
            .db
            .fetch_optional(
                &sql,
                vec![
                    Arg::Blob(uuid_blob(uid)),
                    Arg::Int(gallery_id),
                    Arg::Text(token.clone()),
                    Arg::Text(PREFILL_STATUS_QUEUED.to_string()),
                    Arg::Text(PREFILL_STATUS_RUNNING.to_string()),
                ],
            )
            .await;
        match existing {
            Ok(Some(row)) => {
                let row = row_to_prefill(&row);
                let runs = state.prefill.snapshot_runs();
                let job = prefill_job_json(&row, &runs);
                return Ok(json(StatusCode::OK, &job));
            }
            Ok(None) => {}
            Err(err) => {
                crate::log_event!(
                    Error,
                    "prefill dedupe query failed",
                    "error" => err.to_string()
                );
                return Err(ApiError::internal("query prefill job failed"));
            }
        }
    }

    let now = Utc::now();
    let job_id = Uuid::now_v7();
    let urls_value = serde_json::to_value(&urls).unwrap_or_else(|_| serde_json::json!([]));
    let insert_sql = sql::get("prefill.insert_job");
    let gallery_arg = if gallery_id != 0 {
        Arg::Int(gallery_id)
    } else {
        Arg::Null
    };
    let insert = state
        .prefill
        .db
        .execute(
            insert_sql,
            vec![
                Arg::Blob(uuid_blob(job_id)),
                Arg::Blob(uuid_blob(uid)),
                gallery_arg,
                Arg::Text(token.clone()),
                Arg::Text(title.clone()),
                json_arg(&urls_value),
                Arg::Text(PREFILL_STATUS_QUEUED.to_string()),
                Arg::Int(urls.len() as i64),
                Arg::Int(0),
                ts_arg(now),
                ts_arg(now),
            ],
        )
        .await;
    if let Err(err) = insert {
        crate::log_event!(
            Error,
            "prefill create failed",
            "error" => err.to_string()
        );
        return Err(ApiError::internal("create prefill job failed"));
    }
    let total_pages = urls.len() as i64;
    let row = PrefillRow {
        id: job_id,
        user_id: uid,
        gallery_id: if gallery_id != 0 {
            Some(gallery_id)
        } else {
            None
        },
        token,
        title,
        urls,
        status: PREFILL_STATUS_QUEUED.to_string(),
        total: total_pages,
        failed_count: 0,
        errors: Vec::new(),
        archive_key: None,
        archive_size: None,
        archive_etag: None,
        created_at: now,
        updated_at: now,
        finished_at: None,
    };
    state.prefill.signal();
    let runs = state.prefill.snapshot_runs();
    let job = prefill_job_json(&row, &runs);
    Ok(json(StatusCode::ACCEPTED, &job))
}

pub async fn prefill_list(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult {
    state.prefill.ensure_started().await;
    let uid = principal.id;
    let runs = state.prefill.snapshot_runs();
    let limit = PREFILL_LIST_LIMIT.to_string();
    let sql = sql::render(
        "prefill.list_jobs",
        &[
            ("columns", sql::get("prefill.select_columns")),
            ("limit", &limit),
        ],
    );
    let rows = state
        .prefill
        .db
        .fetch_all(&sql, vec![Arg::Blob(uuid_blob(uid))])
        .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(err) => {
            crate::log_event!(
                Error,
                "prefill list failed",
                "error" => err.to_string()
            );
            return Err(ApiError::internal("query prefill jobs failed"));
        }
    };
    let jobs: Vec<PrefillJobJson> = rows
        .iter()
        .map(row_to_prefill)
        .map(|row| prefill_job_json(&row, &runs))
        .collect();
    Ok(json_ok(&serde_json::json!({ "jobs": jobs })))
}

pub async fn prefill_get(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path(id_raw): Path<String>,
) -> ApiResult {
    state.prefill.ensure_started().await;
    let id = parse_job_id(&id_raw)?;
    let uid = principal.id;
    let row = match state.prefill.get_job(uid, id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(ApiError::not_found("prefill job not found")),
        Err(err) => {
            crate::log_event!(
                Error,
                "prefill get failed",
                "job_id" => id.to_string(),
                "error" => err.to_string()
            );
            return Err(ApiError::internal("query prefill job failed"));
        }
    };
    let runs = state.prefill.snapshot_runs();
    Ok(json_ok(&prefill_job_json(&row, &runs)))
}

pub async fn prefill_cancel(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path(id_raw): Path<String>,
) -> ApiResult {
    state.prefill.ensure_started().await;
    let id = parse_job_id(&id_raw)?;
    let uid = principal.id;
    for _ in 0..3 {
        let row = match state.prefill.get_job(uid, id).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err(ApiError::not_found("prefill job not found")),
            Err(err) => {
                crate::log_event!(
                    Error,
                    "prefill cancel get failed",
                    "job_id" => id.to_string(),
                    "error" => err.to_string()
                );
                return Err(ApiError::internal("query prefill job failed"));
            }
        };
        if row.status != PREFILL_STATUS_QUEUED && row.status != PREFILL_STATUS_RUNNING {
            if row.status == PREFILL_STATUS_CANCELLED {
                let runs = state.prefill.snapshot_runs();
                return Ok(json_ok(&prefill_job_json(&row, &runs)));
            }
            return Err(ApiError::conflict("job already finished"));
        }
        let now = Utc::now();
        let update = state
            .prefill
            .db
            .execute(
                sql::get("prefill.finish_terminal"),
                vec![
                    Arg::Text(PREFILL_STATUS_CANCELLED.to_string()),
                    ts_arg(now),
                    ts_arg(now),
                    Arg::Blob(uuid_blob(id)),
                    Arg::Blob(uuid_blob(uid)),
                    Arg::Text(row.status.clone()),
                ],
            )
            .await;
        let done = match update {
            Ok(done) => done,
            Err(err) => {
                crate::log_event!(
                    Error,
                    "prefill cancel failed",
                    "job_id" => id.to_string(),
                    "error" => err.to_string()
                );
                return Err(ApiError::internal("cancel prefill job failed"));
            }
        };
        if done.rows_affected() == 1 {
            if row.status == PREFILL_STATUS_RUNNING {
                state.prefill.cancel_run(id);
            }
            let mut cancelled = row;
            cancelled.status = PREFILL_STATUS_CANCELLED.to_string();
            cancelled.finished_at = Some(now);
            let runs = state.prefill.snapshot_runs();
            return Ok(json_ok(&prefill_job_json(&cancelled, &runs)));
        }
    }
    Err(ApiError::conflict("cancel conflict, retry"))
}

pub async fn prefill_delete(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path(id_raw): Path<String>,
) -> ApiResult {
    state.prefill.ensure_started().await;
    let id = parse_job_id(&id_raw)?;
    let uid = principal.id;
    let row = match state.prefill.get_job(uid, id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(ApiError::not_found("prefill job not found")),
        Err(err) => {
            crate::log_event!(
                Error,
                "prefill get failed",
                "job_id" => id.to_string(),
                "error" => err.to_string()
            );
            return Err(ApiError::internal("query prefill job failed"));
        }
    };
    if row.status == PREFILL_STATUS_QUEUED || row.status == PREFILL_STATUS_RUNNING {
        return Err(ApiError::conflict("job is active, cancel it first"));
    }
    let deleted = state
        .prefill
        .db
        .execute(
            sql::get("prefill.delete_job"),
            vec![
                Arg::Blob(uuid_blob(id)),
                Arg::Blob(uuid_blob(uid)),
                Arg::Text(PREFILL_STATUS_COMPLETED.to_string()),
                Arg::Text(PREFILL_STATUS_CANCELLED.to_string()),
                Arg::Text(PREFILL_STATUS_FAILED.to_string()),
            ],
        )
        .await;
    let deleted = match deleted {
        Ok(done) => done.rows_affected(),
        Err(err) => {
            crate::log_event!(
                Error,
                "prefill delete failed",
                "job_id" => id.to_string(),
                "error" => err.to_string()
            );
            return Err(ApiError::internal("delete prefill job failed"));
        }
    };
    if deleted == 0 {
        return Err(ApiError::conflict("job is active, cancel it first"));
    }
    if let (Some(archive), Some(key)) = (state.prefill.archive.as_ref(), row.archive_key.as_deref())
    {
        if let Err(err) = archive.delete(key).await {
            crate::log_event!(
                Warn,
                "prefill archive delete failed",
                "job_id" => id.to_string(),
                "key" => key,
                "error" => err
            );
        }
    }
    Ok(json_ok(&serde_json::json!({ "deleted": deleted })))
}

pub async fn prefill_cleanup(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    state.prefill.ensure_started().await;
    let raw_days = params.get("days").map(|s| s.as_str()).unwrap_or("30");
    let days: i64 = raw_days
        .parse()
        .map_err(|_| ApiError::bad_request("invalid days"))?;
    if days < 0 {
        return Err(ApiError::bad_request("invalid days"));
    }
    let uid = principal.id;
    let cutoff = Utc::now() - ChronoDuration::days(days);
    let columns = sql::get("prefill.select_columns");
    let select_sql = if days > 0 {
        sql::render("prefill.select_cleanup_cutoff", &[("columns", columns)])
    } else {
        sql::render("prefill.select_cleanup_all", &[("columns", columns)])
    };
    let mut select_args = vec![
        Arg::Blob(uuid_blob(uid)),
        Arg::Text(PREFILL_STATUS_COMPLETED.to_string()),
        Arg::Text(PREFILL_STATUS_CANCELLED.to_string()),
        Arg::Text(PREFILL_STATUS_FAILED.to_string()),
    ];
    if days > 0 {
        select_args.push(ts_arg(cutoff));
    }
    let rows = state.prefill.db.fetch_all(&select_sql, select_args).await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(err) => {
            crate::log_event!(
                Error,
                "prefill cleanup query failed",
                "error" => err.to_string()
            );
            return Err(ApiError::internal("cleanup prefill jobs failed"));
        }
    };
    if rows.is_empty() {
        return Ok(json_ok(&serde_json::json!({ "days": days, "deleted": 0 })));
    }
    let jobs: Vec<PrefillRow> = rows.iter().map(row_to_prefill).collect();
    let archive_keys: Vec<String> = jobs
        .iter()
        .filter_map(|job| job.archive_key.clone())
        .filter(|key| !key.is_empty())
        .collect();
    let delete_sql = if days > 0 {
        sql::get("prefill.delete_cleanup_cutoff")
    } else {
        sql::get("prefill.delete_cleanup_all")
    };
    let mut delete_args = vec![
        Arg::Blob(uuid_blob(uid)),
        Arg::Text(PREFILL_STATUS_COMPLETED.to_string()),
        Arg::Text(PREFILL_STATUS_CANCELLED.to_string()),
        Arg::Text(PREFILL_STATUS_FAILED.to_string()),
    ];
    if days > 0 {
        delete_args.push(ts_arg(cutoff));
    }
    let deleted = match state.prefill.db.execute(delete_sql, delete_args).await {
        Ok(done) => done.rows_affected(),
        Err(err) => {
            crate::log_event!(
                Error,
                "prefill cleanup failed",
                "error" => err.to_string()
            );
            return Err(ApiError::internal("cleanup prefill jobs failed"));
        }
    };
    if let Some(archive) = state.prefill.archive.as_ref() {
        for key in archive_keys {
            if let Err(err) = archive.delete(&key).await {
                crate::log_event!(
                    Warn,
                    "prefill archive cleanup failed",
                    "key" => key,
                    "error" => err
                );
            }
        }
    }
    Ok(json_ok(
        &serde_json::json!({ "days": days, "deleted": deleted }),
    ))
}

fn validate_zip_access(state: &SharedState) -> Result<(), ApiError> {
    if !state.prefill.has_storage() {
        return Err(ApiError::service_unavailable("no storage configured"));
    }
    Ok(())
}

pub async fn prefill_zip(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path(id_raw): Path<String>,
) -> ApiResult {
    validate_zip_access(&state)?;
    let id = parse_job_id(&id_raw)?;
    let uid = principal.id;
    let row = match state.prefill.get_job(uid, id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(ApiError::not_found("prefill job not found")),
        Err(err) => {
            crate::log_event!(
                Error,
                "prefill get failed",
                "job_id" => id.to_string(),
                "error" => err.to_string()
            );
            return Err(ApiError::internal("query prefill job failed"));
        }
    };

    let name = prefill_zip_filename(&row.title);

    if let (Some(storage), Some(key)) = (state.prefill.archive.as_ref(), row.archive_key.as_deref())
    {
        if state.prefill.cfg.zip_archive.presign_download {
            let disposition = zip_content_disposition(&name);
            match storage
                .presign_get(
                    key,
                    state.prefill.cfg.zip_archive.presign_expiry.as_secs(),
                    Some(&disposition),
                )
                .await
            {
                Ok(location) => match HeaderValue::from_str(&location) {
                    Ok(value) => {
                        let mut resp = Response::new(Body::empty());
                        *resp.status_mut() = StatusCode::FOUND;
                        resp.headers_mut().insert(header::LOCATION, value);
                        return Ok(resp);
                    }
                    Err(err) => {
                        crate::log_event!(
                            Error,
                            "prefill archive presign failed; proxying instead",
                            "job_id" => id.to_string(),
                            "error" => err.to_string()
                        );
                    }
                },
                Err(err) => {
                    crate::log_event!(
                        Error,
                        "prefill archive presign failed; proxying instead",
                        "job_id" => id.to_string(),
                        "error" => err
                    );
                }
            }
        }
        match storage.get_stream(key).await {
            Ok(stream) => {
                let size = stream.size;
                let body =
                    Body::from_stream(stream.map(|item| item.map_err(std::io::Error::other)));
                let mut resp = Response::new(body);
                *resp.status_mut() = StatusCode::OK;
                apply_zip_headers(resp.headers_mut(), &name);
                if let Ok(value) = HeaderValue::from_str(&size.to_string()) {
                    resp.headers_mut().insert(header::CONTENT_LENGTH, value);
                }
                return Ok(resp);
            }
            Err(err) => {
                if !storage::is_not_found(&err) {
                    crate::log_event!(
                        Error,
                        "prefill archive read failed; rebuilding on the fly",
                        "job_id" => id.to_string(),
                        "key" => key,
                        "error" => err
                    );
                }
            }
        }
    }

    // On-the-fly ZIP: find the first page that succeeds before committing the
    // 200 response, so an all-failed job can still return 503.
    let mut missing: Vec<String> = Vec::new();
    let mut first: Option<(usize, Bytes, String)> = None;
    for (i, page_url) in row.urls.iter().enumerate() {
        match state.prefill.fetch_page_timeout(uid, page_url).await {
            Ok((data, content_type)) => {
                first = Some((i, data, content_type));
                break;
            }
            Err(err) => {
                crate::log_event!(
                    Error,
                    "prefill zip fetch failed",
                    "index" => i,
                    "error" => err.clone()
                );
                missing.push(format!("{}: {}", i + 1, err));
            }
        }
    }
    let Some((first_index, first_data, first_content_type)) = first else {
        return Err(ApiError::service_unavailable(
            "no pages could be fetched for ZIP",
        ));
    };

    let (tx, rx) = mpsc::channel::<Result<Bytes, String>>(8);
    let manager = state.prefill.clone();
    let urls = row.urls.clone();
    tokio::spawn(async move {
        zip_http_producer(
            manager,
            uid,
            urls,
            first_index,
            first_data,
            first_content_type,
            missing,
            tx,
        )
        .await;
    });

    let body_stream = ReceiverStream::new(rx).map(|item| item.map_err(std::io::Error::other));
    let mut resp = Response::new(Body::from_stream(body_stream));
    *resp.status_mut() = StatusCode::OK;
    apply_zip_headers(resp.headers_mut(), &name);
    Ok(resp)
}

pub async fn prefill_zip_head(
    State(state): State<SharedState>,
    Extension(principal): Extension<Principal>,
    Path(id_raw): Path<String>,
) -> ApiResult {
    validate_zip_access(&state)?;
    let id = parse_job_id(&id_raw)?;
    let uid = principal.id;
    match state.prefill.get_job(uid, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return Err(ApiError::not_found("prefill job not found")),
        Err(err) => {
            crate::log_event!(
                Error,
                "prefill zip head get failed",
                "job_id" => id.to_string(),
                "error" => err.to_string()
            );
            return Err(ApiError::internal("query prefill job failed"));
        }
    }
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::OK;
    Ok(resp)
}

/// Routes for all prefill endpoints. Auth middleware must provide
/// `Extension<Principal>` on every route.
pub fn prefill_routes() -> Router<SharedState> {
    Router::new()
        .route("/api/prefill", get(prefill_list).post(prefill_start))
        .route("/api/prefill/cleanup", post(prefill_cleanup))
        .route("/api/prefill/{id}", get(prefill_get).delete(prefill_delete))
        .route("/api/prefill/{id}/cancel", post(prefill_cancel))
        .route(
            "/api/prefill/{id}/zip",
            get(prefill_zip).head(prefill_zip_head),
        )
        .layer(axum::extract::DefaultBodyLimit::max(
            PREFILL_START_BODY_LIMIT,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn archive_only_progress_counts_success_and_missing() {
        let path = std::env::temp_dir().join(format!(
            "manga-prefill-progress-{}.db",
            uuid::Uuid::new_v4()
        ));
        let path_str = path.to_string_lossy().to_string();
        let db = crate::db::Db::new("sqlite", &path_str)
            .await
            .expect("open sqlite");
        let user_cookies = Arc::new(crate::usercookie::Service::new(db.clone(), "secret"));
        let manager = PrefillManager::new(db.clone(), Config::default(), None, None, user_cookies);
        let id = uuid::Uuid::now_v7();
        {
            let mut runs = manager
                .runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            runs.insert(
                id,
                RunState {
                    control: Arc::new(RunControl::new()),
                    done: 0,
                    cached: 0,
                    fetched: 0,
                    failed: 0,
                    errs: Vec::new(),
                },
            );
        }
        manager.record_archive_success(id, false);
        let snap = || manager.snapshot_runs().remove(&id).expect("run");
        assert_eq!((snap().done, snap().fetched, snap().failed), (0, 0, 0));
        manager.record_archive_success(id, true);
        let s = snap();
        assert_eq!((s.done, s.fetched, s.failed), (1, 1, 0));
        manager.record_archive_missing(id, true, 0, "https://exhentai.org/s/a/1-1", "boom");
        let s = snap();
        assert_eq!((s.done, s.failed, s.fetched), (2, 1, 1));
        assert_eq!(s.errs.len(), 1);
        manager.record_archive_missing(id, false, 1, "https://exhentai.org/s/b/1-2", "boom");
        let s = snap();
        assert_eq!(
            (s.done, s.failed),
            (2, 2),
            "cache mode already counted page progress"
        );
        assert_eq!(s.errs.len(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn recovering_without_storage_requeues_then_fails_jobs() {
        let path =
            std::env::temp_dir().join(format!("manga-prefill-recover-{}.db", uuid::Uuid::new_v4()));
        let path_str = path.to_string_lossy().to_string();
        let db = crate::db::Db::new("sqlite", &path_str)
            .await
            .expect("open sqlite");
        let user_cookies = Arc::new(crate::usercookie::Service::new(db.clone(), "secret"));
        let manager = PrefillManager::new(db.clone(), Config::default(), None, None, user_cookies);
        let job_id = uuid::Uuid::now_v7();
        let user_id = uuid::Uuid::now_v7();
        let now = chrono::Utc::now();
        db.execute(
            sql::get("prefill.insert_job"),
            vec![
                Arg::Blob(uuid_blob(job_id)),
                Arg::Blob(uuid_blob(user_id)),
                Arg::Null,
                Arg::Text("tok".to_string()),
                Arg::Text("Recovered".to_string()),
                json_arg(&serde_json::json!(["https://exhentai.org/s/a/1-1"])),
                Arg::Text(PREFILL_STATUS_RUNNING.to_string()),
                Arg::Int(1),
                Arg::Int(0),
                ts_arg(now),
                ts_arg(now),
            ],
        )
        .await
        .expect("insert job");

        manager.recover_pending().await;
        let row = db
            .fetch_one(
                "SELECT status FROM prefill_job WHERE job_id = ?",
                vec![Arg::Blob(uuid_blob(job_id))],
            )
            .await
            .expect("status row");
        assert_eq!(
            crate::db::col_str(&row, "status"),
            PREFILL_STATUS_QUEUED,
            "crashed running jobs are re-queued even without storage"
        );

        manager.run_job(job_id, user_id).await;
        let row = db
            .fetch_one(
                "SELECT status, COALESCE(CAST(errors AS TEXT), '') AS errors FROM prefill_job WHERE job_id = ?",
                vec![Arg::Blob(uuid_blob(job_id))],
            )
            .await
            .expect("final row");
        assert_eq!(crate::db::col_str(&row, "status"), PREFILL_STATUS_FAILED);
        let errors: serde_json::Value =
            serde_json::from_str(&crate::db::col_str(&row, "errors")).expect("errors json");
        assert!(errors.to_string().contains("no storage configured"));
        let _ = std::fs::remove_file(&path);
    }
}
