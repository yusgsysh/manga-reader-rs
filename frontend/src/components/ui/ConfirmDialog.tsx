import type { ReactNode } from "react";
import { Button, Dialog } from "@cloudflare/kumo";
import { CircleNotch } from "@phosphor-icons/react";

interface ConfirmDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description?: ReactNode;
  confirmLabel?: string;
  cancelLabel?: string;
  /** Extra content between the description and the action row. */
  children?: ReactNode;
  onConfirm: () => void;
  destructive?: boolean;
  loading?: boolean;
}

/**
 * Shared confirmation dialog. Keeps copy, spacing and button order identical
 * across destructive and sync flows; callers can add extra body content (for
 * example a list of affected items) through `children`.
 */
export function ConfirmDialog({
  open,
  onOpenChange,
  title,
  description,
  confirmLabel = "确认",
  cancelLabel = "取消",
  children,
  onConfirm,
  destructive = false,
  loading = false,
}: ConfirmDialogProps) {
  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog className="w-[min(92vw,26rem)] p-6">
        <Dialog.Title className="text-base font-semibold">{title}</Dialog.Title>
        {description && (
          <Dialog.Description className="mt-1.5 text-sm leading-5 text-kumo-subtle">
            {description}
          </Dialog.Description>
        )}
        {children}
        <div className="mt-5 flex flex-wrap justify-end gap-2">
          <Dialog.Close
            render={
              <Button variant="secondary" disabled={loading}>
                {cancelLabel}
              </Button>
            }
          />
          <Button
            variant={destructive ? "destructive" : "primary"}
            onClick={onConfirm}
            disabled={loading}
            aria-busy={loading || undefined}
          >
            {loading && (
              <CircleNotch className="mr-1 size-4 animate-spin" aria-hidden />
            )}
            {confirmLabel}
          </Button>
        </div>
      </Dialog>
    </Dialog.Root>
  );
}
