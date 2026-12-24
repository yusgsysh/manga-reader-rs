-- name: db.pragma_journal_mode
PRAGMA journal_mode = WAL

-- name: db.pragma_foreign_keys
PRAGMA foreign_keys = ON

-- name: db.pragma_busy_timeout
PRAGMA busy_timeout = 5000

-- name: db.pragma_synchronous
PRAGMA synchronous = NORMAL

-- name: db.ping
SELECT 1

-- name: db.drop_retired_table
DROP TABLE IF EXISTS {table}

-- name: db.cleanup_gallery_cache
DELETE FROM gallery_cache WHERE NOT EXISTS (SELECT 1 FROM bookshelf b WHERE b.gallery_id = gallery_cache.gallery_id AND b.token = gallery_cache.token) AND NOT EXISTS (SELECT 1 FROM reading_progress r WHERE r.gallery_id = gallery_cache.gallery_id AND r.token = gallery_cache.token) RETURNING gallery_id, token
