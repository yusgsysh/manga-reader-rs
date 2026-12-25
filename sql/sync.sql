-- name: sync.record_change
INSERT INTO sync_change (user_id, entity, gallery_id, token, op, changed_at) VALUES (?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ))

-- name: sync.record_deletes
INSERT INTO sync_change (user_id, entity, gallery_id, token, op, changed_at) VALUES {values}

-- name: sync.clear_changes
DELETE FROM sync_change

-- name: sync.select_username
SELECT username FROM users WHERE id = ?

-- name: sync.get_state
SELECT "value" FROM sync_state WHERE "key" = ?

-- name: sync.insert_state
INSERT INTO sync_state ("key", "value", updated_at) VALUES (?, ?, CAST(? AS TIMESTAMPTZ))

-- name: sync.update_state
UPDATE sync_state SET "value" = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE "key" = ?

-- name: sync.pending_tombstones
SELECT user_id, entity, gallery_id, token, op, CAST(changed_at AS TEXT) AS changed_at
FROM (
  SELECT user_id, entity, gallery_id, token, op, changed_at,
         ROW_NUMBER() OVER (PARTITION BY user_id, entity, gallery_id, token ORDER BY id DESC) AS rn
  FROM sync_change
  WHERE user_id IN (?, ?)
) latest
WHERE rn = 1 AND op = 'delete'

-- name: sync.reading_progress_updated_at
SELECT CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE user_id = ? AND gallery_id = ? AND token = ? LIMIT 1

-- name: sync.delete_reading_progress
DELETE FROM reading_progress WHERE user_id = ? AND gallery_id = ? AND token = ?

