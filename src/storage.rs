//! S3-compatible object storage backed by `rust-s3`.
//!
//! This is the provider-agnostic object-store surface the ZIP archive builder
//! and the image cache depend on. MinIO, AWS S3 and other S3-compatible
//! endpoints are hidden behind [`ObjectStorage`], which applies the configured
//! key prefix, uses path-style URLs (required by MinIO and most compatible
//! services) and exposes both buffered and streaming reads plus multipart
//! uploads for unknown or large object sizes.
//!
//! Errors are plain strings. Errors that mean the object (or bucket) does not
//! exist carry a stable marker so callers can distinguish a cache miss from a
//! real failure with [`is_not_found`].

use std::collections::HashMap;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use http::header::{HeaderName, HeaderValue, CACHE_CONTROL};
use http::HeaderMap;
use s3::bucket::Bucket;
use s3::creds::Credentials;
use s3::error::S3Error;
use s3::request::{ResponseData, ResponseDataStream};
use s3::serde_types::Part;
use s3::{BucketConfiguration, Region};

use crate::config::StorageConfig;

/// Default multipart part size (8 MiB). S3 requires at least 5 MiB for every
/// part except the last one.
pub const DEFAULT_PART_SIZE: i64 = 8 << 20;

/// Smallest allowed multipart part size (5 MiB), matching S3's limit.
pub const MINIMUM_PART_SIZE: i64 = 5 << 20;

/// Cap applied to buffered reads from the store (40 MiB).
pub const MAX_OBJECT_BYTES: usize = 40 << 20;

/// Result of the most recent multipart part upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedPart {
    pub part_number: u32,
    pub e_tag: String,
}

/// Minimal snapshot of a stored object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectInfo {
    pub key: String,
    pub size: i64,
    pub content_type: String,
    pub e_tag: String,
}

/// Alias used by [`ObjectStorage::head`] for symmetry with the Go API.
pub type HeadInfo = ObjectInfo;

/// An object opened for streaming reads.
///
/// It exposes the response metadata discovered via `HEAD` (status, headers,
/// content type, size and ETag) and implements [`Stream`] yielding the body as
/// `Result<Bytes, String>`.
pub struct ObjectStream {
    pub status_code: u16,
    pub content_type: String,
    pub size: i64,
    pub e_tag: String,
    pub headers: HashMap<String, String>,
    inner: Pin<Box<ResponseDataStream>>,
}

impl Stream for ObjectStream {
    type Item = Result<Bytes, String>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => Poll::Ready(Some(Ok(chunk))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(format!("storage stream: {err}")))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// In-progress multipart upload that buffers writes into parts of at most
/// `part_size` bytes and uploads each part as it fills.
///
/// Call [`MultipartUpload::finish`] to complete the upload or
/// [`MultipartUpload::abort`] to discard it. Dropping an active upload (for
/// example because the caller cancelled the future) aborts it best-effort in
/// the background.
pub struct MultipartUpload {
    storage: ObjectStorage,
    key: String,
    upload_id: String,
    content_type: String,
    part_size: usize,
    buffer: Vec<u8>,
    next_part_number: u32,
    parts: Vec<UploadedPart>,
    total_size: u64,
    active: bool,
}

impl MultipartUpload {
    /// Maximum bytes buffered per part.
    pub fn part_size(&self) -> usize {
        self.part_size
    }

    /// Original (unprefixed) object key.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Append data to the upload, flushing complete parts as they fill.
    pub async fn write(&mut self, data: &[u8]) -> Result<(), String> {
        if !self.active {
            return Err("storage multipart upload is no longer active".to_string());
        }
        if data.is_empty() {
            return Ok(());
        }
        self.total_size = self
            .total_size
            .saturating_add(u64::try_from(data.len()).unwrap_or(u64::MAX));

        let mut remaining = data;
        while !remaining.is_empty() {
            let space = self.part_size - self.buffer.len();
            let take = space.min(remaining.len());
            self.buffer.extend_from_slice(&remaining[..take]);
            remaining = &remaining[take..];
            if self.buffer.len() == self.part_size {
                self.flush_or_abort().await?;
            }
        }
        Ok(())
    }

    async fn flush_or_abort(&mut self) -> Result<(), String> {
        if let Err(err) = self.flush_part().await {
            self.abort_best_effort().await;
            self.active = false;
            return Err(err);
        }
        Ok(())
    }

