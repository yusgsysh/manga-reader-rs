import { X } from "@phosphor-icons/react";
import { cn } from "@cloudflare/kumo";

export function FilterChip({
  label,
  onRemove,
  className,
}: {
  label: string;
  onRemove: () => void;
  /** Extra classes (e.g. preference colours) merged over the base style. */
  className?: string;
}) {
  return (
    <span
      className={cn(
        "inline-flex min-h-7 items-center gap-1 rounded-full bg-[var(--app-chip-bg)] pr-1 pl-2.5 text-xs font-medium text-[var(--app-chip-fg)]",
        className,
      )}
    >
      {label}
      <button
        type="button"
        onClick={onRemove}
        aria-label={`移除筛选 ${label}`}
        className="flex size-6 items-center justify-center rounded-full transition-colors hover:bg-black/10 focus-visible:outline-offset-1 dark:hover:bg-white/15"
      >
        <X className="size-3" weight="bold" aria-hidden />
      </button>
    </span>
  );
}
