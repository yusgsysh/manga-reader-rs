# Manga Reader

Self-hosted, multi-user ExHentai web manga reader. One image serves the Rust
API and the embedded React SPA.

- Backend: Rust, axum, SQLx (SQLite by default, PostgreSQL optional), optional
  MinIO/S3 image cache and ZIP archive, and the pinned
  `e-hentai-parser` SDK for upstream HTML parsing.
- Images: native libwebp bound through the `webp` crate and linked statically
  (C implementation with SSE2/AVX2/NEON dispatch), plus the pure-Rust
  `image-webp` backend; `WEBP_BACKEND=auto|libwebp|rust` and the `pureonly`
  Cargo feature are supported. See
  [docs/reports/webp-simd.md](docs/reports/webp-simd.md).
- Frontend: Bun, React 19, Vite, TypeScript, TanStack Query, comimi reader.

## Quick start

Requires Docker and Docker Compose.

```bash
cp .env.example .env          # every variable is documented there
docker compose up -d
```

Open `http://localhost:5173`. On first visit `/setup` creates the administrator.
Each account then adds its own ExHentai cookie under **Settings → Account**; the
server encrypts it per user. The image cache is optional: without
`IMAGE_CACHE_*` credentials the app proxies images live.

Update with `docker compose pull && docker compose up -d`.

## Local development

The backend is a normal Rust crate at the repository root (the build embeds
`web/dist` through `build.rs`):

```bash
cargo run --bin manga-reader    # API on 127.0.0.1:8080 (API-only unless web/dist/ exists)
cd frontend && bun install && bun run dev
```

The frontend talks to `VITE_API_BASE_URL` (default `http://localhost:8080`).
Checks: `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`,
`cargo test --all-targets`, and `cargo check --no-default-features --features pureonly` at the root;
`bun run lint && bun run test && bun run build` in `frontend/`.

To serve the full app locally from one binary, build the SPA into `web/dist`
(`cd frontend && bun run build && rm -rf ../web/dist/* && cp -r dist/* ../web/dist/`)
and rebuild. Schema migrations live in `src/db.rs` (`sqlite_ddl` / `pg_ddl`).

## Documentation

- [Architecture and invariants](docs/architecture.md): monolith decision, data
  isolation, cache semantics, sync model.
- [Deployment](docs/deployment.md): HTTPS, credentials, passkeys/TOTP, metrics,
  sad-panda troubleshooting.
- [HTTP API](API.md): routes, payloads and validation rules.
- [Parser library](https://github.com/yusgsysh/e-hentai-parser-rs): Rust SDK used
  for E-Hentai and ExHentai HTML parsing.
- [Frontend](frontend/README.md): commands, layer boundaries, comimi patches.
- [Quadlet](deploy/quadlet/README.md): Podman deployment units.
- [Observability](deploy/observability/): Prometheus + Grafana stack.

CI lives in [`.github/workflows/ci.yml`](.github/workflows/ci.yml) (Rust
fmt/clippy/tests/release build, frontend tests, Docker publish, WebP runtime
validation).
