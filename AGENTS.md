# Agent instructions

## Validate changes

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo check --no-default-features --features pureonly
cd frontend && bun run lint && bun run test && bun run build
```

All Rust compilation, formatting and tests run in CI (`.github/workflows/ci.yml`).
Do not install or invoke a local Rust toolchain. `cargo test --all-targets` and
`bun run test` are the CI gates; the pureonly feature check guards the pure-WebP
build.

## Non-negotiable context (not mechanically checkable)

- ExHentai is a hostile upstream. Classify permanent 4xx instead of retrying;
  never add a blanket retry. Application code always injects the per-user
  cookie into the SDK client; the SDK never reads environment variables, and its
  internal retry/rate limits remain disabled (`max_retries = -1`,
  `request_interval = 0`). Per-user cookies are secrets: never log or share
  them, and never move them into the environment.
- Image responses are private library content. Keep `private` cache headers
  for images/thumbnails/streams; never emit a shared-cache header.
- The image object store is keyed by URL only (`imagecache::cache_key`), so the
  bytes behind a key are shared between accounts: any authenticated user who
  knows a page/thumbnail URL can read it from the cache. That is an accepted
  trade-off, not an oversight: the objects are gallery images fetched from a
  shared upstream, and a per-user key would duplicate every byte and collapse
  the hit rate. If per-account image isolation ever becomes a requirement, the
  key must gain a user dimension together with an eviction story.
- All private-table queries derive `user_id` from the authenticated principal,
  never from request parameters.
- SQLite is single-writer; multi-instance deployments require PostgreSQL. Every
  query must work on both dialects through `src/db.rs`.
- Caches are bounded by TTL and entry-count limits only (fetch-cache entries,
  decoded-sprite entries). Keep eviction policy to TTL and entry count.
- Encode behaviour in types and tests. If a rule can be checked, add the check
  instead of prose.

## Reference docs (read on demand, not authority)

`API.md` is the HTTP contract. `docs/` holds deployment and design notes. When
code and prose disagree, code and tests win; fix the prose.
