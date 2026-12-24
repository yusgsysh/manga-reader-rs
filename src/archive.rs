//! Streaming ZIP archive builder for gallery page images.
//!
//! Entries are stored uncompressed (`Store`) and carry verbatim page bytes, so
//! the ZIP preserves source images exactly. Page fetches run concurrently while
//! entries are still emitted in page order; pages that fail to fetch are
//! omitted and recorded in a trailing manifest (e.g. `_missing.txt`).
//!
//! [`build`] writes into a `Vec<u8>`; [`build_and_upload`] streams the same ZIP
//! directly into object storage through a multipart upload, so the archive is
//! never materialized as a whole in memory. On any hard failure the incomplete
//! multipart upload is aborted so a partial object never becomes visible.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crc32fast::hash as crc32;
use futures_util::{stream, StreamExt};
use url::Url;

use crate::storage::{MultipartUpload, ObjectInfo, ObjectStorage};

const LOCAL_FILE_HEADER_SIGNATURE: u32 = 0x0403_4b50;
const CENTRAL_DIRECTORY_SIGNATURE: u32 = 0x0201_4b50;
const END_OF_CENTRAL_DIRECTORY_SIGNATURE: u32 = 0x0605_4b50;
const ZIP_VERSION: u16 = 20;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_METHOD_STORE: u16 = 0;
// 1980-01-01 00:00:00, the earliest DOS date; deterministic across builds.
const DOS_TIME: u16 = 0;
const DOS_DATE: u16 = 0x0021;

/// One fetched page: raw bytes and the upstream content type.
#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub data: Vec<u8>,
    pub content_type: String,
}

impl FetchedPage {
    pub fn new(data: Vec<u8>, content_type: impl Into<String>) -> Self {
        Self {
            data,
            content_type: content_type.into(),
        }
    }
}

/// Boxed future returned by [`Fetch::fetch`].
pub type FetchFuture = Pin<Box<dyn Future<Output = Result<FetchedPage, String>> + Send>>;

/// Retrieves one page's raw bytes and content type.
///
/// Implemented automatically for closures `Fn(String) -> Future<Output =
/// Result<FetchedPage, String>> + Send` returning a `'static` future, so
/// callers usually pass a closure rather than implementing the trait.
pub trait Fetch: Send + Sync {
    fn fetch(&self, page_url: String) -> FetchFuture;
}

impl<F, Fut> Fetch for F
where
    F: Fn(String) -> Fut + Send + Sync,
    Fut: Future<Output = Result<FetchedPage, String>> + Send + 'static,
{
    fn fetch(&self, page_url: String) -> FetchFuture {
        Box::pin((self)(page_url))
    }
}

/// Computes the ZIP entry name for a page (0-based `index`).
pub type NameEntryFn = Arc<dyn Fn(usize, &str, &str) -> String + Send + Sync>;

/// Called for each page that failed to fetch with `(index, page_url, error)`.
pub type MissingCallback = Arc<dyn Fn(usize, &str, &str) + Send + Sync>;

/// Options tuning ZIP generation.
#[derive(Clone, Default)]
pub struct Options {
    /// Maximum number of pages fetched concurrently. Values `<= 1` mean
    /// serial; entry order is always page order regardless of concurrency.
    pub concurrency: usize,
    /// Entry name callback. Default: `"%03d<ext>"` (1-based index).
    pub name_entry: Option<NameEntryFn>,
    /// Name of the trailing manifest listing failed pages. Empty disables the
    /// manifest.
    pub missing_name: String,
    /// Called for each page that failed to fetch.
    pub on_missing: Option<MissingCallback>,
}

/// Counts pages that could not be included in the archive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildResult {
    pub missing: usize,
}

struct CentralEntry {
    name: String,
    crc: u32,
    size: u32,
    offset: u32,
}

/// In-memory ZIP builder using stored entries and known CRCs.
pub struct ZipBuilder {
    buf: Vec<u8>,
    entries: Vec<CentralEntry>,
}

