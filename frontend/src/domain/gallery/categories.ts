import type { CSSProperties } from "react";
import type { GalleryCategory } from "../../types/gallery";

// Muted category palette matching the reference E-Hentai category selector.
// All fills are dark enough to share a single white ink with no per-chip
// contrast switching, so chips read as one consistent visual system.
interface CategoryMeta {
  label: string;
  from: string;
  to: string;
  border: string;
}

export const CATEGORY_META: Record<GalleryCategory, CategoryMeta> = {
  doujinshi: { label: "Doujinshi", from: "#9e2720", to: "#9e2720", border: "#9e2720" },
  manga: { label: "Manga", from: "#db6c24", to: "#db6c24", border: "#db6c24" },
  artistcg: { label: "Artist CG", from: "#d38f1d", to: "#d38f1d", border: "#d38f1d" },
  gamecg: { label: "Game CG", from: "#6a936d", to: "#6a936d", border: "#6a936d" },
  western: { label: "Western", from: "#ab9f60", to: "#ab9f60", border: "#ab9f60" },
  "non-h": { label: "Non-H", from: "#5fa9cf", to: "#5fa9cf", border: "#5fa9cf" },
  "image-set": { label: "Image Set", from: "#325ca2", to: "#325ca2", border: "#325ca2" },
  cosplay: { label: "Cosplay", from: "#6a32a2", to: "#6a32a2", border: "#6a32a2" },
  asianporn: { label: "Asian Porn", from: "#a23282", to: "#a23282", border: "#a23282" },
  misc: { label: "Misc", from: "#777777", to: "#777777", border: "#777777" },
  other: { label: "Other", from: "#777777", to: "#777777", border: "#777777" },
};

// Source order: row one is doujinshi → western, row two is non-h → misc.
export const ALL_CATEGORY_VALUES: GalleryCategory[] = [
  "doujinshi",
  "manga",
  "artistcg",
  "gamecg",
  "western",
  "non-h",
  "image-set",
  "cosplay",
  "asianporn",
  "misc",
];

function categoryMeta(category?: string): CategoryMeta {
  if (category && category in CATEGORY_META) {
    return CATEGORY_META[category as GalleryCategory];
  }
  return CATEGORY_META.other;
}

export function categoryLabel(category?: string): string {
  return categoryMeta(category).label;
}

// Returns the included categories in source order. An empty/undefined list
// means "all included" (ExHentai includes every category by default).
export function normalizeIncludedCategories(
  categories?: string[],
): GalleryCategory[] {
  if (!categories || categories.length === 0) return [...ALL_CATEGORY_VALUES];
  const set = new Set(categories);
  return ALL_CATEGORY_VALUES.filter((value) => set.has(value));
}

// Toggles one category's inclusion, keeping source order and never allowing
// the last included category to be removed.
export function toggleIncludedCategory(
  included: string[],
  category: string,
): string[] {
  const next = included.includes(category)
    ? included.filter((value) => value !== category)
    : [...included, category];
  if (next.length === 0) return included;
  return ALL_CATEGORY_VALUES.filter((value) => next.includes(value));
}

// Uniform white ink on every category fill keeps chips visually consistent.
export function categoryPillStyle(category?: string): CSSProperties {
  const meta = categoryMeta(category);
  return {
    backgroundColor: meta.from,
    color: "#ffffff",
  };
}
