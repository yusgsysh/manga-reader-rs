# Deployment

## Edge and credentials

Terminate TLS in front of the app (load balancer, Caddy or nginx), redirect
HTTP to HTTPS and set HSTS there. Do not publish the app, PostgreSQL or MinIO
ports directly; the compose and quadlet units bind to `127.0.0.1:5173` by
default. The app must see `X-Forwarded-Proto: https` so the auth cookie gets
`Secure` in `auto` mode.

Credentials are intentionally separate:

| Surface | Credential |
|---|---|
| User API (login, bookshelf, progress, prefill, settings) | user access JWT / HttpOnly access + refresh cookies |
| Sync peer API (`/api/sync/push`, `/api/sync/events`) | user-level sync key |
| `/metrics` | loopback, or `MANGA_READER_METRICS_TOKEN` |
| `/healthz`, `/readyz` | none; minimal status only |

Basic Auth is not supported anywhere. The SPA and API must stay same-origin:
`csrfGuard` rejects cross-site write requests, and the cookie is same-site.

## First administrator

Two supported paths:

1. Leave `ADMIN_PASSWORD` empty and open `/setup` on first boot. Registration is
   allowed only while the users table is empty.
2. Set `ADMIN_USERNAME` + `ADMIN_PASSWORD`; the row is created on first boot.

Passwords are stored as Argon2id hashes. Changing `ADMIN_PASSWORD` later never
overwrites an existing account.

Forgot the password? Use the bundled CLI (reads the password from stdin, so it
does not appear in the process list):

```bash
printf '%s\n' 'new-strong-password' | \
  docker compose exec -T backend /app/reset-admin -username admin
```

This revokes existing tokens, re-enables the account, and clears that account's
TOTP secret and recovery codes.

## JWT secret

`JWT_SECRET` is optional. When empty, the first boot generates 32 random bytes,
stores them in `app_setting`, and reuses them. When set, it must be at least 32
bytes and takes precedence over the database value. It also derives the AES-GCM
key for per-user ExHentai cookies, so rotating it invalidates existing cookies
and TOTP bindings.

## Passkeys and TOTP

- Passkeys require a secure context (HTTPS or localhost). RP ID/origins are
  derived from the request unless `MANGA_READER_WEBAUTHN_RP_*` is set; behind a
  proxy that rewrites Host, set them explicitly.
- TOTP adds a 6-digit second factor after password login. Enabling it returns
  10 one-time recovery codes; only HMAC hashes are stored. Passkey login is not
  affected by TOTP.
- `admin` manages instance users and system sync settings; `user` cannot reach
  `/api/admin/*`, `/api/sync/config`, `/api/sync/status` or `/api/dev/*`.

## Data and trust boundaries

Private rows (bookshelf, progress, prefill, tag preferences, passkeys, sync
changes) carry `user_id`; queries derive it from the JWT and ignore any
client-supplied `user_id`. Gallery metadata and cached images are shared across
accounts, keyed by the upstream URL rather than by user — see
[architecture.md](architecture.md#identity-and-data-isolation) for the
trade-off. Primary keys are UUIDv7 except `sync_change.id`, which is a monotonic
replication cursor.

## WebP codec

The default build links libwebp statically into the binary through the `webp`
crate (`libwebp-sys` compiles the vendored C sources in the builder stage), so
the runtime image needs no `libwebp`/`libwebpdemux` packages, loader symlinks
or C compiler. `WEBP_BACKEND=auto` (default) and `libwebp` both use that native
binding and run an encode/decode round trip at startup. A `pureonly` build
(`--no-default-features --features pureonly`, `--build-arg PURE_WEBP_BUILD=1`
in the Dockerfile) omits the native binding and always uses the pure-Rust
`image-webp` codec; there `libwebp` fails startup, while `auto` (logged at
`warn`) and `rust` use the pure codec. On a default build `rust` fails
startup and explains that a `pureonly` build is required, because the backend
is selected at compile time.

- Confirm the running backend: set `LOG_LEVEL=info` and look for
  `WebP backend: libwebp` (with `binding: webp`, library and architecture).
  A pure backend is logged as `WebP backend: rust`, with any `reason`.
- Inspect the image directly:
  `docker run --rm --entrypoint sh <image> -c 'apk info -e libwebp >/dev/null || echo static-libwebp'`.
- Pure-Rust image: `docker build --build-arg PURE_WEBP_BUILD=1 -t manga-reader:pure .`;
  `WEBP_BACKEND=rust` (or `auto`) boots without the native binding.
- Startup self-test: both codecs losslessly encode (VP8L) and decode an 8x8
  image with alpha; a failed round trip aborts startup instead of silently
  switching backends.
- Native does not mean a specific instruction set: libwebp dispatches to
  SSE2/SSE4.1/AVX2/NEON at runtime based on the build and CPU. Only the
  backend and the measured speedup are guaranteed.
- amd64 and arm64 builds work natively or through buildx per-platform. Keep
  image builds on buildx rather than cross-compiling on a foreign builder.

## Health and metrics

`/healthz` is liveness; `/readyz` pings the datastore and returns 503 when it is
unreachable. Neither exposes paths or DSNs. `/metrics` is loopback-only unless
`MANGA_READER_METRICS_TOKEN` (≥32 chars) is set; send it as
`Authorization: Bearer <token>` or `X-Metrics-Token`.

## ExHentai returns sad panda

sad panda is HTTP 200 with a blank page: the session was rejected, not the
network. Check, in order:

1. `ipb_member_id` / `ipb_pass_hash` are still valid (password change or logout
   elsewhere invalidates them).
2. `igneous` expired. It rotates on every login. The backend detects sad panda,
   drops the cookie, retries once, and writes the new `igneous` from the
   response; re-saving the cookie in Settings skips that round trip.
3. The egress IP is blocked. Datacenter IPs and public proxies are often
   rejected; change egress or configure `HTTPS_PROXY`.
4. User-supplied `sk`/`uconfig` are ignored and never cause sad panda. List
   layout is pinned to Extended via the fixed `sl=dm_2` cookie; the session
   re-acquires upstream settings cookies (`sk`/`uconfig`) in memory from
   `home.php`, and tag preferences are stored in `tag_preference` separately.

`MANGA_READER_TRUSTED_PROXIES` must name the reverse-proxy CIDRs; otherwise
`ClientIP()` sees the proxy for every request and per-IP limits degrade. It is
empty (trust nothing) by default.
