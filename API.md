# Manga Reader API

Base URL: `http://localhost:8080`

> This file is the HTTP contract, read on demand. Every route registered by
> `src/handlers`, `src/auth.rs`, `src/sync.rs` and `src/main.rs` must appear
> here; route contract tests enforce that. Payload details remain hand-written;
> add a test when behaviour is mechanical.

## 分页与列表加载

所有列表端点（Search / Homepage / Watched / Popular / Bookshelf / Recently Read）均以 `page`（从 `0` 开始）分页，客户端可独立请求任意页。上游每页 25 条；响应中的 `page_size` 是**实际返回条数**（末页可能少于 25）。

Search / Homepage / Watched / Popular 的上游（ExHentai）使用 `next=<gallery-id>` 游标翻页，并不支持 `?page=N`。服务端会按列表 URL 缓存游标链，因此 `page=0,1,2...` 能稳定映射到不同页，且顺序翻页（无限滚动）每页只需一次上游请求。

前端列表页在此基础上实现无限滚动：

- 滚动接近底部时自动按 `page=0,1,2...` 递增请求并追加结果，不再提供上一页 / 下一页按钮。
- 通过 `IntersectionObserver`（`rootMargin: 0px 0px 200% 0px`，约提前 2 屏）预取下一页，期间不显示加载动画，即“提前加载”。
- 缩略图使用 `loading="lazy"` 懒加载，接近视口时才请求 `/api/image-cache/thumbnail`。

是否还有下一页按端点元信息判断：Search / Bookshelf / Recently Read 使用 `total` / `total_pages`；Homepage / Watched / Popular 按上游每页 25 条的固定页大小判断。

## 上游请求去重与统一缓存 TTL

多个端点会从同一个上游页面派生不同数据（画廊 HTML 页：详情 / 页列表 / `.gpc` 总数 / 缩略图；种子页：列表 + Information；gdata API：元数据）。服务端在 `src/exhentai.rs` 的文档去重缓存中对「同一 client（Cookie）+ 方法 + URL（+表单）」的上游文档/元数据请求做 **singleflight + 分级 TTL 去重**（最多 128 条）：

| 数据 / 接口 | 后端 fetch cache | 前端 TanStack staleTime |
|---|---|---|
| 画廊元数据 / 详情 / 搜索 / 列表 / 图片页 URL 解析 | 60 秒 | 60 秒 |
| 画廊页面列表（PAGES） | 5 分钟 | 5 分钟 |
| Torrents / Torrent 信息 | 10 秒去重（响应仍 `no-store`） | 不缓存 |
| 书架 / 最近阅读 / 阅读进度 / 预取任务 / 标签偏好 | SQLite，无 TTL | 30 秒 |
| `gallery_cache` 持久缓存（`/api/gallery-cache/*`） | 无 TTL，事件/刷新信号驱动 | 跟随对应在线查询 |
| 在线图片接口（`/api/image/*`） | 图片页 URL 60 秒；解码精灵图 LRU 60 秒 / 4 条 | 浏览器 `max-age=3600` |
| 对象缓存图片接口（`/api/image-cache/*`） | MinIO/S3 read-through | 浏览器 `max-age=86400, immutable` |

- 并发相同请求只发一次，其余等待同一结果；
- 命中对应 TTL 内直接复用，不再回源；
- 抓取与任一调用方解绑（独立的超时任务），单个调用方取消不会影响其他等待者；
- 这是**进程内短共享**，不写 `gallery_cache`/MinIO，也不会跨实例共享。

例外：单页缩略图直抓（`scrape_gallery_page_thumb`）**不参与**此去重，它必须绕过卡住的共享 walk 独立抓取。

### Jump/Seek

Search / Homepage / Watched 支持上游 ExHentai 的 Jump/Seek 定位，通过两个可选查询参数：

| 参数 | 含义 | 示例 |
|------|------|------|
| `seek` | 定位到指定日期 | `seek=2020`、`seek=2020-01`、`seek=20-01-01` |
| `jump` | 相对当前位置偏移 | `jump=3d`、`jump=1w`、`jump=6m`、`jump=1y` |

- 传 `seek` / `jump` 时，从该定位点开始返回结果；可与 `page` 组合，`page` 表示从定位点向后的第 N 页（0-indexed，用于无限滚动续页）。
- 参数格式非法返回 HTTP 400。`seek` 允许 `YYYY` / `YY-MM` / `YYYY-MM-DD`；`jump` 为数字加可选单位 `d`/`w`/`m`/`y`（或 `-`）。
- 上述三个端点的响应都会附带 `nav` 对象，供前端构建 Jump/Seek UI：

```json
"nav": {
  "prev": "1814200",
  "next": "1813761",
  "min_date": "2007-03-20",
  "max_date": "2026-10-01",
  "range_min": 74,
  "range_max": 74,
  "range_span": 2
}
```

`prev` / `next` 为相邻页的游标 id（空字符串表示没有相邻页）；`min_date` / `max_date` 是可定位的日期范围；`range_min` / `range_max` / `range_span` 描述上游日期滑块的当前位置与刻度。无导航栏的列表（如空的 Watched、Popular）返回零值。

> Popular 的 UI 不提供 Jump/Seek 控件；后端仍接受这两个参数并原样转发，响应中的 `nav` 来自上游页面（无导航栏时为零值）。

## Common Response Types

### GalleryCategory

```
"doujinshi" | "manga" | "artistcg" | "gamecg" | "western" | "image-set" | "cosplay" | "asianporn" | "non-h" | "misc" | "other"
```

### Tag

```json
{
  "namespace": "female",
  "name": "yuri"
}
```

### ListingNav（Jump/Seek 元数据）

由 Search / Homepage / Watched 的响应 `nav` 字段返回，用于构建 Jump/Seek UI。

```json
{
  "prev": "1814200",
  "next": "1813761",
  "min_date": "2007-03-20",
  "max_date": "2026-10-01",
  "range_min": 74,
  "range_max": 74,
  "range_span": 2
}
```

### GalleryPageThumb（页面缩略图精灵图坐标）

由 `/api/gallery/:id/:token/pages` 每页的 `thumbnail` 字段返回；用 `sprite_url` + `x/y/width/height` 调用 `/api/image-cache/page-thumbnail` 获取单张缩略图。

```json
{
  "sprite_url": "https://cdn.hath.network/c2/hash/123456-0.webp",
  "x": 0,
  "y": 0,
  "width": 200,
  "height": 282
}
```

---

## Authentication (JWT)

Multi-user mode is always on. `JWT_SECRET` is optional: when unset the API generates a 32-byte random secret on first boot and persists it in the database (`app_setting`, key `auth.jwt_secret`), reusing it on later restarts so sessions and at-rest encrypted cookies survive. Set it explicitly (at least 32 random bytes) for a fixed key — e.g. multiple instances sharing one database — which takes precedence over the stored value. HTTP Basic Authentication is not supported anywhere.

### Public vs protected

Public (no user JWT): `/api/auth/login`, `/api/auth/register` (first-admin setup only), `/api/auth/status`, `/api/auth/refresh`, `/api/auth/passkey/login/begin`, `/api/auth/passkey/login/finish`, `/api/auth/totp/verify`. Peer sync endpoints `/api/sync/push` and `/api/sync/events` require a user sync key instead (separate middleware).

Every other `/api/*` route requires a valid user JWT: search, galleries, image proxies (the browser sends the same-origin HttpOnly cookie), `/api/auth/logout`, `/api/auth/passkeys*`, `/api/auth/totp`, `/api/auth/totp/setup`, `/api/auth/totp/enable`, `/api/auth/totp/disable`, `/api/auth/totp/recovery-codes`, `/api/bookshelf*`, `/api/progress*`, `/api/recently-read`, `/api/reading-progress/cleanup`, `/api/tag-settings*`, `/api/prefill*`, `/api/settings*`, `/api/sync/config`, `/api/sync/status`, `/api/dev/*`, `/api/admin/*`. The middleware is default-deny.

### User isolation

Every private row carries `user_id`: `bookshelf`, `reading_progress`, `prefill_job`, `tag_preference`, `tag_sync_baseline`, `sync_change`, `user_setting`, `passkey`, `refresh_token`. Every query/create/update/delete takes the user ID from the verified JWT and includes it in the predicate. `user_id` in a path, query, header or body is ignored.

`gallery_cache` and the shared image/thumbnail object stores remain instance-wide because they are upstream metadata rather than user data.

### JWT claims

The access JWT carries `sub` (user id), `user_id`, `username`, `role`, `iss`, `iat`, `exp`, `jti` and `ver` (logout generation). `sub` and `user_id` must match. Roles are `admin` and `user`.

Send the access token as `Authorization: Bearer <access_token>`. Browsers may use the `manga_reader_auth` HttpOnly cookie set by login instead; this covers page refreshes, `<img>`/EventSource and direct ZIP download links. The separate `manga_reader_refresh` HttpOnly cookie is scoped to `/api/auth`, stores only an opaque single-use credential, and is rotated on every refresh.

### 0.1 Login

`POST /api/auth/login`

```json
{ "username": "admin", "password": "password" }
```

Success `200`:

```json
{
  "access_token": "<JWT>",
  "refresh_token": "<opaque-token>",
  "token_type": "Bearer",
  "expires_in": 900,
  "refresh_expires_in": 2592000,
  "user": { "id": "7a6c…", "user_id": "7a6c…", "username": "admin", "role": "admin" }
}
```

Failure `401` uses one message for unknown user and wrong password: `{"error":"invalid username or password"}`. Excessive attempts return `429`.

If the account has TOTP enabled, a correct password instead returns `200` with a short-lived step-up token and **no** session:

```json
{ "mfa_required": true, "mfa_token": "<JWT>", "expires_in": 300, "method": "totp" }
```

Complete the login with `POST /api/auth/totp/verify` (see 0.7). The `mfa_token` uses a distinct issuer, so it is rejected by every protected route.

### 0.2 Register first administrator (public)

`POST /api/auth/register`

Only available while the instance is uninitialized (the `users` table is empty). It creates the first `admin` account and logs it in immediately, so the first visitor can finish setup in one step.

```json
{ "username": "admin", "password": "password" }
```

Success `200`:

