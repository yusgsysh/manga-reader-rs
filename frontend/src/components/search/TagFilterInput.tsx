import { useCallback, useEffect, useRef, useState } from "react";
import { Input, cn } from "@cloudflare/kumo";
import { X } from "@phosphor-icons/react";
import { useTagTranslation } from "../../hooks/tag/useTagTranslation";
import {
  useTagPreferences,
  TAG_ACTION_CHIP_CLASS,
} from "../../hooks/tag/useTagPreferences";
import { Section } from "../ui";
import { FilterChip } from "./FilterChip";

interface TagFilterInputProps {
  appliedTags?: string[];
  pendingTags: string[];
  onAddTag: (tag: string) => void;
  onRemovePendingTag: (tag: string) => void;
  onRemoveAppliedTag?: (tag: string) => void;
  disabled?: boolean;
}

type TagSuggestion = { namespace: string; tag: string; translation: string };

// Stable empty list so deriving `suggestions` never changes identity.
const EMPTY_SUGGESTIONS: TagSuggestion[] = [];

export function TagFilterInput({
  appliedTags = [],
  pendingTags,
  onAddTag,
  onRemovePendingTag,
  onRemoveAppliedTag,
  disabled,
}: TagFilterInputProps) {
  const [tagInput, setTagInput] = useState("");
  // Search runs debounced (see effect below): scanning ~44k translation
  // entries per keystroke dropped frames while typing on low-end devices.
  // Results are tagged with the query they belong to and filtered during
  // render, so the effect never has to setState synchronously.
  const [pendingQuery, setPendingQuery] = useState("");
  const [results, setResults] = useState<TagSuggestion[]>([]);
  const [resultsQuery, setResultsQuery] = useState("");
  const [dismissed, setDismissed] = useState(false);
  const [selectedIndex, setSelectedIndex] = useState(-1);

  const tagInputRef = useRef<HTMLInputElement>(null);
  const suggestionsRef = useRef<HTMLDivElement>(null);

  const { searchTags, ready: tagDbReady } = useTagTranslation();
  const { getTagRule } = useTagPreferences();

  const suggestions =
    pendingQuery.length > 0 && resultsQuery === pendingQuery
      ? results
      : EMPTY_SUGGESTIONS;
  const showSuggestions = !dismissed && suggestions.length > 0;

  const addTag = (tagValue?: string) => {
    const tag = (tagValue ?? tagInput).trim();
    if (!tag) return;
    if (pendingTags.includes(tag) || appliedTags.includes(tag)) {
      setTagInput("");
      setDismissed(true);
      setSelectedIndex(-1);
      return;
    }
    onAddTag(tag);
    setTagInput("");
    setDismissed(true);
    setSelectedIndex(-1);
  };

  const handleTagKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setSelectedIndex((prev) => Math.min(prev + 1, suggestions.length - 1));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSelectedIndex((prev) => Math.max(prev - 1, -1));
    } else if (e.key === "Escape") {
      setDismissed(true);
      setSelectedIndex(-1);
    } else if (
      e.key === "Enter" &&
      selectedIndex >= 0 &&
      suggestions[selectedIndex]
    ) {
      e.preventDefault();
      const s = suggestions[selectedIndex];
      addTag(`${s.namespace}:${s.tag}`);
    }
  };

  const handleTagInputChange = useCallback(
    (e: React.ChangeEvent<HTMLInputElement>) => {
      const value = e.target.value;
      setTagInput(value);
      setSelectedIndex(-1);
      setPendingQuery(value.trim());
      setDismissed(false);
    },
    [],
  );

  useEffect(() => {
    if (!tagDbReady || pendingQuery.length === 0) return;
    const timer = setTimeout(() => {
      setResults(searchTags(pendingQuery, 6));
      setResultsQuery(pendingQuery);
    }, 150);
    return () => clearTimeout(timer);
  }, [pendingQuery, tagDbReady, searchTags]);

  useEffect(() => {
    const handleClickOutside = (e: MouseEvent) => {
      if (
        suggestionsRef.current &&
        !suggestionsRef.current.contains(e.target as Node) &&
        tagInputRef.current &&
        !tagInputRef.current.contains(e.target as Node)
      ) {
        setDismissed(true);
      }
    };
    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, []);

  return (
    <Section title="标签">
      <div className="relative">
        <Input
          ref={tagInputRef}
          placeholder="输入标签搜索"
          aria-label="搜索标签"
          aria-autocomplete="list"
          aria-expanded={showSuggestions}
          disabled={disabled}
          value={tagInput}
          onChange={handleTagInputChange}
          onKeyDown={handleTagKeyDown}
          onFocus={() => {
            setDismissed(false);
          }}
          className="w-full"
        />
        {showSuggestions && (
          <div
            ref={suggestionsRef}
            className="absolute top-full right-0 left-0 z-20 mt-1 max-h-56 overflow-y-auto rounded-xl border border-kumo-hairline bg-kumo-elevated p-1 shadow-[var(--app-shadow-lg)]"
            role="listbox"
          >
            {suggestions.map((s, index) => (
              <button
                key={`${s.namespace}:${s.tag}`}
                type="button"
                role="option"
                aria-selected={index === selectedIndex}
                className={cn(
                  "flex w-full items-center justify-between gap-3 rounded-lg px-2.5 py-2 text-left text-xs transition-colors hover:bg-kumo-tint",
                  index === selectedIndex ? "bg-kumo-tint" : "",
                )}
                onClick={() => addTag(`${s.namespace}:${s.tag}`)}
                onMouseEnter={() => setSelectedIndex(index)}
              >
                <span className="truncate font-mono text-[11px] text-kumo-subtle">
                  {s.namespace}:{s.tag}
                </span>
                <span className="shrink-0 text-[11px] text-kumo-default">
                  {s.translation}
                </span>
              </button>
            ))}
          </div>
        )}
      </div>

      {(appliedTags.length > 0 || pendingTags.length > 0) && (
        <div className="mt-2 flex flex-wrap gap-1.5">
          {appliedTags.map((tag) => {
            const rule = getTagRule(tag);
            return (
              <FilterChip
                key={`applied-${tag}`}
                label={tag}
                onRemove={() => onRemoveAppliedTag?.(tag)}
                className={
                  rule ? TAG_ACTION_CHIP_CLASS[rule.action] : undefined
                }
              />
            );
          })}
          {pendingTags.map((tag) => {
            const rule = getTagRule(tag);
            return (
              <span
                key={`pending-${tag}`}
                className={cn(
                  "inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-xs font-medium",
                  rule
                    ? TAG_ACTION_CHIP_CLASS[rule.action]
                    : "bg-kumo-recessed text-kumo-subtle",
                )}
              >
                {tag}
                <button
                  type="button"
                  onClick={() => onRemovePendingTag(tag)}
                  aria-label={`移除标签 ${tag}`}
                  className="flex size-6 items-center justify-center rounded-full transition-colors hover:bg-black/10 dark:hover:bg-white/15"
                >
                  <X className="size-3" weight="bold" aria-hidden />
                </button>
              </span>
            );
          })}
        </div>
      )}
    </Section>
  );
}
