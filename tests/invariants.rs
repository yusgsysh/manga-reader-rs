//! Cross-module invariants: public surface allowlist, cache-key privacy,
//! cookie encryption key derivation and SQLite migration compatibility.

use std::time::Duration;

use chrono::Utc;
use manga_reader::auth::{is_public_api, PUBLIC_APIS};
use manga_reader::crypto::{open, seal, user_cookie_key};
use manga_reader::db::{
    col_bool, col_i64, col_str, col_time, col_uuid, ts_arg, uuid_blob, Arg, Db,
};
use manga_reader::exhentai::{
    fetch_cache_ttl, PAGES_FETCH_CACHE_TTL, SHORT_FETCH_CACHE_TTL, TORRENT_FETCH_CACHE_TTL,
};
use manga_reader::handlers::page_thumbnail::{CachedSprite, DecodedSpriteCache};
use manga_reader::imagecache::{
    cache_key, crop_cache_key, image_cache_key, sprite_cache_key, thumbnail_cache_key,
    IMAGE_CACHE_PREFIX, SPRITE_CACHE_PREFIX, THUMBNAIL_CACHE_PREFIX,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

fn sha256_hex(s: &str) -> String {
    let digest = Sha256::digest(s.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[test]
fn public_api_allowlist_is_exact() {
    assert_eq!(PUBLIC_APIS.len(), 9);
    for path in [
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
        assert!(is_public_api(path), "{path} must be public");
    }
    assert!(!is_public_api("/api/bookshelf"));
    assert!(!is_public_api("/api/admin/users"));
    assert!(!is_public_api("/api/image/page"));
    assert!(!is_public_api("/api/prefill"));
}

#[test]
fn user_cookie_key_derivation_matches_go() {
    let secret = "test-secret";
    let key = user_cookie_key(secret);
    let want = Sha256::digest(format!("manga-reader/user-cookie/v1\0{secret}").as_bytes());
    assert_eq!(&key[..], &want[..]);

    let sealed = seal(&key, b"ipb_member_id=1; ipb_pass_hash=x").expect("seal");
    assert!(!sealed.contains("ipb_"));
    let opened = open(&key, &sealed).expect("open");
    assert_eq!(opened, b"ipb_member_id=1; ipb_pass_hash=x");
    assert!(open(&user_cookie_key("other"), &sealed).is_err());
}

#[test]
fn image_cache_keys_are_url_only() {
    let url = "https://i.exhentai.org/h/abc/123.jpg";
    assert_eq!(image_cache_key(url), format!("images/{}", sha256_hex(url)));
    assert_eq!(
        thumbnail_cache_key(url),
        format!("{THUMBNAIL_CACHE_PREFIX}{}", sha256_hex(url))
    );
    assert_eq!(
        sprite_cache_key(url),
        format!("{SPRITE_CACHE_PREFIX}{}", sha256_hex(url))
    );
    assert_eq!(IMAGE_CACHE_PREFIX, "images/");
    assert_eq!(
        crop_cache_key(url, 1, 2, 3, 4),
        cache_key("crop/", &format!("{url}|{}|{}|{}|{}", 1, 2, 3, 4))
    );
    // The key contains no user-identifying input at all.
    assert!(!image_cache_key(url).contains("user"));
}

#[test]
fn fetch_cache_ttls_follow_unified_tiers() {
    assert_eq!(SHORT_FETCH_CACHE_TTL, Duration::from_secs(60));
    assert_eq!(PAGES_FETCH_CACHE_TTL, Duration::from_secs(5 * 60));
    assert_eq!(TORRENT_FETCH_CACHE_TTL, Duration::from_secs(10));

    assert_eq!(fetch_cache_ttl("GDATA"), SHORT_FETCH_CACHE_TTL);
    assert_eq!(fetch_cache_ttl("DETAIL"), SHORT_FETCH_CACHE_TTL);
    assert_eq!(fetch_cache_ttl("SEARCH"), SHORT_FETCH_CACHE_TTL);
    assert_eq!(fetch_cache_ttl("LISTING"), SHORT_FETCH_CACHE_TTL);
    assert_eq!(fetch_cache_ttl("IMAGEURL"), SHORT_FETCH_CACHE_TTL);
    assert_eq!(fetch_cache_ttl("PAGES"), PAGES_FETCH_CACHE_TTL);
    assert_eq!(fetch_cache_ttl("TORRENTS"), TORRENT_FETCH_CACHE_TTL);
    assert_eq!(fetch_cache_ttl("TORRENTINFO"), TORRENT_FETCH_CACHE_TTL);
}

#[test]
fn decoded_sprite_cache_is_bounded_by_ttl_and_entries_only() {
    let cache = DecodedSpriteCache::new(Duration::from_millis(40), 2);
    let make = || CachedSprite::new(1, 1, vec![0, 0, 0, 255]);
    cache.put("a".into(), std::sync::Arc::new(make()));
    cache.put("b".into(), std::sync::Arc::new(make()));
    cache.put("c".into(), std::sync::Arc::new(make()));
    assert!(cache.get("a").is_none());
    assert!(cache.get("b").is_some());
    assert!(cache.get("c").is_some());
    std::thread::sleep(Duration::from_millis(60));
    assert!(cache.get("b").is_none());
    assert!(cache.get("c").is_none());
}

#[tokio::test]
async fn sqlite_migration_and_casts_smoke() {
    let path = std::env::temp_dir().join(format!("manga-reader-test-{}.db", Uuid::new_v4()));
    let path_str = path.to_string_lossy().to_string();
    let db = Db::new("sqlite", &path_str).await.expect("open sqlite db");
    // Migrations are idempotent.
    db.migrate().await.expect("second migrate");

    let user_id = Uuid::now_v7();
    let now = Utc::now();
    db.execute(
        "INSERT INTO users (id, username, password_hash, role, status, created_at, updated_at) VALUES (?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))",
        vec![
            Arg::Blob(uuid_blob(user_id)),
            Arg::Text("alice".into()),
            Arg::Text("hash".into()),
            Arg::Text("admin".into()),
            Arg::Text("active".into()),
            ts_arg(now),
            ts_arg(now),
        ],
    )
    .await
    .expect("insert user");

    let row = db
        .fetch_one(
            "SELECT id, username, token_version, CASE WHEN totp_enabled THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS totp_enabled, CAST(created_at AS TEXT) AS created_at FROM users WHERE username = ?",
            vec![Arg::Text("alice".into())],
        )
        .await
        .expect("select user");
    assert_eq!(col_uuid(&row, "id"), user_id);
    assert_eq!(col_str(&row, "username"), "alice");
    assert_eq!(col_i64(&row, "token_version"), 0);
    assert!(!col_bool(&row, "totp_enabled"));
    assert!(col_time(&row, "created_at").is_some());

    // SQLite boolean binding and nullable timestamp casts work through Any.
    db.execute(
        "UPDATE users SET totp_enabled = ?, totp_confirmed_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?",
        vec![Arg::Bool(true), Arg::Null, Arg::Blob(uuid_blob(user_id))],
    )
    .await
    .expect("update user");
    let row = db
        .fetch_one(
            "SELECT CASE WHEN totp_enabled THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS totp_enabled, CAST(totp_confirmed_at AS TEXT) AS totp_confirmed_at FROM users WHERE id = ?",
            vec![Arg::Blob(uuid_blob(user_id))],
        )
        .await
        .expect("select flags");
    assert!(col_bool(&row, "totp_enabled"));
    assert!(col_time(&row, "totp_confirmed_at").is_none());

    // Composite gallery_cache and sync outbox schemas exist and coalesce cleanly.
    db.execute(
        "INSERT INTO sync_change (user_id, entity, gallery_id, token, op, changed_at) VALUES (?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ))",
        vec![
            Arg::Blob(uuid_blob(user_id)),
            Arg::Text("gallery_cache".into()),
            Arg::Int(1),
            Arg::Text("tok".into()),
            Arg::Text("upsert".into()),
            ts_arg(now),
        ],
    )
    .await
    .expect("insert sync change");
    let max = db
        .fetch_one(
            "SELECT COALESCE(MAX(id), 0) AS max_id FROM sync_change",
            vec![],
        )
        .await
        .expect("max id");
    assert_eq!(col_i64(&max, "max_id"), 1);

    let _ = std::fs::remove_file(&path);
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path_str}{suffix}"));
    }
}

#[test]
fn env_example_matches_configuration_code() {
    use std::collections::BTreeSet;
    use std::path::Path;

    fn collect_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    collect_rs(&root.join("src"), &mut files);

    let mut code_env = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        for pattern in [
            "get_env(\"",
            "parse_bool_env(\"",
            "std::env::var(\"",
            "env::var(\"",
        ] {
            let mut rest = text.as_str();
            while let Some(pos) = rest.find(pattern) {
                rest = &rest[pos + pattern.len()..];
                let Some(end) = rest.find('"') else {
                    break;
                };
                let name = &rest[..end];
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                {
                    code_env.insert(name.to_string());
                }
            }
        }
    }

    let example = std::fs::read_to_string(root.join(".env.example")).expect(".env.example");
    let mut doc_env = BTreeSet::new();
    for line in example.lines() {
        let line = line.trim_start();
        let line = line.strip_prefix('#').unwrap_or(line).trim_start();
        let Some((key, _)) = line.split_once('=') else {
            continue;
        };
        if !key.is_empty()
            && key.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            doc_env.insert(key.to_string());
        }
    }

    // Standard proxy variables consumed by reqwest, not by our config loader.
    let runtime: BTreeSet<String> = ["HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY"]
        .into_iter()
        .map(String::from)
        .collect();

    let undocumented: Vec<_> = code_env
        .difference(&doc_env)
        .filter(|name| !runtime.contains(*name))
        .cloned()
        .collect();
    let unused: Vec<_> = doc_env
        .difference(&code_env)
        .filter(|name| !runtime.contains(*name))
        .cloned()
        .collect();
    assert!(
        undocumented.is_empty(),
        "env vars read by code but missing from .env.example: {undocumented:?}"
    );
    assert!(
        unused.is_empty(),
        ".env.example documents env vars no code reads: {unused:?}"
    );
}