impl Default for ZipBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ZipBuilder {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            entries: Vec::new(),
        }
    }

    /// Bytes accumulated so far (not yet including the central directory).
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// True when no bytes or entries have been added.
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Append one stored file entry.
    pub fn add_entry(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        let offset = u64::try_from(self.buf.len())
            .map_err(|_| "zip archive too large (zip64 unsupported)".to_string())?;
        let entry = prepare_entry(name, data, offset, self.entries.len())?;
        let header = local_header(name, entry.crc, entry.size)?;
        self.buf.extend_from_slice(&header);
        self.buf.extend_from_slice(data);
        self.entries.push(entry);
        Ok(())
    }

    /// Write the central directory and end-of-central-directory record,
    /// returning the complete ZIP bytes.
    pub fn finish(mut self) -> Result<Vec<u8>, String> {
        append_central_directory(&mut self.buf, &self.entries)?;
        Ok(self.buf)
    }
}

/// Write an ordered ZIP archive of `pages` into `dst` (normally empty),
/// invoking `fetch` for each page.
///
/// Per-page fetch failures are recorded (in the result, `on_missing`, and the
/// optional manifest) rather than aborting the archive. Hard failures — a
/// broken sink or a malformed entry — return an error and the partially
/// written output must be discarded. Empty page lists produce a valid empty
/// ZIP.
pub async fn build<F: Fetch + ?Sized>(
    dst: &mut Vec<u8>,
    pages: &[String],
    fetch: &F,
    opts: &Options,
) -> Result<BuildResult, String> {
    run_build(dst, pages, fetch, opts).await
}

/// Build a ZIP archive and stream it straight into object storage at `key`.
///
/// The returned [`ObjectInfo`] describes the stored object only when the whole
/// archive completed. Any failure aborts the multipart upload so a partial
/// archive is never left visible. Like the Go implementation, an archive in
/// which every page failed still completes (with `missing == pages.len()`);
/// callers that want to reject that case should inspect the returned result.
pub async fn build_and_upload<F: Fetch + ?Sized>(
    storage: &ObjectStorage,
    key: &str,
    pages: &[String],
    fetch: &F,
    opts: &Options,
) -> Result<(ObjectInfo, BuildResult), String> {
    let mut upload = storage.multipart_upload(key, "application/zip").await?;
    match run_build(&mut upload, pages, fetch, opts).await {
        Ok(result) => {
            let info = upload.finish().await?;
            Ok((info, result))
        }
        Err(err) => {
            let _ = upload.abort().await;
            Err(err)
        }
    }
}

/// Pick a stable file extension for a page, preferring the content type and
/// falling back to the URL's path extension. Unknown combinations default to
/// `.jpg`.
pub fn ext_for_content_type(content_type: &str, page_url: &str) -> &'static str {
    let content_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let from_content_type = match content_type.as_str() {
        "image/jpeg" | "image/jpg" => Some(".jpg"),
        "image/png" => Some(".png"),
        "image/webp" => Some(".webp"),
        "image/gif" => Some(".gif"),
        _ => None,
    };
    if let Some(ext) = from_content_type {
        return ext;
    }
    match url_extension(page_url).as_str() {
        ".jpg" | ".jpeg" => ".jpg",
        ".png" => ".png",
        ".webp" => ".webp",
        ".gif" => ".gif",
        _ => ".jpg",
    }
}

/// Default entry naming: 1-based zero-padded index plus extension
/// (`001.png`, `002.webp`, ...).
pub fn default_name_entry(index: usize, page_url: &str, content_type: &str) -> String {
    let index = index + 1;
    let ext = ext_for_content_type(content_type, page_url);
    format!("{index:03}{ext}")
}

fn url_extension(page_url: &str) -> String {
    let path = match Url::parse(page_url) {
        Ok(parsed) => parsed.path().to_string(),
        Err(_) => {
            let without_fragment = page_url.split('#').next().unwrap_or("");
            let without_query = without_fragment.split('?').next().unwrap_or("");
            match without_query.split_once("://") {
                Some((_, rest)) => match rest.find('/') {
                    Some(pos) => rest[pos..].to_string(),
                    None => String::new(),
                },
                None => without_query.to_string(),
            }
        }
    };
    let last_segment = path.rsplit('/').next().unwrap_or("");
    match last_segment.rfind('.') {
        Some(pos) => last_segment[pos..].to_ascii_lowercase(),
        None => String::new(),
    }
}

