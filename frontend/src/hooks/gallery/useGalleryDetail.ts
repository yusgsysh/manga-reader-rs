import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { fetchGalleryDetail, fetchGalleryDetailCached } from "../../api/gallery";
import {
  addToBookshelf,
  getBookshelfStatus,
  removeFromBookshelf,
} from "../../api/bookshelf";
import type { GalleryDetail } from "../../types/gallery";
import { GALLERY_DETAIL_STALE_TIME } from "../../lib/cacheConfig";
import { useOnlineThenCached } from "../useOnlineCached";

interface BookshelfStatus {
  in_bookshelf: boolean;
  created_at?: string;
}

interface BookshelfMutationResult {
  success: boolean;
  in_bookshelf: boolean;
  offline?: boolean;
}

export function useGalleryDetail(id: number, token: string) {
  return useOnlineThenCached<GalleryDetail>({
    enabled: Number.isFinite(id) && token.length > 0,
    onlineKey: ["gallery-detail", id, token],
    cacheKey: ["gallery-detail-cache", id, token],
    onlineFn: () => fetchGalleryDetail(id, token),
    cacheFn: () => fetchGalleryDetailCached(id, token),
    staleTime: GALLERY_DETAIL_STALE_TIME,
    // Show the cached details immediately while the live scrape loads.
    useCacheAsPlaceholder: true,
  });
}

export function useBookshelfStatus(id: number, token: string) {
  return useQuery({
    queryKey: ["bookshelf-status", id, token],
    queryFn: () => getBookshelfStatus(id, token),
    enabled: Number.isFinite(id) && token.length > 0,
  });
}

export function useBookshelfToggle(id: number, token: string) {
  const queryClient = useQueryClient();
  const statusKey = ["bookshelf-status", id, token] as const;

  const invalidateBookshelf = () => {
    void queryClient.invalidateQueries({ queryKey: ["bookshelf"] });
  };

  // Predict the new state immediately (rollback netcode): cancel any in-flight
  // status read that could overwrite the prediction, snapshot the previous
  // value, then paint the predicted state before the request resolves.
  const predict = async (inBookshelf: boolean) => {
    await queryClient.cancelQueries({ queryKey: statusKey });
    const previous = queryClient.getQueryData<BookshelfStatus>(statusKey);
    queryClient.setQueryData<BookshelfStatus>(statusKey, (old) =>
      old ? { ...old, in_bookshelf: inBookshelf } : { in_bookshelf: inBookshelf },
    );
    return { previous, predicted: inBookshelf };
  };

  const rollback = (context: { previous: BookshelfStatus | undefined } | undefined) => {
    if (!context) return;
    if (context.previous === undefined) {
      queryClient.removeQueries({ queryKey: statusKey, exact: true });
    } else {
      queryClient.setQueryData(statusKey, context.previous);
    }
  };

  // Reconcile with the server's authoritative `in_bookshelf` value. If the
  // server disagreed with the prediction, this immediately reverts the UI.
  const reconcile = (
    result: BookshelfMutationResult | undefined,
    context: { predicted: boolean } | undefined,
  ) => {
    const confirmed =
      typeof result?.in_bookshelf === "boolean"
        ? result.in_bookshelf
        : context?.predicted;
    if (confirmed === undefined) return;
    queryClient.setQueryData<BookshelfStatus>(statusKey, (old) =>
      old
        ? { ...old, in_bookshelf: confirmed }
        : { in_bookshelf: confirmed },
    );
  };

  const settle = () => {
    void queryClient.invalidateQueries({ queryKey: statusKey });
    invalidateBookshelf();
  };

  const add = useMutation({
    mutationFn: () => addToBookshelf(id, token),
    onMutate: () => predict(true),
    onSuccess: (result, _vars, context) => reconcile(result, context),
    onError: (_error, _vars, context) => rollback(context),
    onSettled: settle,
  });

  const remove = useMutation({
    mutationFn: () => removeFromBookshelf(id, token),
    onMutate: () => predict(false),
    onSuccess: (result, _vars, context) => reconcile(result, context),
    onError: (_error, _vars, context) => rollback(context),
    onSettled: settle,
  });

  return { add, remove };
}