    async fn flush_part(&mut self) -> Result<(), String> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        if self.next_part_number > 10_000 {
            return Err("storage multipart upload exceeded 10000 parts".to_string());
        }
        let chunk = std::mem::take(&mut self.buffer);
        let part_number = self.next_part_number;
        let part = self
            .storage
            .upload_part(&self.key, &self.upload_id, part_number, chunk)
            .await?;
        self.parts.push(part);
        self.next_part_number += 1;
        self.buffer = Vec::with_capacity(self.part_size);
        Ok(())
    }

    async fn abort_best_effort(&self) {
        let _ = self
            .storage
            .abort_multipart(&self.key, &self.upload_id)
            .await;
    }

    /// Upload the final buffered part and complete the multipart upload.
    ///
    /// On failure the incomplete upload is aborted best-effort so a partial
    /// object never becomes visible.
    pub async fn finish(mut self) -> Result<ObjectInfo, String> {
        if !self.active {
            return Err("storage multipart upload is no longer active".to_string());
        }
        if self.total_size == 0 {
            self.active = false;
            let _ = self
                .storage
                .abort_multipart(&self.key, &self.upload_id)
                .await;
            let metadata = HashMap::new();
            return self
                .storage
                .put_with_meta(&self.key, Vec::new(), &self.content_type, &metadata, "")
                .await;
        }
        let Ok(size) = i64::try_from(self.total_size) else {
            self.abort_best_effort().await;
            self.active = false;
            return Err("storage multipart upload: object too large".to_string());
        };
        self.flush_or_abort().await?;
        let parts = std::mem::take(&mut self.parts);
        match self
            .storage
            .complete_multipart(&self.key, &self.upload_id, parts)
            .await
        {
            Ok(e_tag) => {
                self.active = false;
                Ok(ObjectInfo {
                    key: self.key.clone(),
                    size,
                    content_type: self.content_type.clone(),
                    e_tag,
                })
            }
            Err(err) => {
                self.abort_best_effort().await;
                self.active = false;
                Err(err)
            }
        }
    }

    /// Abort the upload and discard every uploaded part.
    pub async fn abort(mut self) -> Result<(), String> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        self.storage
            .abort_multipart(&self.key, &self.upload_id)
            .await
    }
}

impl Drop for MultipartUpload {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        // Cancellation (for example dropping a build future) skips explicit
        // error handling; abort best-effort in the background so a partial
        // archive never becomes visible.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let storage = self.storage.clone();
            let key = self.key.clone();
            let upload_id = self.upload_id.clone();
            drop(handle.spawn(async move {
                let _ = storage.abort_multipart(&key, &upload_id).await;
            }));
        }
    }
}

/// S3-compatible object store configured from [`StorageConfig`].
#[derive(Clone)]
pub struct ObjectStorage {
    bucket: Bucket,
    prefix: String,
    part_size: i64,
}

