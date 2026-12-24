//! Manga Reader server entry point: configuration, database, auth, optional
//! MinIO/libwebp integrations, route assembly and graceful shutdown.

use std::net::SocketAddr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::{get, post};
use axum::Router;
use tokio::sync::Mutex;

use manga_reader::app::{AppState, SharedState};
use manga_reader::auth::{self, AuthService};
use manga_reader::config::Config;
use manga_reader::db::Db;
use manga_reader::handlers::{
    bookshelf, gallery, gallery_pages, image, page_thumbnail, progress, system, tag_settings,
};
use manga_reader::imagecache::MinioCache;
use manga_reader::logging;
use manga_reader::prefill::{self, PrefillManager};
use manga_reader::storage::ObjectStorage;
use manga_reader::sync::{self, EventHub, SyncService};
use manga_reader::usercookie;
use manga_reader::webpcodec;
use manga_reader::{log_event, middleware, web};

fn main() {
    if let Err(err) = run() {
        log_event!(Error, "application failed", "error" => err);
        std::process::exit(1);
    }
}

#[tokio::main]
async fn run() -> Result<(), String> {
    let mut cfg = Config::load()?;
    logging::set_level(logging::parse_level(&cfg.log_level));

    let codec = webpcodec::resolve(&cfg.webp_backend)?;
    codec.log();

    log_event!(
        Info,
        "starting server",
        "port" => cfg.port.as_str(),
        "db_driver" => cfg.database.driver.as_str()
    );

    let (driver, dsn) = if cfg.database.is_postgres() {
        ("postgres", cfg.database.dsn.as_str())
    } else {
        ("sqlite", cfg.database.path.as_str())
    };
    let db = Db::new(driver, dsn).await?;

    let env_secret = if cfg.auth.jwt_secret.trim().is_empty() {
        None
    } else {
        Some(cfg.auth.jwt_secret.clone())
    };
    let (secret, secret_generated) = auth::resolve_jwt_secret(&db, env_secret.as_deref()).await?;
    cfg.auth.jwt_secret = secret.clone();

    let user_cookies = Arc::new(usercookie::Service::new(db.clone(), &secret));
    match user_cookies.scrub_legacy_cookies().await {
        Ok(scrubbed) if scrubbed > 0 => {
            log_event!(Info, "removed legacy cookie settings from stored sessions");
        }
        Ok(_) => {}
        Err(err) => {
            log_event!(Warn, "could not scrub legacy cookie settings", "error" => err.as_str());
        }
    }
    let auth_service = AuthService::new(db.clone(), cfg.auth.clone(), secret.clone());
    let created_admin = auth_service.ensure_admin().await?;
    if created_admin {
        log_event!(
            Info,
            "administrator account initialized",
            "username" => cfg.auth.admin_username.as_str()
        );
    } else if !auth_service.is_initialized().await? {
        log_event!(
            Info,
            "no administrator yet; create the first admin account through the web setup page"
        );
    }
    log_event!(
        Info,
        "JWT auth enabled",
        "issuer" => cfg.auth.jwt_issuer.as_str(),
        "expires_in" => cfg.auth.expires_in_seconds()
    );
    if secret_generated {
        log_event!(
            Info,
            "generated and persisted a new JWT secret (JWT_SECRET was not set)"
        );
    }
    let auth_service = Arc::new(auth_service);

    let sync_service = SyncService::new(db.clone(), cfg.sync.enabled, cfg.sync.request_timeout);
    sync_service.set_disable_inactive_outbox(true);
    if cfg.sync.enabled {
        log_event!(Info, "sync host enabled");
    }

    let image_cache = if cfg.image_cache.enabled {
        let cache = MinioCache::new(&cfg.image_cache).await?;
        log_event!(
            Info,
            "image cache enabled",
            "bucket" => cfg.image_cache.bucket.as_str(),
            "provider" => cfg.image_cache.provider.as_str()
        );
        Some(cache)
    } else {
        log_event!(
            Warn,
            "image cache not configured, image-cache endpoints will fall back to live upstream proxies"
        );
        None
    };

    let archive = if cfg.zip_archive.enabled {
        let store = ObjectStorage::new(&cfg.zip_archive).await?;
        log_event!(
            Info,
            "zip archive enabled",
            "bucket" => cfg.zip_archive.bucket.as_str(),
            "prefix" => cfg.zip_archive.prefix.as_str(),
            "provider" => cfg.zip_archive.provider.as_str(),
            "presign" => cfg.zip_archive.presign_download
        );
        Some(store)
    } else {
        None
    };

    let prefill = PrefillManager::new(
        db.clone(),
        cfg.clone(),
        image_cache.clone(),
        archive.clone(),
        user_cookies.clone(),
    );
    let local_events: EventHub = sync_service.hub.clone();

    let state: SharedState = Arc::new(AppState {
        cfg: cfg.clone(),
        db: db.clone(),
        jwt_secret: secret,
        auth: auth_service,
        user_cookies,
        sync: sync_service.clone(),
        local_events,
        image_cache,
        archive,
        webp: codec,
        prefill: prefill.clone(),
        decoded_sprites: Arc::new(page_thumbnail::DecodedSpriteCache::default()),
        upstream_down: AtomicBool::new(false),
        admin_mu: Mutex::new(()),
        tag_sync_mu: Mutex::new(()),
    });

    let app = build_router(state.clone());
    if web::has_assets() {
        log_event!(Info, "embedded frontend enabled");
    } else {
        log_event!(
            Warn,
            "no embedded frontend in this binary; serving the API only"
        );
    }

    prefill.resume().await;
    let sync_task = tokio::spawn(sync_service.clone().run_engine());

    let addr = normalize_listen_addr(&cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    log_event!(Info, "listening", "addr" => addr.as_str());

    let serve_result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;
    prefill.stop();
    sync_task.abort();
    serve_result.map_err(|e| format!("server error: {e}"))
}

fn normalize_listen_addr(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "127.0.0.1:8080".to_string();
    }
    if !trimmed.contains(':') {
        return format!("0.0.0.0:{trimmed}");
    }
    if let Some(port) = trimmed.strip_prefix(':') {
        return format!("0.0.0.0:{port}");
    }
    trimmed.to_string()
}

