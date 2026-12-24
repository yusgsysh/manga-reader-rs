-- name: auth.count_users
SELECT COUNT(*) AS c FROM users

-- name: auth.insert_user
INSERT INTO users (id, username, password_hash, role, status, created_at, updated_at) VALUES (?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: auth.delete_expired_refresh
DELETE FROM refresh_token WHERE user_id = ? AND expires_at < CAST(? AS TIMESTAMPTZ)

-- name: auth.insert_refresh
INSERT INTO refresh_token (id, user_id, token_hash, token_version, expires_at, created_at) VALUES (?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ))

-- name: auth.find_refresh
SELECT id, user_id, token_version, COALESCE(CAST(expires_at AS TEXT), '') AS expires_at FROM refresh_token WHERE token_hash = ? LIMIT 1

-- name: auth.delete_refresh
DELETE FROM refresh_token WHERE id = ? AND token_hash = ?

-- name: auth.update_totp_last_step
UPDATE users SET totp_last_step = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ? AND totp_last_step < ?

-- name: auth.update_recovery_used
UPDATE users SET recovery_code_hashes = CAST(? AS JSONB), recovery_codes_version = recovery_codes_version + 1, updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ? AND recovery_codes_version = ?

-- name: auth.get_setting
SELECT "value" FROM app_setting WHERE "key" = ? LIMIT 1

-- name: auth.insert_setting
INSERT INTO app_setting ("key", "value", updated_at) VALUES (?, ?, CAST(? AS TIMESTAMPTZ))

-- name: auth.update_setting
UPDATE app_setting SET "value" = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE "key" = ?

-- name: auth.user_columns
id, username, password_hash, role, status, token_version, totp_secret_ciphertext, CASE WHEN totp_enabled THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS totp_enabled, COALESCE(CAST(totp_confirmed_at AS TEXT), '') AS totp_confirmed_at, COALESCE(CAST(recovery_code_hashes AS TEXT), '') AS recovery_code_hashes, recovery_codes_version, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at

-- name: auth.user_by_id
SELECT {columns} FROM users WHERE id = ? LIMIT 1

-- name: auth.user_by_username_status
SELECT {columns} FROM users WHERE username = ? AND status = ? LIMIT 1

-- name: auth.passkey_columns
id, user_id, name, COALESCE(CAST(transports AS TEXT), '') AS transports, CASE WHEN clone_warning THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS clone_warning, CASE WHEN backup_eligible THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS backup_eligible, CASE WHEN backup_state THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS backup_state, CASE WHEN user_verified THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS user_verified, sign_count, credential_json, CAST(created_at AS TEXT) AS created_at, COALESCE(CAST(last_used_at AS TEXT), '') AS last_used_at

-- name: auth.passkeys_by_user
SELECT {columns} FROM passkey WHERE user_id = ? ORDER BY created_at ASC

-- name: auth.bump_token_version
UPDATE users SET token_version = token_version + 1, updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?

-- name: auth.delete_refresh_user
DELETE FROM refresh_token WHERE user_id = ?

-- name: auth.rename_passkey
UPDATE passkey SET name = ? WHERE id = ? AND user_id = ?

-- name: auth.passkey_by_id_user
SELECT {columns} FROM passkey WHERE id = ? AND user_id = ? LIMIT 1

-- name: auth.delete_passkey
DELETE FROM passkey WHERE id = ? AND user_id = ?

-- name: auth.insert_passkey
INSERT INTO passkey (id, user_id, credential_id, public_key, attestation_type, attestation_format, transports, aaguid, sign_count, clone_warning, backup_eligible, backup_state, user_present, user_verified, name, credential_json, created_at, last_used_at) VALUES (?, ?, ?, ?, ?, ?, CAST(? AS JSONB), ?, ?, ?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMPTZ), NULL)

-- name: auth.passkey_by_credential
SELECT {columns} FROM passkey WHERE credential_id = ? LIMIT 1

-- name: auth.update_passkey_login
UPDATE passkey SET credential_json = ?, sign_count = ?, clone_warning = ?, backup_state = ?, user_present = ?, user_verified = ?, last_used_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?

-- name: auth.reset_totp_setup
UPDATE users SET totp_secret_ciphertext = ?, totp_enabled = ?, totp_last_step = 0, totp_confirmed_at = NULL, recovery_code_hashes = CAST(? AS JSONB), recovery_codes_version = recovery_codes_version + 1, updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?

-- name: auth.confirm_totp
UPDATE users SET totp_enabled = ?, totp_confirmed_at = CAST(? AS TIMESTAMPTZ), recovery_code_hashes = CAST(? AS JSONB), recovery_codes_version = recovery_codes_version + 1, updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?

-- name: auth.refresh_recovery_codes
UPDATE users SET recovery_code_hashes = CAST(? AS JSONB), recovery_codes_version = recovery_codes_version + 1, updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?

-- name: auth.count_other_admins
SELECT COUNT(*) AS c FROM users WHERE role = ? AND status = ? AND id <> ?

-- name: auth.user_list
SELECT {columns} FROM users ORDER BY id ASC

-- name: auth.update_user
UPDATE users SET {sets} WHERE id = ?

-- name: auth.disable_user_status
UPDATE users SET status = ?, token_version = token_version + 1, updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?

-- name: auth.enable_user_status
UPDATE users SET status = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE id = ?

-- name: auth.delete_user_table
DELETE FROM {table} WHERE user_id = ?

-- name: auth.delete_user_setting
DELETE FROM user_setting WHERE user_id = ?

-- name: auth.delete_user
DELETE FROM users WHERE id = ?

-- name: auth.user_set_username
username = ?

-- name: auth.user_set_password_hash
password_hash = ?

-- name: auth.user_set_role
role = ?

-- name: auth.user_set_status
status = ?

-- name: auth.user_set_token_version
token_version = token_version + 1

-- name: auth.user_set_updated_at
updated_at = CAST(? AS TIMESTAMPTZ)
