import type { Tag } from "../../types/gallery";
import type { TranslationIndex, TranslationRows } from "./types";

interface RawDbEntry {
  name?: string;
  intro?: string;
}

interface RawDbNamespace {
  namespace: string;
  data?: Record<string, RawDbEntry>;
}

interface RawDbRoot {
  version?: string | number;
  head?: { sha?: string };
  data?: RawDbNamespace[];
}

const NAMESPACE_TRANSLATIONS_KEY = "rows";

export function getTagKey(tag: Pick<Tag, "namespace" | "name">): string {
  return `${tag.namespace}:${tag.name}`;
}

function cleanText(text: string): string {
  if (text.indexOf("<") === -1) return text.trim();
  return text.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();
}

export function parseDb(data: unknown): TranslationIndex {
  const root = data as RawDbRoot;
  const translationMap = new Map<string, number>();
  const namespaceMap = new Map<string, string>();
  const rows: TranslationRows = {
    namespaces: [],
    tags: [],
    translations: [],
    descriptions: [],
    searchKeys: [],
  };

  for (const ns of root.data ?? []) {
    const namespace = ns.namespace;
    const entries = ns.data ?? {};

    for (const [tagName, info] of Object.entries(entries)) {
      const translation = cleanText(info.name ?? "");
      if (!translation) continue;

      const description = info.intro ? cleanText(info.intro) : undefined;
      const key = getTagKey({ namespace, name: tagName });
      const searchKey = `${translation}\0${tagName}`.toLowerCase();
      const existing = translationMap.get(key);
      if (existing !== undefined) {
        // Match Map semantics for duplicate upstream keys: last value wins,
        // without retaining an extra row that searches would also return.
        rows.translations[existing] = translation;
        rows.descriptions[existing] = description;
        rows.searchKeys[existing] = searchKey;
        continue;
      }
      translationMap.set(key, rows.tags.length);
      rows.namespaces.push(namespace);
      rows.tags.push(tagName);
      rows.translations.push(translation);
      rows.descriptions.push(description);
      rows.searchKeys.push(searchKey);
    }

    if (namespace === NAMESPACE_TRANSLATIONS_KEY) {
      for (const [tagName, info] of Object.entries(entries)) {
        const translation = cleanText(info.name ?? "");
        if (translation) namespaceMap.set(tagName, translation);
      }
    }
  }

  return {
    translationMap,
    rows,
    namespaceMap,
    version: root.version?.toString(),
    sha: root.head?.sha,
  };
}
