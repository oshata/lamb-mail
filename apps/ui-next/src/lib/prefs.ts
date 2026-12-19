import { setActiveLocale, type AppLocale } from "../i18n";

const UNDO_KEY = "lm-mail:undo-send-secs";
const ACCENT_KEY = "lm-mail:accent";
const DENSITY_KEY = "lm-mail:density";
const LOCALE_KEY = "lm-mail:locale";
const BACKDROP_KEY = "lm-mail:backdrop";
const NOTIF_KEY = "lm-mail:notifications";
const MARK_READ_DELAY_KEY = "lm-mail:mark-read-delay-ms";
const MINIMIZE_ON_CLOSE_KEY = "lm-mail:minimize-on-close";
const READER_ZOOM_KEY = "lm-mail:reader-zoom";
const AI_ENABLED_KEY = "lm-mail:ai-enabled";

export const DEFAULT_ACCENT = "#28CD41";

export const MARK_READ_DELAY_OPTIONS = [
  { label: "Immediately", ms: 0 },
  { label: "After 2 seconds", ms: 2000 },
  { label: "Manually", ms: -1 },
] as const;

export const DEFAULT_UNDO_HOLD_SECS = 10;
export const MAX_UNDO_HOLD_SECS = 3600;
export const UNDO_HOLD_OPTIONS = [0, 5, 10, 30, 60, 120, 300, 600] as const;

export function formatHoldDuration(secs: number): string {
  const s = Math.max(0, Math.round(secs));
  if (s === 0) return "Off";
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  const rem = s % 60;
  return rem === 0 ? `${m}m` : `${m}m ${rem}s`;
}

export type ListDensity = "comfortable" | "compact";
export type BackdropTint = "sunset" | "neutral" | "ocean" | "forest" | "amber";

export const BACKDROP_OPTIONS: readonly { readonly id: BackdropTint; readonly label: string }[] = [
  { id: "neutral", label: "Neutral" },
  { id: "sunset", label: "Cal Sunset" },
  { id: "ocean", label: "Pacific Mist" },
  { id: "forest", label: "Redwood" },
  { id: "amber", label: "Golden Hour" },
] as const;

export const ACCENT_SWATCHES = [
  { name: "Green", value: "#28CD41" },
  { name: "Blue", value: "#3478F6" },
  { name: "Purple", value: "#AF52DE" },
  { name: "Pink", value: "#FF2D55" },
  { name: "Orange", value: "#FF9500" },
] as const;

export function getUndoHoldSecs(): number {
  try {
    const raw = localStorage.getItem(UNDO_KEY);
    if (raw === null) return DEFAULT_UNDO_HOLD_SECS;
    const n = Number(raw);
    if (Number.isInteger(n) && n >= 0 && n <= MAX_UNDO_HOLD_SECS) return n;
  } catch {
    // localStorage unavailable
  }
  return DEFAULT_UNDO_HOLD_SECS;
}

export function setUndoHoldSecs(secs: number): void {
  const clamped = Math.max(0, Math.min(MAX_UNDO_HOLD_SECS, Math.round(secs)));
  try {
    localStorage.setItem(UNDO_KEY, String(clamped));
  } catch {
    // localStorage unavailable
  }
}

export function getAccentPref(): string {
  try {
    return localStorage.getItem(ACCENT_KEY) || DEFAULT_ACCENT;
  } catch {
    return DEFAULT_ACCENT;
  }
}

export function setAccentPref(color: string): void {
  try {
    localStorage.setItem(ACCENT_KEY, color);
  } catch {
    // ignore
  }
  if (typeof document !== "undefined") {
    document.documentElement.style.setProperty("--fill-selected", color);
  }
}

export function getDensityPref(): ListDensity {
  try {
    return localStorage.getItem(DENSITY_KEY) === "compact" ? "compact" : "comfortable";
  } catch {
    return "comfortable";
  }
}

