import type { ReactNode } from "react";
import { Logo } from "../ui";

interface AuthShellProps {
  title: string;
  description?: ReactNode;
  children: ReactNode;
}

/**
 * Shared cardless-on-grid canvas for Login and first-run Setup. One panel
 * geometry, heading block and brand lockup keeps both routes visually
 * identical apart from their fields.
 */
export function AuthShell({ title, description, children }: AuthShellProps) {
  return (
    <div className="login-backdrop relative flex min-h-dvh flex-col text-kumo-default">
      <main
        id="main-content"
        className="page-enter relative flex flex-1 items-center justify-center px-4 py-12 sm:py-16"
      >
        <div className="w-full max-w-[24rem]">
          <div className="auth-panel flex flex-col p-6 sm:p-8">
            <div className="flex flex-col items-center text-center">
              <Logo className="[&_svg]:size-9" />
              <p className="mt-3 text-[11px] font-semibold tracking-[0.18em] text-kumo-subtle uppercase">
                Manga Reader
              </p>
              <h1 className="mt-2 text-[1.75rem] leading-[1.15] font-semibold tracking-[-0.02em] text-kumo-default sm:text-[2rem]">
                {title}
              </h1>
              {description && (
                <p className="mt-3 max-w-[21rem] text-sm leading-5 text-kumo-subtle">
                  {description}
                </p>
              )}
            </div>
            {children}
          </div>
        </div>
      </main>
    </div>
  );
}
