import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { useQueryClient } from "@tanstack/react-query";
import { updateReadingProgress } from "../../api/progress";
import { getAuthEpoch } from "../../api/client";
import { calculateProgress, clampPageIndex } from "../../domain/reader/reader";
import { trackProgressSave } from "../../domain/reader/progressSave";
import type { ReadingProgress } from "../../types/reader";
import {
  applyReadingProgressToCaches,
  invalidateReadingLists,
} from "./useReaderData";

const SAVE_DEBOUNCE_MS = 800;

export function useReadingProgressSync(
  id: number,
  token: string,
  total: number,
  initialPage: number,
) {
  const queryClient = useQueryClient();
  const [currentPage, setCurrentPage] = useState(initialPage);
  const [pendingSaves, setPendingSaves] = useState(0);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const latestPageRef = useRef(initialPage);
  const navigatedRef = useRef(false);
  const flushedRef = useRef(false);
  const totalRef = useRef(total);
  // Monotonic request order. Responses may arrive out of order; only the newest
  // one may write the cache, otherwise a slow save for page 2 can overwrite a
  // newer save for page 9.
  const nextSaveSeqRef = useRef(0);
  const appliedSeqRef = useRef(0);

  // Keep the latest total visible to the unmount cleanup even when that
  // cleanup runs right after a commit.
  useLayoutEffect(() => {
    totalRef.current = total;
  }, [total]);

  // Keep the restored page in sync while the reader data is still loading.
  useEffect(() => {
    if (!navigatedRef.current) {
      latestPageRef.current = initialPage;
      setCurrentPage(initialPage);
    }
  }, [initialPage]);

  const buildBody = useCallback((page: number) => {
    const clamped = clampPageIndex(page, totalRef.current);
    const { progress, completed } = calculateProgress(
      clamped,
      totalRef.current,
    );
    return {
      current_page: clamped,
      progress,
      completed,
    };
  }, []);

  const persist = useCallback(
    (body: { current_page: number; progress: number; completed: boolean }) => {
      const seq = ++nextSaveSeqRef.current;
      const epoch = getAuthEpoch();
      setPendingSaves((count) => count + 1);
      const save = updateReadingProgress(id, token, body);
      trackProgressSave(save);
      save
        .then((data) => {
          // A different session (logout/login) owns the caches now; never
          // repopulate them with the previous account's progress.
          if (epoch !== getAuthEpoch()) return;
          if (seq < appliedSeqRef.current) return;
          appliedSeqRef.current = seq;
          applyReadingProgressToCaches(queryClient, id, token, data);
          invalidateReadingLists(queryClient);
        })
        .catch(() => {
          if (epoch !== getAuthEpoch()) return;
          if (seq >= appliedSeqRef.current) invalidateReadingLists(queryClient);
        })
        .finally(() => {
          setPendingSaves((count) => Math.max(0, count - 1));
        });
    },
    [id, queryClient, token],
  );

  const flushProgress = useCallback(() => {
    if (flushedRef.current) return;
    // The reader may be left before the gallery/page data arrives. Saving then
    // would clamp every page to 0 and reset an existing progress record, so a
    // zero total means there is nothing reliable to persist yet.
    if (totalRef.current <= 0) return;
    flushedRef.current = true;
    if (timerRef.current) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }

    const body = buildBody(latestPageRef.current);
    const epoch = getAuthEpoch();
    const previous = queryClient.getQueryData<ReadingProgress>([
      "reading-progress",
      id,
      token,
    ]);

    if (epoch === getAuthEpoch()) {
      applyReadingProgressToCaches(queryClient, id, token, {
        gallery_id: previous?.gallery_id ?? id,
        token: previous?.token ?? token,
        current_page: body.current_page,
        progress: body.progress,
        completed: body.completed,
        created_at: previous?.created_at ?? null,
        updated_at: new Date().toISOString(),
      });
    }
    persist(body);
  }, [buildBody, id, persist, queryClient, token]);

  const onPageChange = useCallback(
    (pageIndex: number) => {
      navigatedRef.current = true;
      flushedRef.current = false;
      latestPageRef.current = pageIndex;
      setCurrentPage(pageIndex);
      if (timerRef.current) clearTimeout(timerRef.current);
      timerRef.current = setTimeout(() => {
        timerRef.current = null;
        persist(buildBody(latestPageRef.current));
      }, SAVE_DEBOUNCE_MS);
    },
    [buildBody, persist],
  );

  // Flush the latest progress when leaving the reader.
  useEffect(() => {
    return () => {
      flushProgress();
    };
  }, [flushProgress]);

  return {
    currentPage,
    onPageChange,
    isSaving: pendingSaves > 0,
    flushProgress,
  };
}
