import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { Search, X } from "lucide-react";
import {
  CHAT_TYPE_LABELS,
  CHAT_TYPE_ORDER,
  DATE_PRESET_OPTIONS,
  dialogKey,
  formatOverrideSummary,
  formatTimestamp,
  hasDialogOverride,
} from "../lib/format";
import { useAppStore } from "../stores/appStore";
import { Collapsible } from "./MotionPrimitives";

const SEARCH_DEBOUNCE_MS = 120;
let savedDialogScrollTop = 0;

export function DialogListPane() {
  const dialogs = useAppStore((s) => s.dialogs);
  const querying = useAppStore((s) => s.querying);
  const keyword = useAppStore((s) => s.keyword);
  const datePreset = useAppStore((s) => s.datePreset);
  const customStartDate = useAppStore((s) => s.customStartDate);
  const customEndDate = useAppStore((s) => s.customEndDate);
  const selectedChatTypes = useAppStore((s) => s.selectedChatTypes);
  const selectedFolder = useAppStore((s) => s.selectedFolder);
  const knownFolders = useAppStore((s) => s.knownFolders);
  const selectedTargets = useAppStore((s) => s.selectedTargets);
  const dialogOverrides = useAppStore((s) => s.dialogOverrides);

  const setKeyword = useAppStore((s) => s.setKeyword);
  const setDatePreset = useAppStore((s) => s.setDatePreset);
  const setCustomDateRange = useAppStore((s) => s.setCustomDateRange);
  const toggleChatType = useAppStore((s) => s.toggleChatType);
  const setSelectedFolder = useAppStore((s) => s.setSelectedFolder);
  const toggleDialogSelection = useAppStore((s) => s.toggleDialogSelection);
  const selectAllFiltered = useAppStore((s) => s.selectAllFiltered);
  const clearSelection = useAppStore((s) => s.clearSelection);

  const parentRef = useRef<HTMLDivElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const dateGroupRef = useRef<HTMLDivElement>(null);
  const dateBtnRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const [datePill, setDatePill] = useState<{
    left: number;
    top: number;
    width: number;
    height: number;
    ready: boolean;
  }>({ left: 0, top: 0, width: 0, height: 0, ready: false });
  const [localKeyword, setLocalKeyword] = useState(keyword);
  const isComposingRef = useRef(false);
  const debounceTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const activeDateIdx = Math.max(
    0,
    DATE_PRESET_OPTIONS.findIndex((o) => o.value === datePreset),
  );

  useLayoutEffect(() => {
    const updatePill = () => {
      const btn = dateBtnRefs.current[activeDateIdx];
      if (!btn || btn.offsetWidth <= 0) {
        return;
      }
      setDatePill({
        left: btn.offsetLeft,
        top: btn.offsetTop,
        width: btn.offsetWidth,
        height: btn.offsetHeight,
        ready: true,
      });
    };
    updatePill();
    const container = dateGroupRef.current;
    if (!container || typeof ResizeObserver === "undefined") {
      return;
    }
    const observer = new ResizeObserver(updatePill);
    observer.observe(container);
    return () => observer.disconnect();
  }, [activeDateIdx]);

  useEffect(() => {
    setLocalKeyword(keyword);
  }, [keyword]);

  useEffect(() => {
    return () => {
      if (debounceTimerRef.current !== null) {
        clearTimeout(debounceTimerRef.current);
      }
    };
  }, []);

  useLayoutEffect(() => {
    if (parentRef.current && savedDialogScrollTop > 0) {
      parentRef.current.scrollTop = savedDialogScrollTop;
    }
  }, []);

  const scheduleKeywordCommit = (nextVal: string, immediate = false) => {
    if (debounceTimerRef.current !== null) {
      clearTimeout(debounceTimerRef.current);
      debounceTimerRef.current = null;
    }
    if (immediate) {
      void setKeyword(nextVal);
      return;
    }
    debounceTimerRef.current = setTimeout(() => {
      debounceTimerRef.current = null;
      void setKeyword(nextVal);
    }, SEARCH_DEBOUNCE_MS);
  };

  const availableFolders = useMemo(() => {
    const set = new Set<string>(knownFolders);
    const activeFolder = selectedFolder?.trim();
    if (activeFolder) {
      set.add(activeFolder);
    }
    return Array.from(set).sort((a, b) => a.localeCompare(b, "zh-CN"));
  }, [knownFolders, selectedFolder]);

  const selectedCount = useMemo(
    () => Object.keys(selectedTargets).length,
    [selectedTargets],
  );

  const virtualizer = useVirtualizer({
    count: dialogs.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => 68,
    overscan: 8,
  });

  const virtualItems = virtualizer.getVirtualItems();

  return (
    <section
      className="flex-1 min-w-[300px] h-full min-h-0 flex flex-col border-r"
      style={{
        backgroundColor: "var(--bg-content)",
        color: "var(--text-primary)",
        borderColor: "var(--border-hairline)",
      }}
    >
      <div
        className="shrink-0 p-3 border-b space-y-2"
        style={{ borderColor: "var(--border-hairline)" }}
      >
        <div className="relative">
          <Search
            className="w-3.5 h-3.5 absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none"
            style={{ color: "var(--text-secondary)" }}
          />
          <input
            ref={searchInputRef}
            type="search"
            value={localKeyword}
            onCompositionStart={() => {
              isComposingRef.current = true;
            }}
            onCompositionEnd={(e) => {
              isComposingRef.current = false;
              const val = e.currentTarget.value;
              setLocalKeyword(val);
              scheduleKeywordCommit(val, false);
            }}
            onChange={(e) => {
              const val = e.target.value;
              setLocalKeyword(val);
              if (!isComposingRef.current) {
                scheduleKeywordCommit(val, val === "");
              }
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                scheduleKeywordCommit(localKeyword, true);
              }
            }}
            onBlur={() => {
              if (localKeyword !== keyword) {
                scheduleKeywordCommit(localKeyword, true);
              }
            }}
            placeholder="搜索会话标题、@用户名或 ID"
            aria-label="搜索会话"
            className="tga-field w-full rounded-lg border pl-8 pr-7 py-1.5 text-xs"
            style={{
              backgroundColor: "var(--bg-input)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          />
          <button
            type="button"
            aria-label="清空搜索"
            tabIndex={localKeyword ? 0 : -1}
            onClick={() => {
              setLocalKeyword("");
              scheduleKeywordCommit("", true);
              searchInputRef.current?.focus();
            }}
            className="tga-interactive absolute right-1.5 top-1/2 -translate-y-1/2 rounded-md p-0.5 cursor-pointer"
            style={{
              color: "var(--text-secondary)",
              opacity: localKeyword ? 1 : 0,
              pointerEvents: localKeyword ? "auto" : "none",
              transform: localKeyword ? "scale(1)" : "scale(0.85)",
            }}
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>

        {/* 仅筛选该时间段内活跃的会话，不影响右侧导出消息日期范围 */}
        <div>
          <div
            ref={dateGroupRef}
            role="group"
            aria-label="按活跃时间筛选会话"
            title="仅筛选该时间段内有消息活跃的会话；导出消息的日期范围请在右侧「导出配置」中设置"
            className="relative inline-flex flex-wrap items-center gap-0.5 rounded-lg p-0.5 border max-w-full"
            style={{
              backgroundColor: "var(--bg-window)",
              borderColor: "var(--border-hairline)",
            }}
          >
            <span
              aria-hidden="true"
              className="pointer-events-none absolute left-0 top-0 rounded-md"
              style={{
                backgroundColor: "var(--bg-segment-pill)",
                boxShadow: "var(--shadow-segment-pill)",
                transform: `translate(${datePill.left}px, ${datePill.top}px)`,
                width: `${datePill.width}px`,
                height: `${datePill.height}px`,
                opacity: datePill.ready ? 1 : 0,
                transition:
                  "transform 230ms var(--ease-in-out-smooth), width 230ms var(--ease-in-out-smooth), height 230ms var(--ease-in-out-smooth), opacity 140ms ease",
              }}
            />
            {DATE_PRESET_OPTIONS.map((opt, idx) => {
              const active = datePreset === opt.value;
              return (
                <button
                  key={opt.value}
                  ref={(el) => {
                    dateBtnRefs.current[idx] = el;
                  }}
                  type="button"
                  aria-pressed={active}
                  onClick={() => void setDatePreset(opt.value)}
                  className="tga-chip relative z-10 rounded-md px-2 py-0.5 text-[11px] font-medium cursor-pointer"
                  style={{
                    backgroundColor:
                      active && !datePill.ready ? "var(--bg-selected)" : "transparent",
                    color: active ? "var(--accent-text)" : "var(--text-secondary)",
                  }}
                >
                  {opt.label}
                </button>
              );
            })}
          </div>

          <Collapsible open={datePreset === "custom"} innerClassName="pt-2">
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <label className="inline-flex items-center gap-1.5">
                <span style={{ color: "var(--text-secondary)" }}>开始</span>
                <input
                  type="date"
                  value={customStartDate}
                  onChange={(e) => void setCustomDateRange(e.target.value, customEndDate)}
                  className="tga-field rounded-md border px-2 py-0.5 text-xs"
                  style={{
                    backgroundColor: "var(--bg-input)",
                    borderColor: "var(--border-hairline)",
                    color: "var(--text-primary)",
                  }}
                />
              </label>
              <label className="inline-flex items-center gap-1.5">
                <span style={{ color: "var(--text-secondary)" }}>结束</span>
                <input
                  type="date"
                  value={customEndDate}
                  onChange={(e) => void setCustomDateRange(customStartDate, e.target.value)}
                  className="tga-field rounded-md border px-2 py-0.5 text-xs"
                  style={{
                    backgroundColor: "var(--bg-input)",
                    borderColor: "var(--border-hairline)",
                    color: "var(--text-primary)",
                  }}
                />
              </label>
            </div>
          </Collapsible>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-1.5">
          <div className="flex flex-wrap items-center gap-1">
            {CHAT_TYPE_ORDER.map((ct) => {
              const active = selectedChatTypes.includes(ct);
              return (
                <button
                  key={ct}
                  type="button"
                  aria-pressed={active}
                  onClick={() => void toggleChatType(ct)}
                  className="tga-chip rounded-md px-1.5 py-0.5 text-[11px] border cursor-pointer"
                  style={{
                    backgroundColor: active ? "var(--bg-selected)" : "transparent",
                    borderColor: active ? "var(--accent)" : "var(--border-hairline)",
                    color: active ? "var(--accent-text)" : "var(--text-secondary)",
                  }}
                >
                  {CHAT_TYPE_LABELS[ct]}
                </button>
              );
            })}
          </div>

          <select
            aria-label="按文件夹筛选"
            value={selectedFolder ?? ""}
            onChange={(e) => void setSelectedFolder(e.target.value || null)}
            className="tga-field rounded-md border px-2 py-0.5 text-[11px] max-w-[140px]"
            style={{
              backgroundColor: "var(--bg-input)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          >
            <option value="">全部分组</option>
            {availableFolders.map((folder) => (
              <option key={folder} value={folder}>
                {folder}
              </option>
            ))}
          </select>
        </div>

        <div className="flex items-center justify-between gap-2 pt-0.5 text-xs">
          <span className="tabular-nums" style={{ color: "var(--text-secondary)" }}>
            共 {dialogs.length} 个会话 · 已选 {selectedCount} 项
            {querying ? "（检索中）" : ""}
          </span>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              onClick={selectAllFiltered}
              disabled={dialogs.length === 0}
              className="tga-interactive rounded-md px-2 py-0.5 text-[11px] font-medium border cursor-pointer disabled:opacity-50"
              style={{
                backgroundColor: "var(--bg-window)",
                borderColor: "var(--border-hairline)",
                color: "var(--text-primary)",
              }}
            >
              全选
            </button>
            <button
              type="button"
              onClick={clearSelection}
              disabled={selectedCount === 0}
              className="tga-interactive rounded-md px-2 py-0.5 text-[11px] font-medium border cursor-pointer disabled:opacity-50"
              style={{
                backgroundColor: "var(--bg-window)",
                borderColor: "var(--border-hairline)",
                color: "var(--text-secondary)",
              }}
            >
              清空
            </button>
          </div>
        </div>
      </div>

      <div className="relative flex-1 min-h-0 flex flex-col">
        {/* 检索进行中的顶部 2px 细流动条，无布局抖动 */}
        <div
          aria-hidden="true"
          className="pointer-events-none absolute top-0 inset-x-0 h-[2px] z-10 overflow-hidden transition-opacity duration-150"
          style={{ opacity: querying ? 1 : 0 }}
        >
          <div
            className="tga-query-bar h-full w-1/2 rounded-full"
            style={{ backgroundColor: "var(--accent)" }}
          />
        </div>

        <div
          ref={parentRef}
          onScroll={(e) => {
            savedDialogScrollTop = e.currentTarget.scrollTop;
          }}
          className="flex-1 min-h-0 overflow-y-auto relative"
        >
          {dialogs.length === 0 ? (
            <div
              className="tga-view-enter h-full flex items-center justify-center p-6 text-xs text-center"
              style={{ color: "var(--text-secondary)" }}
            >
              暂无匹配的本地缓存会话。请调整筛选条件，或在左侧客户端点击“同步”拉取活跃会话。
            </div>
          ) : (
            <div
              style={{
                height: `${virtualizer.getTotalSize()}px`,
                width: "100%",
                position: "relative",
              }}
            >
              {virtualItems.map((virtualRow) => {
                const item = dialogs[virtualRow.index];
                if (!item) {
                  return null;
                }
                const key = dialogKey(item.account_id, item.peer_id);
                const checked = Boolean(selectedTargets[key]);
                const override = dialogOverrides[key];
                const isCustomized = checked && hasDialogOverride(override);

                return (
                  <div
                    key={key}
                    data-index={virtualRow.index}
                    data-selected={checked ? "true" : "false"}
                    onClick={() => toggleDialogSelection(item)}
                    className="tga-row px-3 border-b flex items-center gap-2.5 cursor-pointer select-none"
                    style={{
                      position: "absolute",
                      top: 0,
                      left: 0,
                      width: "100%",
                      height: `${virtualRow.size}px`,
                      transform: `translateY(${virtualRow.start}px)`,
                      borderColor: "var(--border-hairline)",
                      backgroundColor: checked ? "var(--bg-selected)" : "transparent",
                    }}
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      aria-label={`选择会话 ${item.title}`}
                      onClick={(e) => e.stopPropagation()}
                      onChange={() => toggleDialogSelection(item)}
                      className="w-3.5 h-3.5 shrink-0 accent-[#0a84ff] cursor-pointer"
                    />

                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="flex items-center justify-between gap-2 min-w-0">
                        <div className="flex items-center gap-1.5 min-w-0">
                          <span className="text-xs font-semibold truncate">
                            {item.title}
                          </span>
                          <span
                            className="shrink-0 rounded px-1.5 py-0.5 text-[10px]"
                            style={{
                              backgroundColor: "var(--bg-window)",
                              color: "var(--text-secondary)",
                            }}
                          >
                            {CHAT_TYPE_LABELS[item.chat_type]}
                          </span>
                          {isCustomized && (
                            <span
                              title={`已配置独立导出策略：${formatOverrideSummary(override)}`}
                              className="tga-badge-pop shrink-0 rounded px-1.5 py-0.5 text-[10px] font-medium"
                              style={{
                                backgroundColor: "var(--bg-selected)",
                                color: "var(--accent-text)",
                              }}
                            >
                              独立策略
                            </span>
                          )}
                        </div>
                        <span
                          className="shrink-0 text-[11px] tabular-nums"
                          style={{ color: "var(--text-secondary)" }}
                        >
                          {formatTimestamp(item.last_message_at)}
                        </span>
                      </div>

                      <div className="flex items-center justify-between gap-2 min-w-0">
                        <p
                          className="text-[11px] truncate"
                          style={{ color: "var(--text-secondary)" }}
                        >
                          {item.username ? `@${item.username} · ` : ""}
                          {item.last_message_preview || "（无预览摘要）"}
                        </p>
                        {item.unread_count > 0 && (
                          <span
                            className="shrink-0 rounded-full px-1.5 py-0.5 text-[10px] leading-none font-medium tabular-nums"
                            style={{
                              backgroundColor: "var(--accent-solid)",
                              color: "#ffffff",
                            }}
                          >
                            {item.unread_count}
                          </span>
                        )}
                      </div>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </div>
    </section>
  );
}