```json
{
  "access_token": "<JWT>",
  "refresh_token": "<opaque-token>",
  "token_type": "Bearer",
  "expires_in": 900,
  "refresh_expires_in": 2592000,
  "user": { "id": "7a6c…", "user_id": "7a6c…", "username": "admin", "role": "admin" }
}
```

Failure `409 {"error":"already initialized"}` once any account exists; `400` for a missing username or a password shorter than 8 characters; `429` after excessive attempts. The endpoint cannot be used to mint additional administrators.

### 0.3 Status (public)

`GET /api/auth/status`

The SPA's boot probe. It is public so a signed-out visitor can discover first-run state; when the request carries a valid access session (cookie or bearer token) the identity is included. If the access token is missing or expired but the refresh cookie is valid, this endpoint rotates the refresh token, sets replacement cookies and still restores the identity in one round-trip. Login and register return the same `user` object, which is why there is no separate `/api/auth/me`.

```json
{
  "initialized": true,
  "user": { "id": "7a6c…", "user_id": "7a6c…", "username": "admin", "role": "admin" }
}
```

Signed out (or with an invalid/revoked access and refresh token) `user` is `null`. A stale token never makes the probe itself fail; the protected routes still answer `401` and clear the auth cookies.

### 0.4 Refresh

`POST /api/auth/refresh` (public; requires a valid refresh token)

Browsers send the `manga_reader_refresh` HttpOnly cookie. Non-browser clients may instead send `{"refresh_token":"…"}`. Success returns the same token-pair payload as login, sets both replacement cookies, and invalidates the submitted refresh token. Replaying a consumed, expired or revoked token returns `401`.

```json
{ "access_token": "<JWT>", "refresh_token": "<opaque-token>", "token_type": "Bearer", "expires_in": 900, "refresh_expires_in": 2592000, "user": { "id": "7a6c…", "user_id": "7a6c…", "username": "admin", "role": "admin" } }
```

### 0.5 Logout

`POST /api/auth/logout` (requires JWT)

Increments `users.token_version`, deletes every refresh token for the account and clears both auth cookies. All access and refresh tokens issued before logout return `401` immediately.

```json
{ "success": true }
```

### 0.6 Passkeys (WebAuthn)

Passkeys are an additional passwordless login method. A credential's private key stays on the user's device/authenticator; the server stores only the public key, flags and signature counter. Registration requires a session; login does not. The browser requires a secure context (HTTPS or `localhost`).

Ceremonies are two requests. The begin call stores the challenge server-side and sets the HttpOnly `manga_reader_passkey` cookie (5 minutes); the finish call must send that cookie and the WebAuthn JSON collected by `navigator.credentials.*`. A ceremony is consumed once, so a failed finish cannot be replayed.

| Method | Path | Auth | Purpose |
|--------|------|------|---------|
| POST | `/api/auth/passkey/login/begin` | public | Start discoverable login; returns `{publicKey:{challenge,…}}` |
| POST | `/api/auth/passkey/login/finish` | public | Verify assertion; returns the same token payload as password login |
| GET | `/api/auth/passkeys` | JWT | List the caller's passkeys |
| POST | `/api/auth/passkeys/register/begin` | JWT | Start registration; returns `{publicKey:{…}}` |
| POST | `/api/auth/passkeys/register/finish?name=…` | JWT | Verify attestation; returns `201 {passkey:{…}}` |
| PATCH | `/api/auth/passkeys/:id` | JWT | Rename (`{"name":"Laptop"}`, max 64 chars) |
| DELETE | `/api/auth/passkeys/:id` | JWT | Delete the credential |

Relying-party defaults follow the request `Origin` (RP ID = its hostname). Behind a reverse proxy that rewrites `Host`, pin them with `MANGA_READER_WEBAUTHN_RP_ID` and `MANGA_READER_WEBAUTHN_RP_ORIGINS`. Each account may hold at most 20 passkeys.

### 0.7 TOTP two-factor authentication

An optional second factor for password login. Passkey login is unaffected: a WebAuthn credential is already a phishing-resistant multi-factor authenticator.

| Method | Path | Auth | Purpose |
|--------|------|------|---------|
| GET | `/api/auth/totp` | JWT | `{enabled, confirmed_at, recovery_codes_remaining}` |
| POST | `/api/auth/totp/setup` | JWT | Generate a pending secret; returns `secret`, `otpauth_url`, `qr_data_url` |
| POST | `/api/auth/totp/enable` | JWT | `{"code":"123456"}`; returns the 10 recovery codes **once** |
| POST | `/api/auth/totp/disable` | JWT | `{"password":"…","code":"123456"}`; code may be a recovery code |
| POST | `/api/auth/totp/recovery-codes` | JWT | `{"password":"…","code":"123456"}`; rotates all recovery codes |
| POST | `/api/auth/totp/verify` | public | `{"mfa_token":"…","code":"123456"}` → normal session |

Details:

- The TOTP secret is AES-256-GCM encrypted with a key derived from `JWT_SECRET`; plaintext is returned only by `setup`.
- Verification accepts the current 30-second step plus one step of clock skew. Recovery codes are 16 base32 characters grouped as `XXXX-XXXX-XXXX-XXXX`, stored only as HMAC-SHA256 hashes, and removed on first use.
- A six-digit code has a million possibilities, so `/verify` has its own strict per-IP rate limit (`429`).
- `disable` and `recovery-codes` require both the password and a valid TOTP/recovery code. Losing every authenticator and recovery code cannot be recovered through a public endpoint; run `reset-admin` on the server: it resets the password and clears TOTP/recovery codes by default.
- `MANGA_READER_TOTP_ISSUER` sets the issuer label shown by the authenticator app. Changing `JWT_SECRET` invalidates existing TOTP enrollments (they must be re-bound).

### 0.8 ExHentai Cookie and site preference

All routes are scoped to the JWT user.

| Method | Path | Body |
|--------|------|------|
| GET | `/api/settings/cookie` | - |
| PUT | `/api/settings/cookie` | `{ "cookie"?: "ipb_member_id=...; ...", "ipb_member_id"?, "ipb_pass_hash"?, "igneous"?, "site"? }` |
| DELETE | `/api/settings/cookie` | - |
| POST | `/api/settings/cookie/verify` | - |

Cookie settings accept either a browser-style `cookie` header or the three
individual fields (`ipb_member_id`, `ipb_pass_hash`, `igneous`). When a cookie
is already configured, supplying only some fields (for example a freshly
rotated `igneous`) merges into the stored credentials; a body with no
credential fields and only `site` changes just the site preference. On
`e-hentai` the cookie is optional: an account without one browses public
galleries anonymously. `exhentai` still requires `ipb_member_id` and
`ipb_pass_hash`.

User-supplied `sk` and `uconfig` fields are ignored and never persisted or
exposed in the API. Each configured session fetches `home.php` once to obtain
the upstream-issued settings cookies (`sk`, `uconfig`) and keeps them only in
the in-memory cookie jar, forwarding them with later requests so account tag
and watched state stays attached. List pages are pinned to the Extended
layout with the session's fixed `sl=dm_2` cookie.

Cookie responses contain only a non-secret summary:

```json
{
  "configured": true,
  "status": "valid",
  "site": "exhentai",
  "verified_at": "2026-01-01T00:00:00Z",
  "updated_at": "2026-01-01T00:00:00Z",
  "has_igneous": true
}
```

- The cookie is encrypted at rest with AES-256-GCM (key derived from `JWT_SECRET`); it is never returned, logged, or shared with another user.
- Each user gets a separate HTTP client and cookie jar; every ExHentai API/scrape request uses the current user's session.
- The per-user `site` picks the browsing host: `e-hentai` (default) scrapes e-hentai.org, `exhentai` scrapes exhentai.org (search, listings, gallery pages, torrents; gallery ids/tokens are valid on both). The session cookie jar authenticates both hosts; with no cookie stored, e-hentai browsing is anonymous and exhentai endpoints answer `412` (precondition failed). Tag synchronisation always uses exhentai — the `s.exhentai.org` mutation API has no e-hentai equivalent.
- `status` is `unset`, `unverified`, `valid` or `invalid`; `verify` performs one authenticated upstream request and returns `200` with the updated summary. Authentication rejections (sad panda), IP bans and permanent upstream 4xx mark the cookie `invalid`; network failures, timeouts, `408`, `429` and upstream `5xx` return `502` without overwriting the stored status.

### 0.9 User administration (admin)

| Method | Path | Body |
|--------|------|------|
| GET | `/api/admin/users` | - |
| POST | `/api/admin/users` | `{ "username", "password", "role"?: "admin" \| "user", "status"? }` |
| GET | `/api/admin/users/:id` | - |
| PUT | `/api/admin/users/:id` | `{ "username"?, "password"?, "role"?, "status"? }` |
| PATCH | `/api/admin/users/:id/status` | `{ "status": "active" \| "disabled" }` |
| DELETE | `/api/admin/users/:id` | - |

- Password/role/status changes increment `token_version`, revoking that user's existing access and refresh tokens.
- The last active administrator cannot be demoted, disabled or deleted; an administrator cannot delete their own account.
- Deleting a user removes their private rows (bookshelf, progress, prefill jobs, tag preferences/baseline, outbox, settings) in one transaction.

### 0.10 System-level endpoints

- `/api/sync/config` and `/api/sync/status` are instance-wide: administrator JWT required.
- `/api/dev/*` is administrator-only (and only registered when `MANGA_READER_DEV_TOOLS=true`).
- `/metrics` accepts the dedicated `MANGA_READER_METRICS_TOKEN`; with no token configured it is loopback-only. User JWTs and sync keys are always rejected.
- Sync endpoints (`/api/sync/push`, `/api/sync/events`) accept only user sync keys. User keys scope private rows to their account; only an administrator's sync key may write shared `gallery_cache` rows or prune the shared outbox stream, ordinary keys have such changes skipped.

---

## Endpoints

### 1. Search

`GET /api/search`

**Query Parameters:**

