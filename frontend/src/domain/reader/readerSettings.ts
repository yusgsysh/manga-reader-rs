/**
 * The reader settings the app chrome shares with comimi.
 *
 * comimi owns its full settings store, but the reader top bar mirrors this
 * subset so it can draw the current direction, page mode and autoplay interval
 * without holding a second copy of the reading position.
 */

import type { ViewerSettings } from "@yui540/comimi-react";

/**
 * `paged` delegates page turns to comimi; `vertical` is the long-strip /
 * webtoon mode rendered by the app's own seamless vertical reader.
 */
export type ReadingMode = "paged" | "vertical";

export interface ReaderSettings {
  readingMode: ReadingMode;
  readingDirection: "rtl" | "ltr";
  pageTurnMode: "single" | "spread";
  hasCover: boolean;
  autoPageTurnIntervalMs: number;
}

export const DEFAULT_READER_SETTINGS: ReaderSettings = Object.freeze({
  readingMode: "paged",
  readingDirection: "rtl",
  pageTurnMode: "single",
  hasCover: true,
  autoPageTurnIntervalMs: 5000,
});

export function pickReaderSettings(
  settings: ViewerSettings,
  readingMode: ReadingMode,
): ReaderSettings {
  return {
    readingMode,
    readingDirection: settings.readingDirection,
    pageTurnMode: settings.pageTurnMode,
    hasCover: settings.hasCover,
    autoPageTurnIntervalMs: settings.autoPageTurnIntervalMs,
  };
}

export function sameReaderSettings(
  a: ReaderSettings,
  b: ReaderSettings,
): boolean {
  return (
    a.readingMode === b.readingMode &&
    a.readingDirection === b.readingDirection &&
    a.pageTurnMode === b.pageTurnMode &&
    a.hasCover === b.hasCover &&
    a.autoPageTurnIntervalMs === b.autoPageTurnIntervalMs
  );
}

export function mergeReaderSettings(
  current: ReaderSettings,
  patch: Partial<ReaderSettings>,
): ReaderSettings {
  const next = { ...current, ...patch };
  return sameReaderSettings(current, next) ? current : next;
}
