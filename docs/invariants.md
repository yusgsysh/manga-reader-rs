# Invariants, regressions and performance notes

_2026-12-25. This note records the implicit invariants we extracted, the
counterexamples found while checking them, the regression properties added to
`cargo test --all-targets`, and the honest limits of the "100× faster / delete
half" goals. Numbers in this file are symbolic or reproducible from the test
suite; no workstation timings are claimed._

## 1. Counterexamples found and fixed

| Implicit invariant | Counterexample | Fix | Guard |
| --- | --- | --- | --- |
| An oversized sprite must be rejected before its RGBA buffer is allocated. | `validate_sprite_dimensions` ran *after* `WebpCodec::decode`; a 16k×16k header could allocate ~1 GiB first. | `probe_sprite` checks the header and `MAX_SPRITE_PIXELS` before decoding; decode/crop/encode run in `spawn_blocking`. | `probe_accepts_valid_headers_only_within_pixel_cap`, `optimized_crop_matches_scan_reference` |
| Internal-address blocking applies to every loopback spelling. | `is_blocked_internal_host("localhost.")` returned false (DNS root dot), bypassing the allowlist check before a raw request. | Trim trailing DNS root dots before matching/parsing. | `internal_hosts_and_url_allowlists_hold` |
| Per-IP sync-key failure throttling cannot be keyed by a spoofable header from an untrusted peer. | `rate_limit_key` trusted raw `X-Forwarded-For` / `X-Real-IP` from any peer, so rotating the header bypassed the 20-token failure bucket. | Use `Config::client_ip(peer, xff)`, which only honours `X-Forwarded-For` from `MANGA_READER_TRUSTED_PROXIES`, with the `ConnectInfo` peer address. | `sync_rate_limit_ignores_untrusted_forwarded_headers`, `cookie_and_config_parsing_is_idempotent` |
| Cookie value normalization is idempotent and shared by config and session jars. | `normalize_cookie_value("\"'X0\t';")` changed between the first and second pass because quote stripping ran before trailing `;`/`,` stripping; the session jar had a separate weaker copy. | Normalize in a fixed-point loop (trim, strip trailing delimiters, trim, unquote) and reuse it from `usercookie`. | `cookie_and_config_parsing_is_idempotent` |
| Expired cookies disappear from the session header as soon as they expire. | `UserSession` cached a snapshot header/`has_igneous` only refreshed on jar mutations, so expired `Set-Cookie` entries stayed visible until the next mutation. | Drop the snapshot; read the jar with `Instant::now()` on every header/igneous check. | `session_cookie_reads_filter_expired_entries` |

## 2. Invariants and executable proofs

"Formally" here means either a proof sketch from the code shape plus a
property test that enumerates or randomly searches the input space, or an
explicit counterexample above. Tests use a deterministic xorshift generator
(seeds are constants in the test files) so failures are reproducible.

