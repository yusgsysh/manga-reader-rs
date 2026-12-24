import { Button } from "@cloudflare/kumo";
import { CaretLeft, CaretRight } from "@phosphor-icons/react";

interface SimplePaginationProps {
  page: number;
  hasMore: boolean;
  totalPages?: number;
  onPageChange: (page: number) => void;
}

export function SimplePagination({
  page,
  hasMore,
  totalPages,
  onPageChange,
}: SimplePaginationProps) {
  if (totalPages !== undefined && totalPages <= 1) return null;
  if (page === 0 && !hasMore) return null;

  return (
    <nav
      aria-label="分页"
      className="flex flex-wrap items-center justify-center gap-2 py-6"
    >
      <Button
        variant="secondary"
        disabled={page === 0}
        aria-label="上一页"
        onClick={() => onPageChange(page - 1)}
      >
        <CaretLeft className="size-4" weight="bold" aria-hidden />
        <span className="max-sm:sr-only">上一页</span>
      </Button>
      <span className="tnum px-3 text-sm text-kumo-subtle" aria-live="polite">
        {totalPages === undefined
          ? `第 ${page + 1} 页`
          : `${page + 1} / ${totalPages}`}
      </span>
      <Button
        variant="secondary"
        disabled={!hasMore}
        aria-label="下一页"
        onClick={() => onPageChange(page + 1)}
      >
        <span className="max-sm:sr-only">下一页</span>
        <CaretRight className="size-4" weight="bold" aria-hidden />
      </Button>
    </nav>
  );
}
