import { useEffect, type KeyboardEvent } from "react";
import { AlertTriangle, Info, X } from "lucide-react";
import { ClientSettingsModal } from "./components/ClientSettingsModal";
import { DialogListPane } from "./components/DialogListPane";
import { ExportInspector } from "./components/ExportInspector";
import { HistoryView } from "./components/HistoryView";
import { PasscodeModal } from "./components/PasscodeModal";
import { Sidebar } from "./components/Sidebar";
import { isTauriRuntimeAvailable } from "./lib/tauri";
import { useAppStore } from "./stores/appStore";
import type { ThemeMode } from "./types/ipc";

const THEME_OPTIONS: ReadonlyArray<{ value: ThemeMode; label: string }> = [
  { value: "system", label: "跟随系统" },
  { value: "light", label: "浅色" },
  { value: "dark", label: "深色" },
];

export default function App() {
  const activeView = useAppStore((s) => s.activeView);
  const themeMode = useAppStore((s) => s.themeMode);
  const settingsClientId = useAppStore((s) => s.settingsClientId);
  const passcodeClientId = useAppStore((s) => s.passcodeClientId);
  const bannerError = useAppStore((s) => s.bannerError);
  const pendingRetryAction = useAppStore((s) => s.pendingRetryAction);

  const setActiveView = useAppStore((s) => s.setActiveView);
  const setThemeMode = useAppStore((s) => s.setThemeMode);
  const clearBannerError = useAppStore((s) => s.clearBannerError);
  const retryPendingAction = useAppStore((s) => s.retryPendingAction);
  const initialize = useAppStore((s) => s.initialize);

  const isPreviewMode = !isTauriRuntimeAvailable();

  useEffect(() => {
    void initialize();
  }, [initialize]);

  useEffect(() => {
    const root = document.documentElement;
    if (themeMode === "system") {
      delete root.dataset.theme;
    } else {
      root.dataset.theme = themeMode;
    }
  }, [themeMode]);

  const handleThemeKeyDown = (event: KeyboardEvent<HTMLButtonElement>, idx: number) => {
    if (event.key !== "ArrowRight" && event.key !== "ArrowLeft") {
      return;
    }
    event.preventDefault();
    const delta = event.key === "ArrowRight" ? 1 : -1;
    const nextIdx = (idx + delta + THEME_OPTIONS.length) % THEME_OPTIONS.length;
    const nextOpt = THEME_OPTIONS[nextIdx];
    setThemeMode(nextOpt.value);
    const parent = event.currentTarget.parentElement;
    const buttons = parent?.querySelectorAll<HTMLButtonElement>('[role="radio"]');
    buttons?.[nextIdx]?.focus();
  };

  return (
    <div
      className="h-screen w-full flex flex-col overflow-hidden"
      style={{
        backgroundColor: "var(--bg-window)",
        color: "var(--text-primary)",
      }}
    >
      <header
        className="h-12 shrink-0 border-b px-4 flex items-center justify-between gap-3 select-none"
        style={{
          backgroundColor: "var(--bg-window)",
          borderColor: "var(--border-hairline)",
        }}
      >
        <div className="flex items-center gap-4">
          <h1 className="text-sm font-semibold tracking-tight">tg-archive</h1>
          <nav
            aria-label="视图切换"
            className="inline-flex items-center rounded-lg p-0.5 border"
            style={{
              backgroundColor: "var(--bg-content)",
              borderColor: "var(--border-hairline)",
            }}
          >
            <button
              type="button"
              aria-current={activeView === "workspace" ? "page" : undefined}
              onClick={() => setActiveView("workspace")}
              className="tga-interactive rounded-md px-3 py-1 text-xs font-medium cursor-pointer"
              style={{
                backgroundColor:
                  activeView === "workspace" ? "var(--bg-selected)" : "transparent",
                color:
                  activeView === "workspace"
                    ? "var(--accent-text)"
                    : "var(--text-secondary)",
              }}
            >
              工作台
            </button>
            <button
              type="button"
              aria-current={activeView === "history" ? "page" : undefined}
              onClick={() => setActiveView("history")}
              className="tga-interactive rounded-md px-3 py-1 text-xs font-medium cursor-pointer"
              style={{
                backgroundColor:
                  activeView === "history" ? "var(--bg-selected)" : "transparent",
                color:
                  activeView === "history"
                    ? "var(--accent-text)"
                    : "var(--text-secondary)",
              }}
            >
              导出历史
            </button>
          </nav>
        </div>

        <div
          role="radiogroup"
          aria-label="外观主题"
          className="inline-flex items-center rounded-lg p-0.5 border"
          style={{
            backgroundColor: "var(--bg-content)",
            borderColor: "var(--border-hairline)",
          }}
        >
          {THEME_OPTIONS.map((opt, idx) => {
            const active = themeMode === opt.value;
            return (
              <button
                key={opt.value}
                type="button"
                role="radio"
                aria-checked={active}
                tabIndex={active ? 0 : -1}
                onClick={() => setThemeMode(opt.value)}
                onKeyDown={(e) => handleThemeKeyDown(e, idx)}
                className="tga-interactive rounded-md px-2.5 py-1 text-xs font-medium cursor-pointer"
                style={{
                  backgroundColor: active ? "var(--bg-selected)" : "transparent",
                  color: active ? "var(--accent-text)" : "var(--text-secondary)",
                }}
              >
                {opt.label}
              </button>
            );
          })}
        </div>
      </header>

      {isPreviewMode && (
        <div
          role="status"
          className="shrink-0 border-b px-4 py-1.5 flex items-center gap-2 text-xs"
          style={{
            backgroundColor: "var(--bg-elevated)",
            borderColor: "var(--border-hairline)",
            color: "var(--text-secondary)",
          }}
        >
          <Info className="w-3.5 h-3.5 shrink-0" style={{ color: "var(--accent)" }} />
          <span className="truncate">
            当前处于浏览器预览模式，本地客户端扫描与桌面导出功能需在桌面应用中运行。
          </span>
        </div>
      )}

      {bannerError && (
        <div
          role="alert"
          className="shrink-0 border-b px-4 py-2 flex items-center justify-between gap-3 text-xs"
          style={{
            backgroundColor: "var(--bg-elevated)",
            borderColor: "var(--border-hairline)",
          }}
        >
          <div className="flex items-center gap-2 min-w-0">
            <AlertTriangle
              className="w-4 h-4 shrink-0"
              style={{
                color:
                  bannerError.code === "client_running_confirmation_required"
                    ? "var(--warning)"
                    : "var(--danger)",
              }}
            />
            <span className="truncate font-medium">{bannerError.message}</span>
            {bannerError.detail && (
              <span
                className="truncate hidden md:inline"
                style={{ color: "var(--text-secondary)" }}
              >
                {bannerError.detail}
              </span>
            )}
          </div>
          <div className="flex items-center gap-2 shrink-0">
            {bannerError.code === "client_running_confirmation_required" &&
              pendingRetryAction && (
                <button
                  type="button"
                  onClick={() => void retryPendingAction()}
                  className="tga-primary-btn rounded-md px-2.5 py-1 text-xs font-semibold cursor-pointer"
                >
                  关闭客户端并继续
                </button>
              )}
            <button
              type="button"
              onClick={clearBannerError}
              aria-label="关闭提示"
              className="tga-interactive rounded-md p-1 cursor-pointer"
              style={{ color: "var(--text-secondary)" }}
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>
      )}

      {activeView === "workspace" ? (
        <main className="flex-1 min-h-0 flex w-full overflow-hidden">
          <Sidebar />
          <DialogListPane />
          <ExportInspector />
        </main>
      ) : (
        <main className="flex-1 min-h-0 flex w-full overflow-hidden">
          <HistoryView />
        </main>
      )}

      {settingsClientId !== null && (
        <ClientSettingsModal key={settingsClientId} />
      )}
      {passcodeClientId !== null && <PasscodeModal key={passcodeClientId} />}
    </div>
  );
}
