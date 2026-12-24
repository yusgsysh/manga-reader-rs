import { useState } from "react";
import { Link } from "react-router";
import { Badge, Button, Meter } from "@cloudflare/kumo";
import {
  DownloadSimple,
  CircleNotch,
  Trash,
  X,
  WarningCircle,
} from "@phosphor-icons/react";
import {
  useCancelPrefillJob,
  useCleanupPrefillJobs,
  useDeletePrefillJob,
  usePrefillJobs,
} from "../hooks/prefill/usePrefillJobs";
import { prefillZipUrl, headPrefillZip } from "../api/prefill";
import {
  isActivePrefillStatus,
  prefillProgressPercent,
  prefillProgressText,
  prefillStatusLabel,
} from "../domain/prefill/prefill";
import { formatRelativeTime } from "../lib/time";
import { EmptyState } from "../components/common/EmptyState";
import { ErrorBanner } from "../components/common/ErrorBanner";
import { ErrorState } from "../components/common/ErrorState";
import {
  ConfirmDialog,
  Section,
  Skeleton,
  useToast,
} from "../components/ui";
import type { PrefillJob, PrefillStatus } from "../types/prefill";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { useLastListRoute } from "../hooks/useLastListRoute";
import { routePreloadHandlers } from "../router/preload";

function statusBadgeVariant(
  status: PrefillStatus,
): "secondary" | "info" | "success" | "neutral" | "error" {
  switch (status) {
    case "queued":
      return "secondary";
    case "running":
      return "info";
    case "completed":
      return "success";
    case "cancelled":
      return "neutral";
    case "failed":
      return "error";
  }
}

interface JobRowProps {
  job: PrefillJob;
  zippingIds: Set<string>;
  onZipStart: (id: string) => void;
}

function JobRow({ job, zippingIds, onZipStart }: JobRowProps) {
  const active = isActivePrefillStatus(job.status);
  const isZipping = zippingIds.has(job.id);
  const cancel = useCancelPrefillJob();
  const remove = useDeletePrefillJob();
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);

  const confirmDelete = () => {
    remove.mutate(job.id);
    setDeleteConfirmOpen(false);
  };

  return (
    <div className="card-surface space-y-3 p-4">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h3 className="min-w-0 truncate text-sm font-semibold">
              {job.title || "未命名任务"}
            </h3>
            <Badge variant={statusBadgeVariant(job.status)}>
              {prefillStatusLabel(job.status)}
            </Badge>
            {job.failed_count > 0 && (
              <span className="text-xs text-kumo-danger">
                失败 {job.failed_count} 页
              </span>
            )}
          </div>
          <p className="mt-1 text-xs leading-5 text-kumo-subtle">
            共 {job.total} 页 · 创建于 {formatRelativeTime(job.created_at)}
            {job.finished_at && (
              <> · 结束于 {formatRelativeTime(job.finished_at)}</>
            )}
          </p>
        </div>

        <div className="flex shrink-0 flex-wrap items-center gap-2 sm:justify-end">
          {active ? (
            <Button
              variant="outline"
              onClick={() => cancel.mutate(job.id)}
              disabled={cancel.isPending}
              aria-label="取消任务"
            >
              <X className="size-3.5" weight="bold" aria-hidden />
              取消
            </Button>
          ) : (
            <>
              {job.status === "completed" && (
                <Button
                  variant="outline"
                  onClick={() => onZipStart(job.id)}
                  disabled={isZipping}
                  aria-label="下载为 ZIP"
                >
                  {isZipping ? (
                    <CircleNotch className="size-3.5 animate-spin" aria-hidden />
                  ) : (
                    <DownloadSimple
                      className="size-3.5"
                      weight="bold"
                      aria-hidden
                    />
                  )}
                  ZIP
                </Button>
              )}
              <Button
                variant="secondary-destructive"
                onClick={() => setDeleteConfirmOpen(true)}
                disabled={remove.isPending}
                aria-label="删除记录"
              >
                <Trash className="size-3.5" weight="bold" aria-hidden />
                删除
              </Button>
            </>
          )}
        </div>
      </div>

      {active && (
        <Meter
          label="下载进度"
          value={prefillProgressPercent(job)}
          customValue={prefillProgressText(job)}
          showValue
        />
      )}

      {job.failed_count > 0 && !active && (
        <p className="flex items-start gap-1.5 text-xs leading-5 text-kumo-danger">
          <WarningCircle
            className="mt-0.5 size-3.5 shrink-0"
            weight="fill"
            aria-hidden
          />
          <span>
            下载完成，但有 {job.failed_count} 页缺失（已在 ZIP 中标记为
            _missing.txt）
          </span>
        </p>
      )}

      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-kumo-subtle">
        {job.gallery_id !== null && job.token && (
          <Link
            {...routePreloadHandlers(`/gallery/${job.gallery_id}/${job.token}`)}
            to={`/gallery/${job.gallery_id}/${job.token}`}
            className="rounded font-medium text-[var(--app-accent)] hover:underline"
          >
            打开画廊
          </Link>
        )}
        {job.errors.length > 0 && (
          <span className="min-w-0 break-words text-kumo-danger">
            {job.errors
              .slice(0, 2)
              .map((e) => `第 ${e.index + 1} 页：${e.error}`)
              .join("；")}
            {job.failed_count > 2 && `等 ${job.failed_count} 个错误`}
          </span>
        )}
      </div>

      <ConfirmDialog
        open={deleteConfirmOpen}
        onOpenChange={setDeleteConfirmOpen}
        title="删除记录"
        description={`确定要删除 "${job.title || "未命名任务"}" 的记录吗？此操作不可恢复。`}
        confirmLabel="删除"
        destructive
        loading={remove.isPending}
        onConfirm={confirmDelete}
      />
    </div>
  );
}

