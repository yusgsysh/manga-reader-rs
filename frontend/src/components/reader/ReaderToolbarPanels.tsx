import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { pageThumbnailUrl } from "../../lib/image";
import { loadThumbnails, THUMBNAIL_CONCURRENCY } from "../../lib/thumbnails";

/*
 * App-owned reader panels, rendered from the reader top bar.
 *
 * comimi no longer renders a menu or settings panel here: its hidden native
 * chrome was removed in the patch, so these app-owned panels are the only ones.
 * The top bar (ReaderToolbar) anchors them to the top-right buttons.
 */

/* ------------------------------------------------------------------ */
/* Keyboard shortcuts                                                  */
/* ------------------------------------------------------------------ */

interface Shortcut {
  keys: string[];
  label: string;
}

interface ShortcutSection {
  title: string;
  /** Wrap items into a flowing multi-column list instead of one per row. */
  wrap?: boolean;
  items: Shortcut[];
}

// Mirrors comimi's own shortcut sheet (`buildShortcutView`), with the labels
// the app already shows elsewhere. "显示模式" is shown because the app does
// not lock the layout mode.
const SHORTCUT_SECTIONS: ShortcutSection[] = [
  {
    title: "翻页",
    items: [
      { keys: ["←", "Space"], label: "向左移动" },
      { keys: ["→", "Space + Shift"], label: "向右移动" },
      { keys: ["A"], label: "自动播放" },
    ],
  },
  {
    title: "显示模式",
    wrap: true,
    items: [
      { keys: ["F"], label: "切换全屏" },
      { keys: ["C"], label: "切换跨页" },
    ],
  },
  {
    title: "通用",
    wrap: true,
    items: [
      { keys: ["M"], label: "菜单" },
      { keys: ["P"], label: "页面列表" },
      { keys: ["Esc"], label: "退出阅读器" },
    ],
  },
];

function KeyBadge({ keys }: { keys: string[] }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      {keys.map((key, index) => (
        <span key={key} className="inline-flex items-center gap-1.5">
          {index > 0 && (
            <span className="text-[11px] text-kumo-subtle" aria-hidden>
              /
            </span>
          )}
          <kbd className="min-w-5 rounded-md bg-kumo-recessed px-1.5 py-0.5 text-center text-xs font-semibold text-kumo-default">
            {key}
          </kbd>
        </span>
      ))}
    </span>
  );
}

