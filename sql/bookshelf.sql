-- name: bookshelf.count
SELECT COUNT(*) AS n FROM bookshelf WHERE user_id = ?

-- name: bookshelf.list
SELECT gallery_id, token, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM bookshelf WHERE user_id = ? ORDER BY updated_at DESC, gallery_id DESC, token DESC LIMIT ? OFFSET ?

-- name: bookshelf.progress_by_gallery_ids
SELECT gallery_id, token, current_page, progress, CASE WHEN completed THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS completed, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at FROM reading_progress WHERE user_id = ? AND gallery_id IN ({placeholders})

-- name: bookshelf.exists
SELECT id FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ? LIMIT 1

-- name: bookshelf.insert
INSERT INTO bookshelf (id, user_id, gallery_id, token, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: bookshelf.delete
DELETE FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ?

-- name: bookshelf.status
SELECT CAST(created_at AS TEXT) AS created_at FROM bookshelf WHERE user_id = ? AND gallery_id = ? AND token = ? LIMIT 1