| Name | Type | Required | Default | Description |
|------|------|----------|---------|-------------|
| q | string | yes | - | Search keyword (空字符串返回全站) |
| page | int | no | `0` | 页码 (0-indexed) |
| seek | string | no | - | Jump/Seek: 定位到日期，如 `2020`、`2020-01`、`20-01-01` |
| jump | string | no | - | Jump/Seek: 相对偏移，如 `3d`、`1w`、`6m`、`1y` |
| tags | string | no | - | 逗号分隔的标签，如 `"female:yuri,full color"`，转换为 `tag:<tag>` |
| categories | string | no | - | 逗号分隔的分类，如 `"doujinshi,manga"` |
| min_pages | int | no | - | 最小页数 (>= 0) |
| max_pages | int | no | - | 最大页数 (>= 0) |
| min_rating | int | no | - | 最低评分: `2`, `3`, `4`, `5` |
| has_torrent | bool | no | `false` | 仅显示有种子的画廊 |
| include_expunged | bool | no | `false` | 包含已删除的画廊 |
| disable_language_filter | bool | no | `false` | 禁用语言自定义过滤器 |
| disable_uploader_filter | bool | no | `false` | 禁用上传者自定义过滤器 |
| disable_tag_filter | bool | no | `false` | 禁用标签自定义过滤器 |

> **注意**: 当指定任何高级搜索参数时，`advsearch=1` 会自动启用，无需手动传递。

**Validation Rules:**

- `min_pages` 和 `max_pages` 必须 >= 0；值为 `0` 时视为未设置（与 ExHentai 一致，不会发送 `f_spf`/`f_spt`）
- 若同时提供 `min_pages` 和 `max_pages`，则 `min_pages <= max_pages`
- `min_rating` 只允许 `2`, `3`, `4`, `5`
- 布尔参数接受: `true`, `false`, `1`, `0`
- 无效参数返回 HTTP 400

**ExHentai Parameter Mapping:**

| API Parameter | ExHentai Parameter |
|---|---|
| `q` | `f_search` |
| `tags` | `f_search`（每个标签加 `tag:` 前缀，与 `q` 以空格拼接） |
| `min_pages` | `f_spf` |
| `max_pages` | `f_spt` |
| `min_rating` | `f_srdd` |
| `has_torrent` | `f_sto=on` |
| `include_expunged` | `f_sh=on` |
| `disable_language_filter` | `f_sfl=on` |
| `disable_uploader_filter` | `f_sfu=on` |
| `disable_tag_filter` | `f_sft=on` |
| `page` | 上游 `next=<id>` 游标（服务端解析并缓存，见「分页与列表加载」） |
| `seek` | `seek` |
| `jump` | `jump` |

**Example:**

```
GET /api/search?q=o:3d$&has_torrent=true&min_pages=10&max_pages=200&min_rating=4
```

等价于 ExHentai 请求:

```
https://exhentai.org/?f_search=o%3A3d%24&advsearch=1&f_sto=on&f_spf=10&f_spt=200&f_srdd=4
```

**Response (200):**

```json
{
  "total": 100,
  "total_pages": 4,
  "page": 0,
  "page_size": 25,
  "results": [
    {
      "id": 123456,
      "token": "abcdef1234",
      "title": "Gallery Title",
      "title_jpn": "タイトル",
      "category": "doujinshi",
      "cover": "https://example.com/thumb.webp",
      "posted": "2024-01-01",
      "rating": 4.5,
      "url": "https://exhentai.org/g/123456/abcdef1234/",
      "tags": ["female:yuri", "full color"],
      "uploader": "uploader_name",
      "pages": 24,
      "domain": "exhentai.org"
    }
  ],
  "nav": {
    "prev": "1814200",
    "next": "1813761",
    "min_date": "2007-03-20",
    "max_date": "2026-10-01",
    "range_min": 0,
    "range_max": 0,
    "range_span": 2
  }
}
```

> `nav` 见「分页与列表加载 › Jump/Seek」。

---

### 2. Gallery Detail (Official API)

`GET /api/gallery/:id/:token`

**Path Parameters:**

| Name | Type | Description |
|------|------|-------------|
| id | int | Gallery ID |
| token | string | Gallery token |

**Response (200):**

```json
{
  "id": 123456,
  "token": "abcdef1234",
  "title": "Gallery Title",
  "title_jpn": "タイトル",
  "category": "doujinshi",
  "thumbnail": "https://example.com/thumb.webp",
  "page_count": 24,
  "rating": 4.5,
  "rating_count": 100,
  "uploader": "uploader_name",
  "posted_at": "2024-01-01T00:00:00Z",
  "tags": [
    { "namespace": "female", "name": "yuri" }
  ],
  "file_size": "15 MB",
  "expunged": false
}
```

> 在线接口只请求上游，不读写 `gallery_cache`；本接口不返回缓存回退，回退由前端调用 `/api/gallery-cache/*` 完成。

---

### 3. Gallery Detail (Scraped)

`GET /api/gallery/:id/:token/details`

**Path Parameters:**

| Name | Type | Description |
|------|------|-------------|
| id | int | Gallery ID |
| token | string | Gallery token |

**Response (200):**

```json
{
  "id": 123456,
  "token": "abcdef1234",
  "domain": "exhentai.org",
  "title": "Gallery Title",
  "title_jpn": "タイトル",
  "cover": "https://example.com/thumb.webp",
  "category": "doujinshi",
  "uploader": "uploader_name",
  "posted": "2024-01-01",
  "parent": 0,
  "visible": "Yes",
  "language": "English",
  "translated": true,
  "file_size": "15 MB",
  "page_count": 24,
  "favorited": 50,
  "rating_count": 100,
  "rating": 4.5,
  "tags": [
    { "namespace": "female", "name": "yuri" }
  ]
}
```

> 完整的页面 URL 列表请使用 `/pages` 接口（见第 4 节）。`details` 只抓取 gallery 首页，单次上游请求即可返回。
> 在线接口只请求上游，不读写 `gallery_cache`；本接口不做缓存回退。

---

### 4. Gallery Page List

`GET /api/gallery/:id/:token/pages`

**Path Parameters:**

| Name | Type | Description |
|------|------|-------------|
| id | int | Gallery ID |
| token | string | Gallery token |

**Response (200): NDJSON 流**

`Content-Type: application/x-ndjson; charset=utf-8`，`Cache-Control: no-store`。响应为**流式 chunked 传输**：每抓到一页立即写出一行，无需等待整份列表抓取完成。每行是一个 JSON 对象，按顺序：

| 行类型 | 字段 | 说明 |
|--------|------|------|
| `meta` | `id`、`token`、`total` | 首行且**唯一**；`total` 为源站 `.gpc` 的总图片数。解析不到 `.gpc` 或首个缩略图页无页链接即判定失败（见错误语义，不发 `meta`） |
| `page` | `page_url`、`index`、`thumbnail?` | 每页一行；`index` 从 `0` **连续**递增，不得重复或跳号（跨多个 `?p` 批次仍是全局连续） |
| `done` | `total` | 成功终止行；`total` 为实收条数（等于 `page` 行数，且 `meta.total > 0` 时必须等于 `meta.total`） |
| `error` | `error` | 失败终止行；发出后流立即结束，客户端必须**丢弃已收到的全部 `page` 行** |

```json
{"type":"meta","id":"123456","token":"abcdef1234","total":24}
{"type":"page","page_url":"https://exhentai.org/s/abcdef1234/123456-1","index":0,"thumbnail":{"sprite_url":"https://cdn.hath.network/c2/hash/123456-0.webp","x":0,"y":0,"width":200,"height":282}}
{"type":"page","page_url":"https://exhentai.org/s/abcdef1234/123456-2","index":1,"thumbnail":{"sprite_url":"https://cdn.hath.network/c2/hash/123456-0.webp","x":200,"y":0,"width":200,"height":282}}
{"type":"done","total":24}
```

**错误语义（成功 / 失败，没有中间状态）：**

- 参数非法：`400` + `{"error": ...}`（普通 JSON）。
- 首个上游文档加载失败、`.gpc` 总数解析失败、或首个缩略图页无页链接（均在发出任何行之前）：`502` + `{"error": ...}`（普通 JSON）。
- 中途失败（`meta` 行已在传输中，如缩略图页抓取报错、中途出现空页、实收页数与 `meta.total` 不符）：HTTP 状态保持 `200`，以 `{"type":"error","error":...}` 终止行报告；此前发出的 `page` 行全部作废，前端应回退到 `gallery-cache` 端点。

**缓存：** 只有**完整成功**（所有缩略图页无错误、中途无空页、且实收页数 == `meta.total`）才把列表写入 `gallery_cache`；任何失败都**不写入**，缓存中不会出现部分数据。

**抓取生命周期：**

- 抓取与请求上下文**解绑**：客户端中途断开不会取消上游抓取，只要最终完整成功，列表仍会写入 `gallery_cache`（客户端断开时后续行自然丢失）。整次抓取有 10 分钟硬上限。
- `?p=N` 续页抓取按 `meta.total` 动态限时：`30s + 0.5s/页`，钳制在 `[1 分钟, 10 分钟]`；首个文档与缓存写入不在此预算内。
- 同一 `(id, token)` 的并发请求通过 singleflight 合并为一次上游抓取：首个请求边抓边推流，其余请求等抓取完成后**一次性**收到完整的 `meta` + 全部 `page` + `done`。缩略图索引解析（`/api/image-cache/page-thumbnail` 的 `id`+`token`+`index`）也订阅这条共享抓取流。

> `thumbnail` 描述该页缩略图在精灵图中的位置（源站用一张大图 + CSS `background-position` 切割）。用 `sprite_url` + `x/y/width/height` 调用 `/api/image-cache/page-thumbnail` 获取单张缩略图。无缩略图元数据时该字段省略。

---

### 4.1 Gallery Torrents（实时，不缓存）

上游 `gallerytorrents.php` 的实时抓取，**不读写任何缓存**（不使用 `gallery_cache`/MinIO），所有响应 `Cache-Control: no-store`。列表 / Information / 下载共享同一条上游请求的 10 秒短去重（见「上游请求去重与统一缓存 TTL」），因此打开弹窗后点下载不会重复抓取种子页。

#### 列表

`GET /api/gallery/:id/:token/torrents`

**Response (200):**

```json
{
  "torrents": [
    {
      "gtid": "2250081",
      "name": "[Yanje] ... [中国翻訳].zip",
      "size": "42.13 MiB",
      "posted": "2026-10-02 06:30",
      "seeds": 8,
      "peers": 4,
      "downloads": 12,
      "uploader": "Konazumi"
    }
  ]
}
```

