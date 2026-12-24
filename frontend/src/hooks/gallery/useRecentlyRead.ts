import { useMemo } from "react";
import { useInfiniteQuery, useMutation, useQueryClient } from "@tanstack/react-query";
import type { InfiniteData } from "@tanstack/react-query";
import { fetchRecentlyRead } from "../../api/recentlyRead";
import { cleanupReadingProgress } from "../../api/progress";
import { RECENTLY_READ_STALE_TIME } from "../../lib/cacheConfig";
import { whenProgressSavesSettled } from "../../domain/reader/progressSave";
import { useToast } from "../../components/ui";
import type { RecentlyReadResponse } from "../../types/recentlyRead";

const RECENTLY_READ_KEY = ["recently-read"] as const;

export function useRecentlyRead() {
  const listQuery = useInfiniteQuery({
    queryKey: ["recently-read"],
    queryFn: async ({ pageParam }) => {
      await whenProgressSavesSettled();
      return fetchRecentlyRead(pageParam);
    },
    initialPageParam: 0,
    getNextPageParam: (lastPage) =>
      lastPage.page + 1 < lastPage.total_pages
        ? lastPage.page + 1
        : undefined,
    staleTime: RECENTLY_READ_STALE_TIME,
  });

  // Metadata (title/thumbnail/pages/category) is persisted with the reading
  // record on the backend, so no per-item gallery lookups are needed here.
  const items = useMemo(
    () => listQuery.data?.pages.flatMap((page) => page.results) ?? [],
    [listQuery.data],
  );

  return { ...listQuery, items };
}

export function useCleanupReadingProgress() {
  const queryClient = useQueryClient();
  const toast = useToast();
  return useMutation({
    mutationFn: (days: number) => cleanupReadingProgress(days),
    onMutate: async (days) => {
      // Explicit "clear all" removes every visible row; paint that immediately
      // and let the refetch confirm (or the error handler roll it back).
      if (days !== 0) return {};
      await queryClient.cancelQueries({ queryKey: RECENTLY_READ_KEY });
      const previous = queryClient.getQueryData<
        InfiniteData<RecentlyReadResponse>
      >(RECENTLY_READ_KEY);
      queryClient.setQueryData<InfiniteData<RecentlyReadResponse>>(
        RECENTLY_READ_KEY,
        (old) => {
          if (!old || old.pages.length === 0) return old;
          return {
            ...old,
            pages: [
              { ...old.pages[0], results: [], total: 0, total_pages: 0 },
            ],
          };
        },
      );
      return { previous };
    },
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: RECENTLY_READ_KEY });
      queryClient.invalidateQueries({ queryKey: ["bookshelf"] });
    },
    onError: (
      err: unknown,
      _days,
      context: { previous?: InfiniteData<RecentlyReadResponse> } | undefined,
    ) => {
      if (context?.previous !== undefined) {
        queryClient.setQueryData(RECENTLY_READ_KEY, context.previous);
      }
      toast.error("清理阅读记录失败", err);
    },
  });
}
