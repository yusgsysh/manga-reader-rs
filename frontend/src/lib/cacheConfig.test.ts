import { describe, expect, it } from "vitest";
import {
  BOOKSHELF_STALE_TIME,
  DOWNLOAD_PAGES_STALE_TIME,
  GALLERY_DETAIL_STALE_TIME,
  GALLERY_LIST_STALE_TIME,
  GALLERY_STALE_TIME,
  PAGES_STALE_TIME,
  PREFILL_STALE_TIME,
  PROGRESS_STALE_TIME,
  RECENTLY_READ_STALE_TIME,
  SEARCH_STALE_TIME,
  SETTINGS_STALE_TIME,
  TAG_PREFERENCES_STALE_TIME,
} from "./cacheConfig";

describe("cacheConfig", () => {
  it("matches the backend TTL tiers", () => {
    expect(GALLERY_LIST_STALE_TIME).toBe(60_000);
    expect(GALLERY_STALE_TIME).toBe(60_000);
    expect(GALLERY_DETAIL_STALE_TIME).toBe(60_000);
    expect(SEARCH_STALE_TIME).toBe(60_000);

    expect(DOWNLOAD_PAGES_STALE_TIME).toBe(5 * 60_000);
    expect(PAGES_STALE_TIME).toBe(5 * 60_000);

    expect(BOOKSHELF_STALE_TIME).toBe(30_000);
    expect(RECENTLY_READ_STALE_TIME).toBe(30_000);
    expect(PROGRESS_STALE_TIME).toBe(30_000);
    expect(PREFILL_STALE_TIME).toBe(30_000);
    expect(TAG_PREFERENCES_STALE_TIME).toBe(30_000);
    expect(SETTINGS_STALE_TIME).toBe(0);
  });
});
