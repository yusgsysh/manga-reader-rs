# Frontend

React 19 + Vite + TypeScript SPA, built with Bun. It is embedded into the Rust
binary at release time; there is no separate frontend container.

## Commands

```bash
cd frontend
bun install
bun run dev        # VITE_API_BASE_URL, default http://localhost:8080
bun run lint       # oxlint
bun run test       # vitest
bun run build      # tsc -b && vite build
bun run db:update  # refresh the committed tag-translation snapshot (network)
```

`public/db.text.js` is a snapshot of the EhTagTranslation database, which
upstream rebuilds about daily. The Docker build refreshes it at build time
(`TAG_DB_REV` keys the layer to the build date) and falls back to the committed
snapshot when the download fails, so a release never blocks on GitHub. Committing
a refreshed snapshot is still worthwhile: it is what a failed download ships, and
it is what `bun run dev` / `bun run build` use locally.

E2E (Playwright, no real backend; `e2e/mock-server.mjs` serves the build and
mocks `/api/*`):

```bash
bun run test:e2e:install   # once
bun run test:e2e
```

## Structure and layer boundaries

```
src/
  api/         request/response modules (no UI)
  domain/      pure business rules; no React, no requests
  lib/         generic infrastructure (time, theme, URLs, WebAuthn)
  hooks/       reusable React data/state
  components/  UI, grouped by domain
  pages/       route composition
  context/ router/ services/ types/
```

`domain` may not import `components`, `hooks`, `pages`, `context`, `services` or
`api`; `lib` may not import `domain` or any UI layer; `components` and `hooks`
may not import `pages`. This is enforced by `src/architecture.test.ts` — edit
that test if the graph intentionally changes, not a README.

Client cache lifetimes live in `src/lib/cacheConfig.ts`; the reader's thumbnail
queue and keyboard map live with their components. Do not duplicate those values
in prose.

## comimi patches

The paged reader uses `@yui540/comimi` with local patches (declared in
`package.json#patchedDependencies`, applied by `bun install`):

1. Preloaded pages keep the loading mascot instead of flashing white.
2. Touch devices get the seek-bar thumbnail preview.
3. The app toolbar owns back/fullscreen/panels; comimi's native menu, settings,
   arrows and toast UI are removed.
4. Click/keyboard page turns use the same slide animation as swipe turns.

`@yui540/comimi-react` is patched to allow the `fullscreenRequest` event prop.
The exact code lives in `patches/*.patch`.

The 条漫 (vertical strip) reading mode is an app-owned reader
(`src/components/reader/VerticalReader.tsx`): a seamless column that lazy-mounts
only the pages around the viewport, resolves each page's aspect ratio as its
image loads, and preserves the reading position when heights change. The mode
choice lives in the reader settings panel and persists in reader preferences.

Upgrade procedure:

```bash
bun add @yui540/comimi@x.y.z
bun run build:e2e && EXPECT_FIXED=1 bun e2e/repro-reader-loading.mjs
# fixed upstream: delete the patch and patchedDependencies entry
# otherwise: bun patch @yui540/comimi@x.y.z, re-apply patches/*.patch,
#            bun patch --commit 'node_modules/@yui540/comimi'
bun run lint && bun run test && bun run build && bun run test:e2e
```

The e2e reader test covers two behaviours: a fully cached gallery opens without
calling online `/pages`, and an uncached gallery mounts progressively as pages
stream in. `bun run repro:reader-loading` is a diagnostic probe for the
preloaded-page flash (exit 0 = still broken, 1 = fixed).

## Embedding

The root `Dockerfile` builds `dist/` with `VITE_API_BASE_URL=""` (same-origin
`/api/*`), copies it into `web/dist`, and compiles it into the Rust binary. For local full-stack runs, do the same copy described in the root
[README](../README.md). A static-only deployment needs the
same `dist/` plus a reverse proxy for `/api/*` and SPA fallback to `index.html`.