fn build_router(state: SharedState) -> Router {
    let mut router = Router::new()
        .route("/healthz", get(system::healthz))
        .route("/readyz", get(system::readyz))
        .route("/api/gallery/{id}/{token}", get(gallery::get_gallery))
        .route(
            "/api/gallery/{id}/{token}/details",
            get(gallery::gallery_details),
        )
        .route(
            "/api/gallery/{id}/{token}/pages",
            get(gallery_pages::handle_gallery_pages),
        )
        .route(
            "/api/gallery/{id}/{token}/torrents",
            get(gallery::gallery_torrents),
        )
        .route(
            "/api/gallery/{id}/{token}/torrents/{gtid}/info",
            get(gallery::gallery_torrent_info),
        )
        .route(
            "/api/gallery/{id}/{token}/torrents/{gtid}/download",
            get(gallery::gallery_torrent_download),
        )
        .route(
            "/api/gallery-cache/{id}/{token}",
            get(gallery::cached_gallery),
        )
        .route(
            "/api/gallery-cache/{id}/{token}/details",
            get(gallery::cached_gallery_details),
        )
        .route(
            "/api/gallery-cache/{id}/{token}/pages",
            get(gallery_pages::handle_cached_gallery_pages),
        )
        .route("/api/search", get(gallery::search))
        .route("/api/galleries", get(gallery::galleries))
        .route("/api/watched", get(gallery::watched))
        .route("/api/popular", get(gallery::popular))
        .route("/api/bookshelf", get(bookshelf::list_bookshelf))
        .route(
            "/api/bookshelf/{id}/{token}",
            post(bookshelf::add_bookshelf).delete(bookshelf::remove_bookshelf),
        )
        .route(
            "/api/bookshelf/{id}/{token}/status",
            get(bookshelf::bookshelf_status),
        )
        .route(
            "/api/progress/{id}/{token}",
            get(progress::get_progress).put(progress::update_progress),
        )
        .route("/api/recently-read", get(progress::recently_read))
        .route(
            "/api/reading-progress/cleanup",
            post(progress::cleanup_progress),
        )
        .route(
            "/api/tag-settings",
            get(tag_settings::get_tag_settings).put(tag_settings::put_tag_settings),
        )
        .route(
            "/api/tag-settings/sync",
            post(tag_settings::sync_tag_settings),
        )
        .route("/api/image/page", get(image::handle_page_image))
        .route("/api/image/thumbnail", get(image::handle_thumbnail))
        .route(
            "/api/image/page-thumbnail",
            get(page_thumbnail::handle_page_thumbnail),
        )
        .route("/api/image-cache/page", get(image::handle_cached_image))
        .route(
            "/api/image-cache/thumbnail",
            get(image::handle_cached_thumbnail),
        )
        .route(
            "/api/image-cache/page-thumbnail",
            get(page_thumbnail::handle_cached_page_thumbnail),
        )
        .merge(auth::auth_routes())
        .merge(sync::routes())
        .merge(prefill::prefill_routes());

    if state.cfg.metrics.enabled {
        router = router.route("/metrics", get(system::metrics_endpoint));
    }
    if state.cfg.dev_tools {
        router = router.route(
            "/api/dev/upstream-down",
            get(system::dev_upstream_down_get).put(system::dev_upstream_down_put),
        );
    }

    router
        .fallback(web::fallback)
        .layer(from_fn_with_state(
            state.clone(),
            middleware::upstream_simulation_middleware,
        ))
        .layer(from_fn_with_state(
            state.clone(),
            auth::admin_only_middleware,
        ))
        .layer(from_fn_with_state(state.clone(), auth::auth_middleware))
        .layer(from_fn_with_state(state.clone(), auth::csrf_middleware))
        .layer(from_fn(auth::security_headers_middleware))
        .layer(from_fn_with_state(state.clone(), auth::cors_middleware))
        .layer(from_fn(middleware::recovery_middleware))
        .layer(from_fn(middleware::request_id_middleware))
        .layer(from_fn(middleware::metrics_middleware))
        .with_state(state)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{HeaderMap, Method, Request, StatusCode};
    use tower::ServiceExt;

    use manga_reader::config::{
        AuthConfig, DatabaseConfig, MetricsConfig, StorageConfig, SyncConfig, WebAuthnConfig,
    };

    fn test_config(db_path: &str) -> Config {
        Config {
            port: "127.0.0.1:0".to_string(),
            database: DatabaseConfig {
                driver: "sqlite".to_string(),
                path: db_path.to_string(),
                dsn: String::new(),
            },
            image_cache: StorageConfig::default(),
            zip_archive: StorageConfig::default(),
            log_level: "error".to_string(),
            sync: SyncConfig {
                enabled: true,
                request_timeout: std::time::Duration::from_secs(30),
            },
            dev_tools: false,
            metrics: MetricsConfig {
                enabled: true,
                token: String::new(),
            },
            auth: AuthConfig {
                jwt_secret: "test-secret-0123456789abcdef0123456789".to_string(),
                jwt_issuer: "manga-reader".to_string(),
                jwt_expires_in: std::time::Duration::from_secs(900),
                jwt_refresh_expires_in: std::time::Duration::from_secs(30 * 86400),
                admin_username: "admin".to_string(),
                admin_password: String::new(),
                cookie_secure: false,
                cookie_secure_auto: true,
                webauthn: WebAuthnConfig::default(),
                totp_issuer: "Manga Reader".to_string(),
            },
            webp_backend: "auto".to_string(),
            trusted_proxies: Vec::new(),
            cors_origins: vec![
                "http://localhost:5173".to_string(),
                "http://127.0.0.1:5173".to_string(),
            ],
        }
    }

    async fn test_app() -> (Router, SharedState) {
        let path = std::env::temp_dir().join(format!("manga-app-{}.db", uuid::Uuid::new_v4()));
        let cfg = test_config(&path.to_string_lossy());
        let db = Db::new("sqlite", &path.to_string_lossy())
            .await
            .expect("db");
        let user_cookies = Arc::new(usercookie::Service::new(db.clone(), &cfg.auth.jwt_secret));
        let auth_service = Arc::new(AuthService::new(
            db.clone(),
            cfg.auth.clone(),
            cfg.auth.jwt_secret.clone(),
        ));
        let sync_service = SyncService::new(db.clone(), true, std::time::Duration::from_secs(30));
        let prefill =
            PrefillManager::new(db.clone(), cfg.clone(), None, None, user_cookies.clone());
        let codec = webpcodec::resolve("auto").expect("codec");
        let state: SharedState = Arc::new(AppState {
            cfg: cfg.clone(),
            db,
            jwt_secret: cfg.auth.jwt_secret.clone(),
            auth: auth_service,
            user_cookies,
            sync: sync_service.clone(),
            local_events: sync_service.hub.clone(),
            image_cache: None,
            archive: None,
            webp: codec,
            prefill,
            decoded_sprites: Arc::new(page_thumbnail::DecodedSpriteCache::default()),
            upstream_down: AtomicBool::new(false),
            admin_mu: Mutex::new(()),
            tag_sync_mu: Mutex::new(()),
        });
        let router = build_router(state.clone());
        (router, state)
    }

    async fn call(
        app: &Router,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        extra: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> (StatusCode, HeaderMap, serde_json::Value) {
        let (status, headers, bytes) = call_raw(app, method, path, bearer, extra, body).await;
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, headers, json)
    }

    async fn call_raw(
        app: &Router,
        method: Method,
        path: &str,
        bearer: Option<&str>,
        extra: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> (StatusCode, HeaderMap, axum::body::Bytes) {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(token) = bearer {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        for (k, v) in extra {
            builder = builder.header(*k, *v);
        }
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let resp = app
            .clone()
            .oneshot(builder.body(body).expect("request"))
            .await
            .expect("response");
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap_or_default();
        (status, headers, bytes)
    }

    #[tokio::test]
    async fn api_smoke_auth_settings_progress_sync_prefill() {
        let (app, state) = test_app().await;

        let (status, headers, _) = call(&app, Method::GET, "/healthz", None, &[], None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            headers.get("x-frame-options").and_then(|v| v.to_str().ok()),
            Some("SAMEORIGIN")
        );

        let (status, _, _) = call(&app, Method::GET, "/api/bookshelf", None, &[], None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, _, body) = call(
            &app,
            Method::GET,
            "/api/auth/status",
            None,
            &[("x-request-id", "test-req")],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["initialized"], false);

        let (status, headers, body) = call(
            &app,
            Method::POST,
            "/api/auth/register",
            None,
            &[],
            Some(serde_json::json!({"username": "admin", "password": "password123"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "register body: {body}");
        let token = body["access_token"]
            .as_str()
            .expect("access token")
            .to_string();
        let refresh_token = body["refresh_token"]
            .as_str()
            .expect("refresh token")
            .to_string();
        assert!(headers
            .get_all("set-cookie")
            .iter()
            .any(|v| v.to_str().unwrap_or("").contains("manga_reader_auth=")));

        let (status, _, body) = call(
            &app,
            Method::GET,
            "/api/settings/cookie",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cookie get: {body}");
        assert_eq!(body["configured"], false);

        let (status, _, body) = call(
            &app,
            Method::PUT,
            "/api/settings/cookie",
            Some(&token),
            &[],
            Some(serde_json::json!({"site": "e-hentai"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cookie site update: {body}");

        let (status, _, body) = call(
            &app,
            Method::PUT,
            "/api/settings/cookie",
            Some(&token),
            &[],
            Some(serde_json::json!({
                "cookie": "ipb_member_id=123; ipb_pass_hash=secretpasshash; igneous=abc; sk=xyz",
                "site": "exhentai"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cookie put: {body}");
        assert_eq!(body["configured"], true);
        assert_eq!(body["has_igneous"], true);
        assert!(body.get("has_sk").is_none());
        let body_text = body.to_string();
        assert!(!body_text.contains("secretpasshash"));
        let (status, _, body) = call(
            &app,
            Method::DELETE,
            "/api/settings/cookie",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cookie delete: {body}");
        assert_eq!(body["configured"], false);

        let (status, _, body) = call(
            &app,
            Method::GET,
            "/api/auth/passkeys",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "passkey list: {body}");
        let (status, _, body) =
            call(&app, Method::GET, "/api/auth/totp", Some(&token), &[], None).await;
        assert_eq!(status, StatusCode::OK, "totp status: {body}");
        assert_eq!(body["enabled"], false);

        let snapshot = manga_reader::models::GallerySnapshot {
            title: "Cached Gallery".to_string(),
            title_jpn: "キャッシュ".to_string(),
            category: "doujinshi".to_string(),
            thumbnail: "https://ehgt.org/t.jpg".to_string(),
            page_count: 12,
            rating: 4.5,
            rating_count: 7,
            uploader: "up".to_string(),
            posted: "1700000000".to_string(),
            posted_at: None,
            language: "english".to_string(),
            translated: true,
            file_size: "10 MiB".to_string(),
            favorited: 3,
            expunged: false,
            tags: vec![manga_reader::models::Tag {
                namespace: "female".to_string(),
                name: "yuri".to_string(),
            }],
        };
        manga_reader::gallerycache::upsert_meta(&state.db, 777, "cachetok", &snapshot, true)
            .await
            .expect("seed gallery cache");
        let (status, _, body) = call(
            &app,
            Method::GET,
            "/api/gallery-cache/777/cachetok",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cached gallery: {body}");
        assert_eq!(body["title"], "Cached Gallery");
        assert_eq!(body["page_count"], 12);
        assert_eq!(body["rating"], 4.5);
        let (status, _, body) = call(
            &app,
            Method::GET,
            "/api/gallery-cache/777/cachetok/details",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cached details: {body}");
        assert_eq!(body["translated"], true);
        assert!(body.get("torrent_count").is_none());

        let page_urls = vec![
            "https://exhentai.org/s/aaa/777-1".to_string(),
            "https://exhentai.org/s/bbb/777-2".to_string(),
        ];
        let thumbs = vec![manga_reader::models::GalleryPageThumb {
            sprite_url: "https://ehgt.org/t.webp".to_string(),
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        }];
        manga_reader::gallerycache::replace_pages(&state.db, 777, "cachetok", &page_urls)
            .await
            .expect("seed gallery pages");
        manga_reader::gallerycache::replace_thumbnails(&state.db, 777, "cachetok", &thumbs)
            .await
            .expect("seed gallery thumbnails");
        let (status, headers, bytes) = call_raw(
            &app,
            Method::GET,
            "/api/gallery-cache/777/cachetok/pages",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cached pages status");
        assert_eq!(
            headers.get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/x-ndjson; charset=utf-8")
        );
        assert_eq!(
            headers.get("cache-control").and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let lines: Vec<&str> = std::str::from_utf8(&bytes)
            .expect("utf8 ndjson")
            .lines()
            .collect();
        assert_eq!(lines.len(), 4, "meta + 2 pages + done");
        let meta: serde_json::Value = serde_json::from_str(lines[0]).expect("meta json");
        assert_eq!(meta["type"], "meta");
        assert_eq!(meta["total"], 2);
        let first: serde_json::Value = serde_json::from_str(lines[1]).expect("page json");
        assert_eq!(first["type"], "page");
        assert_eq!(first["page_url"], page_urls[0]);
        assert_eq!(first["thumbnail"]["sprite_url"], "https://ehgt.org/t.webp");
        let done: serde_json::Value = serde_json::from_str(lines[3]).expect("done json");
        assert_eq!(done["type"], "done");
        assert_eq!(done["total"], 2);

        let (status, _, body) = call(
            &app,
            Method::POST,
            "/api/auth/refresh",
            None,
            &[],
            Some(serde_json::json!({"refresh_token": refresh_token})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "refresh: {body}");
        assert!(body["access_token"].is_string());
        let (status, _, _) = call(
            &app,
            Method::POST,
            "/api/auth/refresh",
            None,
            &[],
            Some(serde_json::json!({"refresh_token": refresh_token})),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "replayed refresh token");

        let (status, _, body) = call(
            &app,
            Method::GET,
            "/api/tag-settings",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "tag get: {body}");
        let (status, _, body) = call(
            &app,
            Method::PUT,
            "/api/tag-settings",
            Some(&token),
            &[],
            Some(serde_json::json!({"tags": [
                {"tag": "female:yuri", "action": "like", "weight": 10}
            ]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "tag put: {body}");

        let (status, _, body) = call(
            &app,
            Method::PUT,
            "/api/progress/123/tok",
            Some(&token),
            &[],
            Some(serde_json::json!({"current_page": 3, "progress": 0.5, "completed": false})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "progress put: {body}");
        let (status, _, body) = call(
            &app,
            Method::GET,
            "/api/progress/123/tok",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "progress get: {body}");
        assert_eq!(body["progress"], 0.5);
        assert_eq!(body["current_page"], 3);
        let (status, _, body) = call(
            &app,
            Method::GET,
            "/api/recently-read",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "recently read: {body}");

        let (status, _, body) =
            call(&app, Method::GET, "/api/bookshelf", Some(&token), &[], None).await;
        assert_eq!(status, StatusCode::OK, "bookshelf list: {body}");
        assert!(body["results"].is_array());
        let (status, _, body) = call(
            &app,
            Method::DELETE,
            "/api/bookshelf/123/tok",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "bookshelf remove: {body}");
        assert_eq!(body["in_bookshelf"], false);

        let (status, _, body) =
            call(&app, Method::GET, "/api/sync/keys", Some(&token), &[], None).await;
        assert_eq!(status, StatusCode::OK, "sync key list: {body}");
        let (status, _, body) = call(
            &app,
            Method::POST,
            "/api/sync/keys",
            Some(&token),
            &[],
            Some(serde_json::json!({"name": "desktop"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "sync key create: {body}");
        let (status, _, body) =
            call(&app, Method::GET, "/api/sync/keys", Some(&token), &[], None).await;
        assert_eq!(status, StatusCode::OK, "sync key list after create: {body}");

        let (status, _, _) = call(&app, Method::GET, "/api/prefill", Some(&token), &[], None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, body) = call(
            &app,
            Method::POST,
            "/api/prefill",
            Some(&token),
            &[],
            Some(serde_json::json!({"urls": ["https://exhentai.org/s/abc/1-1"]})),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "prefill start: {body}"
        );

        let (status, _, body) = call(
            &app,
            Method::GET,
            "/api/admin/users",
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "admin list: {body}");
        let (status, _, body) = call(
            &app,
            Method::POST,
            "/api/admin/users",
            Some(&token),
            &[],
            Some(serde_json::json!({"username": "bob", "password": "password123", "role": "user"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "admin create: {body}");
        let bob_id = body["id"].as_str().expect("bob id").to_string();
        let (status, _, body) = call(
            &app,
            Method::PATCH,
            &format!("/api/admin/users/{bob_id}/status"),
            Some(&token),
            &[],
            Some(serde_json::json!({"status": "disabled"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "admin disable: {body}");
        let (status, _, _) = call(
            &app,
            Method::POST,
            "/api/auth/login",
            None,
            &[],
            Some(serde_json::json!({"username": "bob", "password": "password123"})),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, body) = call(
            &app,
            Method::DELETE,
            &format!("/api/admin/users/{bob_id}"),
            Some(&token),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "admin delete: {body}");

        let (status, _, body) = call(&app, Method::GET, "/api/nope", Some(&token), &[], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "unmatched path: {body}");
        assert_eq!(body["error"], "not found");

        let (status, _, _) = call(
            &app,
            Method::POST,
            "/api/tag-settings/sync",
            Some(&token),
            &[("origin", "https://evil.example")],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, headers, _) = call(
            &app,
            Method::OPTIONS,
            "/api/auth/login",
            None,
            &[("origin", "http://localhost:5173")],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            headers
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("http://localhost:5173")
        );

        let (status, headers, _) =
            call(&app, Method::GET, "/api/nope", Some(&token), &[], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            headers.get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/json; charset=utf-8")
        );
    }
}
