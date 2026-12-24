// Dynamic import functions shared by the lazy route components and the route
// preloader. Keeping them in a static-import-free module avoids pulling any
// page (or its dependencies) into the initial bundle.

export type RouteLoader = () => Promise<unknown>;

export const loadHomePage = () => import("../pages/HomePage");
export const loadSubscriptionsPage = () => import("../pages/SubscriptionsPage");
export const loadPopularPage = () => import("../pages/PopularPage");
export const loadSearchPage = () => import("../pages/SearchPage");
export const loadBookshelfPage = () => import("../pages/BookshelfPage");
export const loadRecentlyReadPage = () => import("../pages/RecentlyReadPage");
export const loadDownloadManagerPage = () =>
  import("../pages/DownloadManagerPage");
export const loadGalleryDetailPage = () => import("../pages/GalleryDetailPage");
export const loadReaderPage = () => import("../pages/ReaderPage");
export const loadSettingsPage = () => import("../pages/SettingsPage");
export const loadLoginPage = () => import("../pages/LoginPage");
export const loadSetupPage = () => import("../pages/SetupPage");
export const loadNotFoundPage = () => import("../pages/NotFoundPage");

// Mirrors the route table in router/index.tsx. Keys with `:param` segments are
// matched against concrete pathnames by createRoutePreloader.
export const ROUTE_LOADERS: Record<string, RouteLoader> = {
  "/": loadHomePage,
  "/watched": loadSubscriptionsPage,
  "/popular": loadPopularPage,
  "/search": loadSearchPage,
  "/bookshelf": loadBookshelfPage,
  "/recently-read": loadRecentlyReadPage,
  "/downloads": loadDownloadManagerPage,
  "/settings": loadSettingsPage,
  "/gallery/:id/:token": loadGalleryDetailPage,
  "/reader/:id/:token": loadReaderPage,
  "/login": loadLoginPage,
  "/setup": loadSetupPage,
};
