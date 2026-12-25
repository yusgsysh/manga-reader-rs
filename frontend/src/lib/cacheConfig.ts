// Centralized TanStack Query staleTime values (milliseconds). Keep in sync with
// the backend TTLs documented in API.md ("统一缓存 TTL").
export const GLOBAL_STALE_TIME = 30_000;
export const SETTINGS_STALE_TIME = 0;

// Online metadata/details/search/listing: matches the 60 s backend fetch cache.
export const GALLERY_LIST_STALE_TIME = 60_000;
export const SEARCH_STALE_TIME = 60_000;
export const GALLERY_STALE_TIME = 60_000;
export const GALLERY_DETAIL_STALE_TIME = 60_000;

// Gallery page lists: matches the 5 min backend PAGES fetch cache.
export const DOWNLOAD_PAGES_STALE_TIME = 5 * 60_000;
export const PAGES_STALE_TIME = 5 * 60_000;

// Local/SQLite-backed user data: live-ish, refreshed via responses and sync events.
export const BOOKSHELF_STALE_TIME = 30_000;
export const RECENTLY_READ_STALE_TIME = 30_000;
export const PROGRESS_STALE_TIME = 30_000;
export const PREFILL_STALE_TIME = 30_000;
export const TAG_PREFERENCES_STALE_TIME = 30_000;
