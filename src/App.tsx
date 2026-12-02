import { useEffect, useRef } from "react";
import { AlertTriangle, Info, ShieldAlert, X } from "lucide-react";
import { ClientSettingsModal } from "./components/ClientSettingsModal";
import { DialogListPane } from "./components/DialogListPane";
import { ExportInspector } from "./components/ExportInspector";
import { HistoryView } from "./components/HistoryView";
import {
  Collapsible,
  SlidingSegmentedControl,
  type SegmentOption,
} from "./components/MotionPrimitives";
import { PasscodeModal } from "./components/PasscodeModal";
import { Sidebar } from "./components/Sidebar";
import { isTauriRuntimeAvailable } from "./lib/tauri";
import { useAppStore } from "./stores/appStore";
import type { ActiveView, ThemeMode, UiError } from "./types/ipc";

const VIEW_OPTIONS: ReadonlyArray<SegmentOption<ActiveView>> = [
  { value: "workspace", label: "工作台" },
  { value: "history", label: "导出历史" },
];

const THEME_OPTIONS: ReadonlyArray<SegmentOption<ThemeMode>> = [
  { value: "system", label: "跟随系统" },
  { value: "light", label: "浅色" },
  { value: "dark", label: "深色" },
];

export default function App() {
  const activeView = useAppStore((s) => s.activeView);
  const themeMode = useAppStore((s) => s.themeMode);
  const syncing = useAppStore((s) => s.syncing);
  const exporting = useAppStore((s) => s.exporting);
  const bannerError = useAppStore((s) => s.bannerError);
  const pendingRetryAction = useAppStore((s) => s.pendingRetryAction);

  const setActiveView = useAppStore((s) => s.setActiveView);
  const setThemeMode = useAppStore((s) => s.setThemeMode);
  const clearBannerError = useAppStore((s) => s.clearBannerError);
  const retryPendingAction = useAppStore((s) => s.retryPendingAction);
  const initialize = useAppStore((s) => s.initialize);

  const isPreviewMode = !isTauriRuntimeAvailable();
  const isFirstThemeRender = useRef(true);
  const lastBannerRef = useRef<UiError | null>(null);
  const lastBusyTaskRef = useRef<"sync" | "export">("export");

  const sessionBusy = syncing || exporting;
  if (exporting) {
    lastBusyTaskRef.current = "export";
  } else if (syncing) {
    lastBusyTaskRef.current = "sync";
  }
  const busyTaskLabel = lastBusyTaskRef.current === "export" ? "导出" : "同步";

  if (bannerError) {
    lastBannerRef.current = bannerError;
  }
  const displayedBanner = bannerError ?? lastBannerRef.current;

  useEffect(() => {
    void initialize();
  }, [initialize]);

  useEffect(() => {
    const root = document.documentElement;
    let timer: ReturnType<typeof setTimeout> | null = null;
    if (!isFirstThemeRender.current) {
      root.classList.add("tga-theme-transition");
      timer = setTimeout(() => {
        root.classList.remove("tga-theme-transition");
      }, 250);
    }
    isFirstThemeRender.current = false;

    if (themeMode === "system") {
      delete root.dataset.theme;
    } else {
      root.dataset.theme = themeMode;
    }

    return () => {
      if (timer !== null) {
        clearTimeout(timer);
      }
      root.classList.remove("tga-theme-transition");
    };
  }, [themeMode]);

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
          <SlidingSegmentedControl
            options={VIEW_OPTIONS}
            value={activeView}
            onChange={setActiveView}
            ariaLabel="视图切换"
            roleMode="nav"
            buttonClassName="px-3 py-1"
          />
        </div>

        <SlidingSegmentedControl
          options={THEME_OPTIONS}
          value={themeMode}
          onChange={setThemeMode}
          ariaLabel="外观主题"
          roleMode="radiogroup"
          buttonClassName="px-2.5 py-1"
        />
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

      <Collapsible open={sessionBusy} className="shrink-0">
        <div
          role={sessionBusy ? "status" : undefined}
          className="border-b px-4 py-2 flex items-center gap-2 text-xs"
          style={{
            backgroundColor: "var(--bg-warning-soft)",
            borderColor: "var(--border-warning-soft)",
            color: "var(--text-primary)",
          }}
        >
          <ShieldAlert
            className="w-4 h-4 shrink-0"
            style={{ color: "var(--warning)" }}
          />
          <span className="font-medium leading-snug">
            正在占用客户端会话执行{busyTaskLabel}：期间请勿手动打开同一个 Telegram 客户端，以免触发服务端安全下线；任务结束或取消后将自动恢复。
          </span>
        </div>
      </Collapsible>

      <Collapsible open={bannerError !== null} className="shrink-0">
        {displayedBanner && (
          <div
            role={bannerError ? "alert" : undefined}
            className="border-b px-4 py-2 flex items-center justify-between gap-3 text-xs"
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
                    displayedBanner.code === "client_running_confirmation_required"
                      ? "var(--warning)"
                      : "var(--danger)",
                }}
              />
              <span className="truncate font-medium">{displayedBanner.message}</span>
              {displayedBanner.detail && (
                <span
                  className="truncate hidden md:inline"
                  style={{ color: "var(--text-secondary)" }}
                >
                  {displayedBanner.detail}
                </span>
              )}
            </div>
            <div className="flex items-center gap-2 shrink-0">
              {displayedBanner.code === "client_running_confirmation_required" &&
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
      </Collapsible>

      {activeView === "workspace" ? (
        <main
          key="workspace"
          className="tga-view-enter flex-1 min-h-0 flex w-full overflow-hidden"
        >
          <Sidebar />
          <DialogListPane />
          <ExportInspector />
        </main>
      ) : (
        <main
          key="history"
          className="tga-view-enter flex-1 min-h-0 flex w-full overflow-hidden"
        >
          <HistoryView />
        </main>
      )}

      <ClientSettingsModal />
      <PasscodeModal />
    </div>
  );
}
