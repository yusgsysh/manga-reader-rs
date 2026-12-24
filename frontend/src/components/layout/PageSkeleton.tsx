import { useLocation } from "react-router";
import { Skeleton } from "../ui";
import { GalleryGridSkeleton } from "../gallery/GallerySkeleton";

/*
 * First paint for a lazily loaded route, shown while the page's JS chunk is
 * still in flight.
 *
 * On a hard refresh the shell (header + main padding) is already mounted at
 * this point, so a centered full-viewport spinner threw that layout away and
 * made the boot read as a blank screen before the skeleton finally appeared.
 * These placeholders mirror the route's outer shape instead — the skeleton
 * cards land in the same grid the real galleries will occupy — so the chunk
 * swap moves nothing.
 *
 * Each entry only has to cover a route a refresh can land on; anything else
 * (settings, downloads, gallery detail) gets a neutral block placeholder.
 */

// Listing routes that land directly on the gallery grid with no page title.
const LISTING_ROUTES = new Set(["/popular", "/bookshelf", "/recently-read"]);

// Routes whose first screen carries the filter / jump-seek action row.
const ACTION_ROUTES = new Set(["/", "/watched"]);

export function PageSkeleton() {
  const { pathname } = useLocation();

  if (pathname === "/search") return <SearchSkeleton />;
  if (ACTION_ROUTES.has(pathname)) {
    return (
      <div>
        <div className="-mt-3 mb-1 flex flex-wrap items-center justify-end gap-2 sm:-mt-4 sm:mb-2">
          <HeaderActionsSkeleton />
        </div>
        <GalleryGridSkeleton />
      </div>
    );
  }
  if (LISTING_ROUTES.has(pathname)) return <GalleryGridSkeleton />;
  return <BlockSkeleton showTitle={pathname.startsWith("/gallery/")} />;
}

// Mirrors PageHeader's action row: two icon buttons (AdvancedSearchMenu and
// JumpSeekMenu).
function HeaderActionsSkeleton() {
  return (
    <div className="flex items-center gap-2">
      <Skeleton className="size-8 rounded-lg" />
      <Skeleton className="size-8 rounded-lg" />
    </div>
  );
}

// Search keeps its sticky field and category card above the results, so a
// bare grid here would jump once the real page mounts.
function SearchSkeleton() {
  return (
    <div className="space-y-5">
      <div className="flex gap-2 py-3">
        <Skeleton className="h-9 flex-1" />
        <Skeleton className="h-9 w-24" />
      </div>
      <Skeleton className="h-[4.5rem] rounded-xl" />
      <GalleryGridSkeleton />
    </div>
  );
}

function BlockSkeleton({ showTitle = false }: { showTitle?: boolean }) {
  return (
    <div className="mx-auto max-w-6xl space-y-4">
      {showTitle && <Skeleton className="mb-6 h-8 w-40" />}
      <Skeleton className="h-24 rounded-xl" />
      <Skeleton className="h-24 rounded-xl" />
      <Skeleton className="h-24 rounded-xl" />
    </div>
  );
}