export function ReaderShortcuts() {
  return (
    <div className="space-y-5">
      {SHORTCUT_SECTIONS.map((section) => (
        <div key={section.title}>
          <div className="mb-2 text-xs font-semibold text-kumo-subtle">
            {section.title}
          </div>
          <div
            className={
              section.wrap
                ? "flex flex-wrap gap-x-5 gap-y-2.5"
                : "space-y-2.5"
            }
          >
            {section.items.map((item) => (
              <div key={item.label} className="flex items-center gap-2.5">
                <KeyBadge keys={item.keys} />
                <span className="text-sm text-kumo-default">{item.label}</span>
              </div>
            ))}
          </div>
        </div>
      ))}
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* Page list                                                           */
/* ------------------------------------------------------------------ */

interface ReaderPageListProps {
  id: number;
  token: string;
  total: number;
  currentPage: number;
  onGoToPage: (pageIndex: number) => void;
}

function PageThumb({
  id,
  token,
  index,
  active,
  onSelect,
}: {
  id: number;
  token: string;
  index: number;
  active: boolean;
  onSelect: (pageIndex: number) => void;
}) {
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
  // Index-addressed thumbnail; the backend resolves the sprite itself.
  const src = token ? pageThumbnailUrl(id, token, index) : "";
  const showShimmer = src !== "" && !loaded && !failed;

  return (
    <button
      type="button"
      aria-label={`第 ${index + 1} 页`}
      aria-current={active ? "page" : undefined}
      onClick={() => onSelect(index)}
      className="reader-page-list-item group relative block aspect-[100/141] overflow-hidden rounded-md border border-kumo-hairline bg-kumo-recessed transition hover:-translate-y-0.5 hover:shadow-md focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--app-accent)]"
    >
      {src && !failed ? (
        <img
          src={src}
          alt={`第 ${index + 1} 页`}
          decoding="async"
          className="app-image block h-full w-full object-cover"
          onLoad={() => setLoaded(true)}
          onError={() => {
            setFailed(true);
            setLoaded(true);
          }}
        />
      ) : (
        <span
          className="block h-full w-full bg-gradient-to-br from-kumo-recessed to-kumo-tint"
          aria-hidden
        />
      )}
      {showShimmer && (
        // The wrapper is absolute while .skeleton-shimmer keeps
        // `position: relative`, so the shimmer fills the tile. Use block-level
        // <div>s (like the gallery grid): `position: relative` does not
        // blockify an inline <span>, so `h-full w-full` would be ignored and
        // the placeholder would collapse to nothing.
        <div className="absolute inset-0 overflow-hidden" aria-hidden>
          <div className="skeleton-shimmer h-full w-full bg-kumo-recessed" />
        </div>
      )}
      <span className="absolute right-1 bottom-1 rounded-full bg-black/65 px-1.5 py-0.5 text-[11px] font-semibold leading-relaxed text-white tabular-nums">
        {index + 1}
      </span>
      {active && (
        <span
          className="absolute inset-0 rounded-md ring-2 ring-[var(--app-accent)]"
          aria-hidden
        />
      )}
    </button>
  );
}

// Pages are appended/prepended in chunks as the list scrolls, so a long
// gallery never mounts every tile at once up front and has no page controls.
const READER_PAGE_CHUNK = 100;
// Load the next chunk before the user hits the very edge of the scroll box.
const READER_PAGE_LOAD_THRESHOLD = 240;

interface PageRange {
  start: number;
  end: number;
}

function initialPageRange(total: number, currentPage: number): PageRange {
  if (total <= READER_PAGE_CHUNK) return { start: 0, end: Math.max(0, total) };
  const current = Math.max(0, Math.min(currentPage, total - 1));
  const chunkStart =
    Math.floor(current / READER_PAGE_CHUNK) * READER_PAGE_CHUNK;
  const start = Math.min(chunkStart, total - READER_PAGE_CHUNK);
  return { start, end: Math.min(total, start + READER_PAGE_CHUNK) };
}

export function ReaderPageList({
  id,
  token,
  total,
  currentPage,
  onGoToPage,
}: ReaderPageListProps) {
  const listRef = useRef<HTMLDivElement>(null);
  // Start with the chunk containing the current page; scrolling toward either
  // end grows the rendered range by another chunk.
  const [range, setRange] = useState<PageRange>(() =>
    initialPageRange(total, currentPage),
  );
  const start = Math.min(range.start, total);
  const end = Math.min(range.end, total);
  const pages = Array.from(
    { length: Math.max(0, end - start) },
    (_, index) => start + index,
  );

  const prependAnchorRef = useRef<number | null>(null);
  const previousStartRef = useRef(start);

  // The top-bar page list is a user-opened view of the rendered page window,
  // so its index-addressed thumbnails load through their own concurrency-limited queue.
  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    return loadThumbnails(el, { concurrency: THUMBNAIL_CONCURRENCY });
  }, [id, token]);

  // Centre the current page when the list opens so deep progress is visible.
  useEffect(() => {
    const container = listRef.current;
    const active =
      container?.querySelector<HTMLElement>('[aria-current="page"]');
    if (!container) return;
    if (!active) {
      container.scrollTop = 0;
      return;
    }
    const target =
      active.offsetTop - container.clientHeight / 2 + active.offsetHeight / 2;
    container.scrollTop = Math.max(0, target);
  }, []);

  // Prepending earlier pages must not move the tiles the user is looking at.
  useLayoutEffect(() => {
    const container = listRef.current;
    const anchor = prependAnchorRef.current;
    prependAnchorRef.current = null;
    if (
      container &&
      anchor !== null &&
      start < previousStartRef.current
    ) {
      const growth = container.scrollHeight - anchor;
      if (growth > 0) container.scrollTop += growth;
    }
    previousStartRef.current = start;
  }, [start]);

  const handleScroll = () => {
    const container = listRef.current;
    if (!container) return;

    if (container.scrollTop <= READER_PAGE_LOAD_THRESHOLD && start > 0) {
      prependAnchorRef.current = container.scrollHeight;
      setRange((prev) => ({
        ...prev,
        start: Math.max(0, prev.start - READER_PAGE_CHUNK),
      }));
    }

    const remaining =
      container.scrollHeight - container.scrollTop - container.clientHeight;
    if (remaining <= READER_PAGE_LOAD_THRESHOLD && end < total) {
      setRange((prev) => {
        const prevEnd = Math.min(prev.end, total);
        if (prevEnd >= total) return prev;
        return {
          ...prev,
          end: Math.min(total, prevEnd + READER_PAGE_CHUNK),
        };
      });
    }
  };

  return (
    <div
      ref={listRef}
      onScroll={handleScroll}
      className="reader-page-list relative grid max-h-[60vh] grid-cols-4 gap-2.5 overflow-y-auto overscroll-contain pr-1 sm:grid-cols-5"
    >
      {pages.map((index) => (
        <PageThumb
          key={index}
          id={id}
          token={token}
          index={index}
          active={index === currentPage}
          onSelect={onGoToPage}
        />
      ))}
    </div>
  );
}
