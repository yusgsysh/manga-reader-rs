# Architecture and invariants

## Shape

A modular monolith: Rust + axum + SQLx (runtime `Any` driver over SQLite and
PostgreSQL), SQLite by default and PostgreSQL optional, MinIO/S3 for image and
ZIP objects, React SPA embedded into the same binary through `build.rs` and
`web/dist`.

- One process keeps the transaction boundary, deployment unit and debug path
  short, which matches the self-hosted single-team target.
- Upstream HTML parsing is delegated exclusively to the pinned
  `e-hentai-parser` SDK (`tag = "v0.1.2"`). The SDK runs inside
  `spawn_blocking`; its internal retries and rate limits are disabled
  (`max_retries = -1`, `request_interval = 0`). Application code adds cookie
  injection, permanent-4xx classification, one-shot sad-panda/igneous healing
  per client, allowlisted cross-host redirects and response body caps. Session
  cookies pin the Extended list layout (`sl=dm_2`); user-supplied `sk`/`uconfig`
  are never stored, while upstream-issued settings cookies are re-acquired in
  memory per session. Tag preferences live in `tag_preference` and sync
  separately.
- Image decoding is CPU-heavy and runs in-process; decoded sprites are shared
  through a small in-memory LRU bounded by TTL and entry count only.
- SQLite is single-writer and cannot back multiple instances. Multi-instance
  deployments must use PostgreSQL. SQL helpers in `src/db.rs` translate
  placeholders and casts so every query works on both dialects.

Re-evaluate only if one of these becomes true: sustained >5k concurrent readers
or image QPS saturating CPU; multiple write regions; sync grows from progress to
collaborative editing.

## Identity and data isolation

Authentication is mandatory for every `/api/*` route except the exact public
allowlist in `src/auth.rs` (`PUBLIC_APIS`, enforced by a unit test).
A short-lived access JWT carries both `sub` and `user_id`; a separate opaque
refresh token is stored only as a hash and rotated on use. Every private table
stores `user_id` and every query derives it from the authenticated principal,
never from request input.

- Per-user ExHentai cookies are sealed with AES-256-GCM using a key derived from
  `JWT_SECRET` (`SHA-256("manga-reader/user-cookie/v1\0" + JWT_SECRET)`); only a
  summary is returned by the API. Logs never contain values.
- Gallery metadata and cached upstream images are shared across accounts;
  bookshelf, progress, prefill, tag preferences, passkeys and sync rows are not.
- The upstream has no user context. A cache key must never embed user identity or
  private URLs: keys are derived from the upstream URL alone
  (`imagecache::cache_key`), so the same object serves every account. `AGENTS.md`
  records that consequence explicitly.

## Upstream and cache semantics

`gallery_cache` has **no TTL and is read-through**. Once written it is trusted;
nothing refreshes on a timer. Online endpoints (`/api/gallery/*`) always go
upstream and never write the cache. Cached endpoints (`/api/gallery-cache/*`)
return a hit immediately and stream-fill on a miss.

- Concurrent identical upstream page/document requests are coalesced in
  `src/exhentai.rs` (128 entries) with per-mode TTLs: 60 s for metadata,
  details, listings/search and image URLs; 5 min for gallery page documents;
  10 s for torrents. This is deduplication, not a durable cache. Refresh paths
  invalidate the affected fetch-cache mode for the calling session first.
- Cache refresh happens only on an explicit signal: a permanent image/URL
  failure, an expired sprite (404) during a thumbnail request, a changed `.gpc`
  page count, or a sparse page-metadata repair. 5xx is transient and must not
  trigger a refresh.
- Expired-sprite recovery is bounded to one request: refresh the gallery cache,
  re-resolve, fall back to a direct scrape when the refreshed page still cannot
  resolve the page, merge by index, retry once. Concurrent requests share the
  work by `galleryID:token:index`.
- Frontend TanStack Query stale times live in `frontend/src/lib/cacheConfig.ts`
  and match the same tiers: 60 s for online metadata/details/search/listings,
  5 min for page lists/reader downloads, 30 s for local user data. The durable
  `gallery_cache` stays no-TTL by contract.
- Page URLs and thumbnail geometry merge by index (non-empty wins, empty keeps,
  never shrink); a page-count change replaces the whole record.
- Image bytes are private library content. Image/thumbnail/stream responses emit
  `private` cache headers and never a shared-cache header. Content-addressed
  MinIO responses are `private, max-age=86400, immutable`; live proxies are
  `private, max-age=3600`; streams are `no-store`.
- The decoded-sprite LRU is bounded by TTL (60 s) and entry count (4); the
  document dedupe window is bounded by TTL and entry count (128). In-flight
  decodes and upstream image buffers are limited only by request concurrency and
  response body safety caps. Size the container against peak concurrency.
- WebP encode/decode runs on the codec resolved once at startup
  (`src/webpcodec.rs`): the `webp` crate binding statically links libwebp in
  default builds, while a `pureonly` build uses only the pure-Rust `image-webp`
  codec (`auto`/`rust`). Cropped page thumbnails are encoded losslessly
  (VP8L). A failed startup round trip is fatal; after startup the codec never
  switches backends. See [reports/webp-simd.md](reports/webp-simd.md).

## Sync

Desktop peers connect outbound (NAT-friendly). A user-level sync key identifies
one account; private rows land under that key's account and pulls return only
that account's rows. Gallery cache is shared metadata: reads are shared across
accounts, while only an administrator sync key may write gallery cache rows or
prune the shared outbox tombstones (ordinary user keys can never mutate or
erase shared cache state).

## Performance guardrails

Benchmark-sensitive paths are the fetch/dedupe cache, decoded sprite cache, crop
pipeline and WebP codec. Changes to those paths should keep their unit tests
(limits, TTL/entry eviction, crop bounds and threshold semantics) green and
avoid adding global memory accounting. CI validates both the native and pure
WebP builds and boots both runtime images.