function JobsSkeleton() {
  return (
    <div className="space-y-3" aria-busy="true" aria-label="正在加载下载任务">
      {Array.from({ length: 3 }).map((_, index) => (
        <div key={index} className="card-surface space-y-3 p-4">
          <div className="flex items-center justify-between gap-3">
            <Skeleton className="h-5 w-48 max-w-[60%]" />
            <Skeleton className="h-9 w-24" />
          </div>
          <Skeleton className="h-4 w-64 max-w-full" />
        </div>
      ))}
    </div>
  );
}

export function DownloadManagerPage() {
  useLastListRoute("/downloads");
  useDocumentTitle("下载管理");
  const toast = useToast();
  const { data, isLoading, error, refetch } = usePrefillJobs();
  const cleanup = useCleanupPrefillJobs();
  const [cleanupOpen, setCleanupOpen] = useState(false);
  const [zippingIds, setZippingIds] = useState<Set<string>>(new Set());

  const jobs = data?.jobs ?? [];
  const activeJobs = jobs.filter((job) => isActivePrefillStatus(job.status));
  const finishedJobs = jobs.filter((job) => !isActivePrefillStatus(job.status));

  const handleCleanup = () => {
    cleanup.mutate(0);
    setCleanupOpen(false);
  };

  const onZipStart = (id: string) => {
    setZippingIds((prev) => new Set(prev).add(id));
    headPrefillZip(id)
      .then((ok) => {
        if (!ok) {
          throw new Error("无法下载：任务不存在或缓存未就绪");
        }
        const anchor = document.createElement("a");
        anchor.href = prefillZipUrl(id);
        anchor.target = "_blank";
        anchor.rel = "noopener";
        document.body.appendChild(anchor);
        anchor.click();
        anchor.remove();
      })
      .catch((err) => {
        toast.error("下载失败", err);
      })
      .finally(() => {
        setZippingIds((prev) => {
          const next = new Set(prev);
          next.delete(id);
          return next;
        });
      });
  };

  if (isLoading) {
    return (
      <div>
        <JobsSkeleton />
      </div>
    );
  }

  if (error && !data) {
    return (
      <div>
        <ErrorState
          message={error.message || "加载下载任务失败"}
          onRetry={() => refetch()}
        />
      </div>
    );
  }

  return (
    <div>
      {jobs.length > 0 && (
        <div className="-mt-3 mb-1 flex flex-wrap items-center justify-end gap-2 sm:-mt-4 sm:mb-2">
          <Button
            variant="secondary-destructive"
            onClick={() => setCleanupOpen(true)}
          >
            <Trash className="size-4" weight="bold" aria-hidden />
            清理记录
          </Button>
        </div>
      )}

      <div className="space-y-6">
        {error && data && (
          <ErrorBanner
            message={`刷新失败，正在重试… (${error.message})`}
            onRetry={() => refetch()}
            retryLabel="立即重试"
          />
        )}

        {jobs.length === 0 ? (
          <EmptyState
            message="暂无下载任务"
            actionLabel="浏览首页"
            actionTo="/"
          />
        ) : (
          <div className="space-y-8">
            {activeJobs.length > 0 && (
              <Section title="进行中">
                <div className="space-y-3">
                  {activeJobs.map((job) => (
                    <JobRow
                      key={job.id}
                      job={job}
                      zippingIds={zippingIds}
                      onZipStart={onZipStart}
                    />
                  ))}
                </div>
              </Section>
            )}
            {finishedJobs.length > 0 && (
              <Section title="已完成">
                <div className="space-y-3">
                  {finishedJobs.map((job) => (
                    <JobRow
                      key={job.id}
                      job={job}
                      zippingIds={zippingIds}
                      onZipStart={onZipStart}
                    />
                  ))}
                </div>
              </Section>
            )}
          </div>
        )}

        {jobs.length >= 200 && (
          <p className="text-center text-xs text-kumo-subtle">
            仅显示最近 200 条记录
          </p>
        )}
      </div>

      <ConfirmDialog
        open={cleanupOpen}
        onOpenChange={setCleanupOpen}
        title="清理全部下载记录"
        description="清空所有已结束（已完成 / 已取消 / 失败）的任务记录，进行中的任务不受影响。"
        confirmLabel="清理"
        loading={cleanup.isPending}
        onConfirm={handleCleanup}
      />
    </div>
  );
}