impl ObjectStorage {
    /// Create the backend and ensure its bucket exists, creating it when
    /// missing. Bound to 15 seconds like the Go backend so an unreachable
    /// store cannot hang startup.
    pub async fn new(cfg: &StorageConfig) -> Result<Self, String> {
        if !cfg.is_configured() {
            return Err(
                "storage config incomplete: endpoint, access_key, secret_key and bucket are required"
                    .to_string(),
            );
        }
        let bucket_name = cfg.bucket.trim().to_string();
        if bucket_name.is_empty() {
            return Err(
                "storage config incomplete: endpoint, access_key, secret_key and bucket are required"
                    .to_string(),
            );
        }
        let endpoint = normalize_endpoint(&cfg.endpoint, cfg.use_ssl);
        let region_name = if cfg.region.trim().is_empty() {
            "us-east-1".to_string()
        } else {
            cfg.region.trim().to_string()
        };
        let region = Region::Custom {
            region: region_name,
            endpoint: endpoint.clone(),
        };
        let credentials = Credentials::new(
            Some(cfg.access_key.as_str()),
            Some(cfg.secret_key.as_str()),
            None,
            None,
            None,
        )
        .map_err(|err| format!("storage client init failed: {err}"))?;

        let bucket = *Bucket::new(&bucket_name, region.clone(), credentials.clone())
            .map_err(|err| format!("storage client init failed: {err}"))?;
        let bucket = *bucket.with_path_style();

        let exists =
            tokio::time::timeout(std::time::Duration::from_secs(15), bucket_exists(&bucket))
                .await
                .map_err(|_| "storage bucket check failed: timed out after 15s".to_string())??;
        if !exists {
            let response = tokio::time::timeout(
                std::time::Duration::from_secs(15),
                Bucket::create_with_path_style(
                    &bucket_name,
                    region,
                    credentials,
                    BucketConfiguration::default(),
                ),
            )
            .await
            .map_err(|_| "storage make bucket failed: timed out after 15s".to_string())?
            .map_err(|err| format!("storage make bucket failed: {err}"))?;
            let code = response.response_code;
            let already_owned =
                code == 409 && response.response_text.contains("BucketAlreadyOwnedByYou");
            if !(200..300).contains(&code) && !already_owned {
                return Err(format!(
                    "storage make bucket failed: HTTP status {code}: {}",
                    response.response_text.trim()
                ));
            }
            crate::log_event!(Info, "storage bucket created", "bucket" => bucket_name);
        }

        let prefix = normalize_prefix(&cfg.prefix);
        let part_size = if cfg.part_size <= 0 {
            DEFAULT_PART_SIZE
        } else {
            cfg.part_size.max(MINIMUM_PART_SIZE)
        };
        let storage = Self {
            bucket,
            prefix,
            part_size,
        };
        crate::log_event!(
            Info,
            "object storage initialized",
            "endpoint" => cfg.endpoint,
            "bucket" => cfg.bucket,
            "prefix" => storage.prefix,
            "ssl" => cfg.use_ssl
        );
        Ok(storage)
    }

    /// Configured key prefix, normalized to end with `/` when non-empty.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Multipart part size in bytes.
    pub fn part_size(&self) -> i64 {
        self.part_size
    }

    /// Full object-store key including the configured prefix.
    pub fn full_key(&self, key: &str) -> String {
        let key = key.trim_start_matches('/');
        let prefix = &self.prefix;
        format!("{prefix}{key}")
    }

    /// Upload `data` to `key`.
    pub async fn put(&self, key: &str, data: Vec<u8>, content_type: &str) -> Result<(), String> {
        let metadata = HashMap::new();
        self.put_with_meta(key, data, content_type, &metadata, "")
            .await
            .map(|_| ())
    }

    /// Upload `data` with optional cache control and `x-amz-meta-*` metadata.
    pub async fn put_with_meta(
        &self,
        key: &str,
        data: Vec<u8>,
        content_type: &str,
        metadata: &HashMap<String, String>,
        cache_control: &str,
    ) -> Result<ObjectInfo, String> {
        let path = self.full_key(key);
        let content_type = effective_content_type(content_type);
        let mut headers = HeaderMap::new();
        if !cache_control.is_empty() {
            let value = HeaderValue::from_str(cache_control)
                .map_err(|err| format!("storage upload: invalid cache-control: {err}"))?;
            headers.insert(CACHE_CONTROL, value);
        }
        for (name, value) in metadata {
            let suffix = name.to_ascii_lowercase();
            let header_name = format!("x-amz-meta-{suffix}");
            let header_name = HeaderName::from_bytes(header_name.as_bytes())
                .map_err(|err| format!("storage upload: invalid metadata key {name:?}: {err}"))?;
            let header_value = HeaderValue::from_str(value).map_err(|err| {
                format!("storage upload: invalid metadata value for {name:?}: {err}")
            })?;
            headers.insert(header_name, header_value);
        }
        let custom_headers = if headers.is_empty() {
            None
        } else {
            Some(headers)
        };
        let size = i64::try_from(data.len())
            .map_err(|_| "storage upload: object too large".to_string())?;
        let response = self
            .bucket
            .put_object_with_content_type_and_headers(&path, &data, content_type, custom_headers)
            .await
            .map_err(|err| map_s3_error("upload", key, err))?;
        let status = response.status_code();
        if !(200..300).contains(&status) {
            let body = String::from_utf8_lossy(response.as_slice());
            return Err(map_status_error("upload", key, status, &body));
        }
        let e_tag = etag_from_response(&response);
        Ok(ObjectInfo {
            key: key.to_string(),
            size,
            content_type: content_type.to_string(),
            e_tag,
        })
    }

