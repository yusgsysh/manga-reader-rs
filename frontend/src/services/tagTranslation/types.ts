export type TranslationStatus = "idle" | "loading" | "ready" | "error";

export interface TagTranslationEntry {
  namespace: string;
  tag: string;
  translation: string;
  description?: string;
  /**
   * Lowercased `translation + "\0" + tag`, precomputed once when the database
   * is parsed so suggestion searches never re-allocate ~88k strings per call.
   */
  searchKey: string;
}

export interface TagTranslationDatabaseInfo {
  version?: string;
  sha?: string;
  loadedAt: number;
}

/**
 * Columnar storage keeps the session-long tag index compact: one object per
 * tag (44k entries in the bundled database) costs far more than parallel string
 * arrays. Public lookups still materialize TagTranslationEntry on demand.
 */
export interface TranslationRows {
  namespaces: string[];
  tags: string[];
  translations: string[];
  descriptions: Array<string | undefined>;
  searchKeys: string[];
}

export interface TranslationIndex {
  translationMap: Map<string, number>;
  rows: TranslationRows;
  namespaceMap: Map<string, string>;
  version?: string;
  sha?: string;
}
