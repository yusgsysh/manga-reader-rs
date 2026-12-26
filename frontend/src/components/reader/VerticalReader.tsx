import {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { cn } from "@cloudflare/kumo";
import { clampPageIndex, getReaderImageURL } from "../../domain/reader/reader";
import {
  DEFAULT_STRIP_ASPECT_RATIO,
  findCurrentStripPage,
  findStripWindow,
  scrollTopAfterPageResize,
  type StripWindow,
} from "../../domain/reader/verticalReader";

const OVERLAY_HIDE_MS = 3000;
const OVERSCAN_VIEWPORTS = 2;
const FALLBACK_VIEW_HEIGHT = 800;
const ARROW_SCROLL_PX = 120;

export interface VerticalReaderHandle {
  goToPage: (pageIndex: number) => void;
  setOverlayVisible: (visible: boolean) => void;
}

interface VerticalReaderProps {
  title: string;
  total: number;
  /** Raw upstream page URLs, keyed by 0-based page index, as they stream in. */
  pageUrls: ReadonlyMap<number, string>;
  /** True once the stream has settled, so missing URLs are actual gaps. */
  streamEnded: boolean;
  initialPage: number;
  dark: boolean;
  overlayVisible: boolean;
  onPageChange: (event: { pageIndex: number }) => void;
  onOverlayChange: (event: { visible: boolean }) => void;
}

interface PendingResize {
  index: number;
  oldHeight: number;
}

/**
 * Vertical webtoon reader: one seamless column of page images with no gaps,
 * lazy-mounting only the pages around the viewport (plus overscan) and keeping
 * off-screen placeholders at their known aspect ratio. This lets long galleries
 * scroll continuously without loading every image at once or shifting the
 * reading position when a page height resolves.
 */
export const VerticalReader = forwardRef<
  VerticalReaderHandle,
  VerticalReaderProps
>(function VerticalReader(
  {
    title,
    total,
    pageUrls,
    streamEnded,
    initialPage,
    dark,
    overlayVisible,
    onPageChange,
    onOverlayChange,
  },
  ref,
) {
  const containerRef = useRef<HTMLDivElement>(null);
  const columnRef = useRef<HTMLDivElement>(null);
  const [initialPageIndex] = useState(() =>
    clampPageIndex(initialPage, total),
  );
  const [displayedPage, setDisplayedPage] = useState(initialPageIndex);
  const lastReportedPageRef = useRef(initialPageIndex);

  const onPageChangeRef = useRef(onPageChange);
  const onOverlayChangeRef = useRef(onOverlayChange);
  useEffect(() => {
    onPageChangeRef.current = onPageChange;
  }, [onPageChange]);
  useEffect(() => {
    onOverlayChangeRef.current = onOverlayChange;
  }, [onOverlayChange]);

  const [aspects, setAspects] = useState<ReadonlyMap<number, number>>(
    () => new Map(),
  );
  const aspectsRef = useRef<ReadonlyMap<number, number>>(new Map());

  const [failures, setFailures] = useState<ReadonlySet<number>>(
    () => new Set(),
  );
  const [retries, setRetries] = useState<ReadonlyMap<number, number>>(
    () => new Map(),
  );
  const [windowRange, setWindowRange] = useState<StripWindow>(() => ({
    start: Math.max(0, initialPageIndex - 1),
    end: Math.min(total - 1, initialPageIndex + 1),
  }));

  const pendingResizesRef = useRef<PendingResize[]>([]);

  /* ---------------------------------------------------------------- */
  /* Overlay visibility (top bar + panels)                             */
  /* ---------------------------------------------------------------- */

  const overlayTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const clearOverlayTimer = useCallback(() => {
    if (overlayTimerRef.current !== null) {
      clearTimeout(overlayTimerRef.current);
      overlayTimerRef.current = null;
    }
  }, []);

  const scheduleOverlayHide = useCallback(() => {
    clearOverlayTimer();
    overlayTimerRef.current = setTimeout(() => {
      overlayTimerRef.current = null;
      onOverlayChangeRef.current({ visible: false });
    }, OVERLAY_HIDE_MS);
  }, [clearOverlayTimer]);

  const showOverlay = useCallback(() => {
    onOverlayChangeRef.current({ visible: true });
    scheduleOverlayHide();
  }, [scheduleOverlayHide]);

  const setOverlayVisible = useCallback(
    (visible: boolean) => {
      if (visible) {
        showOverlay();
        return;
      }
      clearOverlayTimer();
      onOverlayChangeRef.current({ visible: false });
    },
    [clearOverlayTimer, showOverlay],
  );

  const toggleOverlay = useCallback(() => {
    if (overlayVisible) {
      clearOverlayTimer();
      onOverlayChangeRef.current({ visible: false });
      return;
    }
    showOverlay();
  }, [clearOverlayTimer, overlayVisible, showOverlay]);

  const handleActivity = useCallback(() => {
    if (overlayVisible) scheduleOverlayHide();
  }, [overlayVisible, scheduleOverlayHide]);

  useEffect(() => {
    onOverlayChangeRef.current({ visible: true });
    scheduleOverlayHide();
    return clearOverlayTimer;
  }, [clearOverlayTimer, scheduleOverlayHide]);

  /* ---------------------------------------------------------------- */
  /* Geometry: current page + mounted image window                     */
  /* ---------------------------------------------------------------- */

  const syncView = useCallback(() => {
    const container = containerRef.current;
    const column = columnRef.current;
    if (!container || !column) return;
    const count = column.children.length;
    if (count === 0) return;

    const getTop = (index: number) =>
      (column.children[index] as HTMLElement).offsetTop;
    const getBottom = (index: number) => {
      const element = column.children[index] as HTMLElement;
      return element.offsetTop + element.offsetHeight;
    };

    const viewTop = container.scrollTop;
    const viewHeight = container.clientHeight || FALLBACK_VIEW_HEIGHT;
    const maxScroll = container.scrollHeight - container.clientHeight;
    const atBottom = maxScroll > 0 && viewTop >= maxScroll - 1;
    const currentPage = atBottom
      ? count - 1
      : findCurrentStripPage(count, getTop, viewTop);

    if (currentPage !== lastReportedPageRef.current) {
      lastReportedPageRef.current = currentPage;
      setDisplayedPage(currentPage);
      onPageChangeRef.current({ pageIndex: currentPage });
    }

    const next = findStripWindow(
      count,
      getTop,
      getBottom,
      viewTop,
      viewTop + viewHeight,
      viewHeight * OVERSCAN_VIEWPORTS,
    );
    setWindowRange((previous) =>
      previous.start === next.start && previous.end === next.end
        ? previous
        : next,
    );
  }, []);

  const scrollToPage = useCallback(
    (pageIndex: number, report: boolean) => {
      const container = containerRef.current;
      const column = columnRef.current;
      if (!container || !column) return;
      const page = clampPageIndex(pageIndex, total);
      const element = column.children[page] as HTMLElement | undefined;
      if (!element) return;
      container.scrollTop = element.offsetTop;
      if (report) {
        lastReportedPageRef.current = page;
        setDisplayedPage(page);
        onPageChangeRef.current({ pageIndex: page });
      }
      syncView();
    },
    [syncView, total],
  );

  /* ---------------------------------------------------------------- */
  /* Initial position, resize anchoring, and image loading             */
  /* ---------------------------------------------------------------- */

  const didInitialScrollRef = useRef(false);
  useLayoutEffect(() => {
    if (didInitialScrollRef.current) return;
    didInitialScrollRef.current = true;
    scrollToPage(initialPageIndex, false);
  }, [initialPageIndex, scrollToPage]);

  useLayoutEffect(() => {
    const pending = pendingResizesRef.current;
    if (pending.length === 0) return;
    pendingResizesRef.current = [];
    const container = containerRef.current;
    const column = columnRef.current;
    if (!container || !column) return;

    // Earlier pages affect the offsets of later ones, so process top-down.
    pending.sort((a, b) => a.index - b.index);
    for (const resize of pending) {
      const element = column.children[resize.index] as HTMLElement | undefined;
      if (!element || resize.oldHeight <= 0) continue;
      const newHeight = element.offsetHeight;
      if (newHeight === resize.oldHeight) continue;
      container.scrollTop = scrollTopAfterPageResize(
        container.scrollTop,
        element.offsetTop,
        resize.oldHeight,
        newHeight,
      );
    }
    syncView();
  }, [aspects, syncView]);

  const handleImageLoad = useCallback(
    (index: number, image: HTMLImageElement) => {
      const { naturalWidth, naturalHeight } = image;
      if (naturalWidth <= 0 || naturalHeight <= 0) return;
      const ratio = naturalWidth / naturalHeight;

      setFailures((previous) => {
        if (!previous.has(index)) return previous;
        const next = new Set(previous);
        next.delete(index);
        return next;
      });

      const existing = aspectsRef.current.get(index);
      if (existing !== undefined && Math.abs(existing - ratio) < 1e-6) return;

      const column = columnRef.current;
      const element = column?.children[index] as HTMLElement | undefined;
      if (element) {
        pendingResizesRef.current.push({
          index,
          oldHeight: element.offsetHeight,
        });
      }
      const next = new Map(aspectsRef.current);
      next.set(index, ratio);
      aspectsRef.current = next;
      setAspects(next);
    },
    [],
  );

  const handleImageError = useCallback((index: number) => {
    setFailures((previous) => {
      if (previous.has(index)) return previous;
      const next = new Set(previous);
      next.add(index);
      return next;
    });
  }, []);

  const handleRetry = useCallback((index: number) => {
    setFailures((previous) => {
      if (!previous.has(index)) return previous;
      const next = new Set(previous);
      next.delete(index);
      return next;
    });
    setRetries((previous) => {
      const next = new Map(previous);
      next.set(index, (previous.get(index) ?? 0) + 1);
      return next;
    });
  }, []);

  /* ---------------------------------------------------------------- */
  /* Input: scroll, pointer activity, keyboard                         */
  /* ---------------------------------------------------------------- */

  const handleScroll = useCallback(() => {
    handleActivity();
    syncView();
  }, [handleActivity, syncView]);

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (event.ctrlKey || event.metaKey || event.altKey) return;
      const target = event.target;
      if (
        target instanceof Element &&
        target.closest("input, select, textarea, [contenteditable='true']")
      ) {
        return;
      }
      const container = containerRef.current;
      if (!container) return;

      const viewHeight = container.clientHeight || FALLBACK_VIEW_HEIGHT;
      const pageStep = viewHeight * 0.9;
      let nextScroll: number | null = null;
      switch (event.key) {
        case "ArrowDown":
          nextScroll = container.scrollTop + ARROW_SCROLL_PX;
          break;
        case "ArrowUp":
          nextScroll = container.scrollTop - ARROW_SCROLL_PX;
          break;
        case "PageDown":
          nextScroll = container.scrollTop + pageStep;
          break;
        case "PageUp":
          nextScroll = container.scrollTop - pageStep;
          break;
        case " ":
          if (
            target instanceof Element &&
            target.closest("button, a, [role='button']")
          ) {
            return;
          }
          nextScroll =
            container.scrollTop + (event.shiftKey ? -pageStep : pageStep);
          break;
        case "Home":
          nextScroll = 0;
          break;
        case "End":
          nextScroll = container.scrollHeight;
          break;
        default:
          return;
      }

      event.preventDefault();
      container.scrollTop = nextScroll;
      handleActivity();
      syncView();
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [handleActivity, syncView]);

  useImperativeHandle(
    ref,
    () => ({
      goToPage: (pageIndex: number) => scrollToPage(pageIndex, true),
      setOverlayVisible,
    }),
    [scrollToPage, setOverlayVisible],
  );

  /* ---------------------------------------------------------------- */
  /* Render                                                            */
  /* ---------------------------------------------------------------- */

  const pages = Array.from({ length: total }, (_, index) => {
    const aspect = aspects.get(index);
    const active = index >= windowRange.start && index <= windowRange.end;
    const url = pageUrls.get(index);
    const failed = failures.has(index);
    const missing = active && url === undefined && streamEnded;
    const imageSrc =
      active && url !== undefined && !failed ? getReaderImageURL(url) : null;
    const pendingImage =
      active && !failed && aspect === undefined && url !== undefined;
    const waitingForUrl = active && !failed && url === undefined && !streamEnded;
    const retry = retries.get(index) ?? 0;

    return (
      <div
        key={index}
        data-strip-page={index}
        className="relative w-full shrink-0 overflow-hidden bg-kumo-recessed"
        style={{ aspectRatio: String(aspect ?? DEFAULT_STRIP_ASPECT_RATIO) }}
      >
        {imageSrc !== null && (
          <img
            key={`${index}:${retry}`}
            src={imageSrc}
            alt={`${title} - ${index + 1}`}
            draggable={false}
            decoding="async"
            className={cn(
              "absolute inset-0 block h-full w-full",
              aspect === undefined ? "opacity-0" : "opacity-100",
            )}
            onLoad={(event) => handleImageLoad(index, event.currentTarget)}
            onError={() => handleImageError(index)}
          />
        )}
        {(pendingImage || waitingForUrl) && (
          <div className="skeleton-shimmer absolute inset-0" aria-hidden />
        )}
        {active && failed && (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-2 p-4 text-center text-xs text-kumo-subtle">
            <span>第 {index + 1} 页加载失败</span>
            <button
              type="button"
              className="rounded-md bg-kumo-base px-2 py-1 text-kumo-default shadow-sm"
              onClick={() => handleRetry(index)}
            >
              重试
            </button>
          </div>
        )}
        {missing && (
          <div className="absolute inset-0 flex items-center justify-center p-4 text-center text-xs text-kumo-subtle">
            第 {index + 1} 页加载失败
          </div>
        )}
      </div>
    );
  });

  const progress = total <= 1 ? 0 : (displayedPage / (total - 1)) * 100;

  return (
    <div
      className="relative h-full w-full"
      onPointerMove={handleActivity}
      onPointerDown={handleActivity}
      onTouchStart={handleActivity}
      onClick={(event) => {
        const target = event.target;
        if (
          target instanceof Element &&
          target.closest(
            ".comimi-controls-dock, button, a, input, select, textarea, iframe, [role='button']",
          )
        ) {
          return;
        }
        toggleOverlay();
      }}
    >
      <div
        ref={containerRef}
        data-vertical-reader="true"
        className={cn(
          "reader-strip relative h-full w-full overflow-x-hidden overflow-y-auto overscroll-contain",
          dark ? "bg-black" : "bg-white",
        )}
        onScroll={handleScroll}
      >
        <div
          ref={columnRef}
          className="mx-auto flex w-full max-w-[860px] flex-col"
        >
          {pages}
        </div>
      </div>

      <div
        className="comimi-controls-dock reader-dock"
        data-overlay={String(overlayVisible)}
        data-autoplay="false"
      >
        <div className="comimi-controls-bg" />
        <div className="comimi-seek">
          <div className="comimi-seek-text">
            <span className="comimi-seek-current">{displayedPage + 1}</span>
            <span className="comimi-seek-total">
              {" "}
              / {Math.max(1, total)}
            </span>
          </div>
          <div className="comimi-seek-bar" data-direction="ltr">
            <div className="comimi-seek-track">
              <div
                className="comimi-seek-fill"
                style={{ width: `${progress}%` }}
              />
            </div>
            <input
              className="comimi-seek-input"
              data-direction="ltr"
              type="range"
              min={0}
              max={Math.max(0, total - 1)}
              step={1}
              value={displayedPage}
              aria-label="Seek bar"
              onChange={(event) =>
                scrollToPage(Number(event.currentTarget.value), true)
              }
            />
          </div>
        </div>
      </div>
    </div>
  );
});