> 无种子时返回 `{"torrents":[]}`。上游下载链接不会返回给客户端（由后端代理）。

#### Information

`GET /api/gallery/:id/:token/torrents/:gtid/info`

后端向上游 POST `torrent_info=Information` 并解析统计与评论。

**Response (200):**

```json
{
  "posted": "2026-10-02 06:30",
  "seeds": 9,
  "uploader": "Konazumi",
  "dlers": 5,
  "size": "42.13 MiB",
  "completes": 12,
  "comments": "No comments were given for this torrent.",
  "personalized": true
}
```

#### 下载 `.torrent`

`GET /api/gallery/:id/:token/torrents/:gtid/download?variant=redistributable|personalized`

后端用已登录 Cookie 重新解析上游链接并代理下载（浏览器没有 exhentai session，无法直连）。`variant` 默认 `redistributable`；`personalized` 会先 POST Information 取带 session 段的个性化链接。

**Response (200):** `Content-Type: application/x-bittorrent`，`Content-Disposition: attachment; filename*=UTF-8''...`，响应体为 `.torrent` 文件；文件大小上限 10 MB。

> 详情页的画廊信息中包含 `torrent_count`（解析自源站 “Torrent Download (N)”）；缓存/离线详情不含该字段。

---

### 5. Image (live)

图片源站代理，**不依赖 MinIO**，每次请求都从上游获取。缓存版本见第 9-11 节（`/api/image-cache/*`）。

#### Page Image

`GET /api/image/page`

代理 ExHentai 图片，返回原始图片字节。

**Query Parameters:**

| Name | Type | Required | Description |
|------|------|----------|-------------|
| url | string | yes | 页面 URL (来自 `pages` 数组的 `page_url`) |

**Response:**

- 成功: 原始图片数据 (`Content-Type: image/jpeg` / `image/png` / `image/webp` / `image/gif`)
- 流式转发: 上游响应边读边推给客户端，不在内存中缓存整图（开头 512 字节探测成功后即开始转发，兼容性与 NL 重试语义不变）
- NL 重试: 初次下载失败时自动重试最多 2 次
- Headers: `Cache-Control: private, max-age=3600`

**Error Response:**

- `400`: 参数缺失/非法
- `502`: 上游下载失败

```json
{
  "error": "download image failed: ..."
}
```

#### Thumbnail

`GET /api/image/thumbnail`

代理 ExHentai 封面缩略图，返回原始图片字节。**不依赖 MinIO**。

**Query Parameters:**

| Name | Type | Required | Description |
|------|------|----------|-------------|
| url | string | yes | 缩略图 URL (来自 `cover` / `thumbnail` 字段) |

**Response:**

- 成功: 原始图片数据，按源站实际 `Content-Type` 返回，不强制转换
- 失败时自动重试最多 2 次
- Headers: `Cache-Control: private, max-age=3600`

**URL 安全限制:** 仅允许 `https://`，主机白名单 `s.exhentai.org`、`ehgt.org`、`ul.e-hentai.org`；阻止内网地址。

**Error Response:** `400` 参数/URL 非法；`502` 上游失败。

#### Page Thumbnail

`GET /api/image/page-thumbnail`

从 ExHentai 页面缩略图精灵图中裁出单张缩略图并返回 WebP。源站用一张大图（精灵图）承载多页缩略图，本接口在服务端解码、裁剪、无损重新编码为 WebP（VP8L）。支持两种寻址方式：

- **直接裁剪**：`url` + `x`/`y`/`w`/`h`（前端从 `pages[].thumbnail` 取矩形）。
- **按索引**：`id` + `token` + `index`（服务端抓取该页所属精灵图并裁剪，无需先请求 `/pages`）。

**Query Parameters:**

| Name | Type | Required | Description |
|------|------|----------|-------------|
| url | string | 二选一 | 精灵图 URL（直接裁剪模式） |
| x | int | 二选一 | 裁剪起点 X（>= 0） |
| y | int | 二选一 | 裁剪起点 Y（>= 0） |
| w | int | 二选一 | 裁剪宽度（1..4096） |
| h | int | 二选一 | 裁剪高度（1..4096） |
| id | int | 二选一 | Gallery ID（索引模式） |
| token | string | 二选一 | Gallery token（索引模式） |
| index | int | 二选一 | 页索引 (0-indexed)（索引模式） |

**Response (200):**

- `Content-Type: image/webp`，`Cache-Control: private, max-age=3600`
- 裁剪后会去掉四周完全透明的内边距（源站把页面缩略图居中放入精灵图单元，留有透明边），返回的图片尺寸因此可能小于请求的 `w`/`h`，避免显示时出现白边。

**URL 安全限制（直接裁剪）:** 仅允许 `https`，主机后缀白名单 `hath.network`、`e-hentai.org`、`exhentai.org`、`ehgt.org`；阻止内网地址。

**Error Response:**

- `400`: 参数缺失/非法、URL 不在白名单、裁剪矩形超出精灵图范围、未提供 `url` 或 `id`+`token`
- `404`: 索引超出范围或该页无缩略图元数据
- `502`: 上游下载或裁剪失败

```json
{
  "error": "crop rectangle out of bounds: ..."
}
```

---

### 6. Homepage Gallery List

`GET /api/galleries`

**Query Parameters:**

| Name | Type | Required | Default | Description |
|------|------|----------|---------|-------------|
| page | int | no | `0` | 页码 (0-indexed) |
| seek | string | no | - | Jump/Seek: 定位到日期，如 `2020`、`2020-01` |
| jump | string | no | - | Jump/Seek: 相对偏移，如 `3d`、`1w`、`6m`、`1y` |
| tags | string | no | - | 逗号分隔的标签，如 `"female:yuri,full color"`，转换为 `tag:<tag>` |
| categories | string | no | - | 逗号分隔的分类，如 `"doujinshi,manga"` |
| min_pages | int | no | - | 最小页数 (>= 0) |
| max_pages | int | no | - | 最大页数 (>= 0) |
| min_rating | int | no | - | 最低评分: `2`, `3`, `4`, `5` |
| has_torrent | bool | no | `false` | 仅显示有种子的画廊 |
| include_expunged | bool | no | `false` | 包含已删除的画廊 |
| disable_language_filter | bool | no | `false` | 禁用语言自定义过滤器 |
| disable_uploader_filter | bool | no | `false` | 禁用上传者自定义过滤器 |
| disable_tag_filter | bool | no | `false` | 禁用标签自定义过滤器 |

**Response (200):**

```json
{
  "page": 0,
  "page_size": 25,
  "results": [
    {
      "id": 123456,
      "token": "abcdef1234",
      "title": "Gallery Title",
      "category": "doujinshi",
      "cover": "https://example.com/thumb.webp",
      "posted": "2024-01-01",
      "rating": 4.5,
      "url": "https://exhentai.org/g/123456/abcdef1234/",
      "tags": ["female:yuri"],
      "uploader": "uploader_name",
      "pages": 24,
      "domain": "exhentai.org"
    }
  ],
  "nav": {
    "prev": "1814200",
    "next": "1813761",
    "min_date": "2007-03-20",
    "max_date": "2026-10-01",
    "range_min": 0,
    "range_max": 0,
    "range_span": 2
  }
}
```

> `nav` 见「分页与列表加载 › Jump/Seek」。

---

### 7. Watched List

`GET /api/watched`

获取关注标签的画廊列表。

**Query Parameters:**

| Name | Type | Required | Default | Description |
|------|------|----------|---------|-------------|
| page | int | no | `0` | 页码 (0-indexed) |
| seek | string | no | - | Jump/Seek: 定位到日期，如 `2020`、`2020-01` |
| jump | string | no | - | Jump/Seek: 相对偏移，如 `3d`、`1w`、`6m`、`1y` |
| tags | string | no | - | 逗号分隔的标签，如 `"female:yuri,full color"`，转换为 `tag:<tag>` |
| categories | string | no | - | 逗号分隔的分类，如 `"doujinshi,manga"` |
| min_pages | int | no | - | 最小页数 (>= 0) |
| max_pages | int | no | - | 最大页数 (>= 0) |
| min_rating | int | no | - | 最低评分: `2`, `3`, `4`, `5` |
| has_torrent | bool | no | `false` | 仅显示有种子的画廊 |
| include_expunged | bool | no | `false` | 包含已删除的画廊 |
| disable_language_filter | bool | no | `false` | 禁用语言自定义过滤器 |
| disable_uploader_filter | bool | no | `false` | 禁用上传者自定义过滤器 |
| disable_tag_filter | bool | no | `false` | 禁用标签自定义过滤器 |

**Response (200):**

与 `/api/galleries` 格式相同（含 `nav`）。支持 `seek` / `jump` Jump/Seek 定位。

> **注意**: 如果未设置关注标签，返回空列表，且 `nav` 为零值。

---

### 8. Popular List

`GET /api/popular`

获取热门画廊列表。

**Query Parameters:**

| Name | Type | Required | Default | Description |
|------|------|----------|---------|-------------|
| page | int | no | `0` | 页码 (0-indexed) |

**Response (200):**

与 `/api/galleries` 格式相同（含 `nav`）。

> **注意**: ExHentai 的 popular 页面不支持翻页与 Jump/Seek，只有第一页有数据，`page > 0` 始终返回空，`nav` 为零值。

---

### 9. Cached Page Image

`GET /api/image-cache/page`

带 MinIO 缓存的阅读页图片代理。首次请求从 ExHentai 获取图片并缓存到 MinIO，后续相同 URL 直接从 MinIO 返回。live 版本见第 5 节 `/api/image/page`。

**Query Parameters:**

| Name | Type | Required | Description |
|------|------|----------|-------------|
| url | string | yes | 页面 URL (来自 `pages` 数组的 `page_url`) |

**Response:**

- 成功: 原始图片数据 (`Content-Type: image/jpeg`, `image/png`, `image/webp`, `image/gif`)
- Cache Hit: 直接从 MinIO **流式返回**（边读边转发，不整块缓冲到内存），不请求 ExHentai
- Cache Miss: 从 ExHentai 获取，写入 MinIO，返回图片
- 并发保护: 同一 URL 的并发 miss 只触发一次远程请求 (singleflight)

**Headers:**

```
Cache-Control: private, max-age=86400, immutable
```

