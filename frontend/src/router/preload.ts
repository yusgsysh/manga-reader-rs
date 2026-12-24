import { ROUTE_LOADERS, type RouteLoader } from "./loaders";

export interface RoutePreloader {
  /** Resolves the route pattern (e.g. `/gallery/:id/:token`) for a path. */
  resolveKey(path: string): string | undefined;
  /** Starts (or joins) the chunk load for a path; never rejects. */
  preload(path: string): Promise<void>;
  /** True once a prefetch for the path has been started or completed. */
  isPreloaded(path: string): boolean;
}

/** Strips query/hash and trailing slashes so prefetch keys match route paths. */
export function normalizeRoutePath(path: string): string {
  const pathname = path.split(/[?#]/, 1)[0] ?? "";
  if (!pathname) return "/";
  const prefixed = pathname.startsWith("/") ? pathname : `/${pathname}`;
  const trimmed = prefixed.replace(/\/+$/, "");
  return trimmed || "/";
}

function matchesPattern(pattern: string, pathname: string): boolean {
  const patternSegments = pattern.split("/").filter(Boolean);
  const pathSegments = pathname.split("/").filter(Boolean);
  if (patternSegments.length !== pathSegments.length) return false;
  return patternSegments.every(
    (segment, index) =>
      segment.startsWith(":") || segment === pathSegments[index],
  );
}

export function resolveRouteKey(
  path: string,
  routes: Record<string, RouteLoader>,
): string | undefined {
  const pathname = normalizeRoutePath(path);
  if (Object.hasOwn(routes, pathname)) return pathname;
  return Object.keys(routes).find(
    (pattern) => pattern.includes(":") && matchesPattern(pattern, pathname),
  );
}

export function createRoutePreloader(
  routes: Record<string, RouteLoader>,
): RoutePreloader {
  const pending = new Map<string, Promise<void>>();

  const resolveKey = (path: string) => resolveRouteKey(path, routes);

  return {
    resolveKey,
    isPreloaded(path) {
      const key = resolveKey(path);
      return key !== undefined && pending.has(key);
    },
    preload(path) {
      const key = resolveKey(path);
      if (key === undefined) return Promise.resolve();
      const existing = pending.get(key);
      if (existing) return existing;

      const loader = routes[key];
      let promise: Promise<void>;
      try {
        promise = Promise.resolve(loader()).then(
          () => undefined,
          () => {
            // A failed prefetch must not surface as an unhandled rejection or
            // poison the cache: React.lazy retries the import on navigation.
            pending.delete(key);
          },
        );
      } catch {
        return Promise.resolve();
      }
      pending.set(key, promise);
      return promise;
    },
  };
}

const preloader = createRoutePreloader(ROUTE_LOADERS);

function shouldPrefetch(): boolean {
  if (typeof navigator === "undefined") return false;
  if (navigator.onLine === false) return false;
  const connection = (
    navigator as Navigator & {
      connection?: { saveData?: boolean; effectiveType?: string };
    }
  ).connection;
  if (connection?.saveData) return false;
  if (
    connection?.effectiveType === "slow-2g" ||
    connection?.effectiveType === "2g"
  ) {
    return false;
  }
  return true;
}

/**
 * Prefetches a route's JS chunk. Intended for hover/focus/touch intent and
 * idle warming; skips offline, Save-Data and 2G connections.
 */
export function preloadRoute(path: string): Promise<void> {
  if (!shouldPrefetch()) return Promise.resolve();
  return preloader.preload(path);
}

/** Props that trigger a route chunk prefetch on pointer/keyboard/touch intent. */
export function routePreloadHandlers(path: string) {
  const trigger = () => {
    void preloadRoute(path);
  };
  return {
    onMouseEnter: trigger,
    onFocus: trigger,
    onTouchStart: trigger,
  };
}

/** Exposed for tests. */
export const routePreloader = preloader;
