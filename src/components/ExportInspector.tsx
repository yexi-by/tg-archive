import { useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, FolderOpen, RotateCcw, SlidersHorizontal, X } from "lucide-react";
import {
  DATE_PRESET_OPTIONS,
  DEFAULT_DIALOG_OVERRIDE,
  MEDIA_POLICY_OPTIONS,
  dialogKey,
  formatOverrideSummary,
  formatStatusLabel,
  hasDialogOverride,
} from "../lib/format";
import { pickDirectory } from "../lib/tauri";
import { useAppStore } from "../stores/appStore";
import type {
  DatePreset,
  DialogExportOverride,
  MediaPolicy,
  OverrideDatePreset,
  OverrideMediaPolicy,
} from "../types/ipc";
import { Collapsible } from "./MotionPrimitives";

interface SelectedDialogRow {
  key: string;
  title: string;
  override: DialogExportOverride;
  isCustomized: boolean;
}

export function ExportInspector() {
  const dialogs = useAppStore((s) => s.dialogs);
  const selectedTargets = useAppStore((s) => s.selectedTargets);
  const selectedDialogMeta = useAppStore((s) => s.selectedDialogMeta);
  const dialogOverrides = useAppStore((s) => s.dialogOverrides);
  const exportDatePreset = useAppStore((s) => s.exportDatePreset);
  const exportCustomStartDate = useAppStore((s) => s.exportCustomStartDate);
  const exportCustomEndDate = useAppStore((s) => s.exportCustomEndDate);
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

  const setExportDatePreset = useAppStore((s) => s.setExportDatePreset);
  const setExportCustomDateRange = useAppStore((s) => s.setExportCustomDateRange);
  const setDialogOverride = useAppStore((s) => s.setDialogOverride);
  const resetDialogOverride = useAppStore((s) => s.resetDialogOverride);
  const resetAllDialogOverrides = useAppStore((s) => s.resetAllDialogOverrides);
  const removeSelectedTarget = useAppStore((s) => s.removeSelectedTarget);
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

  const [expandedKey, setExpandedKey] = useState<string | null>(null);

  const dialogTitleMap = useMemo(() => {
    const map = new Map<string, string>();
    for (const d of dialogs) {
      map.set(dialogKey(d.account_id, d.peer_id), d.title);
    }
    return map;
  }, [dialogs]);

  const selectedRows = useMemo<SelectedDialogRow[]>(() => {
    return Object.entries(selectedTargets).map(([key, target]) => {
      const title =
        selectedDialogMeta[key]?.title ??
        dialogTitleMap.get(key) ??
        `会话 ${target.peer_id}`;
      const rawOverride = dialogOverrides[key];
      const override = rawOverride ?? DEFAULT_DIALOG_OVERRIDE;
      return {
        key,
        title,
        override,
        isCustomized: hasDialogOverride(rawOverride),
      };
    });
  }, [selectedTargets, selectedDialogMeta, dialogTitleMap, dialogOverrides]);

  const selectedCount = selectedRows.length;
  const customizedCount = useMemo(
    () => selectedRows.filter((r) => r.isCustomized).length,
    [selectedRows],
  );

  // 清空选中项时保留最近非空快照，避免折叠动画收起途中瞬间闪白
  const lastSelectedRowsRef = useRef<SelectedDialogRow[]>([]);
  if (selectedRows.length > 0) {
    lastSelectedRowsRef.current = selectedRows;
  }
  const displayedSelectedRows =
    selectedRows.length > 0 ? selectedRows : lastSelectedRowsRef.current;

  const activeExpandedKey =
    expandedKey && selectedTargets[expandedKey] ? expandedKey : null;

  // 选中会话数变化时触发一次克制的徽章微弹反馈
  const prevCountRef = useRef(selectedCount);
  const [badgePopKey, setBadgePopKey] = useState(0);
  useEffect(() => {
    if (prevCountRef.current !== selectedCount) {
      prevCountRef.current = selectedCount;
      setBadgePopKey((k) => k + 1);
    }
  }, [selectedCount]);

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

  const showProgressCard = Boolean(exporting || exportLiveStats || lastExportSummary);

  return (
    <aside
      className="w-[292px] xl:w-[336px] shrink-0 h-full min-h-0 flex flex-col"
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
          key={badgePopKey}
          className={`rounded-full px-2 py-0.5 text-[11px] font-medium tabular-nums transition-colors duration-200 ${
            badgePopKey > 0 ? "tga-badge-pop" : ""
          }`}
          style={{
            backgroundColor: selectedCount > 0 ? "var(--bg-selected)" : "var(--bg-hover)",
            color: selectedCount > 0 ? "var(--accent-text)" : "var(--text-secondary)",
          }}
        >
          已选 {selectedCount} 个会话
        </span>
      </div>

      <div className="flex-1 min-h-0 overflow-y-auto p-3.5 space-y-3">
        {/* 默认消息日期范围（独立于左侧活跃会话筛选） */}
        <div>
          <div className="space-y-1">
            <div className="flex items-center justify-between gap-2">
              <label
                htmlFor="export-date-preset-select"
                className="block text-xs font-medium"
              >
                默认消息日期范围
              </label>
              <span
                className="text-[10px]"
                style={{ color: "var(--text-secondary)" }}
              >
                可按会话单独覆盖
              </span>
            </div>
            <select
              id="export-date-preset-select"
              value={exportDatePreset}
              onChange={(e) => setExportDatePreset(e.target.value as DatePreset)}
              disabled={exporting}
              className="tga-field w-full rounded-lg border px-2.5 py-1.5 text-xs"
              style={{
                backgroundColor: "var(--bg-content)",
                borderColor: "var(--border-hairline)",
                color: "var(--text-primary)",
              }}
            >
              {DATE_PRESET_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
          </div>

          <Collapsible open={exportDatePreset === "custom"} innerClassName="pt-2">
            <div className="grid grid-cols-2 gap-1.5 text-xs">
              <label className="space-y-0.5">
                <span
                  className="block text-[11px]"
                  style={{ color: "var(--text-secondary)" }}
                >
                  开始日期
                </span>
                <input
                  type="date"
                  aria-label="默认导出开始日期"
                  value={exportCustomStartDate}
                  onChange={(e) =>
                    setExportCustomDateRange(e.target.value, exportCustomEndDate)
                  }
                  disabled={exporting}
                  className="tga-field w-full rounded-md border px-1.5 py-1 text-[11px]"
                  style={{
                    backgroundColor: "var(--bg-content)",
                    borderColor: "var(--border-hairline)",
                    color: "var(--text-primary)",
                  }}
                />
              </label>
              <label className="space-y-0.5">
                <span
                  className="block text-[11px]"
                  style={{ color: "var(--text-secondary)" }}
                >
                  结束日期
                </span>
                <input
                  type="date"
                  aria-label="默认导出结束日期"
                  value={exportCustomEndDate}
                  onChange={(e) =>
                    setExportCustomDateRange(exportCustomStartDate, e.target.value)
                  }
                  disabled={exporting}
                  className="tga-field w-full rounded-md border px-1.5 py-1 text-[11px]"
                  style={{
                    backgroundColor: "var(--bg-content)",
                    borderColor: "var(--border-hairline)",
                    color: "var(--text-primary)",
                  }}
                />
              </label>
            </div>
          </Collapsible>
        </div>

        <div className="space-y-1">
          <label
            htmlFor="media-policy-select"
            className="block text-xs font-medium"
          >
            默认媒体策略
          </label>
          <select
            id="media-policy-select"
            value={mediaPolicy}
            onChange={(e) => setMediaPolicy(e.target.value as MediaPolicy)}
            disabled={exporting}
            className="tga-field w-full rounded-lg border px-2.5 py-1.5 text-xs"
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
            className="tga-field w-full rounded-lg border px-2.5 py-1.5 text-xs tabular-nums"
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

        {/* 导出目录 + 单会话策略覆盖 + 导出进度放同一块，间距全由 Collapsible 平滑接管 */}
        <div>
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
                className="tga-field min-w-0 flex-1 rounded-lg border px-2.5 py-1.5 text-xs"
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

          <Collapsible open={selectedCount > 0} innerClassName="pt-3">
            <div
              className="rounded-xl border overflow-hidden"
              style={{
                backgroundColor: "var(--bg-content)",
                borderColor: "var(--border-hairline)",
              }}
            >
              <div
                className="px-2.5 py-2 border-b flex items-center justify-between gap-2"
                style={{ borderColor: "var(--border-hairline)" }}
              >
                <div className="flex items-center gap-1.5 min-w-0">
                  <SlidersHorizontal
                    className="w-3.5 h-3.5 shrink-0"
                    style={{ color: "var(--text-secondary)" }}
                  />
                  <span className="text-xs font-semibold truncate">
                    已选会话策略
                  </span>
                  {customizedCount > 0 && (
                    <span
                      className="tga-badge-pop shrink-0 rounded-full px-1.5 py-0.5 text-[10px] font-medium tabular-nums"
                      style={{
                        backgroundColor: "var(--bg-selected)",
                        color: "var(--accent-text)",
                      }}
                    >
                      {customizedCount} 项自定义
                    </span>
                  )}
                </div>
                {customizedCount > 0 && (
                  <button
                    type="button"
                    disabled={exporting}
                    onClick={resetAllDialogOverrides}
                    className="tga-interactive shrink-0 text-[11px] font-medium px-1.5 py-0.5 rounded cursor-pointer disabled:opacity-45"
                    style={{ color: "var(--accent-text)" }}
                  >
                    重置全部
                  </button>
                )}
              </div>

              <div
                className="max-h-60 overflow-y-auto divide-y"
                style={{ borderColor: "var(--border-hairline)" }}
              >
                {displayedSelectedRows.map((row) => {
                  const isExpanded = activeExpandedKey === row.key;
                  const summaryText = formatOverrideSummary(row.override);
                  return (
                    <div
                      key={row.key}
                      style={{ borderColor: "var(--border-hairline)" }}
                    >
                      <div className="flex items-center gap-1 px-2 py-1.5">
                        <button
                          type="button"
                          aria-expanded={isExpanded}
                          onClick={() =>
                            setExpandedKey((cur) => (cur === row.key ? null : row.key))
                          }
                          className="tga-row flex-1 min-w-0 flex items-center justify-between gap-2 rounded-md px-1.5 py-1 text-left cursor-pointer"
                        >
                          <div className="min-w-0 flex-1">
                            <div className="text-xs font-medium truncate">
                              {row.title}
                            </div>
                            <div
                              className="text-[10px] truncate mt-0.5"
                              style={{
                                color: row.isCustomized
                                  ? "var(--accent-text)"
                                  : "var(--text-secondary)",
                              }}
                            >
                              {summaryText}
                            </div>
                          </div>
                          <ChevronDown
                            className="w-3.5 h-3.5 shrink-0 transition-transform duration-200"
                            style={{
                              color: "var(--text-secondary)",
                              transform: isExpanded ? "rotate(180deg)" : "rotate(0deg)",
                              transitionTimingFunction: "var(--ease-out-expo)",
                            }}
                          />
                        </button>

                        <button
                          type="button"
                          disabled={exporting}
                          aria-label={`移除会话 ${row.title}`}
                          onClick={() => removeSelectedTarget(row.key)}
                          className="tga-interactive shrink-0 rounded-md p-1 cursor-pointer disabled:opacity-40"
                          style={{ color: "var(--text-secondary)" }}
                        >
                          <X className="w-3 h-3" />
                        </button>
                      </div>

                      <Collapsible
                        open={isExpanded}
                        innerClassName="px-2.5 pb-2.5 pt-1"
                      >
                        <div
                          className="rounded-lg border p-2.5 space-y-2 text-[11px]"
                          style={{
                            backgroundColor: "var(--bg-window)",
                            borderColor: "var(--border-hairline)",
                          }}
                        >
                          <div>
                            <label className="block space-y-1">
                              <span style={{ color: "var(--text-secondary)" }}>
                                消息日期范围
                              </span>
                              <select
                                aria-label={`${row.title} 日期范围`}
                                value={row.override.datePreset}
                                disabled={exporting}
                                onChange={(e) =>
                                  setDialogOverride(row.key, {
                                    datePreset: e.target.value as OverrideDatePreset,
                                  })
                                }
                                className="tga-field w-full rounded-md border px-2 py-1 text-[11px]"
                                style={{
                                  backgroundColor: "var(--bg-content)",
                                  borderColor: "var(--border-hairline)",
                                  color: "var(--text-primary)",
                                }}
                              >
                                <option value="inherit">跟随默认设置</option>
                                {DATE_PRESET_OPTIONS.map((opt) => (
                                  <option key={opt.value} value={opt.value}>
                                    {opt.label}
                                  </option>
                                ))}
                              </select>
                            </label>

                            <Collapsible
                              open={row.override.datePreset === "custom"}
                              innerClassName="pt-1.5"
                            >
                              <div className="grid grid-cols-2 gap-1.5">
                                <input
                                  type="date"
                                  aria-label={`${row.title} 开始日期`}
                                  value={row.override.customStartDate}
                                  disabled={exporting}
                                  onChange={(e) =>
                                    setDialogOverride(row.key, {
                                      datePreset: "custom",
                                      customStartDate: e.target.value,
                                    })
                                  }
                                  className="tga-field w-full rounded-md border px-1.5 py-0.5 text-[11px]"
                                  style={{
                                    backgroundColor: "var(--bg-content)",
                                    borderColor: "var(--border-hairline)",
                                    color: "var(--text-primary)",
                                  }}
                                />
                                <input
                                  type="date"
                                  aria-label={`${row.title} 结束日期`}
                                  value={row.override.customEndDate}
                                  disabled={exporting}
                                  onChange={(e) =>
                                    setDialogOverride(row.key, {
                                      datePreset: "custom",
                                      customEndDate: e.target.value,
                                    })
                                  }
                                  className="tga-field w-full rounded-md border px-1.5 py-0.5 text-[11px]"
                                  style={{
                                    backgroundColor: "var(--bg-content)",
                                    borderColor: "var(--border-hairline)",
                                    color: "var(--text-primary)",
                                  }}
                                />
                              </div>
                            </Collapsible>
                          </div>

                          <label className="block space-y-1">
                            <span style={{ color: "var(--text-secondary)" }}>
                              媒体策略
                            </span>
                            <select
                              aria-label={`${row.title} 媒体策略`}
                              value={row.override.mediaPolicy}
                              disabled={exporting}
                              onChange={(e) =>
                                setDialogOverride(row.key, {
                                  mediaPolicy: e.target.value as OverrideMediaPolicy,
                                })
                              }
                              className="tga-field w-full rounded-md border px-2 py-1 text-[11px]"
                              style={{
                                backgroundColor: "var(--bg-content)",
                                borderColor: "var(--border-hairline)",
                                color: "var(--text-primary)",
                              }}
                            >
                              <option value="inherit">跟随默认设置</option>
                              {MEDIA_POLICY_OPTIONS.map((opt) => (
                                <option key={opt.value} value={opt.value}>
                                  {opt.label}
                                </option>
                              ))}
                            </select>
                          </label>

                          <div className="grid grid-cols-2 gap-1.5">
                            <label className="block space-y-1">
                              <span style={{ color: "var(--text-secondary)" }}>
                                体积上限 (MB)
                              </span>
                              <input
                                type="number"
                                min={0}
                                max={4294967295}
                                step={1}
                                aria-label={`${row.title} 单文件体积上限`}
                                placeholder={`默认 (${maxFileSizeMb})`}
                                value={
                                  row.override.maxFileSizeMb === null
                                    ? ""
                                    : row.override.maxFileSizeMb
                                }
                                disabled={exporting}
                                onChange={(e) => {
                                  const raw = e.target.value.trim();
                                  if (raw === "") {
                                    setDialogOverride(row.key, {
                                      maxFileSizeMb: null,
                                    });
                                    return;
                                  }
                                  const n = Number(raw);
                                  setDialogOverride(row.key, {
                                    maxFileSizeMb:
                                      Number.isFinite(n) && n > 0
                                        ? Math.min(4294967295, Math.trunc(n))
                                        : 0,
                                  });
                                }}
                                className="tga-field w-full rounded-md border px-2 py-1 text-[11px] tabular-nums"
                                style={{
                                  backgroundColor: "var(--bg-content)",
                                  borderColor: "var(--border-hairline)",
                                  color: "var(--text-primary)",
                                }}
                              />
                            </label>

                            <label className="block space-y-1">
                              <span style={{ color: "var(--text-secondary)" }}>
                                增量模式
                              </span>
                              <select
                                aria-label={`${row.title} 增量模式`}
                                value={
                                  row.override.incremental === null
                                    ? "inherit"
                                    : row.override.incremental
                                      ? "true"
                                      : "false"
                                }
                                disabled={exporting}
                                onChange={(e) => {
                                  const v = e.target.value;
                                  setDialogOverride(row.key, {
                                    incremental:
                                      v === "inherit" ? null : v === "true",
                                  });
                                }}
                                className="tga-field w-full rounded-md border px-2 py-1 text-[11px]"
                                style={{
                                  backgroundColor: "var(--bg-content)",
                                  borderColor: "var(--border-hairline)",
                                  color: "var(--text-primary)",
                                }}
                              >
                                <option value="inherit">跟随默认</option>
                                <option value="true">开启增量</option>
                                <option value="false">全量重导</option>
                              </select>
                            </label>
                          </div>

                          {row.isCustomized && (
                            <button
                              type="button"
                              disabled={exporting}
                              onClick={() => resetDialogOverride(row.key)}
                              className="tga-interactive w-full inline-flex items-center justify-center gap-1 rounded-md border px-2 py-1 text-[11px] font-medium cursor-pointer disabled:opacity-45"
                              style={{
                                backgroundColor: "var(--bg-content)",
                                borderColor: "var(--border-hairline)",
                                color: "var(--text-secondary)",
                              }}
                            >
                              <RotateCcw className="w-3 h-3" />
                              <span>恢复跟随默认</span>
                            </button>
                          )}
                        </div>
                      </Collapsible>
                    </div>
                  );
                })}
              </div>
            </div>
          </Collapsible>

          <Collapsible open={showProgressCard} innerClassName="pt-3">
            <div
              className="rounded-xl border p-3 space-y-2 text-xs"
              style={{
                backgroundColor: "var(--bg-content)",
                borderColor: "var(--border-hairline)",
              }}
            >
              <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-1.5">
                  {exporting && (
                    <span
                      aria-hidden="true"
                      className="w-1.5 h-1.5 rounded-full animate-pulse"
                      style={{ backgroundColor: "var(--accent)" }}
                    />
                  )}
                  <span className="font-semibold">
                    {exporting
                      ? "正在导出"
                      : lastExportSummary
                        ? formatStatusLabel(lastExportSummary.status)
                        : "任务状态"}
                  </span>
                </div>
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
                  className={`relative h-full rounded-full overflow-hidden transition-all duration-300 ${
                    exporting ? "tga-progress-shimmer" : ""
                  }`}
                  style={{
                    width: `${progressPct}%`,
                    backgroundColor: "var(--accent)",
                    transitionTimingFunction: "var(--ease-out-expo)",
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

              <Collapsible open={Boolean(lastExportSummary && !exporting)}>
                {lastExportSummary && (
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
              </Collapsible>
            </div>
          </Collapsible>
        </div>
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
