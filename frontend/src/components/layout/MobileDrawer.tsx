import { useEffect, useRef } from "react";
import { Link, useLocation } from "react-router";
import { AnimatePresence, m } from "motion/react";
import { SignOut, X } from "@phosphor-icons/react";
import { cn } from "@cloudflare/kumo";
import { IconButton, Logo } from "../ui";
import {
  PRIMARY_NAV,
  SECONDARY_NAV,
  isNavActive,
  type NavItem,
} from "./nav";
import { useNavigationContext } from "../../context/navigation";
import { useAuth } from "../../context/auth";
import { preloadRoute, routePreloadHandlers } from "../../router/preload";
import { scheduleIdle } from "../../lib/idle";

interface MobileDrawerProps {
  open: boolean;
  onClose: () => void;
}

function DrawerLink({
  item,
  active,
  onNavigate,
}: {
  item: NavItem;
  active: boolean;
  onNavigate: () => void;
}) {
  const Icon = item.icon;
  return (
    <Link
      {...routePreloadHandlers(item.to)}
      to={item.to}
      onClick={onNavigate}
      aria-current={active ? "page" : undefined}
      className={cn(
        "flex items-center gap-3 rounded-xl px-3 py-2.5 text-sm font-medium transition-colors",
        active
          ? "bg-[var(--app-accent)] text-[var(--app-accent-contrast)]"
          : "text-kumo-subtle hover:bg-kumo-tint hover:text-kumo-default",
      )}
    >
      <Icon
        className="size-5 shrink-0"
        weight={active ? "fill" : "regular"}
        aria-hidden
      />
      {item.label}
    </Link>
  );
}

export function MobileDrawer({ open, onClose }: MobileDrawerProps) {
  const location = useLocation();
  const panelRef = useRef<HTMLDivElement>(null);
  const restoreFocusRef = useRef<HTMLElement | null>(null);
  const { lastListRoute } = useNavigationContext();
  const { logout, isLoggingOut } = useAuth();

  // Opening the drawer is explicit navigation intent: warm every destination
  // once the panel is on screen so taps resolve without a chunk round-trip.
  useEffect(() => {
    if (!open) return;
    return scheduleIdle(() => {
      for (const item of [...PRIMARY_NAV, ...SECONDARY_NAV]) {
        if (item.to !== location.pathname) void preloadRoute(item.to);
      }
    });
  }, [open, location.pathname]);

  useEffect(() => {
    if (!open) return;
    restoreFocusRef.current =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    const previous = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    document.addEventListener("keydown", onKeyDown);
    panelRef.current?.focus();
    return () => {
      document.body.style.overflow = previous;
      document.removeEventListener("keydown", onKeyDown);
      restoreFocusRef.current?.focus();
    };
  }, [open, onClose]);

  return (
    <AnimatePresence>
      {open && (
        <div className="fixed inset-0 z-[60] lg:hidden">
          <m.div
            className="absolute inset-0 bg-black/40"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.15 }}
            onClick={onClose}
            aria-hidden
          />
          <m.div
            id="mobile-nav-drawer"
            ref={panelRef}
            role="dialog"
            aria-modal="true"
            aria-label="导航菜单"
            tabIndex={-1}
            className="absolute top-0 left-0 flex h-full w-[78vw] max-w-xs flex-col border-r border-kumo-hairline bg-kumo-elevated pt-[env(safe-area-inset-top)] shadow-[var(--app-shadow-lg)] outline-none"
            initial={{ x: "-100%" }}
            animate={{ x: 0 }}
            exit={{ x: "-100%" }}
            transition={{ type: "tween", duration: 0.22, ease: "easeOut" }}
          >
            <div className="flex h-[var(--app-header-height)] items-center justify-between px-4">
              <Logo withText />
              <IconButton label="关闭菜单" onClick={onClose}>
                <X className="size-5" weight="bold" />
              </IconButton>
            </div>

            <nav
              aria-label="站点导航"
              className="flex flex-1 flex-col gap-1 overflow-y-auto px-3 pt-1"
            >
              {PRIMARY_NAV.map((item) => (
                <DrawerLink
                  key={item.to}
                  item={item}
                  active={isNavActive(location.pathname, item.to, lastListRoute)}
                  onNavigate={onClose}
                />
              ))}

              <div className="my-3 border-t border-kumo-hairline" />

              {SECONDARY_NAV.map((item) => (
                <DrawerLink
                  key={item.to}
                  item={item}
                  active={isNavActive(location.pathname, item.to, lastListRoute)}
                  onNavigate={onClose}
                />
              ))}
            </nav>

            <div className="shrink-0 space-y-2 border-t border-kumo-hairline p-3 pb-[calc(0.75rem+env(safe-area-inset-bottom))]">
              <button
                type="button"
                onClick={() => {
                  onClose();
                  void logout().catch(() => undefined);
                }}
                disabled={isLoggingOut}
                className="flex w-full items-center gap-3 rounded-xl px-3 py-2.5 text-sm font-medium text-kumo-subtle transition-colors hover:bg-kumo-tint hover:text-kumo-default disabled:opacity-50"
              >
                <SignOut className="size-5 shrink-0" aria-hidden />
                退出登录
              </button>
            </div>
          </m.div>
        </div>
      )}
    </AnimatePresence>
  );
}
