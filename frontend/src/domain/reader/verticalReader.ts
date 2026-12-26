/**
 * Pure layout rules for the vertical (webtoon / long-strip) reader.
 *
 * The strip renders one block per page with no gaps. Its page heights are
 * estimated from an aspect ratio until each image loads, so all geometry is
 * expressed as page tops/bottoms in scroll coordinates.
 */

/** Placeholder aspect ratio (width / height) used before an image resolves. */
export const DEFAULT_STRIP_ASPECT_RATIO = 100 / 141;

export interface StripWindow {
  /** First mounted page index (inclusive). */
  start: number;
  /** Last mounted page index (inclusive). */
  end: number;
}

/**
 * Returns the index of the page that occupies `referenceY` in scroll
 * coordinates. `getTop` must return non-decreasing page tops. An empty list
 * returns 0.
 */
export function findCurrentStripPage(
  count: number,
  getTop: (index: number) => number,
  referenceY: number,
): number {
  if (count <= 0) return 0;
  let low = 0;
  let high = count - 1;
  let result = 0;
  while (low <= high) {
    const mid = (low + high) >> 1;
    if (getTop(mid) <= referenceY) {
      result = mid;
      low = mid + 1;
    } else {
      high = mid - 1;
    }
  }
  return result;
}

/**
 * Pages that overlap the expanded viewport [viewTop, viewBottom] by
 * `overscan` pixels on both sides. Keeps at least one page in the window even
 * when the measurements are momentarily degenerate (e.g. unlaid-out DOM).
 */
export function findStripWindow(
  count: number,
  getTop: (index: number) => number,
  getBottom: (index: number) => number,
  viewTop: number,
  viewBottom: number,
  overscan: number,
): StripWindow {
  if (count <= 0) return { start: 0, end: -1 };
  const from = viewTop - overscan;
  const to = viewBottom + overscan;

  // First page whose bottom reaches `from`.
  let low = 0;
  let high = count - 1;
  let start = count;
  while (low <= high) {
    const mid = (low + high) >> 1;
    if (getBottom(mid) > from) {
      start = mid;
      high = mid - 1;
    } else {
      low = mid + 1;
    }
  }

  // Last page whose top is still above `to`.
  low = 0;
  high = count - 1;
  let end = -1;
  while (low <= high) {
    const mid = (low + high) >> 1;
    if (getTop(mid) < to) {
      end = mid;
      low = mid + 1;
    } else {
      high = mid - 1;
    }
  }

  if (start >= count) return { start: count - 1, end: count - 1 };
  if (end < 0) return { start: 0, end: 0 };
  if (start > end) return { start, end: start };
  return { start, end };
}

/**
 * Adjusts scrollTop so the visible content stays anchored when one page
 * changes height after its image resolves its natural aspect ratio.
 *
 * - Page below the viewport: no movement.
 * - Page above the viewport: shift by the full height delta.
 * - Viewport inside the page: preserve the relative position within it.
 */
export function scrollTopAfterPageResize(
  scrollTop: number,
  pageTop: number,
  oldHeight: number,
  newHeight: number,
): number {
  if (oldHeight <= 0 || newHeight === oldHeight) return scrollTop;
  const relative = Math.min(Math.max(scrollTop - pageTop, 0), oldHeight);
  const delta = (relative / oldHeight) * (newHeight - oldHeight);
  return Math.max(0, scrollTop + delta);
}