    /// Read the full object, refusing objects larger than [`MAX_OBJECT_BYTES`].
    pub async fn get(&self, key: &str) -> Result<Vec<u8>, String> {
        let path = self.full_key(key);
        let mut stream = self
            .bucket
            .get_object_stream(&path)
            .await
            .map_err(|err| map_s3_error("get", key, err))?;
        let status = stream.status_code;
        if status == 404 {
            return Err(not_found_error("get", key));
        }
        if !(200..300).contains(&status) {
            return Err(format!("storage get: HTTP status {status} for key {key:?}"));
        }
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| format!("storage get: {err}"))?;
            if data.len().saturating_add(chunk.len()) > MAX_OBJECT_BYTES {
                return Err(format!(
                    "storage get: object {key:?} too large: exceeds {MAX_OBJECT_BYTES} bytes"
                ));
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    /// Open the object for streaming reads. Missing objects produce an error
    /// matching [`is_not_found`].
    pub async fn get_stream(&self, key: &str) -> Result<ObjectStream, String> {
        let path = self.full_key(key);
        let (head, head_status) = self
            .bucket
            .head_object(&path)
            .await
            .map_err(|err| map_s3_error("head", key, err))?;
        if head_status == 404 {
            return Err(not_found_error("get", key));
        }
        if !(200..300).contains(&head_status) {
            return Err(format!(
                "storage get: HTTP status {head_status} for key {key:?}"
            ));
        }
        let stream = self
            .bucket
            .get_object_stream(&path)
            .await
            .map_err(|err| map_s3_error("get", key, err))?;
        let status = stream.status_code;
        if status == 404 {
            return Err(not_found_error("get", key));
        }
        if !(200..300).contains(&status) {
            return Err(format!("storage get: HTTP status {status} for key {key:?}"));
        }

        let content_type = head.content_type.clone().unwrap_or_default();
        let size = head.content_length.unwrap_or(0);
        let e_tag = normalize_etag(head.e_tag.as_deref().unwrap_or(""));

        let mut headers = HashMap::new();
        if let Some(value) = head.content_type {
            headers.insert("content-type".to_string(), value);
        }
        if let Some(value) = head.content_length {
            headers.insert("content-length".to_string(), value.to_string());
        }
        if let Some(value) = head.e_tag {
            headers.insert("etag".to_string(), value);
        }
        if let Some(value) = head.cache_control {
            headers.insert("cache-control".to_string(), value);
        }
        if let Some(value) = head.last_modified {
            headers.insert("last-modified".to_string(), value);
        }
        if let Some(value) = head.content_disposition {
            headers.insert("content-disposition".to_string(), value);
        }
        if let Some(metadata) = head.metadata {
            for (name, value) in metadata {
                headers.insert(format!("x-amz-meta-{name}"), value);
            }
        }

        Ok(ObjectStream {
            status_code: status,
            content_type,
            size,
            e_tag,
            headers,
            inner: Box::pin(stream),
        })
    }

    /// Return metadata without reading the object body.
    pub async fn head(&self, key: &str) -> Result<HeadInfo, String> {
        let path = self.full_key(key);
        let (head, status) = self
            .bucket
            .head_object(&path)
            .await
            .map_err(|err| map_s3_error("head", key, err))?;
        if status == 404 {
            return Err(not_found_error("head", key));
        }
        if !(200..300).contains(&status) {
            return Err(format!(
                "storage head: HTTP status {status} for key {key:?}"
            ));
        }
        let size = head.content_length.unwrap_or(0);
        let content_type = head.content_type.unwrap_or_default();
        let e_tag = normalize_etag(head.e_tag.as_deref().unwrap_or(""));
        Ok(ObjectInfo {
            key: key.to_string(),
            size,
            content_type,
            e_tag,
        })
    }

    /// Delete an object. A missing object is not an error.
    pub async fn delete(&self, key: &str) -> Result<(), String> {
        let path = self.full_key(key);
        let response = self
            .bucket
            .delete_object(&path)
            .await
            .map_err(|err| map_s3_error("delete", key, err))?;
        let status = response.status_code();
        let body = String::from_utf8_lossy(response.as_slice());
        if (200..300).contains(&status) || status == 404 || is_not_found_body(&body) {
            return Ok(());
        }
        Err(map_status_error("delete", key, status, &body))
    }

    /// Create a time-limited signed GET URL for `key`. When supplied,
    /// `response_content_disposition` is included in the signature.
    pub async fn presign_get(
        &self,
        key: &str,
        expiry_secs: u64,
        response_content_disposition: Option<&str>,
    ) -> Result<String, String> {
        let expiry = u32::try_from(expiry_secs)
            .map_err(|_| "storage presign: expiry is out of range".to_string())?;
        let mut queries = HashMap::new();
        if let Some(disposition) = response_content_disposition {
            queries.insert(
                "response-content-disposition".to_string(),
                disposition.to_string(),
            );
        }
        let custom_queries = if queries.is_empty() {
            None
        } else {
            Some(queries)
        };
        let path = self.full_key(key);
        self.bucket
            .presign_get(&path, expiry, custom_queries)
            .await
            .map_err(|err| map_s3_error("presign", key, err))
    }

    /// Initiate a multipart upload and return its upload id.
    pub async fn initiate_multipart(
        &self,
        key: &str,
        content_type: &str,
    ) -> Result<String, String> {
        let path = self.full_key(key);
        let content_type = effective_content_type(content_type);
        let response = self
            .bucket
            .initiate_multipart_upload(&path, content_type)
            .await
            .map_err(|err| map_s3_error("initiate multipart", key, err))?;
        Ok(response.upload_id)
    }

    /// Upload one part of an in-progress multipart upload.
    pub async fn upload_part(
        &self,
        key: &str,
        upload_id: &str,
        part_number: u32,
        data: Vec<u8>,
    ) -> Result<UploadedPart, String> {
        let path = self.full_key(key);
        let part = self
            .bucket
            .put_multipart_chunk(
                data,
                &path,
                part_number,
                upload_id,
                "application/octet-stream",
            )
            .await
            .map_err(|err| map_s3_error("upload part", key, err))?;
        Ok(UploadedPart {
            part_number: part.part_number,
            e_tag: normalize_etag(&part.etag),
        })
    }

    /// Complete a multipart upload and return the object's ETag.
    pub async fn complete_multipart(
        &self,
        key: &str,
        upload_id: &str,
        mut parts: Vec<UploadedPart>,
    ) -> Result<String, String> {
        if parts.is_empty() {
            return Err("storage complete multipart: no parts uploaded".to_string());
        }
        parts.sort_by_key(|part| part.part_number);
        let parts: Vec<Part> = parts
            .into_iter()
            .map(|part| Part {
                part_number: part.part_number,
                etag: part.e_tag,
            })
            .collect();
        let path = self.full_key(key);
        let response = self
            .bucket
            .complete_multipart_upload(&path, upload_id, parts)
            .await
            .map_err(|err| map_s3_error("complete multipart", key, err))?;
        let status = response.status_code();
        let body = String::from_utf8_lossy(response.as_slice()).into_owned();
        if !(200..300).contains(&status) {
            return Err(map_status_error("complete multipart", key, status, &body));
        }
        Ok(extract_xml_tag(&body, "ETag")
            .map(|value| normalize_etag(&value))
            .unwrap_or_default())
    }

    /// Abort an in-progress multipart upload.
    pub async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<(), String> {
        let path = self.full_key(key);
        self.bucket
            .abort_upload(&path, upload_id)
            .await
            .map_err(|err| map_s3_error("abort multipart", key, err))
    }

    /// Start a buffered streaming upload to `key`.
    pub async fn multipart_upload(
        &self,
        key: &str,
        content_type: &str,
    ) -> Result<MultipartUpload, String> {
        let content_type = effective_content_type(content_type).to_string();
        let upload_id = self.initiate_multipart(key, &content_type).await?;
        let part_size_i64 = self.part_size.max(MINIMUM_PART_SIZE);
        let part_size = usize::try_from(part_size_i64)
            .map_err(|_| "storage multipart: invalid part size".to_string())?;
        Ok(MultipartUpload {
            storage: self.clone(),
            key: key.to_string(),
            upload_id,
            content_type,
            part_size,
            buffer: Vec::with_capacity(part_size),
            next_part_number: 1,
            parts: Vec::new(),
            total_size: 0,
            active: true,
        })
    }
}

/// True when an error returned by [`ObjectStorage`] means the object or bucket
/// is missing rather than that the operation failed.
pub fn is_not_found(err: &str) -> bool {
    err.contains("storage: not found")
        || err.contains("NoSuchKey")
        || err.contains("NoSuchBucket")
        || err.contains("NotFound")
}

const NOT_FOUND_MARKER: &str = "storage: not found";

fn not_found_error(op: &str, key: &str) -> String {
    format!("{NOT_FOUND_MARKER} ({op} key {key:?})")
}

fn is_not_found_body(body: &str) -> bool {
    body.contains("NoSuchKey") || body.contains("NoSuchBucket") || body.contains("NotFound")
}

fn map_status_error(op: &str, key: &str, status: u16, body: &str) -> String {
    if status == 404 || is_not_found_body(body) {
        return not_found_error(op, key);
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        format!("storage {op}: HTTP status {status} for key {key:?}")
    } else {
        format!("storage {op}: HTTP status {status} for key {key:?}: {trimmed}")
    }
}

fn map_s3_error(op: &str, key: &str, err: S3Error) -> String {
    match err {
        S3Error::HttpFailWithBody(status, body) => map_status_error(op, key, status, &body),
        other => format!("storage {op}: {other}"),
    }
}

fn effective_content_type(content_type: &str) -> &str {
    if content_type.is_empty() {
        "application/octet-stream"
    } else {
        content_type
    }
}

fn normalize_etag(raw: &str) -> String {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_prefix("W/").unwrap_or(trimmed);
    trimmed.trim_matches('"').to_string()
}

fn etag_from_response(response: &ResponseData) -> String {
    let from_headers = response
        .headers()
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("etag"))
        .map(|(_, value)| value);
    let raw = from_headers
        .or_else(|| response.as_str().ok().map(str::to_string))
        .unwrap_or_default();
    normalize_etag(&raw)
}

