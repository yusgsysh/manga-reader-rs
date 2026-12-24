-- name: user_setting.insert_cookie
INSERT INTO user_setting (user_id, cookie_ciphertext, cookie_status, cookie_verified_at, site, preferences, created_at, updated_at) VALUES (?, ?, ?, NULL, ?, NULL, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: user_setting.update_cookie
UPDATE user_setting SET cookie_ciphertext = ?, cookie_status = ?, cookie_verified_at = NULL, site = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?

-- name: user_setting.list_ciphers
SELECT user_id, cookie_ciphertext FROM user_setting WHERE cookie_ciphertext <> ''

-- name: user_setting.update_ciphertext
UPDATE user_setting SET cookie_ciphertext = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?

-- name: user_setting.clear_cookie
UPDATE user_setting SET cookie_ciphertext = ?, cookie_status = ?, cookie_verified_at = NULL, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?

-- name: user_setting.set_status
UPDATE user_setting SET cookie_status = ?, cookie_verified_at = CAST(? AS TIMESTAMPTZ), updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?

-- name: user_setting.insert_preferences
INSERT INTO user_setting (user_id, cookie_ciphertext, cookie_status, cookie_verified_at, site, preferences, created_at, updated_at) VALUES (?, '', ?, NULL, ?, CAST(? AS JSONB), CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: user_setting.update_preferences
UPDATE user_setting SET preferences = CAST(? AS JSONB), updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?

-- name: user_setting.insert_site
INSERT INTO user_setting (user_id, cookie_ciphertext, cookie_status, cookie_verified_at, site, preferences, created_at, updated_at) VALUES (?, '', ?, NULL, ?, NULL, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: user_setting.update_site
UPDATE user_setting SET site = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE user_id = ?

-- name: user_setting.get
SELECT cookie_ciphertext, cookie_status, CAST(cookie_verified_at AS TEXT) AS cookie_verified_at, site, CAST(preferences AS TEXT) AS preferences, CAST(updated_at AS TEXT) AS updated_at FROM user_setting WHERE user_id = ?
