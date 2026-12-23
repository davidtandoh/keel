// Theme mode (P3-3, D1 + D2): System, Dark or Light — no extra palettes.
// A saved Dark or Light wins. System, or no saved choice, follows
// prefers-color-scheme live and falls back to dark when the browser cannot
// say. src/theme-init.js applies the same rule before first paint.
import { useEffect, useState } from "react";
import { persist, stored } from "../model";

export type Theme = "dark" | "light";
export type ThemeMode = "system" | Theme;
export const THEME_KEY = "keel.theme";
export const THEME_MODES: [ThemeMode, string][] = [
  ["system", "System"],
  ["dark", "Dark"],
  ["light", "Light"],
];
const LIGHT_QUERY = "(prefers-color-scheme: light)";

/** The saved mode. Anything else, including nothing, means System. */
export function readThemeMode(): ThemeMode {
  const saved = stored(THEME_KEY, "");
  return saved === "dark" || saved === "light" ? saved : "system";
}

export function saveThemeMode(mode: ThemeMode) {
  persist(THEME_KEY, mode);
}

function lightQuery(): MediaQueryList | null {
  try {
    return typeof window.matchMedia === "function"
      ? (window.matchMedia(LIGHT_QUERY) ?? null)
      : null;
  } catch {
    return null;
  }
}

/** The system's theme; dark unless the browser explicitly prefers light. */
export function systemTheme(): Theme {
  return lightQuery()?.matches === true ? "light" : "dark";
}

export const resolveTheme = (mode: ThemeMode, system: Theme): Theme =>
  mode === "system" ? system : mode;

/** The system theme, kept current while the OS setting changes. */
export function useSystemTheme(): Theme {
  const [theme, setTheme] = useState<Theme>(systemTheme);
  useEffect(() => {
    const query = lightQuery();
    if (!query || typeof query.addEventListener !== "function") return;
    const update = () => setTheme(query.matches ? "light" : "dark");
    update();
    query.addEventListener("change", update);
    return () => query.removeEventListener("change", update);
  }, []);
  return theme;
}
