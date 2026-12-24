import { cn } from "@cloudflare/kumo";
import { categoryPillStyle } from "../../domain/gallery/categories";
import { CATEGORIES } from "../../domain/gallery/advancedSearch";

interface CategoryFilterProps {
  included: string[];
  onToggle: (value: string) => void;
  disabled?: boolean;
  className?: string;
}

export function CategoryFilter({
  included,
  onToggle,
  disabled,
  className,
}: CategoryFilterProps) {
  return (
    <div
      role="group"
      aria-label="分类筛选"
      className={cn("flex flex-wrap gap-1.5", className)}
    >
      {CATEGORIES.map((cat) => {
        const active = included.includes(cat.value);
        return (
          <button
            key={cat.value}
            type="button"
            onClick={() => onToggle(cat.value)}
            aria-pressed={active}
            disabled={disabled}
            style={active ? categoryPillStyle(cat.value) : undefined}
            className={cn(
              "filter-pill disabled:opacity-50",
              active && "border-transparent",
            )}
          >
            {cat.label}
          </button>
        );
      })}
    </div>
  );
}
