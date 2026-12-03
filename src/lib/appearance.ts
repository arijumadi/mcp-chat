/**
 * Reading comfort settings: theme, density, chat font size and transcript width.
 *
 * Stored per client/device in `localStorage` (`jarvis.ui.*`) so each browser or
 * desktop window keeps its own sizing and theme independently of the shared
 * server settings table. On boot, missing local keys fall back to the server
 * settings (and then defaults).
 */

export type Theme = "system" | "light" | "dark";
export type Density = "comfortable" | "compact";
export type ChatWidth = "narrow" | "default" | "wide" | "full";

export interface Appearance {
  density: Density;
  /** Base size of the chat text, in px. Other chat sizes scale from it. */
  fontSize: number;
  chatWidth: ChatWidth;
}

export const FONT_SIZE = { min: 13, max: 19, step: 1, default: 15 } as const;

export const DEFAULT_THEME: Theme = "system";

export const DEFAULT_APPEARANCE: Appearance = {
  density: "comfortable",
  fontSize: FONT_SIZE.default,
  chatWidth: "default",
};

export const DENSITIES: ReadonlyArray<{ value: Density; label: string; hint: string }> = [
  { value: "comfortable", label: "Comfortable", hint: "Roomy spacing" },
  { value: "compact", label: "Compact", hint: "Fits more on screen" },
];

/** `px` is the transcript's maximum width; null means no limit. */
export const WIDTHS: ReadonlyArray<{ value: ChatWidth; label: string; px: number | null }> = [
  { value: "narrow", label: "Narrow", px: 640 },
  { value: "default", label: "Default", px: 760 },
  { value: "wide", label: "Wide", px: 960 },
  { value: "full", label: "Full", px: null },
];

export const SETTING_KEYS = {
  theme: "theme",
  density: "ui.density",
  fontSize: "ui.fontSize",
  chatWidth: "ui.chatWidth",
} as const;

export const CLIENT_STORAGE_KEYS = {
  theme: "jarvis.ui.theme",
  density: "jarvis.ui.density",
  fontSize: "jarvis.ui.fontSize",
  chatWidth: "jarvis.ui.chatWidth",
} as const;

function clampFontSize(value: number): number {
  const rounded = Math.round(value / FONT_SIZE.step) * FONT_SIZE.step;
  return Math.min(FONT_SIZE.max, Math.max(FONT_SIZE.min, rounded));
}

function parseTheme(raw: string | null | undefined): Theme | null {
  return raw === "system" || raw === "light" || raw === "dark" ? raw : null;
}

/** Read the theme from settings, falling back to `"system"` for anything invalid. */
export function readTheme(settings: Record<string, string | undefined>): Theme {
  return parseTheme(settings[SETTING_KEYS.theme]) ?? DEFAULT_THEME;
}

function defaultStorage(): Storage | null {
  if (typeof window === "undefined") return null;
  try {
    return window.localStorage;
  } catch {
    return null;
  }
}

/** Read any client-stored appearance overrides (including theme) from localStorage. */
export function readClientAppearanceSettings(
  storage: Storage | null = defaultStorage(),
): Record<string, string> {
  if (!storage) return {};
  const result: Record<string, string> = {};
  try {
    const theme = parseTheme(storage.getItem(CLIENT_STORAGE_KEYS.theme));
    if (theme) result[SETTING_KEYS.theme] = theme;

    const density = DENSITIES.find(
      (item) => item.value === storage.getItem(CLIENT_STORAGE_KEYS.density),
    );
    if (density) result[SETTING_KEYS.density] = density.value;

    const rawFontSize = storage.getItem(CLIENT_STORAGE_KEYS.fontSize);
    if (rawFontSize !== null && rawFontSize.trim() !== "") {
      const parsed = Number(rawFontSize);
      if (Number.isFinite(parsed)) {
        result[SETTING_KEYS.fontSize] = String(clampFontSize(parsed));
      }
    }

    const width = WIDTHS.find(
      (item) => item.value === storage.getItem(CLIENT_STORAGE_KEYS.chatWidth),
    );
    if (width) result[SETTING_KEYS.chatWidth] = width.value;
  } catch {
    return {};
  }
  return result;
}

/** Overlay client-stored appearance overrides on top of server settings. */
export function mergeClientAppearanceSettings(
  serverSettings: Record<string, string>,
  storage: Storage | null = defaultStorage(),
): Record<string, string> {
  return { ...serverSettings, ...readClientAppearanceSettings(storage) };
}

/** Persist reading comfort settings to client localStorage. */
export function saveClientAppearance(
  appearance: Appearance,
  storage: Storage | null = defaultStorage(),
): void {
  if (!storage) return;
  storage.setItem(CLIENT_STORAGE_KEYS.density, appearance.density);
  storage.setItem(CLIENT_STORAGE_KEYS.fontSize, String(appearance.fontSize));
  storage.setItem(CLIENT_STORAGE_KEYS.chatWidth, appearance.chatWidth);
}

/** Persist the theme choice to client localStorage. */
export function saveClientTheme(
  theme: Theme,
  storage: Storage | null = defaultStorage(),
): void {
  if (!storage) return;
  storage.setItem(CLIENT_STORAGE_KEYS.theme, theme);
}

/** Read the appearance from settings, falling back to defaults for anything invalid. */
export function readAppearance(settings: Record<string, string | undefined>): Appearance {
  const density = DENSITIES.find((item) => item.value === settings[SETTING_KEYS.density]);
  const width = WIDTHS.find((item) => item.value === settings[SETTING_KEYS.chatWidth]);
  const raw = settings[SETTING_KEYS.fontSize];
  const parsed = raw === undefined || raw.trim() === "" ? Number.NaN : Number(raw);
  return {
    density: density?.value ?? DEFAULT_APPEARANCE.density,
    fontSize: Number.isFinite(parsed) ? clampFontSize(parsed) : DEFAULT_APPEARANCE.fontSize,
    chatWidth: width?.value ?? DEFAULT_APPEARANCE.chatWidth,
  };
}

/** Settings entries to store for an appearance. */
export function appearanceSettings(appearance: Appearance): Record<string, string> {
  return {
    [SETTING_KEYS.density]: appearance.density,
    [SETTING_KEYS.fontSize]: String(appearance.fontSize),
    [SETTING_KEYS.chatWidth]: appearance.chatWidth,
  };
}

export function widthPx(width: ChatWidth): number | null {
  return WIDTHS.find((item) => item.value === width)?.px ?? null;
}

/** Apply an appearance to the document. */
export function applyAppearance(
  appearance: Appearance,
  root: HTMLElement = document.documentElement,
): void {
  root.dataset.density = appearance.density;
  root.style.setProperty("--chat-fs", `${appearance.fontSize}px`);
  const px = widthPx(appearance.chatWidth);
  root.style.setProperty("--chat-width", px === null ? "100%" : `${px}px`);
}
