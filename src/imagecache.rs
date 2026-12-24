//! Read-through image cache backed by an S3-compatible object store.
//!
//! Keys are content-addressed by source URL: `prefix + hex(sha256(url))`,
//! matching the cache key contract. Each cached object is capped at 40 MiB
//! (`MAX_OBJECT_BYTES`) so a foreign oversized object cannot balloon the heap.

use std::collections::HashMap;

use futures_util::StreamExt;
use sha2::{Digest, Sha256};

use crate::config::StorageConfig;
use crate::storage::{ObjectInfo, ObjectStorage, ObjectStream};

pub use crate::storage::is_not_found;

/// Prefix for cached full-size page images.
pub const IMAGE_CACHE_PREFIX: &str = "images/";
/// Prefix for cached thumbnails.
pub const THUMBNAIL_CACHE_PREFIX: &str = "thumbnail/";
/// Prefix for cached sprite sheets.
pub const SPRITE_CACHE_PREFIX: &str = "sprite/";
/// Prefix for cached sprite crops.
pub const CROP_CACHE_PREFIX: &str = "crop/";
/// Hex length of a SHA-256 digest in characters.
pub const CACHE_KEY_LENGTH: usize = 64;
/// Maximum size of a single cached object read (40 MiB).
pub const MAX_OBJECT_BYTES: usize = 40 << 20;

/// Lowercase hex SHA-256 of `value`.
pub fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// Stable cache key: the literal `prefix` followed by `sha256_hex(source_url)`.
pub fn cache_key(prefix: &str, source_url: &str) -> String {
    let digest = sha256_hex(source_url);
    format!("{prefix}{digest}")
}

/// Cache key for a full-size page image (`images/<sha256>`).
pub fn image_cache_key(source_url: &str) -> String {
    cache_key(IMAGE_CACHE_PREFIX, source_url)
}

/// Cache key for a thumbnail (`thumbnail/<sha256>`).
pub fn thumbnail_cache_key(source_url: &str) -> String {
    cache_key(THUMBNAIL_CACHE_PREFIX, source_url)
}

/// Cache key for a sprite sheet (`sprite/<sha256>`).
pub fn sprite_cache_key(sprite_url: &str) -> String {
    cache_key(SPRITE_CACHE_PREFIX, sprite_url)
}

/// Cache key for a crop of one sprite cell (`crop/<sha256>`).
///
/// The digest input matches Go's `cropSingleflightKey`:
/// `"{sprite_url}|{x}|{y}|{width}|{height}"`.
pub fn crop_cache_key(sprite_url: &str, x: i64, y: i64, width: i64, height: i64) -> String {
    let raw = format!("{sprite_url}|{x}|{y}|{width}|{height}");
    cache_key(CROP_CACHE_PREFIX, &raw)
}

/// S3-backed read-through cache matching the Go `MinIOCache` interface.
#[derive(Clone)]
pub struct MinioCache {
    storage: ObjectStorage,
}

impl MinioCache {
    /// Connect to the configured bucket, creating it when missing.
    pub async fn new(cfg: &StorageConfig) -> Result<Self, String> {
        if !cfg.is_configured() {
            return Err(
                "minio config incomplete: endpoint, access_key, secret_key, and bucket are required"
                    .to_string(),
            );
        }
        // The image cache keeps its own content-addressed prefixes; it never
        // applies the archive store's configurable key prefix.
        let mut storage_cfg = cfg.clone();
        storage_cfg.prefix.clear();
        let storage = ObjectStorage::new(&storage_cfg).await?;
        crate::log_event!(
            Info,
            "minio cache initialized",
            "endpoint" => cfg.endpoint,
            "bucket" => cfg.bucket,
            "ssl" => cfg.use_ssl
        );
        Ok(Self { storage })
    }

