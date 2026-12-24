-- name: tag_settings.load_rules
SELECT tag, action, weight FROM tag_preference WHERE user_id = ? ORDER BY tag ASC

-- name: tag_settings.delete_all
DELETE FROM tag_preference WHERE user_id = ?

-- name: tag_settings.insert_rule
INSERT INTO tag_preference (user_id, tag, action, weight, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: tag_settings.load_baseline
SELECT tag, action, weight FROM tag_sync_baseline WHERE user_id = ? ORDER BY tag ASC

-- name: tag_settings.delete_rule
DELETE FROM tag_preference WHERE user_id = ? AND tag = ?

-- name: tag_settings.delete_baseline
DELETE FROM tag_sync_baseline WHERE user_id = ?

-- name: tag_settings.insert_baseline
INSERT INTO tag_sync_baseline (user_id, tag, action, weight, created_at, updated_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))
