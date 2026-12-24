import { useSearchParams } from "react-router";
import { useMemo } from "react";
import { useGalleries } from "../hooks/gallery/useGalleryList";
import { GalleryGrid } from "../components/gallery/GalleryGrid";
import { GalleryGridSkeleton } from "../components/gallery/GallerySkeleton";
import { InfiniteScrollTrigger } from "../components/common/InfiniteScrollTrigger";
import { JumpSeekMenu } from "../components/common/JumpSeekMenu";
import { AdvancedSearchMenu } from "../components/search/AdvancedSearchMenu";
import { ErrorState } from "../components/common/ErrorState";
import { EmptyState } from "../components/common/EmptyState";
import {
  parseListFilters,
  parseNavOptions,
  withListFilters,
  withNavOptions,
} from "../domain/gallery/listingParams";
import type { GalleryListFilters, ListingNavOptions } from "../types/gallery";
import { useLastListRoute } from "../hooks/useLastListRoute";
import { useDocumentTitle } from "../hooks/useDocumentTitle";

export function HomePage() {
  useLastListRoute("/");
  useDocumentTitle("最新");
  const [searchParams, setSearchParams] = useSearchParams();
  const nav = parseNavOptions(searchParams);
  const filters = parseListFilters(searchParams);
  const {
    data,
    isLoading,
    error,
    refetch,
    hasNextPage,
    isFetchingNextPage,
    isFetchNextPageError,
    fetchNextPage,
  } = useGalleries(filters, nav);

  // Stable identities: the grid below is memoized, so these must not be
  // rebuilt on every render (a keystroke or image load would otherwise
  // re-render every card).
  const galleries = useMemo(
    () => data?.pages.flatMap((page) => page.results) ?? [],
    [data],
  );

  const handleFiltersChange = (next: GalleryListFilters) => {
    setSearchParams(withListFilters(searchParams, next));
  };

  const handleNavChange = (next: ListingNavOptions) => {
    setSearchParams(withNavOptions(searchParams, next));
  };

  return (
    <div>
      <div className="-mt-3 mb-1 flex flex-wrap items-center justify-end gap-2 sm:-mt-4 sm:mb-2">
        <AdvancedSearchMenu value={filters} onApply={handleFiltersChange} />
        <JumpSeekMenu
          nav={data?.pages[0]?.nav}
          value={nav}
          onChange={handleNavChange}
        />
      </div>
      {isLoading ? (
        <GalleryGridSkeleton />
      ) : error ? (
        <ErrorState
          message={error.message || "无法加载 Gallery"}
          onRetry={() => refetch()}
        />
      ) : galleries.length === 0 ? (
        <EmptyState message="暂无 Gallery" />
      ) : (
        <>
          <GalleryGrid galleries={galleries} />
          <InfiniteScrollTrigger
            hasNextPage={!!hasNextPage}
            isFetchingNextPage={isFetchingNextPage}
            isFetchNextPageError={isFetchNextPageError}
            fetchNextPage={() => fetchNextPage()}
          />
        </>
      )}
    </div>
  );
}
