import { useState } from "react";
import { useNavigate, useParams } from "react-router";
import { useQueryClient } from "@tanstack/react-query";
import { Button } from "@cloudflare/kumo";
import {
  ArrowLeft,
  BookmarkSimple,
  BookOpen,
  CloudSlash,
  DownloadSimple,
  Magnet,
  Star,
  CircleNotch,
} from "@phosphor-icons/react";

import {
  useBookshelfStatus,
  useBookshelfToggle,
  useGalleryDetail,
} from "../hooks/gallery/useGalleryDetail";
import { useBackNavigation } from "../hooks/useBackNavigation";
import { fetchGalleryPagesWithFallback } from "../api/gallery";
import { useReadingProgress } from "../hooks/reader/useReaderData";
import { useStartPrefillJob } from "../hooks/prefill/usePrefillJobs";
import { ErrorState } from "../components/common/ErrorState";
import { PageThumbnailGrid } from "../components/gallery/PageThumbnailGrid";
import { TagGroups } from "../components/tag/TagGroups";
import { thumbnailUrl } from "../lib/image";
import { DOWNLOAD_PAGES_STALE_TIME } from "../lib/cacheConfig";
import { formatPosted } from "../lib/time";
import { Chip, Section, Skeleton, useToast } from "../components/ui";
import { CategoryChip } from "../components/gallery/CategoryChip";
import { GalleryTorrentsDialog } from "../components/gallery/GalleryTorrentsDialog";
import { useDocumentTitle } from "../hooks/useDocumentTitle";
import { requestReaderFullscreenIfEnabled } from "../domain/reader/readerPrefs";
import { routePreloadHandlers } from "../router/preload";

function DetailSkeleton() {
  return (
    <div className="space-y-8" aria-busy="true" aria-label="正在加载 Gallery">
      <Skeleton className="h-8 w-20" />

      <div className="space-y-6">
        <div className="flex flex-col gap-6 sm:flex-row">
          <div className="mx-auto w-full max-w-[220px] shrink-0 sm:mx-0 sm:w-[220px]">
            {/* Mirrors the real cover's rounded-2xl + hairline ring. */}
            <Skeleton className="aspect-[3/4] rounded-2xl ring-1 ring-kumo-hairline" />
          </div>

          <div className="min-w-0 flex-1 space-y-5">
            <div className="space-y-2">
              <Skeleton className="h-8 w-3/4" />
              <Skeleton className="h-5 w-1/2" />
            </div>

            <Skeleton className="h-6 w-56" />

            <div className="flex gap-2">
              <Skeleton className="h-9 w-28" />
              <Skeleton className="h-9 w-20" />
              <Skeleton className="h-9 w-20" />
            </div>

            <div className="grid grid-cols-1 gap-3 border-t border-kumo-hairline pt-4 sm:grid-cols-2">
              {Array.from({ length: 6 }).map((_, index) => (
                <Skeleton key={index} className="h-5" />
              ))}
            </div>
          </div>
        </div>

        <div className="space-y-3">
          <Skeleton className="h-5 w-12" />
          <div className="flex flex-wrap gap-2">
            {Array.from({ length: 8 }).map((_, index) => (
              <Skeleton key={index} className="h-7 w-20 rounded-full" />
            ))}
          </div>
        </div>
      </div>
    </div>
  );
}