fn extract_xml_tag(body: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = body.find(&open)? + open.len();
    let end = body[start..].find(&close)? + start;
    Some(body[start..end].trim().to_string())
}

fn normalize_endpoint(endpoint: &str, use_ssl: bool) -> String {
    let trimmed = endpoint.trim();
    let lower = trimmed.to_ascii_lowercase();
    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_string()
    } else if use_ssl {
        format!("https://{trimmed}")
    } else {
        format!("http://{trimmed}")
    };
    with_scheme.trim_end_matches('/').to_string()
}

fn normalize_prefix(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.ends_with('/') {
        trimmed.to_string()
    } else {
        format!("{trimmed}/")
    }
}

async fn bucket_exists(bucket: &Bucket) -> Result<bool, String> {
    match bucket.exists().await {
        Ok(exists) => Ok(exists),
        Err(list_err) => {
            // Some S3-compatible deployments deny ListAllMyBuckets while still
            // allowing object access; fall back to a bucket-level HEAD.
            match bucket.head_object("").await {
                Ok((_, status)) if (200..300).contains(&status) => Ok(true),
                Ok((_, 404)) => Ok(false),
                Ok((_, status)) => Err(format!(
                    "storage bucket check failed: bucket HEAD returned HTTP status {status}"
                )),
                Err(head_err) => Err(format!(
                    "storage bucket check failed: {head_err} (listing buckets failed: {list_err})"
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_get_the_right_scheme() {
        assert_eq!(normalize_endpoint("minio:9000", false), "http://minio:9000");
        assert_eq!(normalize_endpoint("minio:9000", true), "https://minio:9000");
        assert_eq!(
            normalize_endpoint("http://minio:9000/", false),
            "http://minio:9000"
        );
        assert_eq!(
            normalize_endpoint("https://project.example/storage/v1/s3/", false),
            "https://project.example/storage/v1/s3"
        );
    }

    #[test]
    fn prefixes_normalize_to_a_single_trailing_slash() {
        assert_eq!(normalize_prefix(""), "");
        assert_eq!(normalize_prefix("archives/"), "archives/");
        assert_eq!(normalize_prefix("archives"), "archives/");
        assert_eq!(normalize_prefix("/archives/"), "archives/");
    }

    #[test]
    fn not_found_classification() {
        assert!(is_not_found(&not_found_error("get", "missing")));
        assert!(is_not_found("<Error><Code>NoSuchKey</Code></Error>"));
        assert!(is_not_found("NoSuchBucket"));
        assert!(!is_not_found("storage get: connection refused"));
        assert!(!is_not_found(""));
    }
}
