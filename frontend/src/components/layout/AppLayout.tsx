import { Suspense, useEffect } from "react";
import { Outlet, ScrollRestoration, useLocation } from "react-router";
import { Header } from "./Header";
import { PRIMARY_NAV } from "./nav";
import { BackToTop } from "../common/BackToTop";
import { PageSkeleton } from "./PageSkeleton";
import { PageTransition } from "../ui";
import { preloadRoute } from "../../router/preload";
import { scheduleIdle } from "../../lib/idle";

export function AppLayout() {
  const location = useLocation();

  // Warm the primary destinations at idle once the authenticated shell has
  // painted, so nav clicks hit an already-loaded chunk. preloadRoute skips
  // offline / Save-Data / 2G connections and dedupes repeated calls.
  useEffect(() => {
    return scheduleIdle(() => {
      for (const item of PRIMARY_NAV) {
        if (item.to === location.pathname) continue;
        void preloadRoute(item.to);
      }
    });
  }, [location.pathname]);

  return (
    <div className="min-h-dvh bg-kumo-base text-kumo-default">
      <ScrollRestoration />
      <a
        href="#main-content"
        className="sr-only z-[100] rounded-lg bg-kumo-elevated px-3 py-2 text-sm font-medium text-kumo-default shadow-[var(--app-shadow-md)] ring-1 ring-kumo-hairline focus:not-sr-only focus:fixed focus:top-[calc(0.75rem+env(safe-area-inset-top))] focus:left-3"
      >
        跳到主要内容
      </a>
      <Header />
      <main
        id="main-content"
        tabIndex={-1}
        className="app-container scroll-mt-20 pt-5 pb-10 focus:outline-none md:pt-6 md:pb-14"
      >
        {/*
          This boundary covers the route's lazy chunk. Its fallback is a
          layout-shaped skeleton (not a full-screen spinner) so a refresh
          paints the header plus skeleton cards immediately; the boundary sits
          outside PageTransition so the skeleton is not affected by the
          route-enter transform.
        */}
        <Suspense fallback={<PageSkeleton />}>
          <PageTransition routeKey={location.pathname}>
            <Outlet />
          </PageTransition>
        </Suspense>
      </main>
      <BackToTop />
    </div>
  );
}
