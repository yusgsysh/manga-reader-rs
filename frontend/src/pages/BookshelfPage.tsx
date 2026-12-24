import { useMemo, useState } from "react";
import { cn } from "@cloudflare/kumo";
import { useBookshelf } from "../hooks/gallery/useBookshelf";
import { BookshelfGrid } from "../components/gallery/BookshelfGrid";
import { GalleryGridSkeleton } from "../components/gallery/GallerySkeleton";
import { InfiniteScrollTrigger } from "../components/common/InfiniteScrollTrigger";
import { ErrorState } from "../components/common/ErrorState";
import { EmptyState } from "../components/common/EmptyState";
import { useLastListRoute } from "../hooks/useLastListRoute";
import { useDocumentTitle } from "../hooks/useDocumentTitle";

type ShelfFilter = "all" | "reading" | "done";

const FILTERS: { value: ShelfFilter; label: string }[] = [
  { value: "all", label: "全部" },
  { value: "reading", label: "在读" },
  { value: "done", label: "已读完" },
];

export function BookshelfPage() {
  useLastListRoute("/bookshelf");
  useDocumentTitle("书架");
  const [filter, setFilter] = useState<ShelfFilter>("all");
  const {
    data,
    isLoading,
    error,
    refetch,
    hasNextPage,
    isFetchingNextPage,
    isFetchNextPageError,
    fetchNextPage,
  } = useBookshelf();

  const items = useMemo(
    () => data?.pages.flatMap((page) => page.results) ?? [],
    [data],
  );
  const filtered = useMemo(() => {
    return items.filter((item) => {
      if (filter === "all") return true;
      const reading = item.reading;
      if (!reading) return false;
      return filter === "done" ? reading.completed : !reading.completed;
    });
  }, [items, filter]);

  const controls = (
    <div
      role="group"
      aria-label="筛选书架"
      className="inline-flex items-center gap-0.5 rounded-lg border border-kumo-hairline bg-kumo-elevated p-0.5"
    >
      {FILTERS.map((option) => (
        <button
          key={option.value}
          type="button"
          onClick={() => setFilter(option.value)}
          aria-pressed={filter === option.value}
          className={cn(
            "min-h-8 rounded-md px-3 text-xs font-medium transition-colors",
            filter === option.value
              ? "bg-[var(--app-accent)] text-[var(--app-accent-contrast)] shadow-[var(--app-shadow-sm)]"
              : "text-kumo-subtle hover:text-kumo-default",
          )}
        >
          {option.label}
        </button>
      ))}
    </div>
  );

  return (
    <div>
      {items.length > 0 && (
        <div className="-mt-3 mb-1 flex flex-wrap items-center justify-end gap-2 sm:-mt-4 sm:mb-2">
          {controls}
        </div>
      )}
      {isLoading ? (
        <GalleryGridSkeleton />
      ) : error ? (
        <ErrorState
          message={error.message || "无法加载书架"}
          onRetry={() => refetch()}
        />
      ) : items.length === 0 ? (
        <EmptyState
          message="书架还是空的"
          actionLabel="浏览首页"
          actionTo="/"
        />
      ) : filtered.length === 0 ? (
        <EmptyState message="没有符合条件的画廊" />
      ) : (
        <>
          <BookshelfGrid items={filtered} />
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