**MinIO Cache:**

- Object Prefix: `images/`
- Cache Key: `images/<sha256(完整页面 URL)>`

**Error Responses:**

| Status Code | Description |
|-------------|-------------|
| 400 | Bad request (参数无效、URL 不合法) |
| 502 | 上游错误 (ExHentai 请求失败) |

> MinIO 未配置时不会返回 503，而是自动回落到 live 端点 `/api/image/page`。

**URL 安全限制:**

仅允许 `exhentai.org` 和 `e-hentai.org` 域名，阻止 localhost、RFC1918 私网地址、云 Metadata Service 等内部地址。

---

### 10. Cached Thumbnail Image

`GET /api/image-cache/thumbnail`

带 MinIO 缓存的封面缩略图代理。首次请求从 ExHentai 获取并缓存到 MinIO，后续相同 URL 直接从 MinIO 返回。live 版本见第 5 节 `/api/image/thumbnail`。

**Query Parameters:**

| Name | Type | Required | Description |
|------|------|----------|-------------|
| url | string | yes | 缩略图 URL (来自 `cover` / `thumbnail` 字段) |

**Response:**

- 成功: 原始图片数据 (`Content-Type: image/webp`, `image/jpeg`, `image/png`, `image/gif`)
- Cache Hit: 直接从 MinIO **流式返回**（边读边转发，不整块缓冲到内存），不请求 ExHentai
- Cache Miss: 从 ExHentai 获取，写入 MinIO，返回图片
- 并发保护: 同一 URL 的并发 miss 只触发一次远程请求 (singleflight)

**Headers:**

```
Cache-Control: private, max-age=86400, immutable
```

**MinIO Cache:**

- Object Prefix: `thumbnail/`
- Cache Key: `thumbnail/<sha256(完整缩略图 URL)>`
- 保存 Metadata: `Content-Type`、`Content-Length`、`x-amz-meta-source-url` (原始 URL)

**Error Responses:**

| Status Code | Description |
|-------------|-------------|
| 400 | Bad request (参数无效、URL 不合法) |
| 502 | 上游错误 (ExHentai 请求失败) |

> MinIO 未配置时不会返回 503，而是自动回落到 live 端点 `/api/image/thumbnail`。

**URL 安全限制:**

与 `/api/image/thumbnail` 相同，仅允许 `https://` 及缩略图域名白名单，阻止内网地址。

**前端使用方式:**

```html
<img src="/api/image-cache/thumbnail?url=https%3A%2F%2Fs.exhentai.org%2Fw%2F00%2F999%2F15582-3owak8q3.webp" />
```

---

### 11. Cached Page Thumbnail

`GET /api/image-cache/page-thumbnail`

带 MinIO 缓存的页面缩略图裁剪，寻址方式与 `/api/image/page-thumbnail` 相同（`url`+矩形 或 `id`+`token`+`index`）。

**行为:**

- **直接裁剪**：精灵图 MinIO read-through，Key 为 `sprite/<sha256(url)>`；裁剪结果持久化为 `crop/<sha256(url + x/y/w/h)>`，命中即直出，未命中才基于缓存精灵图裁剪一次并无损编码回写。同一精灵图的并发裁剪共享同一次解码，避免重复解码大图占用内存。
- **按索引**：几何优先取 `gallery_cache` 的 `pages[].thumbnail`；未命中时**订阅共享的 `/pages` 抓取流**（与上文 singleflight 合并同一条 walk），并发 index 请求共用一次上游抓取，walk 完成后自动把完整列表回填 `gallery_cache`。若 15 秒内 walk 尚未推进到该页，则回退为单页直抓（1~2 个文档），避免请求长时间挂起；图片本身仍走 MinIO read-through（sprite + 裁剪产物）。
- **过期精灵图自愈（按索引）**：命中缓存的几何但 sprite 返回 404（URL 过期）时，整条按索引流程（`galleryID:token:index`）合并执行：① 整份刷新 `gallery_cache`（刷新 walk 会清除该会话的 PAGES fetch cache）；② 重新解析，若 sprite URL 未变，改用单页直抓绕过共享 walk 取新 URL，并按 index 回填；③ 重试一次。并发请求共享同一次刷新、直抓与图片下载，因此过期后首个请求即返回 200，而非 502。

**Headers:**

```
Cache-Control: private, max-age=86400, immutable
```

**Error Responses:**

| Status Code | Description |
|-------------|-------------|
| 400 | 参数缺失/非法、URL 不在白名单、裁剪越界 |
| 404 | 索引超出范围或该页无缩略图元数据 |
| 502 | 上游抓取或裁剪失败 |

> MinIO 未配置时不会返回 503，而是自动回落到 live 端点 `/api/image/page-thumbnail`。

---

### 12. Bookshelf List

`GET /api/bookshelf`

获取书架列表，按最近活跃时间（`updated_at`）倒序排列。`updated_at` 在加入书架时写入，之后每次保存阅读进度时刷新（仅对已在书架中的条目生效）。

> 书架表只保存 `(id, token)` 引用；`title` / `title_jpn` / `category` / `thumbnail` / `pages` 等元数据在返回时从 `gallery_cache` 关联读取，因此始终反映最新已知上游数据（若没有对应的缓存行，这些字段为空/零值）。

**Query Parameters:**

| Name | Type | Required | Default | Description |
|------|------|----------|---------|-------------|
| page | int | no | `0` | 页码 (0-indexed) |

**Response (200):**

```json
{
  "page": 0,
  "page_size": 25,
  "total": 100,
  "total_pages": 4,
  "results": [
    {
      "id": 123456,
      "token": "abcdef1234",
      "title": "Gallery Title",
      "title_jpn": "タイトル",
      "category": "doujinshi",
      "thumbnail": "https://example.com/thumb.webp",
      "pages": 24,
      "created_at": "2026-08-29T10:00:00Z",
      "updated_at": "2026-08-29T10:00:00Z",
      "reading": {
        "gallery_id": 123456,
        "token": "abcdef1234",
        "current_page": 10,
        "progress": 0.416,
        "completed": false,
        "created_at": "2026-08-29T10:00:00Z",
        "updated_at": "2026-08-29T12:00:00Z"
      }
    }
  ]
}
```

> **注意**: `reading` 字段仅在存在阅读进度时出现。

---

### 13. Add to Bookshelf

`POST /api/bookshelf/:id/:token`

将 Gallery 加入书架。首次添加时会获取 Gallery 基本信息并写入 `gallery_cache`（书架表本身只保存 `(id, token)` 引用）。重复添加幂等，不会产生重复数据。

支持离线收藏：当 ExHentai 不可达时，若 `gallery_cache` 中已有该 Gallery 的快照（例如之前浏览/下拉过），则使用缓存元数据完成添加，响应中 `offline` 为 `true`；若既无法访问 ExHentai 也没有缓存，则返回 502。

**Path Parameters:**

| Name | Type | Description |
|------|------|-------------|
| id | int | Gallery ID |
| token | string | Gallery token |

**Response (200):**

```json
{
  "success": true,
  "in_bookshelf": true,
  "offline": true
}
```

> `offline` 仅在离线回退成功时出现（`omitempty`）。

**Error Responses:**

| Status Code | Description |
|-------------|-------------|
| 400 | Gallery ID 或 token 无效 |
| 502 | ExHentai API 请求失败且无可用缓存快照 |

---

### 14. Remove from Bookshelf

`DELETE /api/bookshelf/:id/:token`

从书架移除 Gallery。不会删除阅读进度。

**Path Parameters:**

| Name | Type | Description |
|------|------|-------------|
| id | int | Gallery ID |
| token | string | Gallery token |

**Response (200):**

```json
{
  "success": true,
  "in_bookshelf": false
}
```

---

### 15. Bookshelf Status

`GET /api/bookshelf/:id/:token/status`

查询 Gallery 是否在书架中。

**Path Parameters:**

| Name | Type | Description |
|------|------|-------------|
| id | int | Gallery ID |
| token | string | Gallery token |

**Response (200) - 在书架中:**

```json
{
  "in_bookshelf": true,
  "created_at": "2026-08-29T10:00:00Z"
}
```

**Response (200) - 不在书架中:**

```json
{
  "in_bookshelf": false
}
```

---

### 16. Get Reading Progress

`GET /api/progress/:id/:token`

获取 Gallery 的阅读进度。不存在时返回零值。

**Path Parameters:**

| Name | Type | Description |
|------|------|-------------|
| id | int | Gallery ID |
| token | string | Gallery token |

**Response (200):**

```json
{
  "gallery_id": 123456,
  "token": "abcdef1234",
  "current_page": 10,
  "progress": 0.416,
  "completed": false,
  "created_at": "2026-08-29T10:00:00Z",
  "updated_at": "2026-08-29T12:00:00Z"
}
```

> 无阅读记录时 `created_at` 和 `updated_at` 为 `null`。

---

### 17. Update Reading Progress

`PUT /api/progress/:id/:token`

更新 Gallery 的阅读进度。首次保存自动设置 `created_at`，后续更新只修改 `updated_at`。若该 Gallery 在书架中，同时会刷新书架条目的 `updated_at`（书架据此排序；不在书架时无影响）。

**Path Parameters:**

| Name | Type | Description |
|------|------|-------------|
| id | int | Gallery ID |
| token | string | Gallery token |

**Request Body:**

