import { useMemo } from "react";
import { FolderOpen } from "lucide-react";
import { MEDIA_POLICY_OPTIONS, formatStatusLabel } from "../lib/format";
import { pickDirectory } from "../lib/tauri";
import { useAppStore } from "../stores/appStore";
import type { MediaPolicy } from "../types/ipc";

export function ExportInspector() {
  const selectedTargets = useAppStore((s) => s.selectedTargets);
  const exportOutputDir = useAppStore((s) => s.exportOutputDir);
  const mediaPolicy = useAppStore((s) => s.mediaPolicy);
  const maxFileSizeMb = useAppStore((s) => s.maxFileSizeMb);
  const incremental = useAppStore((s) => s.incremental);
  const exportMarkdown = useAppStore((s) => s.exportMarkdown);
  const exportJsonl = useAppStore((s) => s.exportJsonl);
  const forceCloseRunning = useAppStore((s) => s.forceCloseRunning);
  const syncing = useAppStore((s) => s.syncing);
  const exporting = useAppStore((s) => s.exporting);
  const cancelling = useAppStore((s) => s.cancelling);
  const exportLiveStats = useAppStore((s) => s.exportLiveStats);
  const lastExportSummary = useAppStore((s) => s.lastExportSummary);

  const setExportOutputDir = useAppStore((s) => s.setExportOutputDir);
  const setMediaPolicy = useAppStore((s) => s.setMediaPolicy);
  const setMaxFileSizeMb = useAppStore((s) => s.setMaxFileSizeMb);
  const setIncremental = useAppStore((s) => s.setIncremental);
  const setExportMarkdown = useAppStore((s) => s.setExportMarkdown);
  const setExportJsonl = useAppStore((s) => s.setExportJsonl);
  const setForceCloseRunning = useAppStore((s) => s.setForceCloseRunning);
  const startExport = useAppStore((s) => s.startExport);
  const cancelExport = useAppStore((s) => s.cancelExport);
  const openPath = useAppStore((s) => s.openPath);
  const reportError = useAppStore((s) => s.reportError);

  const selectedCount = useMemo(
    () => Object.keys(selectedTargets).length,
    [selectedTargets],
  );

  const handleBrowseDir = async () => {
    try {
      const dir = await pickDirectory(exportOutputDir);
      if (dir) {
        setExportOutputDir(dir);
      }
    } catch (err) {
      reportError(err);
    }
  };

  const progressPct =
    exportLiveStats && exportLiveStats.totalCount > 0
      ? Math.min(
          100,
          Math.round(
            (exportLiveStats.completedCount / exportLiveStats.totalCount) * 100,
          ),
        )
      : 0;

  return (
    <aside
      className="w-[292px] xl:w-[332px] shrink-0 h-full min-h-0 flex flex-col"
      style={{
        backgroundColor: "var(--bg-window)",
        color: "var(--text-primary)",
      }}
    >
      <div
        className="shrink-0 px-3.5 py-2.5 border-b flex items-center justify-between gap-2"
        style={{ borderColor: "var(--border-hairline)" }}
      >
        <span className="text-xs font-semibold tracking-wide">导出配置</span>
        <span
          className="rounded-full px-2 py-0.5 text-[11px] font-medium tabular-nums"
          style={{
            backgroundColor: "var(--bg-selected)",
            color: "var(--accent-text)",
          }}
        >
          已选 {selectedCount} 个会话
        </span>
      </div>

      <div className="flex-1 min-h-0 overflow-y-auto p-3.5 space-y-3">
        <div className="space-y-1">
          <label
            htmlFor="media-policy-select"
            className="block text-xs font-medium"
          >
            媒体策略
          </label>
          <select
            id="media-policy-select"
            value={mediaPolicy}
            onChange={(e) => setMediaPolicy(e.target.value as MediaPolicy)}
            disabled={exporting}
            className="w-full rounded-lg border px-2.5 py-1.5 text-xs"
            style={{
              backgroundColor: "var(--bg-content)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          >
            {MEDIA_POLICY_OPTIONS.map((opt) => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>
        </div>

        <div className="space-y-1">
          <label
            htmlFor="max-file-size-input"
            className="block text-xs font-medium"
          >
            单文件体积上限 (MB，0 为不限)
          </label>
          <input
            id="max-file-size-input"
            type="number"
            min={0}
            max={4294967295}
            step={1}
            value={maxFileSizeMb}
            onChange={(e) => {
              const n = Number(e.target.value);
              setMaxFileSizeMb(
                Number.isFinite(n) && n > 0 ? Math.min(4294967295, Math.trunc(n)) : 0,
              );
            }}
            disabled={exporting}
            className="w-full rounded-lg border px-2.5 py-1.5 text-xs tabular-nums"
            style={{
              backgroundColor: "var(--bg-content)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          />
        </div>

        <div
          className="rounded-xl border p-2.5 space-y-2 text-xs"
          style={{
            backgroundColor: "var(--bg-content)",
            borderColor: "var(--border-hairline)",
          }}
        >
          <label className="flex items-center gap-2 cursor-pointer">
            <input
              type="checkbox"
              checked={exportMarkdown}
              onChange={(e) => setExportMarkdown(e.target.checked)}
              disabled={exporting}
              className="accent-[#0a84ff]"
            />
            <span>输出 Markdown (chat.md)</span>
          </label>
          <label className="flex items-center gap-2 cursor-pointer">
            <input
              type="checkbox"
              checked={exportJsonl}
              onChange={(e) => setExportJsonl(e.target.checked)}
              disabled={exporting}
              className="accent-[#0a84ff]"
            />
            <span>输出 JSONL (messages.jsonl)</span>
          </label>
          <label className="flex items-center gap-2 cursor-pointer">
            <input
              type="checkbox"
              checked={incremental}
              onChange={(e) => setIncremental(e.target.checked)}
              disabled={exporting}
              className="accent-[#0a84ff]"
            />
            <span>增量导出（跳过已归档消息）</span>
          </label>
          <label
            className="flex items-center gap-2 cursor-pointer"
            title="开启后无需二次确认即可优雅关闭占用同一 tdata 的客户端，并在任务结束或取消后按原参数自动重启"
          >
            <input
              type="checkbox"
              checked={forceCloseRunning}
              onChange={(e) => setForceCloseRunning(e.target.checked)}
              disabled={exporting}
              className="accent-[#0a84ff]"
            />
            <span>免确认关闭并自动恢复运行中的客户端</span>
          </label>
        </div>

        <div className="space-y-1.5">
          <label
            htmlFor="export-output-dir"
            className="block text-xs font-medium"
          >
            导出目录
          </label>
          <div className="flex items-center gap-1.5">
            <input
              id="export-output-dir"
              type="text"
              value={exportOutputDir}
              onChange={(e) => setExportOutputDir(e.target.value)}
              disabled={exporting}
              placeholder="输入或选择导出目录路径"
              className="min-w-0 flex-1 rounded-lg border px-2.5 py-1.5 text-xs"
              style={{
                backgroundColor: "var(--bg-content)",
                borderColor: "var(--border-hairline)",
                color: "var(--text-primary)",
              }}
            />
            <button
              type="button"
              onClick={() => void handleBrowseDir()}
              disabled={exporting}
              className="tga-interactive shrink-0 rounded-lg border px-2.5 py-1.5 text-xs font-medium cursor-pointer disabled:opacity-50"
              style={{
                backgroundColor: "var(--bg-elevated)",
                borderColor: "var(--border-hairline)",
                color: "var(--text-primary)",
              }}
            >
              选择目录
            </button>
          </div>
        </div>

        {(exporting || exportLiveStats || lastExportSummary) && (
          <div
            className="rounded-xl border p-3 space-y-2 text-xs"
            style={{
              backgroundColor: "var(--bg-content)",
              borderColor: "var(--border-hairline)",
            }}
          >
            <div className="flex items-center justify-between gap-2">
              <span className="font-semibold">
                {exporting
                  ? "正在导出"
                  : lastExportSummary
                    ? formatStatusLabel(lastExportSummary.status)
                    : "任务状态"}
              </span>
              <span
                className="tabular-nums text-[11px]"
                style={{ color: "var(--text-secondary)" }}
              >
                {progressPct}%
              </span>
            </div>

            <div
              className="h-1.5 w-full rounded-full overflow-hidden"
              style={{ backgroundColor: "var(--bg-hover)" }}
            >
              <div
                className="h-full transition-all duration-200"
                style={{
                  width: `${progressPct}%`,
                  backgroundColor: "var(--accent)",
                }}
              />
            </div>

            {exportLiveStats && (
              <p
                className="text-[11px] leading-snug break-all"
                style={{ color: "var(--text-secondary)" }}
              >
                {exportLiveStats.statusText}
              </p>
            )}

            <div
              className="flex items-center justify-between text-[11px] tabular-nums"
              style={{ color: "var(--text-secondary)" }}
            >
              <span>
                消息 {lastExportSummary?.total_messages ?? exportLiveStats?.messages ?? 0}
              </span>
              <span>
                媒体 {lastExportSummary?.total_media ?? exportLiveStats?.media ?? 0}
              </span>
            </div>

            {lastExportSummary && !exporting && (
              <button
                type="button"
                onClick={() => void openPath(lastExportSummary.output_dir)}
                className="tga-interactive w-full inline-flex items-center justify-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11px] font-medium cursor-pointer"
                style={{
                  backgroundColor: "var(--bg-window)",
                  borderColor: "var(--border-hairline)",
                  color: "var(--text-primary)",
                }}
              >
                <FolderOpen className="w-3.5 h-3.5" />
                <span>打开输出目录</span>
              </button>
            )}
          </div>
        )}
      </div>

      <div
        className="shrink-0 p-3 border-t"
        style={{ borderColor: "var(--border-hairline)" }}
      >
        {exporting ? (
          <button
            type="button"
            onClick={() => void cancelExport()}
            disabled={cancelling}
            className="tga-danger-btn w-full rounded-lg px-3 py-2 text-xs font-semibold cursor-pointer disabled:opacity-60"
          >
            取消导出
          </button>
        ) : (
          <button
            type="button"
            onClick={() => void startExport()}
            disabled={
              syncing ||
              selectedCount === 0 ||
              !exportOutputDir.trim() ||
              (!exportMarkdown && !exportJsonl)
            }
            className="tga-primary-btn w-full rounded-lg px-3 py-2 text-xs font-semibold cursor-pointer disabled:opacity-45"
          >
            开始导出
          </button>
        )}
      </div>
    </aside>
  );
}
