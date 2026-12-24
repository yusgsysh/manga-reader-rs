import { describe, expect, it, vi } from "vitest";
import {
  createRoutePreloader,
  normalizeRoutePath,
  resolveRouteKey,
} from "./preload";

describe("normalizeRoutePath", () => {
  it("strips query strings, hashes and trailing slashes", () => {
    expect(normalizeRoutePath("/reader/1/tok?page=3")).toBe("/reader/1/tok");
    expect(normalizeRoutePath("/popular/")).toBe("/popular");
    expect(normalizeRoutePath("/popular?tab=top")).toBe("/popular");
    expect(normalizeRoutePath("/")).toBe("/");
    expect(normalizeRoutePath("")).toBe("/");
  });
});

describe("resolveRouteKey", () => {
  const routes = {
    "/": vi.fn(),
    "/popular": vi.fn(),
    "/gallery/:id/:token": vi.fn(),
    "/reader/:id/:token": vi.fn(),
  };

  it("matches exact and dynamic route patterns", () => {
    expect(resolveRouteKey("/", routes)).toBe("/");
    expect(resolveRouteKey("/popular/", routes)).toBe("/popular");
    expect(resolveRouteKey("/gallery/42/abc", routes)).toBe(
      "/gallery/:id/:token",
    );
    expect(resolveRouteKey("/reader/42/abc?page=2", routes)).toBe(
      "/reader/:id/:token",
    );
  });

  it("returns undefined for unknown paths", () => {
    expect(resolveRouteKey("/missing", routes)).toBeUndefined();
    expect(resolveRouteKey("/gallery/42", routes)).toBeUndefined();
  });
});

describe("createRoutePreloader", () => {
  it("dedupes concurrent and repeated prefetches per route", async () => {
    let resolveLoad!: () => void;
    const loader = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          resolveLoad = resolve;
        }),
    );
    const preloader = createRoutePreloader({ "/popular": loader });

    const first = preloader.preload("/popular");
    const second = preloader.preload("/popular?x=1");
    expect(loader).toHaveBeenCalledTimes(1);
    expect(preloader.isPreloaded("/popular")).toBe(true);

    resolveLoad();
    await Promise.all([first, second]);
    await preloader.preload("/popular/");
    expect(loader).toHaveBeenCalledTimes(1);
  });

  it("swallows loader failures so a later navigation can retry", async () => {
    const loader = vi
      .fn<() => Promise<unknown>>()
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce({});
    const preloader = createRoutePreloader({ "/popular": loader });

    await expect(preloader.preload("/popular")).resolves.toBeUndefined();
    expect(preloader.isPreloaded("/popular")).toBe(false);

    await expect(preloader.preload("/popular")).resolves.toBeUndefined();
    expect(loader).toHaveBeenCalledTimes(2);
    expect(preloader.isPreloaded("/popular")).toBe(true);
  });

  it("ignores unknown paths", async () => {
    const preloader = createRoutePreloader({ "/popular": vi.fn() });
    await expect(preloader.preload("/nope")).resolves.toBeUndefined();
    expect(preloader.isPreloaded("/nope")).toBe(false);
  });
});