export function GalleryDetailPage() {
  const { id: idParam, token } = useParams<{
    id: string;
    token: string;
  }>();

  const navigate = useNavigate();
  const goBack = useBackNavigation("/");
  const id = Number(idParam);

  const {
    data: gallery,
    isFallback,
    isLoading,
    error,
    refetch,
  } = useGalleryDetail(id, token ?? "");

  const { data: shelfStatus } = useBookshelfStatus(id, token ?? "");
  const { add, remove } = useBookshelfToggle(id, token ?? "");
  const { data: progress } = useReadingProgress(id, token ?? "");
  const startPrefill = useStartPrefillJob();
  const queryClient = useQueryClient();
  const toast = useToast();

  const [preparingDownload, setPreparingDownload] = useState(false);
  const [torrentsOpen, setTorrentsOpen] = useState(false);

  const inShelf = shelfStatus?.in_bookshelf ?? false;
  const hasProgress =
    progress && (progress.current_page > 0 || progress.completed);

  useDocumentTitle(gallery?.title);

  if (!Number.isFinite(id)) {
    return (
      <ErrorState
        message="无效的 Gallery 地址"
        onRetry={goBack}
        retryLabel="返回"
      />
    );
  }

  if (isLoading) {
    return <DetailSkeleton />;
  }

  if (error || !gallery) {
    return (
      <ErrorState
        message={error?.message || "无法加载 Gallery"}
        onRetry={() => refetch()}
      />
    );
  }

  const togglePending = add.isPending || remove.isPending;

  const handleToggle = () => {
    if (inShelf) {
      remove.mutate(undefined, {
        onError: (error) => {
          toast.error("移出书架失败", error);
        },
      });
      return;
    }

    add.mutate(undefined, {
      onSuccess: (result) => {
        if (result.offline) {
          toast.success("已离线加入书架", "书籍信息来自本地缓存");
        }
      },
      onError: (error) => {
        toast.error("加入书架失败", error);
      },
    });
  };

  const downloadPending = preparingDownload || startPrefill.isPending;

  const handleDownload = async () => {
    if (downloadPending) return;

    setPreparingDownload(true);

    try {
      const pagesData = await queryClient.fetchQuery({
        queryKey: ["download-pages", id, token ?? ""],
        queryFn: () => fetchGalleryPagesWithFallback(id, token ?? ""),
        staleTime: DOWNLOAD_PAGES_STALE_TIME,
      });

      startPrefill.mutate(
        {
          gallery_id: id,
          token: token ?? "",
          title: gallery.title,
          urls: pagesData.pages.map((p) => p.page_url),
        },
        {
          onError: (error) => {
            toast.error("创建下载任务失败", error);
          },
        },
      );
    } catch (error) {
      toast.error("获取页面列表失败", error);
    } finally {
      setPreparingDownload(false);
    }
  };

  const meta: { label: string; value: React.ReactNode }[] = [];

  if (gallery.uploader) {
    meta.push({
      label: "上传者",
      value: gallery.uploader,
    });
  }

  if (gallery.posted) {
    meta.push({
      label: "上传时间",
      value: formatPosted(gallery.posted),
    });
  }

  if (gallery.language) {
    meta.push({
      label: "语言",
      value: (
        <>
          {gallery.language}
          {gallery.translated && (
            <span className="ml-1 text-xs text-kumo-success">(已翻译)</span>
          )}
        </>
      ),
    });
  }

  if (gallery.file_size) {
    meta.push({
      label: "文件大小",
      value: gallery.file_size,
    });
  }

  if (gallery.favorited > 0) {
    meta.push({
      label: "收藏数",
      value: gallery.favorited,
    });
  }

  return (
    <div className="space-y-8">
      {/* Back */}
      <Button
        variant="ghost"
        onClick={goBack}
        className="w-fit"
      >
        <ArrowLeft className="size-4" weight="bold" aria-hidden />
        返回
      </Button>

      {/* Gallery information */}
      <div className="space-y-6">
        {/* Main information */}
        <div className="flex flex-col gap-6 sm:flex-row">
          {/* Cover */}
          <div className="mx-auto w-full max-w-[220px] shrink-0 sm:mx-0 sm:w-[220px]">
            <div className="aspect-[3/4] overflow-hidden rounded-2xl bg-kumo-recessed ring-1 ring-kumo-hairline shadow-[var(--app-shadow-sm)]">
              <img
                src={thumbnailUrl(gallery.cover)}
                alt={gallery.title}
                className="app-image h-full w-full object-cover"
                onError={(e) => {
                  e.currentTarget.style.display = "none";
                  e.currentTarget.nextElementSibling?.classList.remove(
                    "hidden",
                  );
                }}
              />

              <div className="hidden flex h-full items-center justify-center p-4 text-center text-xs text-kumo-subtle">
                图片不可用
              </div>
            </div>
          </div>

          {/* Information */}
          <div className="min-w-0 flex-1 space-y-5">
            {/* Title */}
            <div className="space-y-1.5">
              <h1 className="text-balance break-words text-xl leading-snug font-semibold tracking-tight sm:text-2xl lg:text-3xl">
                {gallery.title}
              </h1>

              {gallery.title_jpn && (
                <p className="break-words text-sm text-kumo-subtle sm:text-base">
                  {gallery.title_jpn}
                </p>
              )}
            </div>

            {/* Summary */}
            <div className="flex flex-wrap items-center gap-2.5 text-sm">
              {isFallback && (
                <Chip tone="outline" className="gap-1 text-kumo-subtle">
                  <CloudSlash className="size-3.5" weight="bold" aria-hidden />
                  离线数据
                </Chip>
              )}

              <CategoryChip category={gallery.category} />

              <span className="inline-flex items-center gap-1 text-kumo-default">
                <Star
                  className="size-4 text-kumo-warning"
                  weight="fill"
                  aria-hidden
                />
                <span className="tnum font-medium">
                  {gallery.rating.toFixed(2)}
                </span>
                {gallery.rating_count > 0 && (
                  <span className="text-xs text-kumo-subtle">
                    ({gallery.rating_count})
                  </span>
                )}
              </span>

              <span className="tnum text-kumo-subtle">
                {gallery.page_count} 页
              </span>
            </div>

            {/* Actions */}
            <div className="flex flex-wrap items-center gap-2.5">
              <Button
                variant="primary"
                {...routePreloadHandlers(`/reader/${id}/${token}`)}
                onClick={() => {
                  // Still inside the click, so the browser accepts the native
                  // fullscreen request when the preference is on.
                  requestReaderFullscreenIfEnabled();
                  navigate(
                    progress?.completed
                      ? `/reader/${id}/${token}?restart=1`
                      : `/reader/${id}/${token}`,
                  );
                }}
              >
                <BookOpen className="size-4" weight="fill" aria-hidden />
                {progress?.completed
                  ? "重新阅读"
                  : hasProgress
                    ? `继续阅读 · 第 ${progress!.current_page + 1} 页`
                    : "开始阅读"}
              </Button>

              <Button
                variant={inShelf ? "secondary" : "outline"}
                onClick={handleToggle}
                disabled={togglePending}
                aria-busy={togglePending}
                aria-label={inShelf ? "从书架移除" : "加入书架"}
              >
                <BookmarkSimple
                  className="size-4"
                  weight={inShelf ? "fill" : "regular"}
                  aria-hidden
                />
                {inShelf ? "已收藏" : "收藏"}
              </Button>

              {gallery.page_count > 0 && (
                <Button
                  variant="outline"
                  onClick={() => void handleDownload()}
                  disabled={downloadPending}
                  aria-busy={downloadPending}
                  aria-label="添加下载任务"
                >
                  {downloadPending ? (
                    <CircleNotch className="size-4 animate-spin" aria-hidden />
                  ) : (
                    <DownloadSimple className="size-4" weight="bold" aria-hidden />
                  )}
                  下载
                </Button>
              )}

              <Button
                variant="outline"
                onClick={() => setTorrentsOpen(true)}
                aria-label="种子下载"
              >
                <Magnet className="size-4" weight="bold" aria-hidden />
                种子下载
                {typeof gallery.torrent_count === "number" &&
                  ` (${gallery.torrent_count})`}
              </Button>
            </div>

            {/* Metadata */}
            {meta.length > 0 && (
              <dl className="grid grid-cols-1 gap-x-8 gap-y-2.5 border-t border-kumo-hairline pt-4 text-sm sm:grid-cols-2">
                {meta.map((entry) => (
                  <div
                    key={entry.label}
                    className="flex min-w-0 items-baseline gap-3"
                  >
                    <dt className="w-16 shrink-0 text-kumo-subtle">
                      {entry.label}
                    </dt>
                    <dd className="min-w-0 font-medium break-all">
                      {entry.value}
                    </dd>
                  </div>
                ))}
              </dl>
            )}
          </div>
        </div>

        {/* Tags */}
        {gallery.tags.length > 0 && (
          <Section>
            <TagGroups tags={gallery.tags} />
          </Section>
        )}
      </div>

      {/* Page thumbnails */}
      <Section title="页面" description={`共 ${gallery.page_count} 页`}>
        {gallery.page_count > 0 ? (
          <PageThumbnailGrid id={id} token={token ?? ""} total={gallery.page_count} />
        ) : (
          <p className="text-sm text-kumo-subtle">暂无页面数据</p>
        )}
      </Section>

      <GalleryTorrentsDialog
        id={id}
        token={token ?? ""}
        open={torrentsOpen}
        onOpenChange={setTorrentsOpen}
      />
    </div>
  );
}