| Area | Invariant | Evidence |
| --- | --- | --- |
| Auth surface | Every `/api/*` route except the exact `PUBLIC_APIS` allowlist requires a valid access JWT; public list has 9 entries. | `auth_middleware` default-deny; `public_api_allowlist_is_exact` (also `public_api_surface_is_exact`). |
| Tokens | `parse(issue(x)) == x`; forged signature, wrong secret, wrong issuer, tampered token, `exp <= iat`, empty/garbage token are rejected. Keys/validation are built once per `TokenManager`. | `token_manager_roundtrip_and_rejects_forgeries` |
| Second factor | A TOTP code verifies at most once (strictly increasing stored step CAS), including concurrent/replayed attempts. A recovery code is single-use via `recovery_codes_version` CAS even across two connections. | `totp_code_cannot_be_replayed`, `recovery_code_is_single_use_across_connections` |
| Cookie secrets | AES-256-GCM seal/open round-trips any plaintext; wrong key and tampered ciphertext fail; fresh nonce makes seals differ; derived key matches the specified SHA-256 derivation. Summaries never return ciphertext. | `seal_open_roundtrip_and_tamper_rejection`, `user_cookie_key_derivation_matches_go` |
| Session cookies | Layout cookie `sl=dm_2` is pinned (cannot be overwritten/removed); user `sk`/`uconfig` are ignored while server-issued settings cookies are retained; cookies are sent only to `*.exhentai.org` / `*.e-hentai.org`; expired entries are filtered at read time. | `usercookie::tests` + `cookies_are_scoped_to_upstream_sites_only` |
| URL/SSRF policy | HTTPS only; internal IPv4/IPv6 (private, loopback, link-local, ULA, unspecified, multicast, mapped forms, trailing-dot localhost) rejected; page/thumbnail/page-thumbnail/upstream hosts follow their exact allowlists. | `internal_hosts_and_url_allowlists_hold` |
| Image content | Active content (HTML/XHTML/SVG/JS/XML) is rejected by both header and magic sniffing; binary image magic with an octet-stream header resolves to the sniffed image type. | `safe_image_content_type_blocks_active_content` |
| Page classification | Empty/comment-only/empty-script pages are sad panda; visible text is OK; the IP-ban marker counts only in body text, not comments, scripts or styles. | `classify_page_distinguishes_text_scripts_and_ip_ban_markers` |
| Cache keys | Content-addressed keys are `prefix || hex(sha256(url))`; no user identity input; crop keys are `crop/` + SHA-256 of `url|x|y|w|h` and change with any coordinate. | `cache_keys_are_pure_functions_of_url_and_rectangle` |
| Response caching | Image/thumbnail/stream responses use `private` cache headers only; no shared public/s-maxage header exists. | `image_cache_control_headers_are_always_private` |
| Sprite geometry | Crop rectangle must be non-empty and inside the buffer; scanning finds the exact visible bounding box (alpha >= 8 inclusive), trims transparent padding, falls back to the requested rect when fully transparent, and matches a straightforward reference implementation on randomized sprites. | `optimized_crop_matches_scan_reference`, `crop_rejects_out_of_bounds_and_bad_buffers` |
| Upstream errors | Permanent failures are IP ban, sad panda, oversized image and 4xx except 408 (`(400..500) && code != 408`, so the limit still retries rate limiting); 5xx, 408 and transport/parse/api failures are transient. | `auth_helpers_are_deterministic_on_valid_inputs` |
| Gallery cache | Metadata merge is non-destructive: empty string, zero, false or `None` incoming values never blank existing fields; non-empty values win. Page/thumbnail merge only grows and non-empty entries win; a page-count replacement is allowed to shrink. Concurrent first insert retries after the unique-key conflict. | `gallery_cache_merge_never_blanks_or_shrinks_sparse_geometry`, `gallery_cache_first_write_survives_concurrency`, `gallerycache::tests` |
| Sync merge | Per-row LWW: newer `updated_at` wins, older is skipped; deletes win only when newer; future peer timestamps are clamped to now+1s; invalid progress rows and unknown entities are skipped without aborting the batch; private rows are rewritten to the key owner; shared cache rows stay under `Uuid::nil()`. | `sync_apply_is_lww_owner_scoped_and_skips_invalid_rows`, `clamp_future_timestamps_only` |
| Sync tombstones/outbox | The outbox's newest op per key decides tombstone state (latest upsert cancels an older delete); a pending delete outranks older incoming upserts; only `prune_shared` removes shared cache outbox rows; exports include the owner's private rows plus shared cache only. | `sync_tombstones_latest_op_wins_and_shared_outbox_is_protected`, `sync_export_scopes_private_rows_and_includes_shared_cache` |
| Tag three-way merge | Every key receives at most one of add/update/delete/pull/conflict; canonical keys are trimmed lowercase; weights clamp to [-999,999]; actions are `like`/`dislike`; unresolved conflicts never advance the baseline; explicit resolution removes conflicts; remote rules round-trip. | `tag_settings::tests` |
| SQL translation | The `?` → `$n` rewrite preserves placeholder order; SQLite drops only the three known casts. All named statements load on both schemas and migrations are idempotent. | `sql_placeholder_translation_preserves_order`, `catalog_and_schema_load`, `sqlite_migration_and_casts_smoke` |
| Prefill | Archive-only mode reports one done per page (success or missing); a cache-mode missing page increments failed without double-counting done; crashed `running` jobs are requeued even without storage and then fail with `no storage configured`; ZIP entry names are single path segments safe for headers. | `prefill::tests`, `prefill_names_and_headers_are_single_segment_and_safe` |
| Torrents | Sanitized torrent filenames always end in `.torrent`, stay non-empty, contain no path separators/control characters/quotes, and re-sanitizing is stable. | `torrent_filenames_cannot_escape_or_empty` |
| Archive | Entries are written in page order regardless of concurrency; failed pages are omitted and listed in the trailing manifest; empty page lists yield a valid empty ZIP. | `archive::tests` |
| WebP | One codec backend resolved at startup; native/pureonly selection, lossless VP8L encoding and round-trip semantics; failed self-test is fatal. | `webpcodec::tests`, CI native + pureonly jobs |

