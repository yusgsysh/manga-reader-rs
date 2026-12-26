import { describe, expect, it } from "vitest";
import {
  findCurrentStripPage,
  findStripWindow,
  scrollTopAfterPageResize,
  type StripWindow,
} from "./verticalReader";

const TOPS = [0, 1000, 2500, 3000, 5000];
const BOTTOMS = [1000, 2500, 3000, 5000, 6000];
const getTop = (index: number) => TOPS[index];
const getBottom = (index: number) => BOTTOMS[index];

function windowFor(
  viewTop: number,
  viewBottom: number,
  overscan: number,
): StripWindow {
  return findStripWindow(
    TOPS.length,
    getTop,
    getBottom,
    viewTop,
    viewBottom,
    overscan,
  );
}

describe("findCurrentStripPage", () => {
  it("finds the page at exact boundaries", () => {
    expect(findCurrentStripPage(TOPS.length, getTop, 0)).toBe(0);
    expect(findCurrentStripPage(TOPS.length, getTop, 999)).toBe(0);
    expect(findCurrentStripPage(TOPS.length, getTop, 1000)).toBe(1);
    expect(findCurrentStripPage(TOPS.length, getTop, 3000)).toBe(3);
  });

  it("clamps before the first page and beyond the last", () => {
    expect(findCurrentStripPage(TOPS.length, getTop, -50)).toBe(0);
    expect(findCurrentStripPage(TOPS.length, getTop, 9999)).toBe(4);
  });

  it("handles an empty strip", () => {
    expect(findCurrentStripPage(0, getTop, 100)).toBe(0);
  });
});

describe("findStripWindow", () => {
  it("returns the visible pages plus overscan", () => {
    expect(windowFor(900, 1400, 0)).toEqual({ start: 0, end: 1 });
    expect(windowFor(900, 1400, 1200)).toEqual({ start: 0, end: 2 });
    expect(windowFor(3000, 3600, 0)).toEqual({ start: 3, end: 3 });
  });

  it("clamps to the strip bounds", () => {
    expect(windowFor(0, 500, 0)).toEqual({ start: 0, end: 0 });
    expect(windowFor(5500, 6000, 0)).toEqual({ start: 4, end: 4 });
    expect(windowFor(5000, 6000, 5000)).toEqual({ start: 0, end: 4 });
  });

  it("keeps a single page when the probes miss or measurements are zero", () => {
    expect(
      findStripWindow(
        3,
        () => 0,
        () => 0,
        900,
        1400,
        0,
      ),
    ).toEqual({ start: 2, end: 2 });
    expect(windowFor(9000, 9500, 0)).toEqual({ start: 4, end: 4 });
    expect(findStripWindow(0, getTop, getBottom, 0, 500, 100)).toEqual({
      start: 0,
      end: -1,
    });
  });
});

describe("scrollTopAfterPageResize", () => {
  it("leaves the viewport alone for a page below it", () => {
    expect(scrollTopAfterPageResize(100, 500, 1000, 1500)).toBe(100);
  });

  it("shifts by the full delta for a page above the viewport", () => {
    expect(scrollTopAfterPageResize(2000, 500, 1000, 1500)).toBe(2500);
  });

  it("preserves the relative offset inside the resized page", () => {
    // Viewport is 25% into a 1000px page that grows to 2000px.
    expect(scrollTopAfterPageResize(750, 500, 1000, 2000)).toBe(500 + 500);
  });

  it("ignores zero heights and clamps at the top", () => {
    expect(scrollTopAfterPageResize(100, 0, 0, 500)).toBe(100);
    expect(scrollTopAfterPageResize(10, 500, 1000, 200)).toBe(10);
    expect(scrollTopAfterPageResize(2, 0, 100, 0)).toBe(0);
  });
});