export function setDensityPref(density: ListDensity): void {
  try {
    localStorage.setItem(DENSITY_KEY, density);
  } catch {
    // ignore
  }
  if (typeof document !== "undefined") {
    document.documentElement.dataset.density = density;
  }
}

export function getLocalePref(): AppLocale {
  try {
    const v = localStorage.getItem(LOCALE_KEY);
    if (v === "system" || v === "en" || v === "es" || v === "fr" || v === "ar") {
      return v;
    }
  } catch {
    // ignore
  }
  return "en";
}

export function setLocalePref(loc: AppLocale): void {
  try {
    localStorage.setItem(LOCALE_KEY, loc);
  } catch {
    // ignore
  }
  setActiveLocale(loc);
}

export function getBackdropPref(): BackdropTint {
  try {
    const v = localStorage.getItem(BACKDROP_KEY);
    if (v === "sunset" || v === "neutral" || v === "ocean" || v === "forest" || v === "amber") {
      return v;
    }
  } catch {
    // ignore
  }
  return "neutral";
}

export function setBackdropPref(tint: BackdropTint): void {
  try {
    localStorage.setItem(BACKDROP_KEY, tint);
  } catch {
    // ignore
  }
  if (typeof document !== "undefined") {
    document.documentElement.dataset.backdrop = tint;
  }
}

export function getNotificationsPref(): boolean {
  try {
    return localStorage.getItem(NOTIF_KEY) !== "false";
  } catch {
    return true;
  }
}

export function setNotificationsPref(on: boolean): void {
  try {
    localStorage.setItem(NOTIF_KEY, on ? "true" : "false");
  } catch {
    // ignore
  }
}

export function getMarkReadDelayMs(): number {
  try {
    const raw = localStorage.getItem(MARK_READ_DELAY_KEY);
    if (raw === null) return 2000;
    const n = Number(raw);
    if (n === 0 || n === 2000 || n === -1) return n;
  } catch {
    // ignore
  }
  return 2000;
}

export function setMarkReadDelayMs(ms: number): void {
  try {
    localStorage.setItem(MARK_READ_DELAY_KEY, String(ms));
  } catch {
    // ignore
  }
}

export function getMinimizeOnClosePref(): boolean {
  try {
    return localStorage.getItem(MINIMIZE_ON_CLOSE_KEY) === "true";
  } catch {
    return false;
  }
}

export function setMinimizeOnClosePref(on: boolean): void {
  try {
    localStorage.setItem(MINIMIZE_ON_CLOSE_KEY, on ? "true" : "false");
  } catch {
    // ignore
  }
}

export function getReaderZoomPref(): number {
  try {
    const raw = Number(localStorage.getItem(READER_ZOOM_KEY));
    if (Number.isFinite(raw) && raw >= 85 && raw <= 150) return raw;
  } catch {
    // ignore
  }
  return 100;
}

export function setReaderZoomPref(pct: number): void {
  const clamped = Math.max(85, Math.min(150, Math.round(pct)));
  try {
    localStorage.setItem(READER_ZOOM_KEY, String(clamped));
  } catch {
    // ignore
  }
}

export function hasAiEnabledPref(): boolean {
  try {
    return localStorage.getItem(AI_ENABLED_KEY) !== null;
  } catch {
    return false;
  }
}

export function getAiEnabledPref(): boolean {
  try {
    return localStorage.getItem(AI_ENABLED_KEY) === "true";
  } catch {
    return false;
  }
}

export function setAiEnabledPref(on: boolean): void {
  try {
    localStorage.setItem(AI_ENABLED_KEY, on ? "true" : "false");
  } catch {
    // ignore
  }
}

export function applyAppearancePrefs(): void {
  setAccentPref(getAccentPref());
  setDensityPref(getDensityPref());
  setBackdropPref(getBackdropPref());
  setActiveLocale(getLocalePref());
}
