import type { DatePreset, MediaPolicy, ThemeMode } from "../types/ipc";

const STORAGE_KEY = "tg-archive:ui-preferences:v1";

export interface UiPreferences {
  themeMode: ThemeMode;
  exportDatePreset: DatePreset;
  exportCustomStartDate: string;
  exportCustomEndDate: string;
  exportOutputDir: string;
  mediaPolicy: MediaPolicy;
  maxFileSizeMb: number;
  incremental: boolean;
  exportMarkdown: boolean;
  exportJsonl: boolean;
  forceCloseRunning: boolean;
}

export const DEFAULT_UI_PREFERENCES: Readonly<UiPreferences> = Object.freeze({
  themeMode: "system",
  exportDatePreset: "all",
  exportCustomStartDate: "",
  exportCustomEndDate: "",
  exportOutputDir: "",
  mediaPolicy: "documents_and_images",
  maxFileSizeMb: 50,
  incremental: false,
  exportMarkdown: true,
  exportJsonl: true,
  forceCloseRunning: false,
});

const VALID_THEME_MODES = new Set<ThemeMode>(["system", "light", "dark"]);
const VALID_DATE_PRESETS = new Set<DatePreset>([
  "all",
  "this_month",
  "last_month",
  "last_7_days",
  "last_30_days",
  "custom",
]);
const VALID_MEDIA_POLICIES = new Set<MediaPolicy>([
  "all",
  "documents_and_images",
  "images_only",
  "documents_only",
  "metadata_only",
]);

function clampMaxFileSizeMb(val: unknown): number {
  if (typeof val !== "number" || !Number.isFinite(val) || val <= 0) {
    return 0;
  }
  return Math.min(0xffffffff, Math.trunc(val));
}

export function loadUiPreferences(): UiPreferences {
  if (typeof window === "undefined" || !window.localStorage) {
    return { ...DEFAULT_UI_PREFERENCES };
  }
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) {
      return { ...DEFAULT_UI_PREFERENCES };
    }
    const parsed = JSON.parse(raw) as Partial<Record<keyof UiPreferences, unknown>>;
    if (!parsed || typeof parsed !== "object") {
      return { ...DEFAULT_UI_PREFERENCES };
    }
    return {
      themeMode:
        typeof parsed.themeMode === "string" &&
        VALID_THEME_MODES.has(parsed.themeMode as ThemeMode)
          ? (parsed.themeMode as ThemeMode)
          : DEFAULT_UI_PREFERENCES.themeMode,
      exportDatePreset:
        typeof parsed.exportDatePreset === "string" &&
        VALID_DATE_PRESETS.has(parsed.exportDatePreset as DatePreset)
          ? (parsed.exportDatePreset as DatePreset)
          : DEFAULT_UI_PREFERENCES.exportDatePreset,
      exportCustomStartDate:
        typeof parsed.exportCustomStartDate === "string"
          ? parsed.exportCustomStartDate
          : DEFAULT_UI_PREFERENCES.exportCustomStartDate,
      exportCustomEndDate:
        typeof parsed.exportCustomEndDate === "string"
          ? parsed.exportCustomEndDate
          : DEFAULT_UI_PREFERENCES.exportCustomEndDate,
      exportOutputDir:
        typeof parsed.exportOutputDir === "string"
          ? parsed.exportOutputDir
          : DEFAULT_UI_PREFERENCES.exportOutputDir,
      mediaPolicy:
        typeof parsed.mediaPolicy === "string" &&
        VALID_MEDIA_POLICIES.has(parsed.mediaPolicy as MediaPolicy)
          ? (parsed.mediaPolicy as MediaPolicy)
          : DEFAULT_UI_PREFERENCES.mediaPolicy,
      maxFileSizeMb:
        parsed.maxFileSizeMb !== undefined
          ? clampMaxFileSizeMb(parsed.maxFileSizeMb)
          : DEFAULT_UI_PREFERENCES.maxFileSizeMb,
      incremental:
        typeof parsed.incremental === "boolean"
          ? parsed.incremental
          : DEFAULT_UI_PREFERENCES.incremental,
      exportMarkdown:
        typeof parsed.exportMarkdown === "boolean"
          ? parsed.exportMarkdown
          : DEFAULT_UI_PREFERENCES.exportMarkdown,
      exportJsonl:
        typeof parsed.exportJsonl === "boolean"
          ? parsed.exportJsonl
          : DEFAULT_UI_PREFERENCES.exportJsonl,
      forceCloseRunning:
        typeof parsed.forceCloseRunning === "boolean"
          ? parsed.forceCloseRunning
          : DEFAULT_UI_PREFERENCES.forceCloseRunning,
    };
  } catch {
    return { ...DEFAULT_UI_PREFERENCES };
  }
}

export function saveUiPreferences(prefs: UiPreferences): void {
  if (typeof window === "undefined" || !window.localStorage) {
    return;
  }
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // 忽略本地存储配额不足或隐私模式下的写入失败
  }
}
