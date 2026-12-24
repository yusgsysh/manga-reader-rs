import type { ReactNode } from "react";
import { cn } from "@cloudflare/kumo";

interface PageHeaderProps {
  title: string;
  description?: ReactNode;
  actions?: ReactNode;
  className?: string;
}

/*
 * Visible page title on every route. The sticky header only repeats the
 * primary destinations, and secondary routes are icon-only on desktop and
 * hidden behind the drawer on mobile, so the page itself must say where the
 * reader is. Actions stay on the same baseline on wide screens and wrap below
 * the title on narrow ones.
 */
export function PageHeader({
  title,
  description,
  actions,
  className,
}: PageHeaderProps) {
  return (
    <header
      className={cn(
        "mb-5 flex flex-wrap items-start justify-between gap-x-4 gap-y-3 sm:mb-6",
        className,
      )}
    >
      <div className="min-w-0 flex-1 basis-56">
        <h1 className="text-balance text-[1.5rem] leading-tight font-semibold tracking-[-0.02em] text-kumo-default sm:text-[1.75rem]">
          {title}
        </h1>
        {description && (
          <p className="mt-1.5 max-w-2xl text-sm leading-6 text-kumo-subtle">
            {description}
          </p>
        )}
      </div>
      {actions && (
        <div className="flex shrink-0 flex-wrap items-center gap-2">
          {actions}
        </div>
      )}
    </header>
  );
}
