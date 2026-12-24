import { useSearchParams } from "react-router";
import { useSearch } from "../hooks/gallery/useSearch";
import { GalleryGrid } from "../components/gallery/GalleryGrid";
import { GalleryGridSkeleton } from "../components/gallery/GallerySkeleton";
import { ErrorState } from "../components/common/ErrorState";
import { EmptyState } from "../components/common/EmptyState";
import { InfiniteScrollTrigger } from "../components/common/InfiniteScrollTrigger";
import { JumpSeekPanel } from "../components/common/JumpSeekPanel";
import { Input, Button } from "@cloudflare/kumo";
import { MagnifyingGlass, CaretDown, CaretUp } from "@phosphor-icons/react";
import { useMemo, useState } from "react";
import { AdvancedFilterFields } from "../components/search/AdvancedFilterFields";
import { TagFilterInput } from "../components/search/TagFilterInput";
import { CategoryFilter } from "../components/search/CategoryFilter";
import {
  ADVANCED_LABELS,
  parseAdvancedParams,
  isActiveValue,
  countActiveFilters,
  serializeAdvancedParams,
} from "../domain/gallery/advancedSearch";
import { FilterChip } from "../components/search/FilterChip";
import { ALL_CATEGORY_VALUES, normalizeIncludedCategories, toggleIncludedCategory } from "../domain/gallery/categories";
import type { AdvancedSearchOptions, ListingNavOptions } from "../types/gallery";
import { useLastListRoute } from "../hooks/useLastListRoute";
import { useDocumentTitle } from "../hooks/useDocumentTitle";

function parseTags(searchParams: URLSearchParams): string[] {
  const tags = searchParams.get("tags");
  if (!tags) return [];
  return tags.split(",").filter(Boolean);
}

function buildTagQuery(tags: string[]): string {
  return tags.map((tag) => `tag:${tag.trim()}`).join(" ");
}