-- name: sync.insert_reading_progress
INSERT INTO reading_progress (id, user_id, gallery_id, token, current_page, progress, completed, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: sync.update_reading_progress
UPDATE reading_progress SET current_page = ?, progress = ?, completed = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ? AND gallery_id = ? AND token = ?

-- name: sync.bookshelf_updated_at
SELECT CAST(updated_at AS TEXT) AS updated_at FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ? LIMIT 1

-- name: sync.delete_bookshelf
DELETE FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ?

-- name: sync.insert_bookshelf
INSERT INTO bookshelf (id, user_id, gallery_id, token, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: sync.update_bookshelf
UPDATE bookshelf SET updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ? AND gallery_id = ? AND token = ?

-- name: sync.gallery_cache_updated_at
SELECT CAST(updated_at AS TEXT) AS updated_at FROM gallery_cache WHERE gallery_id = ? AND token = ? LIMIT 1

-- name: sync.delete_gallery_cache
DELETE FROM gallery_cache WHERE gallery_id = ? AND token = ?

-- name: sync.insert_gallery_cache
INSERT INTO gallery_cache (gallery_id, token, created_at, title, title_jpn, category, thumbnail, page_count, rating, rating_count, uploader, posted, posted_at, language, translated, file_size, favorited, expunged, tags, pages, thumbnails, meta_fetched_at, details_fetched_at, pages_fetched_at, thumbnail_fetched_at, updated_at) VALUES (?, ?, CAST(? AS TIMESTAMPTZ), ?, ?, ?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), ?, ?, ?, ?, ?, CAST(? AS JSONB), CAST(? AS JSONB), CAST(? AS JSONB), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: sync.update_gallery_cache
UPDATE gallery_cache SET {sets} WHERE gallery_id = ? AND token = ?

-- name: sync.export_reading_progress
SELECT user_id, gallery_id, token, current_page, progress, CASE WHEN completed THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS completed, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE user_id = ? ORDER BY gallery_id, token

-- name: sync.export_bookshelf
SELECT user_id, gallery_id, token, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM bookshelf WHERE user_id = ? ORDER BY gallery_id, token

-- name: sync.export_gallery_cache
SELECT {columns} FROM gallery_cache ORDER BY gallery_id, token

-- name: sync.max_change_id
SELECT COALESCE(MAX(id), 0) AS max_id FROM sync_change

-- name: sync.fetch_reading_progress_many
SELECT user_id, gallery_id, token, current_page, progress, CASE WHEN completed THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS completed, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE user_id IN ({user_ph}) AND gallery_id IN ({id_ph})

-- name: sync.fetch_bookshelf_many
SELECT user_id, gallery_id, token, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM bookshelf WHERE user_id IN ({user_ph}) AND gallery_id IN ({id_ph})

-- name: sync.fetch_gallery_cache_many
SELECT {columns} FROM gallery_cache WHERE gallery_id IN ({id_ph})

-- name: sync.changes_since
SELECT user_id, entity, gallery_id, token, op, CAST(changed_at AS TEXT) AS changed_at FROM sync_change WHERE id > ? AND (user_id = ? OR user_id = ?) ORDER BY id ASC

-- name: sync.prune_changes_pair
DELETE FROM sync_change WHERE id <= ? AND (user_id = ? OR user_id = ?)

-- name: sync.prune_changes_user
DELETE FROM sync_change WHERE id <= ? AND user_id = ?

-- name: sync.sync_key_by_prefix
SELECT id, user_id, key_hash, CAST(expires_at AS TEXT) AS expires_at FROM user_sync_key WHERE key_prefix = ? AND status = ?

-- name: sync.user_role_status
SELECT role, username, status FROM users WHERE id = ?

-- name: sync.touch_sync_key
UPDATE user_sync_key SET last_used_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?

-- name: sync.count_changes_all
SELECT COUNT(*) AS n FROM sync_change WHERE id > ?

-- name: sync.count_changes_pair
SELECT COUNT(*) AS n FROM sync_change WHERE id > ? AND (user_id = ? OR user_id = ?)

-- name: sync.list_sync_keys
SELECT id, name, key_prefix, status, CAST(expires_at AS TEXT) AS expires_at, CAST(last_used_at AS TEXT) AS last_used_at, CAST(created_at AS TEXT) AS created_at, CAST(revoked_at AS TEXT) AS revoked_at FROM user_sync_key WHERE user_id = ? ORDER BY created_at DESC

-- name: sync.insert_sync_key
INSERT INTO user_sync_key (id, user_id, name, key_hash, key_prefix, status, expires_at, last_used_at, created_at, revoked_at) VALUES (?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: sync.get_sync_key
SELECT name, CAST(expires_at AS TEXT) AS expires_at FROM user_sync_key WHERE id = ? AND user_id = ? LIMIT 1

-- name: sync.delete_sync_key
DELETE FROM user_sync_key WHERE id = ? AND user_id = ?

-- name: sync.change_values
(?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ))

-- name: sync.cache_set_updated_at
updated_at = CAST(? AS TIMESTAMPTZ)

-- name: sync.cache_set_title
title = ?

-- name: sync.cache_set_title_jpn
title_jpn = ?

-- name: sync.cache_set_category
category = ?

-- name: sync.cache_set_thumbnail
thumbnail = ?

-- name: sync.cache_set_page_count
page_count = ?

-- name: sync.cache_set_rating
rating = ?

-- name: sync.cache_set_rating_count
rating_count = ?

-- name: sync.cache_set_uploader
uploader = ?

-- name: sync.cache_set_posted
posted = ?

-- name: sync.cache_set_posted_at
posted_at = CAST(? AS TIMESTAMPTZ)

-- name: sync.cache_set_language
language = ?

-- name: sync.cache_set_translated
translated = ?

-- name: sync.cache_set_file_size
file_size = ?

-- name: sync.cache_set_favorited
favorited = ?

-- name: sync.cache_set_expunged
expunged = ?

-- name: sync.cache_set_tags
tags = CAST(? AS JSONB)

-- name: sync.cache_set_pages
pages = CAST(? AS JSONB)

-- name: sync.cache_set_thumbnails
thumbnails = CAST(? AS JSONB)

-- name: sync.cache_set_meta_fetched_at
meta_fetched_at = CAST(? AS TIMESTAMPTZ)

-- name: sync.cache_set_details_fetched_at
details_fetched_at = CAST(? AS TIMESTAMPTZ)

-- name: sync.cache_set_pages_fetched_at
pages_fetched_at = CAST(? AS TIMESTAMPTZ)

-- name: sync.cache_set_thumbnail_fetched_at
thumbnail_fetched_at = CAST(? AS TIMESTAMPTZ)
