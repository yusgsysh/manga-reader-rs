-- name: reset_admin.find_user
SELECT id FROM users WHERE username = ? LIMIT 1

-- name: reset_admin.reset_password
UPDATE users SET password_hash = ?, status = ?, token_version = token_version + 1, totp_secret_ciphertext = '', totp_enabled = ?, totp_confirmed_at = NULL, recovery_code_hashes = CAST(? AS JSONB), updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?
