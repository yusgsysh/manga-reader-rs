import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { ThemeContext, type ResolvedTheme, type ThemeMode } from "./theme";
import {
  ACCENT_STORAGE_KEY,
  accentContrast,
  isValidHexColor,
  mixHex,
  normalizeAccent,
  resolveAccent,
} from "../lib/accent";

const STORAGE_KEY = "manga-reader-theme";

function readStorage(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

function writeStorage(key: string, value: string | null): void {
  try {
    if (value === null) window.localStorage.removeItem(key);
    else window.localStorage.setItem(key, value);
  } catch {
    // Storage can be disabled (privacy mode, blocked cookies); theme state
    // still works for this page load, it just cannot persist.
  }
}

function getInitialMode(): ThemeMode {
  const stored = readStorage(STORAGE_KEY);
  if (stored === "light" || stored === "dark" || stored === "system") {
    return stored;
  }
  // No explicit choice: follow the system preference (login page included).
  return "system";
}

function getInitialAccent(): string | null {
  const stored = readStorage(ACCENT_STORAGE_KEY);
  return stored && isValidHexColor(stored) ? normalizeAccent(stored) : null;
}

export function ThemeProvider({ children }: { children: ReactNode }) {
  const [mode, setModeState] = useState<ThemeMode>(getInitialMode);
  const [accent, setAccentState] = useState<string | null>(getInitialAccent);
  const [systemPrefersDark, setSystemPrefersDark] = useState(
    () => window.matchMedia("(prefers-color-scheme: dark)").matches,
  );

  const resolvedMode: ResolvedTheme =
    mode === "system" ? (systemPrefersDark ? "dark" : "light") : mode;

  useEffect(() => {
    const mql = window.matchMedia("(prefers-color-scheme: dark)");
    const listener = (e: MediaQueryListEvent) => setSystemPrefersDark(e.matches);
    mql.addEventListener("change", listener);
    return () => mql.removeEventListener("change", listener);
  }, []);

  useEffect(() => {
    document.documentElement.setAttribute("data-mode", resolvedMode);
    writeStorage(STORAGE_KEY, mode);
  }, [mode, resolvedMode]);

  // Apply the accent override on the root element. Every accent (including the
  // default) resolves to a concrete per-mode color, so the behavior is uniform.
  // Derived tokens such as --app-accent-soft and --app-ring are color-mix()
  // expressions over --app-accent, so they follow automatically.
  const appliedAccent = resolveAccent(accent, resolvedMode);

  useLayoutEffect(() => {
    const root = document.documentElement;
    root.style.setProperty("--app-accent", appliedAccent);
    root.style.setProperty(
      "--app-accent-contrast",
      accentContrast(appliedAccent),
    );
    root.style.setProperty("--color-kumo-brand", appliedAccent);
    root.style.setProperty(
      "--color-kumo-brand-hover",
      mixHex(
        appliedAccent,
        resolvedMode === "dark" ? "#ffffff" : "#000000",
        0.18,
      ),
    );
  }, [appliedAccent, resolvedMode]);

  const setMode = useCallback((next: ThemeMode) => {
    setModeState(next);
  }, []);

  const setAccent = useCallback((next: string | null) => {
    setAccentState(next ? normalizeAccent(next) : null);
  }, []);

  useEffect(() => {
    writeStorage(ACCENT_STORAGE_KEY, accent);
  }, [accent]);

  const value = useMemo(
    () => ({ mode, resolvedMode, setMode, accent, setAccent }),
    [mode, resolvedMode, setMode, accent, setAccent],
  );

  return (
    <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>
  );
}