## 3. Performance work (what "100×" becomes in practice)

A global 100× claim is not defensible: latency is dominated by upstream
network, WebP decode, and object storage. The changes below remove real
per-operation overhead and are safe to reason about without stale local
benchmarks:

1. **Tag writes are batched.** `put_tag_settings` and tag-sync baseline/pull
   writes previously issued one `INSERT` per rule. ExHentai's My Tags page
   caps tag settings at 100 entries, so a maximal payload previously took 100
   statements; it now fits in one multi-row `INSERT` (6 bound parameters per
   row, safely below SQLite's historical 999-variable cap) — a 100× reduction
   in database round trips for that path. The local API enforces the same
   100-entry cap, while `insert_tag_rows` still chunks defensively in batches
   of 100 and is covered by `batch_insert_handles_multiple_chunks`.
2. **SDK clients are reused per session/cookie fingerprint.** The parser SDK's
   blocking `reqwest` client (connection pool, TLS sessions) used to be built
   from scratch on every upstream call. `UserSession::sdk_client_for` caches it
   keyed by route and a SHA-256 fingerprint of the cookie jar, rebuilding only
   when credentials change (including igneous healing), so keep-alive reuse is
   preserved without ever reusing stale cookies.
3. **CPU-bound image work leaves the async runtime.** Sprite decode and
   crop+encode run in `spawn_blocking`, keeping Tokio workers responsive under
   concurrent thumbnail requests; the crop scan was simplified and verified
   against the old scan semantics by a randomized reference test.
4. **Cheap hot-path allocations removed.** JWT validation keys/claims are
   precomputed in `TokenManager`; page classification avoids per-tag
   allocations; tombstone lookup reads one latest-op row per key for only the
   owner and shared-cache users instead of scanning the entire global outbox.
5. **Sprite OOM guard runs before allocation**, so malicious/oversized headers
   fail fast instead of allocating and then failing.

## 4. Slimming outcome

The server has ~24.5k lines of Rust plus ~20k lines of frontend TypeScript.
Deleting half while preserving every feature, schema and test is not possible:
that would require removing tests or product capabilities. We instead removed
dead public helpers, unused wire structs, unreferenced SQL statements and Go
compatibility aliases (about 380 lines of Rust/SQL), with `cargo check`,
`clippy`, and the full test suite guarding the result. Unused Prometheus
helper functions were intentionally kept because the metrics families remain
part of the public `/metrics` surface; wiring upstream counters is a separate
observability task, not a deletion.

## 5. Validation

All Rust checks run in GitHub Actions (CI): formatting,
`cargo check --all-targets`, `cargo clippy --all-targets -- -D warnings`, unit +
integration/property + doc tests, the `pureonly` build/tests, and the release
build. Frontend `lint`, unit tests and build run locally with Bun and in CI.
