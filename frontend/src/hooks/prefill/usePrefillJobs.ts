import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  cancelPrefillJob,
  cleanupPrefillJobs,
  deletePrefillJob,
  fetchPrefillJobs,
  startPrefillJob,
} from "../../api/prefill";
import { ApiRequestError } from "../../api/client";
import { PREFILL_STALE_TIME } from "../../lib/cacheConfig";
import {
  hasActivePrefillJob,
  isActivePrefillStatus,
} from "../../domain/prefill/prefill";
import { useToast } from "../../components/ui";
import type {
  PrefillJob,
  PrefillListResponse,
  PrefillStartRequest,
} from "../../types/prefill";

const PREFILL_KEY = ["prefill-jobs"] as const;

type PrefillJobsContext = { previous?: PrefillListResponse };

function updateJobs(
  queryClient: ReturnType<typeof useQueryClient>,
  updater: (jobs: PrefillJob[]) => PrefillJob[],
) {
  queryClient.setQueryData<PrefillListResponse>(PREFILL_KEY, (old) =>
    old ? { ...old, jobs: updater(old.jobs) } : old,
  );
}

function restoreJobs(
  queryClient: ReturnType<typeof useQueryClient>,
  context: PrefillJobsContext | undefined,
) {
  if (context?.previous !== undefined) {
    queryClient.setQueryData(PREFILL_KEY, context.previous);
  }
}

export function usePrefillJobs() {
  return useQuery({
    queryKey: PREFILL_KEY,
    queryFn: fetchPrefillJobs,
    staleTime: PREFILL_STALE_TIME,
    // Poll while any job is queued or running; stop when everything settles.
    refetchInterval: (query) =>
      hasActivePrefillJob(query.state.data?.jobs ?? []) ? 1500 : false,
    // Refetch on window focus to pick up tasks created in other tabs.
    refetchOnWindowFocus: true,
  });
}

function usePrefillInvalidation() {
  const queryClient = useQueryClient();
  return () => queryClient.invalidateQueries({ queryKey: PREFILL_KEY });
}

export function useStartPrefillJob() {
  const invalidate = usePrefillInvalidation();
  const toast = useToast();
  return useMutation({
    mutationFn: (req: PrefillStartRequest) => startPrefillJob(req),
    onSuccess: (_job, req) => {
      toast.success(
        "已添加下载任务",
        `共 ${req.urls.length} 页 · 在「下载管理」查看进度`,
      );
    },
    onError: (_err: unknown) => {
      // Error toast handled by component-level onError
    },
    onSettled: () => {
      invalidate();
    },
  });
}

export function useCancelPrefillJob() {
  const queryClient = useQueryClient();
  const invalidate = usePrefillInvalidation();
  const toast = useToast();
  return useMutation({
    mutationFn: (id: string) => cancelPrefillJob(id),
    onMutate: async (id): Promise<PrefillJobsContext> => {
      await queryClient.cancelQueries({ queryKey: PREFILL_KEY });
      const previous =
        queryClient.getQueryData<PrefillListResponse>(PREFILL_KEY);
      updateJobs(queryClient, (jobs) =>
        jobs.map((job) =>
          job.id === id
            ? {
                ...job,
                status: "cancelled",
                finished_at: job.finished_at ?? new Date().toISOString(),
              }
            : job,
        ),
      );
      return { previous };
    },
    onSuccess: (confirmed) => {
      // Reconcile with the server's job (rollback if it returned a different
      // state than the predicted cancelled one).
      if (confirmed) {
        updateJobs(queryClient, (jobs) =>
          jobs.map((job) => (job.id === confirmed.id ? confirmed : job)),
        );
      }
      toast.info("任务已取消");
    },
    onError: (err: unknown, _id, context) => {
      restoreJobs(queryClient, context);
      if (err instanceof ApiRequestError && err.status === 409) {
        toast.info("任务已结束");
      } else {
        toast.error("取消任务失败", err);
      }
    },
    onSettled: () => {
      invalidate();
    },
  });
}

export function useDeletePrefillJob() {
  const queryClient = useQueryClient();
  const invalidate = usePrefillInvalidation();
  const toast = useToast();
  return useMutation({
    mutationFn: (id: string) => deletePrefillJob(id),
    onMutate: async (id): Promise<PrefillJobsContext> => {
      await queryClient.cancelQueries({ queryKey: PREFILL_KEY });
      const previous =
        queryClient.getQueryData<PrefillListResponse>(PREFILL_KEY);
      updateJobs(queryClient, (jobs) => jobs.filter((job) => job.id !== id));
      return { previous };
    },
    onError: (err: unknown, _id, context) => {
      restoreJobs(queryClient, context);
      if (err instanceof ApiRequestError && err.status === 409) {
        toast.error("任务进行中", "请先取消任务再删除");
      } else {
        toast.error("删除记录失败", err);
      }
    },
    onSuccess: () => {
      toast.success("记录已删除");
    },
    onSettled: () => {
      invalidate();
    },
  });
}

export function useCleanupPrefillJobs() {
  const queryClient = useQueryClient();
  const invalidate = usePrefillInvalidation();
  const toast = useToast();
  return useMutation({
    mutationFn: (days: number) => cleanupPrefillJobs(days),
    onMutate: async (days): Promise<PrefillJobsContext> => {
      await queryClient.cancelQueries({ queryKey: PREFILL_KEY });
      const previous =
        queryClient.getQueryData<PrefillListResponse>(PREFILL_KEY);
      const cutoff = days > 0 ? Date.now() - days * 86_400_000 : null;
      updateJobs(queryClient, (jobs) =>
        jobs.filter((job) => {
          if (isActivePrefillStatus(job.status)) return true;
          if (cutoff === null) return false;
          const finished = job.finished_at
            ? Date.parse(job.finished_at)
            : Number.NaN;
          return !Number.isFinite(finished) || finished >= cutoff;
        }),
      );
      return { previous };
    },
    onError: (err: unknown, _days, context) => {
      restoreJobs(queryClient, context);
      toast.error("清理下载记录失败", err);
    },
    onSuccess: (resp) => {
      toast.success("清理完成", `已删除 ${resp.deleted} 条记录`);
    },
    onSettled: () => {
      invalidate();
    },
  });
}