    /// Read an object into memory, returning `(data, content_type)`.
    /// Missing keys produce an error matching [`is_not_found`].
    pub async fn get(&self, key: &str) -> Result<(Vec<u8>, String), String> {
        let mut stream = self.storage.get_stream(key).await?;
        let size = stream.size;
        if size > MAX_OBJECT_BYTES as i64 {
            return Err(format!("cached object {key:?} too large: {size} bytes"));
        }
        let content_type = stream.content_type.clone();
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| format!("minio read object: {err}"))?;
            if data.len().saturating_add(chunk.len()) > MAX_OBJECT_BYTES {
                return Err(format!(
                    "cached object {key:?} too large: exceeds {MAX_OBJECT_BYTES} bytes"
                ));
            }
            data.extend_from_slice(&chunk);
        }
        Ok((data, content_type))
    }

    /// Open an object for streaming reads without buffering it. Missing keys
    /// produce an error matching [`is_not_found`]; oversized objects are
    /// rejected before any body bytes are returned.
    pub async fn get_stream(&self, key: &str) -> Result<ObjectStream, String> {
        let stream = self.storage.get_stream(key).await?;
        let size = stream.size;
        if size > MAX_OBJECT_BYTES as i64 {
            return Err(format!("cached object {key:?} too large: {size} bytes"));
        }
        Ok(stream)
    }

    /// Store a cached object, overwriting any existing value.
    pub async fn put(
        &self,
        key: &str,
        data: Vec<u8>,
        content_type: &str,
        cache_control: &str,
    ) -> Result<(), String> {
        let meta = HashMap::new();
        self.storage
            .put_with_meta(key, data, content_type, &meta, cache_control)
            .await
            .map(|_| ())
    }

    /// Store a cached object with `x-amz-meta-*` metadata (for example
    /// `source-url`), overwriting any existing value.
    pub async fn put_with_meta(
        &self,
        key: &str,
        data: Vec<u8>,
        content_type: &str,
        meta: &HashMap<String, String>,
        cache_control: &str,
    ) -> Result<(), String> {
        self.storage
            .put_with_meta(key, data, content_type, meta, cache_control)
            .await
            .map(|_| ())
    }

    /// Read object metadata without reading the body.
    pub async fn head(&self, key: &str) -> Result<ObjectInfo, String> {
        self.storage.head(key).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE_URL: &str = "https://exhentai.org/s/51d1aa689c/4153369-29";
    const PAGE_DIGEST: &str = "e9d593328527174791e2fd2875e58e5df23b73706d3b68b87c306cc51e33b80c";

    #[test]
    fn cache_keys_match_go_derivation() {
        assert_eq!(CACHE_KEY_LENGTH, PAGE_DIGEST.len());
        assert_eq!(sha256_hex(PAGE_URL), PAGE_DIGEST);
        assert_eq!(
            cache_key(IMAGE_CACHE_PREFIX, PAGE_URL),
            format!("images/{PAGE_DIGEST}")
        );
        assert_eq!(image_cache_key(PAGE_URL), format!("images/{PAGE_DIGEST}"));
        assert_eq!(
            thumbnail_cache_key(PAGE_URL),
            format!("thumbnail/{PAGE_DIGEST}")
        );
        assert_eq!(sprite_cache_key(PAGE_URL), format!("sprite/{PAGE_DIGEST}"));
    }

    #[test]
    fn cache_key_concatenates_prefix_literally() {
        assert_eq!(
            cache_key("custom/", "abc"),
            "custom/ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn crop_key_hashes_url_and_rectangle() {
        let key = crop_cache_key("https://img.example/sprite.webp", 10, 20, 100, 150);
        assert_eq!(
            key,
            "crop/025ae40a813f509bc70d57f126615ea4b244f374ba8f25e968a2f43e1898d7d9"
        );
    }

    #[test]
    fn not_found_detection_is_reexported() {
        assert!(is_not_found("storage: not found (get key \"x\")"));
        assert!(!is_not_found("storage get: connection refused"));
    }
}