export function SearchPage() {
  useLastListRoute("/search");
  useDocumentTitle("搜索");
  const [searchParams, setSearchParams] = useSearchParams();
  const q = searchParams.get("q") ?? "";
  const categoriesParam = searchParams.get("categories") ?? "";
  const appliedAdvancedOptions = parseAdvancedParams(searchParams);
  const appliedTags = parseTags(searchParams);
  const appliedNav: ListingNavOptions = {
    seek: searchParams.get("seek") ?? undefined,
    jump: searchParams.get("jump") ?? undefined,
  };
  // The URL is the source of truth for applied filters. Copy it into the
  // editable form state on mount and whenever the URL changes (browser
  // back/forward, chip removal, a new search), otherwise removing a filter and
  // pressing 搜索 again would resurrect the old pending value.
  const searchKey = searchParams.toString();

  const [inputValue, setInputValue] = useState(q);
  const [categories, setCategories] = useState(categoriesParam);
  const [pendingAdvancedOptions, setPendingAdvancedOptions] =
    useState<AdvancedSearchOptions>(appliedAdvancedOptions);
  const [pendingTags, setPendingTags] = useState<string[]>([]);
  const [syncedSearchKey, setSyncedSearchKey] = useState(searchKey);
  if (syncedSearchKey !== searchKey) {
    setSyncedSearchKey(searchKey);
    setInputValue(q);
    setCategories(categoriesParam);
    setPendingAdvancedOptions(appliedAdvancedOptions);
    setPendingTags([]);
  }
  const [showAdvanced, setShowAdvanced] = useState(false);

  const tagQuery = buildTagQuery(appliedTags);
  const fullQuery = [q, tagQuery].filter(Boolean).join(" ");

  const {
    data,
    isLoading,
    error,
    refetch,
    hasNextPage,
    isFetchingNextPage,
    isFetchNextPageError,
    fetchNextPage,
  } = useSearch({
    q: fullQuery || undefined,
    site: "exhentai",
    categories: categoriesParam,
    ...appliedAdvancedOptions,
    ...appliedNav,
  });

  const updateAdvancedFilter = (
    key: keyof AdvancedSearchOptions,
    value: string | boolean | number | undefined,
  ) => {
    setPendingAdvancedOptions((prev) => {
      const next = { ...prev };
      if (value === undefined || value === false || value === "") {
        delete next[key];
      } else {
        (next as Record<string, unknown>)[key] = value;
      }
      return next;
    });
  };

  const handleSearch = () => {
    const params = new URLSearchParams();
    if (inputValue.trim()) params.set("q", inputValue.trim());
    if (categories) params.set("categories", categories);
    const allTags = [...appliedTags, ...pendingTags];
    if (allTags.length > 0) params.set("tags", [...new Set(allTags)].join(","));
    serializeAdvancedParams(pendingAdvancedOptions).forEach((value, key) =>
      params.set(key, value),
    );
    setSearchParams(params);
    setPendingTags([]);
  };

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Enter") handleSearch();
  };

  // ExHentai semantics: every category is included by default; clicking one
  // excludes it. The `categories` param stores the still-included set, and an
  // empty value means "all included".
  const toggleCategory = (cat: string) => {
    setCategories((prev) => {
      const included = normalizeIncludedCategories(
        prev ? prev.split(",") : undefined,
      );
      const next = toggleIncludedCategory(included, cat);
      return next.length === ALL_CATEGORY_VALUES.length ? "" : next.join(",");
    });
  };

  const addPendingTag = (tag: string) => {
    setPendingTags((prev) => [...prev, tag]);
  };

  const removePendingTag = (tagToRemove: string) => {
    setPendingTags(pendingTags.filter((t) => t !== tagToRemove));
  };

  const removeAppliedTag = (tagToRemove: string) => {
    const newTags = appliedTags.filter((t) => t !== tagToRemove);
    const params = new URLSearchParams(searchParams);
    if (newTags.length > 0) {
      params.set("tags", newTags.join(","));
    } else {
      params.delete("tags");
    }
    setSearchParams(params);
  };

  const removeAppliedOption = (key: string) => {
    const params = new URLSearchParams(searchParams);
    params.delete(key);
    setSearchParams(params);
    // Keep the pending advanced state in step immediately; the URL-change
    // guard above also handles this on the next render.
    setPendingAdvancedOptions((current) => {
      if (!(key in current)) return current;
      const next = { ...current };
      delete next[key as keyof AdvancedSearchOptions];
      return next;
    });
  };

  const handleNavChange = (next: ListingNavOptions) => {
    const params = new URLSearchParams(searchParams);
    params.delete("seek");
    params.delete("jump");
    if (next.seek) params.set("seek", next.seek);
    if (next.jump) params.set("jump", next.jump);
    setSearchParams(params);
  };

  const resetAdvancedFilters = () => {
    setPendingAdvancedOptions({});
    setPendingTags([]);
  };

  const activeFilterCount =
    countActiveFilters(pendingAdvancedOptions) +
    appliedTags.length +
    pendingTags.length;
  const activeChips: { key: string; label: string; onRemove: () => void }[] = [
    ...appliedTags.map((tag) => ({
      key: `tag:${tag}`,
      label: tag,
      onRemove: () => removeAppliedTag(tag),
    })),
    ...(appliedNav.seek
      ? [
          {
            key: "seek",
            label: `定位 ${appliedNav.seek}`,
            onRemove: () => removeAppliedOption("seek"),
          },
        ]
      : []),
    ...(appliedNav.jump
      ? [
          {
            key: "jump",
            label: `偏移 ${appliedNav.jump}`,
            onRemove: () => removeAppliedOption("jump"),
          },
        ]
      : []),
    ...Object.entries(appliedAdvancedOptions)
      .filter(([, value]) => isActiveValue(value))
      .map(([key, value]) => ({
        key,
        label:
          value === true
            ? (ADVANCED_LABELS[key] ?? key)
            : `${ADVANCED_LABELS[key] ?? key}: ${value}`,
        onRemove: () => removeAppliedOption(key),
      })),
  ];

  // Memoized: the input above is uncontrolled page state, and without a
  // stable array every keystroke re-rendered the entire results grid.
  const galleries = useMemo(
    () => data?.pages.flatMap((page) => page.results) ?? [],
    [data],
  );
  const total = data?.pages[0]?.total ?? 0;
  const includedCategories = normalizeIncludedCategories(
    categories ? categories.split(",") : undefined,
  );

  return (
    <div className="space-y-5">
      {/* Sticky search bar. Sits right below the header, so a blur here would
          stack a second backdrop-filter layer on every scroll frame. */}
      <div
        role="search"
        aria-label="站内搜索"
        className="sticky top-[calc(var(--app-header-height)+env(safe-area-inset-top))] z-30 -mx-1 bg-kumo-base/95 px-1 py-3"
      >
        <div className="flex gap-2">
          <Input
            placeholder="搜索 Gallery..."
            aria-label="搜索 Gallery"
            enterKeyHint="search"
            value={inputValue}
            onChange={(e) => setInputValue(e.target.value)}
            onKeyDown={handleKeyDown}
            maxLength={200}
            className="min-w-0 flex-1"
          />
          <Button onClick={handleSearch} aria-label="搜索" className="shrink-0">
            <MagnifyingGlass className="size-4" weight="bold" aria-hidden />
            搜索
          </Button>
        </div>
      </div>

      {/* Filters */}
      <div className="card-surface p-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <CategoryFilter
            included={includedCategories}
            onToggle={toggleCategory}
            className="min-w-0 flex-1"
          />

          <button
            type="button"
            onClick={() => setShowAdvanced(!showAdvanced)}
            aria-expanded={showAdvanced}
            aria-controls="advanced-search-panel"
            className="flex min-h-8 shrink-0 items-center gap-2 rounded-lg px-2 text-sm font-medium text-kumo-subtle transition-colors hover:bg-kumo-tint hover:text-kumo-default"
          >
            {showAdvanced ? (
              <CaretUp className="size-4" weight="bold" aria-hidden />
            ) : (
              <CaretDown className="size-4" weight="bold" aria-hidden />
            )}
            高级搜索
            {activeFilterCount > 0 && (
              <span className="inline-flex items-center justify-center rounded-full bg-[var(--app-accent)] px-2 py-0.5 text-xs font-medium text-[var(--app-accent-contrast)]">
                {activeFilterCount}
              </span>
            )}
          </button>
        </div>
      </div>

      {/* Advanced panel */}
      {showAdvanced && (
        <div
          id="advanced-search-panel"
          className="card-surface space-y-6 p-4 sm:p-5"
        >
          <TagFilterInput
            appliedTags={appliedTags}
            pendingTags={pendingTags}
            onAddTag={addPendingTag}
            onRemovePendingTag={removePendingTag}
            onRemoveAppliedTag={removeAppliedTag}
          />

          <AdvancedFilterFields
            value={pendingAdvancedOptions}
            onChange={updateAdvancedFilter}
          />

          <JumpSeekPanel
            nav={data?.pages[0]?.nav}
            value={appliedNav}
            onChange={handleNavChange}
          />

          <div className="flex justify-end border-t border-kumo-hairline pt-4">
            <Button
              variant="secondary"
              onClick={resetAdvancedFilters}
              disabled={activeFilterCount === 0}
            >
              重置筛选器
            </Button>
          </div>
        </div>
      )}

      {/* Active filter chips */}
      {activeChips.length > 0 && (
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-xs text-kumo-subtle">已选筛选：</span>
          {activeChips.map((chip) => (
            <FilterChip
              key={chip.key}
              label={chip.label}
              onRemove={chip.onRemove}
            />
          ))}
        </div>
      )}

      {/* Results */}
      {isLoading && <GalleryGridSkeleton />}

      {error && (
        <ErrorState
          message={error.message || "搜索失败"}
          onRetry={() => refetch()}
        />
      )}

      {!isLoading && !error && data && galleries.length === 0 && (
        <EmptyState message="没有找到相关 Gallery，请修改搜索条件" />
      )}

      {!isLoading && !error && galleries.length > 0 && (
        <div className="space-y-4">
          <p
            className="text-sm text-kumo-subtle"
            aria-live="polite"
          >
            共找到 <span className="tnum font-medium text-kumo-default">{total}</span> 个结果
          </p>
          <GalleryGrid galleries={galleries} />
          <InfiniteScrollTrigger
            hasNextPage={!!hasNextPage}
            isFetchingNextPage={isFetchingNextPage}
            isFetchNextPageError={isFetchNextPageError}
            fetchNextPage={() => fetchNextPage()}
          />
        </div>
      )}
    </div>
  );
}