```json
{
  "current_page": 10,
  "progress": 0.416,
  "completed": false
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| current_page | int | yes | 当前阅读页码 (≥ 0) |
| progress | float | yes | 阅读进度 (0.0 ~ 1.0) |
| completed | bool | yes | 是否读完。设为 `true` 时 `progress` 自动设为 `1` |

> 阅读记录只保存进度本身（`current_page`/`progress`/`completed`/`created_at`/`updated_at`）。「最近阅读」所需的元数据来自 `gallery_cache`（见文末「离线缓存」）。

**Response (200):**

```json
{
  "gallery_id": 123456,
  "token": "abcdef1234",
  "current_page": 10,
  "progress": 0.416,
  "completed": false,
  "created_at": "2026-08-29T10:00:00Z",
  "updated_at": "2026-08-29T12:00:00Z"
}
```

**Error Responses:**

| Status Code | Description |
|-------------|-------------|
| 400 | `current_page < 0` 或 `progress` 不在 0~1 范围内 |

---

### 18. Recently Read

`GET /api/recently-read`

获取最近阅读的 Gallery 列表，按最后阅读时间倒序排列，每页 25 条。

不依赖书架，即使 Gallery 已从书架移除，只要存在阅读记录仍会显示。

**Query Parameters:**

| Name | Type | Required | Default | Description |
|------|------|----------|---------|-------------|
| page | int | no | `0` | 页码 (0-indexed) |

**Validation Rules:**

- `page` 必须 >= 0
- 无效参数返回 HTTP 400

**示例:**

```http
GET /api/recently-read?page=0
```

返回第 1 ~ 25 条记录。

```http
GET /api/recently-read?page=1
```

返回第 26 ~ 50 条记录。

不传 `page` 等价于 `page=0`。

**Response (200):**

```json
{
  "page": 0,
  "page_size": 25,
  "total": 100,
  "total_pages": 4,
  "results": [
    {
      "id": 123456,
      "token": "abcdef1234",
      "title": "Gallery Title",
      "title_jpn": "タイトル",
      "category": "doujinshi",
      "thumbnail": "https://example.com/thumb.webp",
      "pages": 24,
      "reading": {
        "gallery_id": 123456,
        "token": "abcdef1234",
        "current_page": 10,
        "progress": 0.416,
        "completed": false,
        "created_at": "2026-08-29T10:00:00Z",
        "updated_at": "2026-08-29T12:00:00Z"
      }
    }
  ]
}
```

| Field | Type | Description |
|-------|------|-------------|
| page | int | 当前页码 (0-indexed) |
| page_size | int | 实际返回条数（通常 25，末页可能更少） |
| total | int | 阅读记录总数 |
| total_pages | int | 总页数，`total = 0` 时为 `0` |
| results | array | 当前页的最近阅读记录 |

> 元数据来自 `gallery_cache`（按 `(id, token)` 关联）：在线端点成功、加入书架预取或历史回填会把元数据写入缓存。若某条阅读记录没有对应的缓存行，`title`、`title_jpn`、`category`、`thumbnail`、`pages` 会为空字符串/零值。

**Error Responses:**

| Status Code | Description |
|-------------|-------------|
| 400 | `page < 0`，响应体 `{"error": "invalid page"}` |

---

### 19. Cleanup Reading Progress

`POST /api/reading-progress/cleanup`

主动清理阅读记录。只有调用本 API 才会删除阅读记录，其他 API（如 `/api/recently-read`）不会触发自动清理。

**Query Parameters:**

| Name | Type | Required | Default | Description |
|------|------|----------|---------|-------------|
| days | int | no | `30` | 清理 N 天以前的阅读记录；`0` 表示删除全部 |

**示例:**

```http
POST /api/reading-progress/cleanup
```

默认清理 30 天以前。

```http
POST /api/reading-progress/cleanup?days=7
```

清理 7 天以前。

```http
POST /api/reading-progress/cleanup?days=0
```

删除全部阅读记录。

**Response (200):**

```json
{
  "days": 30,
  "deleted": 12
}
```

| Field | Type | Description |
|-------|------|-------------|
| days | int | 本次实际使用的清理天数 |
| deleted | int | 实际删除的阅读记录数量 |

**Error Responses:**

| Status Code | Description |
|-------------|-------------|
| 400 | `days` 不是非负整数（如 `days=-1` 或 `days=abc`） |
| 500 | 数据库错误 |

> 只删除 `reading_progress`，不影响 Bookshelf / Gallery / MinIO 缓存。

### 20. Prefill Start（创建离线下载任务）

`POST /api/prefill`

创建后台预填充任务：服务端按 `urls` 顺序**逐页串行**抓取页面图片并写入 MinIO 缓存（仅当图片缓存启用），响应中不包含任何图片数据。启用 ZIP 归档存储时，任务在抓取完成后还会**流式生成 ZIP 并上传到归档对象存储**（详见「26. Prefill ZIP」），成功后 `archive_ready=true`。任务由全局单 worker 严格排队执行（同一时刻只有一个任务、一次只抓一页）。进度通过轮询 `GET /api/prefill/:id` 获取。

**Request Body (JSON):**

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| urls | string[] | yes | 页面 URL 列表（顺序即抓取顺序），1~2000 个，必须为 `exhentai.org` / `e-hentai.org` |
| gallery_id | int | no | 画廊 ID（与 token 一起用于去重） |
| token | string | no | 画廊 token |
| title | string | no | 任务显示标题 |

去重规则：相同 `gallery_id` + `token` 已存在 `queued`/`running` 任务时，直接返回该任务（`200`），不重复创建；否则创建新任务（`202`）。

离线下载：前端获取页面列表时会优先请求在线接口，失败或浏览器离线时回退到 `GET /api/gallery-cache/:id/:token/pages`，因此只要本地缓存过页面列表即可在 ExHentai 不可达时排队下载任务。任务按顺序重试抓取；已在 MinIO 缓存的页面直接命中，未缓存的页面抓取失败会计入 `errors`。

**示例:**

```http
POST /api/prefill
Content-Type: application/json

