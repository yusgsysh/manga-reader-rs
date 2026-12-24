import { cn } from "@cloudflare/kumo";

interface ToggleSwitchProps {
  checked: boolean;
  onCheckedChange: (checked: boolean) => void;
  /** Accessible name; also used by callers as the visible row label. */
  label: string;
  disabled?: boolean;
  className?: string;
}

/**
 * App-owned switch used wherever a toggle needs to follow the user's accent
 * colour. Kumo's Switch hard-codes its checked track to blue, so the two
 * reader preferences and settings toggles share this primitive instead.
 */
export function ToggleSwitch({
  checked,
  onCheckedChange,
  label,
  disabled,
  className,
}: ToggleSwitchProps) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onCheckedChange(!checked)}
      className={cn(
        "relative inline-flex h-6 w-11 shrink-0 items-center rounded-full border-2 border-transparent transition-colors duration-150 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--app-accent)] disabled:cursor-not-allowed disabled:opacity-50",
        checked
          ? "bg-[var(--app-accent)]"
          : "bg-kumo-fill ring-1 ring-kumo-hairline ring-inset",
        className,
      )}
    >
      <span
        aria-hidden
        className={cn(
          "pointer-events-none block size-5 rounded-full bg-white shadow-[0_1px_2px_rgb(0_0_0/0.25)] transition-transform duration-150",
          checked ? "translate-x-5" : "translate-x-0",
        )}
      />
    </button>
  );
}
