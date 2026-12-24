import { lazy, Suspense, type ReactNode } from "react";
import { useParams } from "react-router";
import { LoadingScreen } from "../components/common/LoadingScreen";
import {
  loadBookshelfPage,
  loadDownloadManagerPage,
  loadGalleryDetailPage,
  loadHomePage,
  loadLoginPage,
  loadNotFoundPage,
  loadPopularPage,
  loadReaderPage,
  loadRecentlyReadPage,
  loadSearchPage,
  loadSettingsPage,
  loadSetupPage,
  loadSubscriptionsPage,
} from "./loaders";

export const HomePage = lazy(() =>
  loadHomePage().then((m) => ({ default: m.HomePage })),
);
export const SubscriptionsPage = lazy(() =>
  loadSubscriptionsPage().then((m) => ({
    default: m.SubscriptionsPage,
  })),
);
export const PopularPage = lazy(() =>
  loadPopularPage().then((m) => ({ default: m.PopularPage })),
);
export const SearchPage = lazy(() =>
  loadSearchPage().then((m) => ({ default: m.SearchPage })),
);
export const BookshelfPage = lazy(() =>
  loadBookshelfPage().then((m) => ({ default: m.BookshelfPage })),
);
export const RecentlyReadPage = lazy(() =>
  loadRecentlyReadPage().then((m) => ({
    default: m.RecentlyReadPage,
  })),
);
export const DownloadManagerPage = lazy(() =>
  loadDownloadManagerPage().then((m) => ({
    default: m.DownloadManagerPage,
  })),
);
export const GalleryDetailPage = lazy(() =>
  loadGalleryDetailPage().then((m) => ({
    default: m.GalleryDetailPage,
  })),
);
const ReaderPage = lazy(() =>
  loadReaderPage().then((m) => ({ default: m.ReaderPage })),
);
export const SettingsPage = lazy(() =>
  loadSettingsPage().then((m) => ({ default: m.SettingsPage })),
);
export const LoginPage = lazy(() =>
  loadLoginPage().then((m) => ({ default: m.LoginPage })),
);
export const SetupPage = lazy(() =>
  loadSetupPage().then((m) => ({ default: m.SetupPage })),
);
export const NotFoundPage = lazy(() =>
  loadNotFoundPage().then((m) => ({
    default: m.NotFoundPage,
  })),
);

export function LazyPage({ children }: { children: ReactNode }) {
  return <Suspense fallback={<LoadingScreen />}>{children}</Suspense>;
}

export function ReaderLoading() {
  return <LoadingScreen message="正在加载漫画…" />;
}

// Remount the reader when the gallery changes so all reader state (frozen page
// snapshot, resume target, fullscreen) resets cleanly.
export function ReaderRoute() {
  const { id, token } = useParams<{ id: string; token: string }>();
  return <ReaderPage key={`${id}:${token}`} />;
}

// The detail page owns child state (download preparation, torrent dialog,
// thumbnail grid page). Remount it when the route's gallery changes so those
// controls can never leak into the next gallery.
export function GalleryDetailRoute() {
  const { id, token } = useParams<{ id: string; token: string }>();
  return <GalleryDetailPage key={`${id}:${token}`} />;
}
