import type { ReactNode } from "react";
import { Button } from "@cloudflare/kumo";
import { useNavigate } from "react-router";
import { FolderOpen } from "@phosphor-icons/react";

interface EmptyStateProps {
  title?: string;
  message?: string;
  icon?: ReactNode;
  actionLabel?: string;
  actionTo?: string;
}

export function EmptyState({
  title,
  message,
  icon,
  actionLabel,
  actionTo,
}: EmptyStateProps) {
  const navigate = useNavigate();

  return (
    <div
      role="status"
      className="flex flex-col items-center justify-center gap-3 px-4 py-16 text-center"
    >
      <span className="flex size-12 items-center justify-center rounded-xl border border-kumo-hairline bg-kumo-elevated text-kumo-subtle shadow-[var(--app-shadow-sm)]">
        {icon ?? <FolderOpen className="size-6" aria-hidden />}
      </span>
      {title && (
        <h2 className="text-sm font-semibold text-kumo-default">{title}</h2>
      )}
      <p className="max-w-sm text-sm leading-6 text-kumo-subtle">
        {message ?? "暂无数据"}
      </p>
      {actionLabel && actionTo && (
        <Button
          onClick={() => navigate(actionTo)}
          variant="secondary"
          className="mt-1"
        >
          {actionLabel}
        </Button>
      )}
    </div>
  );
}
