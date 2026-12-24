import type { ReactNode } from "react";
import { cn } from "@cloudflare/kumo";

interface SectionProps {
  title?: ReactNode;
  description?: ReactNode;
  action?: ReactNode;
  children: ReactNode;
  className?: string;
}

export function Section({
  title,
  description,
  action,
  children,
  className,
}: SectionProps) {
  return (
    <section className={cn("space-y-3", className)}>
      {(title || action) && (
        <div className="flex flex-wrap items-start justify-between gap-x-3 gap-y-2">
          <div className="min-w-0 flex-1 basis-48">
            {title && (
              <h2 className="text-[0.9375rem] leading-6 font-semibold tracking-tight text-kumo-default">
                {title}
              </h2>
            )}
            {description && (
              <p className="mt-0.5 text-xs leading-5 text-kumo-subtle">
                {description}
              </p>
            )}
          </div>
          {action && (
            <div className="flex shrink-0 flex-wrap items-center gap-2">
              {action}
            </div>
          )}
        </div>
      )}
      {children}
    </section>
  );
}