{
  "gallery_id": 3138775,
  "token": "30b0285f9b",
  "title": "Test Gallery",
  "urls": [
    "https://exhentai.org/s/abc/3138775-1",
    "https://exhentai.org/s/def/3138775-2"
  ]
}
```

**Response (202 创建 / 200 去重命中):**

```json
{
  "id": "8f9fa365-bc81-4296-a9cd-8a9f5e0715b9",
  "gallery_id": 3138775,
  "token": "30b0285f9b",
  "title": "Test Gallery",
  "status": "queued",
  "total": 2,
  "progress": null,
  "failed_count": 0,
  "errors": [],
  "created_at": "2026-09-28T06:00:00Z",
  "updated_at": "2026-09-28T06:00:00Z",
  "finished_at": null
}
```

**PrefillJob 对象（以下 Prefill 接口共用）:**

| Field | Type | Description |
|-------|------|-------------|
| id | string | 任务 ID（UUID，`GET`/`POST`/`DELETE` 的 `:id` 路径参数即此值） |
| gallery_id | int \| null | 画廊 ID（可空） |
| token | string | 画廊 token |
| title | string | 任务标题 |
| status | string | `queued` / `running` / `completed` / `cancelled` / `failed` |
| total | int | 页面总数（= `urls` 长度） |
| progress | object \| null | 仅本进程内 `running` 时存在：`{done, cached, fetched}`。纯内存计数、不落库（图片缓存约 30 天过期，落库的进度会失真）；其余状态为 `null` |
| failed_count | int | 抓取失败的页数 |
| errors | array | 至多 20 条 `{index, url, error}` |
| archive_ready | bool | ZIP 是否已生成并上传到归档对象存储（`ZIP_ENABLED=true` 且上传成功时为 `true`） |
| created_at | string | 创建时间（RFC3339） |
| updated_at | string | 更新时间（RFC3339） |
| finished_at | string \| null | 结束时间（RFC3339），未结束为 `null` |

进程重启时，数据库中 `queued`/`running` 的任务会自动重新排队继续执行；失败页会在下载 ZIP 时按需补抓。

**Error Responses:**

| Status Code | Description |
|-------------|-------------|
| 400 | body 无效 / `urls` 为空 / 超过 2000 个 / URL 非法（域名或 scheme 不允许） |
| 503 | 数据库未配置，或图片缓存与 ZIP 归档存储均未配置 |

---

### 21. Prefill List（任务列表）

`GET /api/prefill`

按创建时间倒序返回最近 200 个任务。

**Response (200):**

```json
{
  "jobs": [ /* PrefillJob 数组，最新在前 */ ]
}
```

---

### 22. Prefill Get（查询单个任务）

`GET /api/prefill/:id`

返回单个 `PrefillJob` 快照，用于轮询进度。`running` 时包含 `progress`。

**Error Responses:** `400` 非法 id、`404` 不存在。

---

### 23. Prefill Cancel（取消任务）

`POST /api/prefill/:id/cancel`

取消 `queued` 或 `running` 任务。取消在响应中立即生效（状态 CAS 翻转为 `cancelled` 并写入 `finished_at`），正在抓取的 worker 随后停止。

**Response (200):** 取消后的 `PrefillJob`。

**Error Responses:**

| Status Code | Description |
|-------------|-------------|
| 400 | 非法 id |
| 404 | 不存在 |
| 409 | 任务已 `completed`/`failed`（已 `cancelled` 幂等返回 200） |

---

### 24. Prefill Delete（删除任务记录）

`DELETE /api/prefill/:id`

只删除已结束（`completed` / `cancelled` / `failed`）的任务记录。

**Response (200):**

```json
{ "deleted": 1 }
```

**Error Responses:** `409` 任务仍在排队/运行（先取消）、`404` 不存在、`400` 非法 id。

---

### 25. Prefill Cleanup（批量清理任务记录）

`POST /api/prefill/cleanup`

批量删除已结束的任务记录，进行中的任务永远不会被清理。

**Query Parameters:**

| Name | Type | Required | Default | Description |
|------|------|----------|---------|-------------|
| days | int | no | `30` | 删除 N 天以前结束的记录；`0` 表示删除全部已结束记录 |

**Response (200):**

```json
{ "days": 30, "deleted": 12 }
```

**Error Responses:** `400`（`days` 为负数或非整数）、`500` 数据库错误。

---

### 26. Prefill ZIP（流式下载 ZIP）

`GET /api/prefill/:id/zip`

返回 `application/zip`。存在已入库归档（`archive_ready=true`）时：

- `ZIP_PRESIGN_DOWNLOAD=false`（默认）：从归档对象存储流式回源（`Content-Length` 已知）；
- `ZIP_PRESIGN_DOWNLOAD=true`：`302` 跳转到对象存储的签名 URL（`Location`），浏览器直接向存储拉取，后端不中转字节。

归档未就绪时即时打包，边读边写出，不在内存中组装完整压缩包。条目按页面顺序命名为 `001.jpg` / `002.png` / …（扩展名由图片 Content-Type 决定）。

- 缓存命中：直接从 MinIO 读出写入 ZIP；
- 缓存缺失：即时抓取补全（经 singleflight 去重，不排队在 worker 后面）；
- 缺失且抓取失败的页会被跳过（ZIP 中少一个条目，并追加 `_missing.txt`）。

**Headers（流式回源 / 即时打包）:**

```http
Content-Type: application/zip
Content-Disposition: attachment; filename="..."; filename*=UTF-8''...
Cache-Control: no-store
```

**签名 URL 直下：** 响应为 `302 Found`，`Location` 指向带 `X-Amz-*` 签名与 `response-content-disposition` 覆盖的存储 URL（有效期 `ZIP_PRESIGN_EXPIRY`）。

**HEAD `/api/prefill/:id/zip`:** 探测 ZIP 是否就绪，不返回正文（前端在下载前调用）。状态码与 GET 相同。

**Error Responses:** `404` 不存在、`400` 非法 id、`503` 数据库未配置，或图片缓存与 ZIP 归档存储均未配置。

---

### 27. Dev Tools（默认关闭）

仅当 `MANGA_READER_DEV_TOOLS=true` 时注册；生产默认不启用，路由不存在（`404`）。

`GET /api/dev/upstream-down` / `PUT /api/dev/upstream-down`

运行时开关，模拟 ExHentai 不可用，用于验证前端离线回退（书架 / 阅读历史 / 阅读器 / 下载）。开启后，依赖上游的端点（`/api/gallery/:id/:token` 与 `/details` `/pages` `/torrents` `/torrents/:gtid/{info,download}`、`/api/galleries`、`/api/search`、`/api/watched`、`/api/popular`）返回 `502 {"error":"simulated upstream outage"}`；本地缓存与数据库端点（`/api/gallery-cache/*`、`/api/bookshelf*`、`/api/progress*`、`/api/recently-read`、`/api/image-cache/*`）不受影响。

**Request (PUT):**

```json
{ "down": true }
```

**Response (GET / PUT，200):**

```json
{ "down": true }
```

**Error Responses:** `400` 请求体不是 `{"down": bool}`、`404` 未启用 dev tools。

---

### 28. Data Sync（数据同步）

多实例双向同步阅读进度、书架与画廊缓存。同步范围：`reading_progress`、`bookshelf`、`gallery_cache`（settings 不同步）。

架构：所有连接均由桌面端 / 客户端主动发起（`POST /api/sync/push` 推送 + `GET /api/sync/events` SSE 监听），服务端不反向连接客户端。本地变更写入 `sync_change` outbox 表（自增 `id` 即游标），由后台引擎合并推送；远端变更应用到本地后通过本地 SSE（`GET /api/events/changes`）通知前端刷新。

合并语义：按行 LWW（比较 `updated_at`，相等跳过保证幂等、防回声）；删除使用 tombstone；应用远端变更不再写入 outbox。`gallery_cache` 行在 LWW 胜出时按字段合并（空值不覆盖），镜像本地 upsert 语义。

**同步实体：**

| entity | 说明 | key |
|--------|------|-----|
| `reading_progress` | 阅读进度 | `gallery_id` + `token` |
| `bookshelf` | 书架收藏 | `gallery_id` + `token` |
| `gallery_cache` | 画廊元数据/页面/缩略图 | `gallery_id` + `token` |

**客户端配置（无鉴权，与全站一致）：**

`GET /api/sync/config`

```json
{ "enabled": true, "server_url": "https://server.example.com", "token": "********" }
```

`PUT /api/sync/config` — 部分更新；`token` 传 `********` 保持原值，传空串清除：

```json
{ "enabled": true, "server_url": "https://server.example.com", "token": "my-secret" }
```

响应同 GET（脱敏）。设置 `enabled` 会即时启停后台同步引擎；`server_url` 实际变化时自动重置同步状态（`cursor`、`last_pushed_id`、引导标记、`last_sync_at`、`last_error`），下次交换对新对端重新全量快照。

`GET /api/sync/status`

```json
{
  "enabled": true,
  "configured": true,
  "server_url": "https://server.example.com",
  "sse_connected": true,
  "last_sync_at": "2026-01-01T00:00:00Z",
  "last_error": "",
  "cursor": 12,
  "last_pushed_id": 4,
  "pending": 0
}
```

`POST /api/sync/resync` — 手动全量同步：清空客户端同步游标 / outbox 水位 / 引导标记并立即唤醒引擎，下一次 push 重新执行一次双向全量快照（本端全量上传 + 对端全量拉取）。用于长时间断连、对端数据库重建或两端已经不一致时的修复；与普通同步一样按行 LWW 合并，不会清空任一端的数据。

```json
{ "ok": true }
```

未配置同步（`enabled` 为 false、缺少 `server_url` 或 token）时返回 `409`。

**用户级同步 Key（用户 JWT，当前登录账号）：**

- `GET /api/sync/keys` — 列出当前账号的同步 Key（含 `name`、`key_prefix`、`expires_at`、`last_used_at`、`status`）。
- `POST /api/sync/keys` — 为当前账号创建 Key；明文 `key` 只在响应中出现一次。请求体可选：
  ```json
  { "name": "desktop-home", "expires_in_days": 30 }
  ```
  `name` 最长 100 字符；`expires_in_days` 为 1–3650；也可用 `expires_at`（RFC 3339，必须晚于当前时间）指定绝对到期时间，两者同时提供时以 `expires_in_days` 为准；都不提供则永不过期。
- `POST /api/sync/keys/:id/rotate` — 轮换：生成一把新 Key 并删除旧 Key（新 Key 沿用名称；原有效期仍在未来则沿用，否则不过期）。
- `DELETE /api/sync/keys/:id` — 删除当前账号的 Key，立即失效。

用户级 Key 用于“一个 Key 只同步一个账号”：持有该 Key 的对端推送的私有数据全部归属到 Key 的账号，拉取时也只返回该账号的私有数据（`gallery_cache` 为公共元数据，双方共享）。两端不需要相同用户名或相同用户 UUID。创建 Key 需要本实例启用同步宿主（`MANGA_READER_SYNC_ENABLED=true`），否则返回 `409`。

**本地事件流（供前端刷新，用户 JWT）：**

`GET /api/events/changes` — SSE，连接后立即推送 `data: {}`；本地任意同步数据变更（含远端应用）再推 `data: {}`。该路径由 Gin 直接流式写出（无反代缓冲，`WriteTimeout` 未设置）。

**宿主端点（`MANGA_READER_SYNC_ENABLED=true` 时注册）：**

鉴权：`Authorization: Bearer <用户级同步 Key>`。中间件解析 Key 的 SHA-256 哈希、校验用户状态和 key 状态；失败返回 `401`。用户 JWT 不能访问这些端点。私有变更强制归属到 Key 的账号，并且只返回该账号的变更（`gallery_cache` 双方共享）。

`POST /api/sync/push` — 一步推 + 拉。请求：

```json
{
  "request_id": "optional-correlation-id",
  "cursor": 12,
  "snapshot": false,
  "changes": [
    { "entity": "reading_progress", "gallery_id": 100, "token": "abc", "op": "upsert",
      "row": { "gallery_id": 100, "token": "abc", "current_page": 5, "progress": 0.5,
               "completed": false, "created_at": "...", "updated_at": "..." } },
    { "entity": "bookshelf", "gallery_id": 200, "token": "def", "op": "delete",
      "deleted_at": "..." }
  ]
}
```

- `cursor == 0 && snapshot == true`：返回全量快照（首次引导），并附带 outbox 中尚未送达的删除 tombstone，避免首次同步把对端已删除的行重新复活。
- `cursor`：调用方已持有的 outbox 游标，响应会裁剪 `id <= cursor` 的 outbox。

响应：

```json
{ "cursor": 15, "changes": [ ... ], "applied": 3, "skipped": 1 }
```

- `applied`：LWW 胜出并落库的远端行数；`skipped`：过期、回声或无法归属而跳过。
- `cursor`：当前 outbox 最大 id，调用方**无条件采纳**（服务端重置时可回退）。
- 账号归属：私有变更统一写入 Key 绑定的账号，请求里的 `user_id` 不会扩大或改变范围；客户端只拉取该账号的数据。

`GET /api/sync/events` — 宿主 SSE。连接后推送 `data: {"cursor": N}`；此后每次 outbox 新增推送 `data: {"cursor": M}`（`M > N`）。客户端收到后延迟去抖（2s）执行 push 循环，心跳间隔 25s，断线指数退避（1s→60s），并有 60s 轮询兜底。

**示例：**

```bash
# 在服务端「数据同步」页为当前账号创建同步 Key 后：
curl -X PUT http://localhost:8080/api/sync/config -H 'Content-Type: application/json' \
  -d '{"enabled":true,"server_url":"http://server:8080","token":"mrk_..."}'

# 手动推 + 拉（用户级同步 Key）
curl -X POST http://server:8080/api/sync/push \
  -H 'Authorization: Bearer mrk_...' \
  -H 'Content-Type: application/json' \
  -d '{"cursor":0,"snapshot":true,"changes":[]}'

# 监听远端变更
curl -N http://server:8080/api/sync/events -H 'Authorization: Bearer mrk_...'
```

同步请求的 `request_id` 会写入审计日志；数据合并仍按行 LWW 幂等。API Key 明文只在创建/轮换时返回一次，错误日志不记录完整 Key。

**Error Responses:** `400` 配置无效、`401` Key 无效/过期/用户禁用、`404` 宿主端点未启用。

---

### 29. Metrics（Prometheus）

`GET /metrics` — Prometheus 文本格式（`Content-Type: text/plain; version=0.0.4`）。两种访问方式：① 未配置任何凭证时仅允许回环地址；② 配置 `MANGA_READER_METRICS_TOKEN` 后携带 `Authorization: Bearer <token>` 或 `X-Metrics-Token`。用户 JWT 与同步 Key 始终被拒绝。`GET /healthz` 返回存活状态，`GET /readyz` 检查数据库连接，两者都只返回最小状态信息。

缓存命中率相关计数器（完整指标列表见根 README「可观测性」）：

| 指标 | 标签 | 说明 |
|------|------|------|
| `image_cache_requests_total` | `kind` = page_image / thumbnail / sprite，`result` = hit / miss | MinIO 图片缓存（`/api/image-cache/*`）查找 |
| `gallery_cache_requests_total` | `kind` = gallery / details / pages / page_thumb，`result` = hit / miss | `gallery_cache` 读通端点（`/api/gallery-cache/*`）与页面缩略图索引解析 |

计数口径：每次缓存 `Get` 查找计一次（hit 或 miss，读取错误不计）；gallery 缓存按端点实际命中条件判定（details 需已抓取详情、pages 需有页面列表）；sprite 的外层预检与 singleflight 内复检各计一次；离线兜底（书架）与批量装载（最近阅读）不计入。

Hit rate 不存 gauge，用 PromQL 计算：

```promql
sum(rate(image_cache_requests_total{result="hit"}[5m]))
  /
sum(rate(image_cache_requests_total[5m]))
```

**Error Responses:** `401` Metrics Token 缺失或错误；未配置 Token 且来源不是回环地址时返回 `403`。

---

### 30. Tag Settings（标签喜好）

标签喜好用于在前端把标签标成蓝色（喜欢）或红色（不喜欢），语义对齐 ExHentai 的 My Tags 高亮。数据存于 `tag_preference` 表，一行一个标签（`namespace:name`），**本应用内只影响显示与排序、不过滤列表**；同步到源站后，源站自身会按其原生语义过滤（不喜欢 = Hidden）。

每条规则带 `weight`（排序权重，对齐源站 My Tags weight）：

- 取值 `weight ∈ [-999, 999]`，`like` 默认 `10`、`dislike` 默认 `-10`
- 符号与 `action` 无关（允许 `like` + 负权重、`dislike` + 正权重）；仅用于排序（`|weight|` 大者靠前），不影响本应用内的过滤

#### GET `/api/tag-settings`

返回全部规则，按 `tag` 升序。

**Response (200):**

```json
{
  "tags": [
    { "tag": "female:yuri", "action": "like", "weight": 10 },
    { "tag": "tag:netorare", "action": "dislike", "weight": -10 }
  ]
}
```

`action` 取值：`like`（蓝）/ `dislike`（红）。

#### PUT `/api/tag-settings`

**全量替换**：body 为完整规则列表，服务端先归一化（trim + 转小写）、补默认权重并校验取值范围（±999）、按 `tag` 去重（后出现的完整规则覆盖先出现的），再在事务内清空旧数据并写入新列表。`tags: []` 清空全部规则。

**Request Body:**

```json
{
  "tags": [
    { "tag": "Female:Yuri ", "action": "like" },
    { "tag": "female:ntr", "action": "dislike", "weight": -50 },
    { "tag": "artist:someone", "action": "like", "weight": 0 }
  ]
}
```

`weight` 可省略（按 `action` 默认 ±10）；显式 `0` 会被保留。

**Response (200):** 与 GET 相同结构，返回归一化、去重并按 `tag` 升序排列后的最终列表。

**Error Responses:** `400`（非法 JSON、`tag` 为空、`action` 非 `like`/`dislike`、`weight` 超出 ±999、超过 100 条）、`500` 数据库错误。校验失败时不写入任何数据。

#### POST `/api/tag-settings/sync`

**完整同步（三路合并）**：以 `tag_sync_baseline` 表为“上次同步时的源站快照”，对 `本地规则 / 基线 / 源站 My Tags` 做三路合并，**默认拉取源站的变更**，同时把本地变更推送到源站（需要当前用户已配置有效 Cookie）：

- **双方一致**（含同时不存在）→ 不动，基线收敛到一致状态（双方都不存在时基线行删除）
- **仅本地变更**（相对基线；“不存在”也算变更）→ 推送源站：
  - 新增：表单 `usertag_action=add`；更新：`s.exhentai.org/api.php` `setusertag`
  - **本地删除**（基线有、本地无、源站未变）：仅当 `confirm_deletes: true` 或该删除已在冲突中被“保留本地”确认时才执行批量删除（`usertag_action=mass`），否则只出现在 `pending_deletes` 里等客户端确认
- **仅源站变更** → **拉取**：导入/更新本地规则；源站已删则同步删除本地规则（拉取不写源站，也无需确认）
- **双方都变更** → **冲突**：该标签不动（本地、源站、基线均保持原样），作为 `conflicts` 返回，由客户端弹窗让用户选择保留哪边：
  - `conflict_resolution: "remote"`（保留源站）→ 拉取源站值
  - `conflict_resolution: "local"`（保留本地）→ 推送本地值（含删除，视为已确认，无需 `confirm_deletes`）
  - 省略 → 只报告冲突，其余非冲突标签仍正常同步

首次运行（基线为空）：源站独有 → 全部导入本地；本地独有 → 推送源站；两边都有且不一致 → 冲突。源站行归一化：`Hidden → dislike`、`Watched → like`、两者皆无 → `weight<0 ? dislike : like`，weight 截断到 ±999（符号原样保留，与 action 无关），源站自定义色不参与比较。合并的拉取与基线更新在同一事务内完成；推送成功才把基线收敛到推送值（失败保留源站原值以便下次重试）。

字段映射（对齐源站原生语义）：`like → tagwatch=1, taghide=0`；`dislike → tagwatch=0, taghide=1`；`weight` 原样传递（不做符号修正）；`tagcolor` 恒传空（让源站自己套默认蓝/红，同时会清掉源站上的自定义色）。

同步串行执行、写操作间歇 150ms；单条失败不中断其余条目。

**Request Body（可选）:**

```json
{ "confirm_deletes": false, "conflict_resolution": "remote" }
```

- `confirm_deletes`：确认执行 `pending_deletes` 里的源站删除（默认 `false`）
- `conflict_resolution`：`"remote"` / `"local"`，一次性解决本次返回的全部冲突（省略则不解决）；其他值 → `400`

**Response (200):**

```json
{
  "added": 1,
  "updated": 1,
  "deleted": 0,
  "pulled": 3,
  "unchanged": 96,
  "pending_deletes": ["male:males only"],
  "conflicts": [
    {
      "tag": "male:gender change",
      "local": { "tag": "male:gender change", "action": "dislike", "weight": -25 },
      "remote": { "tag": "male:gender change", "action": "like", "weight": 6 }
    }
  ],
  "failed": [{ "tag": "artist:x", "error": "api error: ..." }],
  "tags": [
    { "tag": "female:yuri", "action": "like", "weight": 10 }
  ]
}
```

- `pulled`：本次从源站拉取到本地的条数（导入 + 更新 + 删除）
- `conflicts[].local` / `.remote`：`null` 表示该侧已删除此标签；冲突未解决时对应标签不会被写入任何一侧
- `tags`：合并后的**完整本地规则列表**（按 `tag` 升序），客户端可直接用它覆盖本地缓存

**Error Responses:** `502`（拿不到源站 `/mytags` 页面或未配置上游客户端）、`400` 非法 JSON 或 `conflict_resolution` 取值非法。并发同步在服务端串行化。

---

## 缓存（gallery-cache，无 TTL + read-through）

后端缓存**没有 TTL**：`gallery_cache` 一旦写入即被永久信任，命中直接返回，不再按时间回源。

- **在线端点**（`/api/gallery/:id/:token`、`/details`、`/pages`）：**每次回源上游，只读不写缓存**。`/pages` 以 NDJSON 流式返回。
- **缓存端点**（`/api/gallery-cache/*`）：**read-through** —— 命中直接返回；未命中则回源，**完整成功**时回填（`/pages` 只有整份列表抓取成功才写入，失败绝不写入部分数据）。在线端点在回源失败时返回 502，不再自行回退到缓存。
- 前端在请求在线端点时用缓存端点做**占位**：命中缓存先渲染，在线结果到达后替换。

### Cached Gallery

`GET /api/gallery-cache/:id/:token`

read-through：命中返回缓存的元数据快照；未命中回源并回填，响应结构与 `/api/gallery/:id/:token` 相同。

### Cached Gallery Details

`GET /api/gallery-cache/:id/:token/details`

read-through：命中返回缓存的详情快照；未命中回源并回填。响应结构与 `/api/gallery/:id/:token/details` 相同；`domain`/`parent`/`visible` 等未缓存字段返回零值。

### Cached Gallery Pages

`GET /api/gallery-cache/:id/:token/pages`

read-through，**流式 NDJSON**，与在线 `/pages` 格式一致：命中时回放缓存的 `meta`/`page`/`done` 行；未命中时流式回源并在完整成功后回填。

- 响应头 `Cache-Control: no-store`（反向代理不应缓存）
- 命中后会在后台异步校验上游 `.gpc` 总页数（SWR）：页数变化时整份替换缓存

### 缓存写入与刷新时机

- 缓存端点 miss 时完整成功后整份替换 `pages` + `thumbnails`（允许缩短）
- 图片永久失败（旧 page URL 失效，含页面响应的非 200，如 404）时，从 URL 解析 `gallery_id`，按 `gallery_id` 反查 token，后台整份刷新；5xx 视为瞬态不触发
- 缓存精灵图 404（URL 过期）时，在该次 `/api/image-cache/page-thumbnail` 请求内整份刷新 + 单页直抓新 URL 并重试（见第 11 节）
- 缓存 `/pages` 命中后后台比对 `.gpc` 总页数，变化时整份替换
- 单页缩略图几何缺失 / 解析超时直抓时，按 index 稀疏补洞
- `POST /api/bookshelf/:id/:token` 成功后后台异步预取元数据、详情与页面列表（页面列表同样仅在完整成功时写入）

缓存采用「非空优先」策略：元数据的非空字段覆盖旧值、空值不覆盖；页面 URL 与缩略图几何按索引合并（非空条目覆盖、空条目保留、列表不缩短）；页数变化时改为整份替换。`*_fetched_at` 仅作观测写入，不参与命中/刷新判定。

图片本身由 `/api/image-cache/*` 图片代理提供（MinIO 缓存，见第 9-11 节），离线可读的前提是对应页面图片此前已被浏览或下载过。

清理：当某条缓存既不在书架也不在阅读记录中时，会随「书架移除」「清理阅读记录」以及服务启动时被删除。

---

## Error Responses

所有错误响应格式：

```json
{
  "error": "error message"
}
```

| Status Code | Description |
|-------------|-------------|
| 400 | Bad request (参数无效) |
| 404 | Resource not found |
| 409 | Conflict (任务状态不允许该操作) |
| 500 | Internal server error |
| 502 | Upstream error (ExHentai API 或抓取失败) |
| 503 | Service unavailable (依赖未配置) |
