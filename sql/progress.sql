-- name: progress.select
SELECT gallery_id, token, current_page, progress, CASE WHEN completed THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS completed, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE {where}

-- name: progress.update
UPDATE reading_progress SET current_page = ?, progress = ?, completed = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ? AND gallery_id = ? AND token = ?

-- name: progress.insert
INSERT INTO reading_progress (id, user_id, gallery_id, token, current_page, progress, completed, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: progress.bump_bookshelf
UPDATE bookshelf SET updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ? AND gallery_id = ? AND token = ?

-- name: progress.count
SELECT COUNT(*) AS n FROM reading_progress WHERE user_id = ?

-- name: progress.keys_all
SELECT gallery_id, token FROM reading_progress WHERE user_id = ?

-- name: progress.keys_cutoff
SELECT gallery_id, token FROM reading_progress WHERE user_id = ? AND updated_at < CAST(? AS TIMESTAMPTZ)

-- name: progress.delete_all
DELETE FROM reading_progress WHERE user_id = ?

-- name: progress.delete_cutoff
DELETE FROM reading_progress WHERE user_id = ? AND updated_at < CAST(? AS TIMESTAMPTZ)

-- name: progress.where_by_key
user_id = ? AND gallery_id = ? AND token = ? LIMIT 1

-- name: progress.where_recent
user_id = ? ORDER BY updated_at DESC LIMIT ? OFFSET ?
