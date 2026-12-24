-- name: prefill.select_columns
job_id, user_id, CAST(COALESCE(gallery_id, 0) AS BIGINT) AS gallery_id, token, title, CAST(urls AS TEXT) AS urls, status, total, failed_count, CAST(errors AS TEXT) AS errors, COALESCE(archive_key, '') AS archive_key, CAST(COALESCE(archive_size, 0) AS BIGINT) AS archive_size, COALESCE(archive_etag, '') AS archive_etag, CAST(created_at AS TEXT) AS created_at, CAST(updated_at AS TEXT) AS updated_at, COALESCE(CAST(finished_at AS TEXT), '') AS finished_at

-- name: prefill.requeue_running
UPDATE prefill_job SET status = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE status = ?

-- name: prefill.next_queued
SELECT {columns} FROM prefill_job WHERE status = ? ORDER BY created_at ASC LIMIT 1

-- name: prefill.claim_queued
UPDATE prefill_job SET status = ?, updated_at = CAST(? AS TIMESTAMPTZ) WHERE job_id = ? AND user_id = ? AND status = ?

-- name: prefill.update_job
UPDATE prefill_job SET {sets} WHERE {where}

-- name: prefill.get_job
SELECT {columns} FROM prefill_job WHERE job_id = ? AND user_id = ? LIMIT 1

-- name: prefill.find_active
SELECT {columns} FROM prefill_job WHERE user_id = ? AND gallery_id = ? AND token = ? AND status IN (?, ?) ORDER BY created_at DESC LIMIT 1

-- name: prefill.insert_job
INSERT INTO prefill_job (job_id, user_id, gallery_id, token, title, urls, status, total, failed_count, errors, archive_key, archive_size, archive_etag, created_at, updated_at, finished_at) VALUES (?, ?, CAST(? AS BIGINT), ?, ?, CAST(? AS JSONB), ?, ?, ?, NULL, NULL, NULL, NULL, CAST(? AS TIMESTAMPTZ), CAST(? AS TIMESTAMPTZ), NULL)

-- name: prefill.list_jobs
SELECT {columns} FROM prefill_job WHERE user_id = ? ORDER BY created_at DESC LIMIT {limit}

-- name: prefill.finish_terminal
UPDATE prefill_job SET status = ?, finished_at = CAST(? AS TIMESTAMPTZ), updated_at = CAST(? AS TIMESTAMPTZ) WHERE job_id = ? AND user_id = ? AND status = ?

-- name: prefill.delete_job
DELETE FROM prefill_job WHERE job_id = ? AND user_id = ? AND status IN (?, ?, ?)

-- name: prefill.select_cleanup_cutoff
SELECT {columns} FROM prefill_job WHERE user_id = ? AND status IN (?, ?, ?) AND finished_at < CAST(? AS TIMESTAMPTZ)

-- name: prefill.select_cleanup_all
SELECT {columns} FROM prefill_job WHERE user_id = ? AND status IN (?, ?, ?)

-- name: prefill.delete_cleanup_cutoff
DELETE FROM prefill_job WHERE user_id = ? AND status IN (?, ?, ?) AND finished_at < CAST(? AS TIMESTAMPTZ)

-- name: prefill.delete_cleanup_all
DELETE FROM prefill_job WHERE user_id = ? AND status IN (?, ?, ?)

-- name: prefill.set_status
status = ?

-- name: prefill.set_failed_count
failed_count = ?

-- name: prefill.set_errors
errors = CAST(? AS JSONB)

-- name: prefill.set_finished_at
finished_at = CAST(? AS TIMESTAMPTZ)

-- name: prefill.set_updated_at
updated_at = CAST(? AS TIMESTAMPTZ)

-- name: prefill.set_archive_key
archive_key = ?

-- name: prefill.set_archive_size
archive_size = ?

-- name: prefill.set_archive_etag
archive_etag = ?

-- name: prefill.where_finish
job_id = ? AND status IN ('{queued}', '{running}')

-- name: prefill.where_and_user
 AND user_id = ?
