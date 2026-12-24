import { Button } from "@cloudflare/kumo";
import { ArrowsClockwise, WarningCircle } from "@phosphor-icons/react";

interface ErrorStateProps {
  message?: string;
  onRetry?: () => void;
  retryLabel?: string;
}

export function ErrorState({
  message,
  onRetry,
  retryLabel = "重新加载",
}: ErrorStateProps) {
  return (
    <div
      role="alert"
      className="flex flex-col items-center justify-center gap-3 px-4 py-16 text-center"
    >
      <span className="flex size-12 items-center justify-center rounded-xl border border-kumo-danger/25 bg-kumo-danger/10 text-kumo-danger">
        <WarningCircle className="size-6" weight="fill" aria-hidden />
      </span>
      <p className="max-w-sm text-sm leading-6 text-kumo-subtle">
        {message ?? "无法加载数据"}
      </p>
      {onRetry && (
        <Button onClick={onRetry} variant="secondary" className="mt-1">
          <ArrowsClockwise className="size-3.5" weight="bold" aria-hidden />
          {retryLabel}
        </Button>
      )}
    </div>
  );
}
