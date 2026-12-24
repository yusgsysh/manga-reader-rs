# Manga Reader — single image: React frontend embedded into the Rust binary.
#
# Build (context must be the repository root):
#   docker build -t manga-reader .
#
# Run (bind to loopback):
#   docker run -d -p 127.0.0.1:5173:8080 --env-file .env manga-reader
#
# Stages:
#   frontend  Bun builds the Vite production bundle.
#   builder   rust:alpine compiles the axum/sqlx backend; build.rs embeds the
#             bundle from web/dist into the binary, so one process serves API
#             + static files with no mounted assets or reverse proxy.
#   runtime   minimal Alpine with CA certs and tzdata; libwebp is linked into
#             the binary by the webp crate (no C library needed at runtime).

# ---- Frontend build ----
FROM oven/bun:1 AS frontend

WORKDIR /app

COPY frontend/package.json frontend/bun.lock ./
COPY frontend/patches ./patches
RUN --mount=type=cache,id=manga-bun-install,target=/root/.bun/install/cache,sharing=locked \
    bun install --frozen-lockfile

COPY frontend/ .

# Keep the tag translation DB refreshable once per day without invalidating
# every source change. Fail-soft: the committed snapshot ships on failure.
ARG TAG_DB_REV=snapshot
RUN echo "tag database revision: ${TAG_DB_REV}" \
    && bun run db:update || echo "WARNING: tag database download failed; shipping the committed snapshot"

ENV VITE_API_BASE_URL=""
RUN bun run build

# ---- Backend build ----
FROM rust:1-alpine AS builder

RUN apk add --no-cache build-base perl pkgconfig openssl-dev openssl-libs-static

WORKDIR /src

# Keep the musl binary dynamically linked to match the Alpine runtime packages.
ENV RUSTFLAGS="-C target-feature=-crt-static"

# Dependency layer: compile all third-party crates against a stub crate so
# edits to src/ or the frontend bundle only rebuild `manga-reader` itself.
# Build with default features so the native and pureonly variants share this
# layer (pureonly is a subset of the dependency graph).
COPY Cargo.toml Cargo.lock rust-toolchain.toml build.rs ./
RUN set -eux; \
    mkdir -p src/bin web/dist; \
    printf 'fn main() {}\n' > src/main.rs; \
    printf 'fn main() {}\n' > src/bin/reset_admin.rs; \
    : > src/lib.rs; \
    cargo build --release --bin manga-reader --bin reset-admin

COPY src ./src
COPY sql ./sql
COPY web ./web
# Replace the placeholder with the real bundle produced above.
RUN rm -rf web/dist && mkdir -p web/dist
COPY --from=frontend /app/dist ./web/dist
# COPY preserves source timestamps; touch so Cargo rebuilds the crate and
# reruns build.rs to embed the real sources and frontend bundle.
RUN find src web/dist sql -type f -exec touch {} \; && touch build.rs

# The default build links libwebp statically through the webp crate (vendored
# C sources compiled by libwebp-sys in this builder stage). PURE_WEBP_BUILD=1
# builds with only the pure-Rust `image-webp` codec: the binary rejects
# WEBP_BACKEND=libwebp and contains no libwebp C code.
ARG PURE_WEBP_BUILD=0
RUN set -eux; \
    if [ "$PURE_WEBP_BUILD" = "1" ]; then \
      cargo build --release --no-default-features --features pureonly --bin manga-reader --bin reset-admin; \
    else \
      cargo build --release --bin manga-reader --bin reset-admin; \
    fi; \
    mkdir -p /out; \
    cp target/release/manga-reader /out/manga-reader; \
    cp target/release/reset-admin /out/reset-admin

# ---- Runtime stage ----
FROM alpine:latest

# libwebp is statically linked by the webp crate, so the runtime image needs
# no libwebp/libwebpdemux packages or loader symlinks.
RUN apk add --no-cache ca-certificates tzdata libgcc libssl3 libcrypto3

WORKDIR /app

COPY --from=builder /out/manga-reader /app/manga-reader
COPY --from=builder /out/reset-admin /app/reset-admin

ENV MANGA_READER_DB_DRIVER=sqlite \
    MANGA_READER_DB_PATH=/app/data/manga-reader.db \
    EHENTAI_PORT=:8080 \
    LOG_LEVEL=info

RUN addgroup -S manga && adduser -S -G manga manga \
    && mkdir -p /app/data && chown -R manga:manga /app

USER manga

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
    CMD wget -q -O /dev/null http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/app/manga-reader"]