fn prepare_entry(
    name: &str,
    data: &[u8],
    offset: u64,
    entry_count: usize,
) -> Result<CentralEntry, String> {
    if entry_count >= u16::MAX as usize {
        return Err("zip archive has too many entries (zip64 unsupported)".to_string());
    }
    if name.len() > u16::MAX as usize {
        return Err(format!("zip entry name too long: {name:?}"));
    }
    let offset = u32::try_from(offset)
        .map_err(|_| "zip archive too large (zip64 unsupported)".to_string())?;
    let size = u32::try_from(data.len())
        .map_err(|_| format!("zip entry {name:?} too large (zip64 unsupported)"))?;
    Ok(CentralEntry {
        name: name.to_string(),
        crc: crc32(data),
        size,
        offset,
    })
}

fn local_header(name: &str, crc: u32, size: u32) -> Result<Vec<u8>, String> {
    let name_bytes = name.as_bytes();
    let name_len = u16::try_from(name_bytes.len())
        .map_err(|_| format!("zip entry name too long: {name:?}"))?;
    let mut header = Vec::with_capacity(30 + name_bytes.len());
    header.extend_from_slice(&LOCAL_FILE_HEADER_SIGNATURE.to_le_bytes());
    header.extend_from_slice(&ZIP_VERSION.to_le_bytes());
    header.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
    header.extend_from_slice(&ZIP_METHOD_STORE.to_le_bytes());
    header.extend_from_slice(&DOS_TIME.to_le_bytes());
    header.extend_from_slice(&DOS_DATE.to_le_bytes());
    header.extend_from_slice(&crc.to_le_bytes());
    header.extend_from_slice(&size.to_le_bytes());
    header.extend_from_slice(&size.to_le_bytes());
    header.extend_from_slice(&name_len.to_le_bytes());
    header.extend_from_slice(&0u16.to_le_bytes());
    header.extend_from_slice(name_bytes);
    Ok(header)
}

fn central_header(entry: &CentralEntry) -> Result<Vec<u8>, String> {
    let name = &entry.name;
    let name_bytes = name.as_bytes();
    let name_len = u16::try_from(name_bytes.len())
        .map_err(|_| format!("zip entry name too long: {name:?}"))?;
    let mut buf = Vec::with_capacity(46 + name_bytes.len());
    buf.extend_from_slice(&CENTRAL_DIRECTORY_SIGNATURE.to_le_bytes());
    buf.extend_from_slice(&ZIP_VERSION.to_le_bytes());
    buf.extend_from_slice(&ZIP_VERSION.to_le_bytes());
    buf.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
    buf.extend_from_slice(&ZIP_METHOD_STORE.to_le_bytes());
    buf.extend_from_slice(&DOS_TIME.to_le_bytes());
    buf.extend_from_slice(&DOS_DATE.to_le_bytes());
    buf.extend_from_slice(&entry.crc.to_le_bytes());
    buf.extend_from_slice(&entry.size.to_le_bytes());
    buf.extend_from_slice(&entry.size.to_le_bytes());
    buf.extend_from_slice(&name_len.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&entry.offset.to_le_bytes());
    buf.extend_from_slice(name_bytes);
    Ok(buf)
}

fn end_of_central_directory(
    entry_count: usize,
    cd_size: u64,
    cd_offset: u64,
) -> Result<Vec<u8>, String> {
    let count = u16::try_from(entry_count)
        .map_err(|_| "zip archive has too many entries (zip64 unsupported)".to_string())?;
    let cd_size = u32::try_from(cd_size)
        .map_err(|_| "zip archive too large (zip64 unsupported)".to_string())?;
    let cd_offset = u32::try_from(cd_offset)
        .map_err(|_| "zip archive too large (zip64 unsupported)".to_string())?;
    let mut buf = Vec::with_capacity(22);
    buf.extend_from_slice(&END_OF_CENTRAL_DIRECTORY_SIGNATURE.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    Ok(buf)
}

fn append_central_directory(buf: &mut Vec<u8>, entries: &[CentralEntry]) -> Result<(), String> {
    let cd_offset = u64::try_from(buf.len())
        .map_err(|_| "zip archive too large (zip64 unsupported)".to_string())?;
    let mut central = Vec::new();
    for entry in entries {
        central.extend_from_slice(&central_header(entry)?);
    }
    let cd_size = u64::try_from(central.len())
        .map_err(|_| "zip archive too large (zip64 unsupported)".to_string())?;
    let eocd = end_of_central_directory(entries.len(), cd_size, cd_offset)?;
    buf.extend_from_slice(&central);
    buf.extend_from_slice(&eocd);
    Ok(())
}

trait ChunkSink {
    fn write_chunk<'a>(
        &'a mut self,
        data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
}

impl ChunkSink for Vec<u8> {
    fn write_chunk<'a>(
        &'a mut self,
        data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            self.extend_from_slice(data);
            Ok(())
        })
    }
}

