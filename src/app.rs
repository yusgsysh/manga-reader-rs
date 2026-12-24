//! Shared application state handed to axum handlers.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::auth::AuthService;
use crate::config::Config;
use crate::db::Db;
use crate::handlers::page_thumbnail::DecodedSpriteCache;
use crate::imagecache::MinioCache;
use crate::prefill::PrefillManager;
use crate::storage::ObjectStorage;
use crate::sync::{EventHub, SyncService};
use crate::usercookie;
use crate::webpcodec::WebpCodec;

pub struct AppState {
    pub cfg: Config,
    pub db: Db,
    pub jwt_secret: String,
    pub auth: Arc<AuthService>,
    pub user_cookies: Arc<usercookie::Service>,
    pub sync: Arc<SyncService>,
    pub local_events: EventHub,
    pub image_cache: Option<MinioCache>,
    pub archive: Option<ObjectStorage>,
    pub webp: WebpCodec,
    pub prefill: Arc<PrefillManager>,
    pub decoded_sprites: Arc<DecodedSpriteCache>,
    pub upstream_down: AtomicBool,
    pub admin_mu: Mutex<()>,
    pub tag_sync_mu: Mutex<()>,
}

pub type SharedState = Arc<AppState>;

impl AppState {
    pub fn dev_tools_enabled(&self) -> bool {
        self.cfg.dev_tools
    }

    pub fn upstream_is_down(&self) -> bool {
        self.upstream_down
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_upstream_down(&self, down: bool) {
        self.upstream_down
            .store(down, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn cookie_secure(&self, headers: &axum::http::HeaderMap, scheme_https: bool) -> bool {
        if !self.cfg.auth.cookie_secure_auto {
            return self.cfg.auth.cookie_secure;
        }
        if scheme_https {
            return true;
        }
        headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .map(|v| {
                v.split(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("https")
            })
            .unwrap_or(false)
    }
}
