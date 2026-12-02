import { useEffect } from "react";
import { FolderOpen, RefreshCw } from "lucide-react";
import { formatDuration, formatStatusLabel, formatTimestamp } from "../lib/format";
import { useAppStore } from "../stores/appStore";

export function HistoryView() {
  const exportHistory = useAppStore((s) => s.exportHistory);
  const historyLoading = useAppStore((s) => s.historyLoading);
  const historyLoaded = useAppStore((s) => s.historyLoaded);
  const loadHistory = useAppStore((s) => s.loadHistory);
  const openPath = useAppStore((s) => s.openPath);

  useEffect(() => {
    if (!historyLoaded && !historyLoading) {
      void loadHistory();
    }
  }, [historyLoaded, historyLoading, loadHistory]);

  return (
    <section
      className="flex-1 min-h-0 w-full overflow-y-auto p-5"
      style={{
        backgroundColor: "var(--bg-content)",
        color: "var(--text-primary)",
      }}
    >
      <div className="max-w-4xl mx-auto space-y-4">
        <div className="flex items-center justify-between gap-3">
          <div>
            <h2 className="text-base font-semibold">导出历史</h2>
            <p className="text-xs mt-0.5" style={{ color: "var(--text-secondary)" }}>
              查看历次批量归档结果与输出目录
            </p>
          </div>
          <button
            type="button"
            onClick={() => void loadHistory()}
            disabled={historyLoading}
            className="tga-interactive inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium cursor-pointer disabled:opacity-50"
            style={{
              backgroundColor: "var(--bg-elevated)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          >
            <RefreshCw className={`w-3.5 h-3.5 ${historyLoading ? "animate-spin" : ""}`} />
            <span>刷新</span>
          </button>
        </div>

        {exportHistory.length === 0 ? (
          <div
            className="tga-view-enter rounded-2xl border p-8 text-center text-xs"
            style={{
              backgroundColor: "var(--bg-window)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-secondary)",
            }}
          >
            {historyLoading ? "正在加载导出历史..." : "暂无导出历史"}
          </div>
        ) : (
          <div className="space-y-2.5">
            {exportHistory.map((run, idx) => {
              const statusLabel = formatStatusLabel(run.status);
              const statusColor =
                run.status === "completed"
                  ? "var(--success)"
                  : run.status === "cancelled"
                    ? "var(--warning)"
                    : "var(--danger)";

              return (
                <article
                  key={run.run_id}
                  className="tga-card tga-history-card tga-stagger-item rounded-xl border p-3.5 space-y-2"
                  style={{
                    backgroundColor: "var(--bg-window)",
                    borderColor: "var(--border-hairline)",
                    animationDelay: `${Math.min(idx, 7) * 26}ms`,
                  }}
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2 min-w-0">
                      <span
                        className="rounded-full px-2 py-0.5 text-[11px] font-semibold"
                        style={{
                          backgroundColor: "var(--bg-content)",
                          color: statusColor,
                          border: `1px solid ${statusColor}`,
                        }}
                      >
                        {statusLabel}
                      </span>
                      <span className="text-xs font-medium tabular-nums">
                        {run.run_id}
                      </span>
                    </div>

                    <div
                      className="flex items-center gap-3 text-[11px] tabular-nums"
                      style={{ color: "var(--text-secondary)" }}
                    >
                      <span>{formatTimestamp(run.started_at)}</span>
                      <span>耗时 {formatDuration(run.started_at, run.finished_at)}</span>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                    <div className="flex flex-wrap items-center gap-4 tabular-nums">
                      <span>
                        会话 {run.exported_dialogs} / {run.total_dialogs}
                        {run.failed_dialogs > 0 ? `（失败 ${run.failed_dialogs}）` : ""}
                      </span>
                      <span>消息 {run.total_messages}</span>
                      <span>媒体 {run.total_media}</span>
                    </div>

                    <button
                      type="button"
                      onClick={() => void openPath(run.output_dir)}
                      className="tga-interactive inline-flex items-center gap-1 rounded-lg border px-2.5 py-1 text-[11px] font-medium cursor-pointer"
                      style={{
                        backgroundColor: "var(--bg-content)",
                        borderColor: "var(--border-hairline)",
                        color: "var(--text-primary)",
                      }}
                    >
                      <FolderOpen className="w-3 h-3" />
                      <span>打开目录</span>
                    </button>
                  </div>

                  <div
                    className="text-[11px] break-all"
                    style={{ color: "var(--text-secondary)" }}
                  >
                    输出目录：{run.output_dir}
                  </div>

                  {run.errors.length > 0 && (
                    <div
                      className="rounded-lg p-2 text-[11px] space-y-0.5 break-all"
                      style={{
                        backgroundColor: "var(--bg-content)",
                        color: "var(--danger)",
                      }}
                    >
                      {run.errors.map((errMsg, errIdx) => (
                        <div key={errIdx}>{errMsg}</div>
                      ))}
                    </div>
                  )}
                </article>
              );
            })}
          </div>
        )}
      </div>
    </section>
  );
}