impl ChunkSink for MultipartUpload {
    fn write_chunk<'a>(
        &'a mut self,
        data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move { MultipartUpload::write(self, data).await })
    }
}

#[derive(Default)]
struct ZipState {
    entries: Vec<CentralEntry>,
    offset: u64,
}

impl ZipState {
    async fn add_entry<S: ChunkSink>(
        &mut self,
        sink: &mut S,
        name: &str,
        data: &[u8],
    ) -> Result<(), String> {
        let entry = prepare_entry(name, data, self.offset, self.entries.len())?;
        let header = local_header(name, entry.crc, entry.size)?;
        sink.write_chunk(&header).await?;
        self.offset = self.offset.saturating_add(header.len() as u64);
        if !data.is_empty() {
            sink.write_chunk(data).await?;
            self.offset = self.offset.saturating_add(data.len() as u64);
        }
        self.entries.push(entry);
        Ok(())
    }

    async fn finish<S: ChunkSink>(&mut self, sink: &mut S) -> Result<(), String> {
        let cd_offset = self.offset;
        let mut central = Vec::new();
        for entry in &self.entries {
            central.extend_from_slice(&central_header(entry)?);
        }
        let cd_size = u64::try_from(central.len())
            .map_err(|_| "zip archive too large (zip64 unsupported)".to_string())?;
        let eocd = end_of_central_directory(self.entries.len(), cd_size, cd_offset)?;
        sink.write_chunk(&central).await?;
        sink.write_chunk(&eocd).await?;
        self.offset = self
            .offset
            .saturating_add(cd_size)
            .saturating_add(eocd.len() as u64);
        Ok(())
    }
}

