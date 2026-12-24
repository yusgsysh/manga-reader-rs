-- name: gallery_cache.columns
gallery_id, token, CAST(created_at AS TEXT) AS created_at, title, title_jpn, category, thumbnail, page_count, rating, rating_count, uploader, posted, CAST(posted_at AS TEXT) AS posted_at, language, CASE WHEN translated THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS translated, file_size, favorited, CASE WHEN expunged THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS expunged, COALESCE(CAST(tags AS TEXT), '') AS tags, COALESCE(CAST(pages AS TEXT), '') AS pages, COALESCE(CAST(thumbnails AS TEXT), '') AS thumbnails, CAST(meta_fetched_at AS TEXT) AS meta_fetched_at, CAST(details_fetched_at AS TEXT) AS details_fetched_at, CAST(pages_fetched_at AS TEXT) AS pages_fetched_at, CAST(thumbnail_fetched_at AS TEXT) AS thumbnail_fetched_at, CAST(updated_at AS TEXT) AS updated_at

-- name: gallery_cache.get
SELECT {columns} FROM gallery_cache WHERE gallery_id = ? AND token = ?

-- name: gallery_cache.get_by_gallery_id
SELECT {columns} FROM gallery_cache WHERE gallery_id = ? LIMIT 1

-- name: gallery_cache.get_many
SELECT {columns} FROM gallery_cache WHERE gallery_id IN ({placeholders})

-- name: gallery_cache.insert_full
INSERT INTO gallery_cache (gallery_id, token, created_at, title, title_jpn, category, thumbnail, page_count, rating, rating_count, uploader, posted, posted_at, language, translated, file_size, favorited, expunged, tags, pages, thumbnails, meta_fetched_at, details_fetched_at, pages_fetched_at, thumbnail_fetched_at, updated_at) VALUES (?, ?, CAST(? AS TIMESTAMPTZ), ?, ?, ?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), ?, ?, ?, ?, ?, CAST(? AS JSONB), CAST(? AS JSONB), CAST(? AS JSONB), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: gallery_cache.update_full
UPDATE gallery_cache SET title = ?, title_jpn = ?, category = ?, thumbnail = ?, page_count = ?, rating = ?, rating_count = ?, uploader = ?, posted = ?, posted_at = CAST(? AS TIMESTAMPTZ), language = ?, translated = ?, file_size = ?, favorited = ?, expunged = ?, tags = CAST(? AS JSONB), pages = CAST(? AS JSONB), thumbnails = CAST(? AS JSONB), meta_fetched_at = CAST(? AS TIMESTAMPTZ), details_fetched_at = CAST(? AS TIMESTAMPTZ), pages_fetched_at = CAST(? AS TIMESTAMPTZ), thumbnail_fetched_at = CAST(? AS TIMESTAMPTZ), updated_at = CAST(? AS TIMESTAMPTZ) WHERE gallery_id = ? AND token = ?

-- name: gallery_cache.delete
DELETE FROM gallery_cache WHERE gallery_id = ? AND token = ?