async fn run_build<S: ChunkSink, F: Fetch + ?Sized>(
    sink: &mut S,
    pages: &[String],
    fetch: &F,
    opts: &Options,
) -> Result<BuildResult, String> {
    let mut state = ZipState::default();
    let mut missing = 0usize;
    let mut missing_lines: Vec<String> = Vec::new();
    let mut next_to_write = 0usize;

    if !pages.is_empty() {
        let concurrency = opts.concurrency.max(1).min(pages.len());
        let mut pending: BTreeMap<usize, Result<FetchedPage, String>> = BTreeMap::new();
        let mut results = stream::iter(0..pages.len())
            .map(|index| {
                let page_url = pages[index].clone();
                let future = fetch.fetch(page_url);
                async move { (index, future.await) }
            })
            .buffer_unordered(concurrency);

        while let Some((index, outcome)) = results.next().await {
            pending.insert(index, outcome);
            while let Some(outcome) = pending.remove(&next_to_write) {
                match outcome {
                    Ok(page) => {
                        let url = &pages[next_to_write];
                        let entry_name = match &opts.name_entry {
                            Some(name_entry) => name_entry(next_to_write, url, &page.content_type),
                            None => default_name_entry(next_to_write, url, &page.content_type),
                        };
                        state.add_entry(sink, &entry_name, &page.data).await?;
                    }
                    Err(err) => {
                        missing += 1;
                        let url = &pages[next_to_write];
                        let number = next_to_write + 1;
                        missing_lines.push(format!("{number}: {err}"));
                        if let Some(on_missing) = &opts.on_missing {
                            on_missing(next_to_write, url, &err);
                        }
                    }
                }
                next_to_write += 1;
            }
        }
    }

    if next_to_write < pages.len() {
        return Err("archive stopped before all pages were written".to_string());
    }

    if missing > 0 && !opts.missing_name.is_empty() {
        let manifest = missing_lines.join("\n");
        state
            .add_entry(sink, &opts.missing_name, manifest.as_bytes())
            .await?;
    }

    state.finish(sink).await?;
    Ok(BuildResult { missing })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn le_u16(data: &[u8], pos: usize) -> usize {
        u16::from_le_bytes([data[pos], data[pos + 1]]) as usize
    }

    fn le_u32(data: &[u8], pos: usize) -> u32 {
        u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
    }

    fn zip_names(data: &[u8]) -> Vec<String> {
        let eocd = data
            .windows(4)
            .rposition(|window| {
                window == END_OF_CENTRAL_DIRECTORY_SIGNATURE.to_le_bytes().as_slice()
            })
            .expect("zip end-of-central-directory record");
        assert_eq!(eocd + 22, data.len());
        let count = le_u16(data, eocd + 10);
        let mut pos = le_u32(data, eocd + 16) as usize;
        let mut names = Vec::with_capacity(count);
        for _ in 0..count {
            assert_eq!(le_u32(data, pos), CENTRAL_DIRECTORY_SIGNATURE);
            let name_len = le_u16(data, pos + 28);
            let extra_len = le_u16(data, pos + 30);
            let comment_len = le_u16(data, pos + 32);
            let start = pos + 46;
            names.push(
                String::from_utf8(data[start..start + name_len].to_vec())
                    .expect("utf-8 entry name"),
            );
            pos = start + name_len + extra_len + comment_len;
        }
        assert_eq!(pos, eocd);
        names
    }

    #[test]
    fn ext_mapping_matches_go() {
        let cases = [
            ("image/jpeg", "", ".jpg"),
            ("image/png", "", ".png"),
            ("image/webp", "", ".webp"),
            ("image/gif", "", ".gif"),
            ("", "https://x/s/a.jpg", ".jpg"),
            ("", "https://x/s/a", ".jpg"),
            ("application/octet-stream", "https://x/s/a.webp", ".webp"),
            ("IMAGE/PNG; charset=binary", "", ".png"),
            ("", "/s/a.JPEG?x=1", ".jpg"),
        ];
        for (content_type, page_url, want) in cases {
            assert_eq!(
                ext_for_content_type(content_type, page_url),
                want,
                "content_type={content_type:?} page_url={page_url:?}"
            );
        }
    }

    #[test]
    fn zip_builder_emits_valid_entries() {
        let mut builder = ZipBuilder::new();
        builder.add_entry("001.png", b"one").expect("entry");
        builder.add_entry("002.webp", b"two").expect("entry");
        let data = builder.finish().expect("finish");
        assert_eq!(
            zip_names(&data),
            vec!["001.png".to_string(), "002.webp".to_string()]
        );
    }

    #[test]
    fn zip_builder_empty_archive_is_valid() {
        let data = ZipBuilder::new().finish().expect("finish");
        assert_eq!(data.len(), 22);
        assert!(zip_names(&data).is_empty());
    }

    #[tokio::test]
    async fn build_preserves_order_and_lists_missing() {
        let urls = vec![
            "https://exhentai.org/s/1".to_string(),
            "https://exhentai.org/s/2".to_string(),
            "https://exhentai.org/s/3".to_string(),
        ];
        let fetch = |url: String| async move {
            if url.ends_with("/2") {
                Err("boom".to_string())
            } else {
                Ok(FetchedPage::new(url.into_bytes(), "image/png"))
            }
        };
        let opts = Options {
            concurrency: 3,
            missing_name: "_missing.txt".to_string(),
            ..Options::default()
        };
        let mut out = Vec::new();
        let result = build(&mut out, &urls, &fetch, &opts).await.expect("build");
        assert_eq!(result.missing, 1);
        assert_eq!(
            zip_names(&out),
            vec![
                "001.png".to_string(),
                "003.png".to_string(),
                "_missing.txt".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn build_empty_pages_produces_empty_zip() {
        let urls: Vec<String> = Vec::new();
        let fetch = |_url: String| async move {
            Ok::<FetchedPage, String>(FetchedPage::new(Vec::new(), "image/png"))
        };
        let mut out = Vec::new();
        let result = build(&mut out, &urls, &fetch, &Options::default())
            .await
            .expect("build");
        assert_eq!(result.missing, 0);
        assert_eq!(out.len(), 22);
        assert!(zip_names(&out).is_empty());
    }
}
