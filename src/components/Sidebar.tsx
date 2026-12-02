import { useRef } from "react";
import {
  FolderPlus,
  KeyRound,
  Lock,
  RefreshCw,
  Settings,
  Square,
  Unlock,
} from "lucide-react";
import { PROXY_MODE_LABELS } from "../lib/format";
import { pickDirectory } from "../lib/tauri";
import { useAppStore } from "../stores/appStore";
import { Collapsible } from "./MotionPrimitives";

export function Sidebar() {
  const clients = useAppStore((s) => s.clients);
  const scanning = useAppStore((s) => s.scanning);
  const syncing = useAppStore((s) => s.syncing);
  const syncingClientId = useAppStore((s) => s.syncingClientId);
  const cancellingSync = useAppStore((s) => s.cancellingSync);
  const exporting = useAppStore((s) => s.exporting);
  const syncStatusText = useAppStore((s) => s.syncStatusText);
  const selectedClientId = useAppStore((s) => s.selectedClientId);
  const selectedAccountIds = useAppStore((s) => s.selectedAccountIds);

  const setSelectedClientId = useAppStore((s) => s.setSelectedClientId);
  const toggleAccountFilter = useAppStore((s) => s.toggleAccountFilter);
  const clearAccountFilter = useAppStore((s) => s.clearAccountFilter);
  const scanClients = useAppStore((s) => s.scanClients);
  const addScanRootDir = useAppStore((s) => s.addScanRootDir);
  const syncClientDialogs = useAppStore((s) => s.syncClientDialogs);
  const cancelSync = useAppStore((s) => s.cancelSync);
  const openSettingsModal = useAppStore((s) => s.openSettingsModal);
  const openPasscodeModal = useAppStore((s) => s.openPasscodeModal);
  const lockClient = useAppStore((s) => s.lockClient);
  const reportError = useAppStore((s) => s.reportError);

  // 收起动画期间保留上一次有效文本，避免收拢瞬间闪烁“0 个”或空白
  const lastFilterCountRef = useRef(1);
  if (selectedAccountIds.length > 0) {
    lastFilterCountRef.current = selectedAccountIds.length;
  }
  const displayFilterCount =
    selectedAccountIds.length > 0
      ? selectedAccountIds.length
      : lastFilterCountRef.current;

  const lastStatusTextRef = useRef<string | null>(null);
  if (syncStatusText) {
    lastStatusTextRef.current = syncStatusText;
  }
  const displayStatusText = syncStatusText ?? lastStatusTextRef.current;

  const handleAddRoot = async () => {
    try {
      const dir = await pickDirectory();
      if (dir) {
        await addScanRootDir(dir);
      }
    } catch (err) {
      reportError(err);
    }
  };

  const busy = syncing || exporting;

  return (
    <aside
      className="w-[224px] xl:w-[252px] shrink-0 h-full min-h-0 flex flex-col border-r backdrop-blur-xl select-none"
      style={{
        backgroundColor: "var(--bg-sidebar)",
        color: "var(--text-primary)",
        borderColor: "var(--border-hairline)",
      }}
    >
      <div
        className="shrink-0 px-3 py-2.5 border-b flex items-center justify-between gap-2"
        style={{ borderColor: "var(--border-hairline)" }}
      >
        <span className="text-xs font-semibold tracking-wide">客户端与账号</span>
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={() => void scanClients()}
            disabled={scanning || busy}
            title="重新扫描本地客户端"
            className="tga-interactive inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs font-medium border disabled:opacity-50 cursor-pointer"
            style={{
              backgroundColor: "var(--bg-elevated)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          >
            <RefreshCw className={`w-3 h-3 ${scanning ? "animate-spin" : ""}`} />
            <span>扫描</span>
          </button>
          <button
            type="button"
            onClick={() => void handleAddRoot()}
            disabled={scanning || busy}
            title="添加自定义扫描目录"
            className="tga-interactive inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs font-medium border disabled:opacity-50 cursor-pointer"
            style={{
              backgroundColor: "var(--bg-elevated)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          >
            <FolderPlus className="w-3 h-3" />
            <span>添加</span>
          </button>
        </div>
      </div>

      <div className="flex-1 min-h-0 overflow-y-auto p-2.5">
        {/* 间距内置于 Collapsible 内部，确保展开与收起到 0px 全程丝滑无跳动 */}
        <Collapsible open={selectedAccountIds.length > 0} innerClassName="pb-2.5">
          <div
            className="flex items-center justify-between px-2 py-1.5 rounded-lg text-xs"
            style={{ backgroundColor: "var(--bg-selected)" }}
          >
            <span className="tabular-nums font-medium" style={{ color: "var(--accent-text)" }}>
              已按 {displayFilterCount} 个账号筛选
            </span>
            <button
              type="button"
              onClick={() => void clearAccountFilter()}
              className="tga-interactive rounded px-1 py-0.5 text-[11px] font-medium underline underline-offset-2 cursor-pointer"
              style={{ color: "var(--accent-text)" }}
            >
              全部账号
            </button>
          </div>
        </Collapsible>

        <div className="space-y-2.5">
          {clients.length === 0 ? (
            <div
              className="tga-view-enter rounded-xl border p-3.5 text-xs space-y-3"
              style={{
                backgroundColor: "var(--bg-elevated)",
                borderColor: "var(--border-hairline)",
                color: "var(--text-secondary)",
              }}
            >
              <p className="leading-relaxed">
                未检测到本地 Telegram 客户端目录。请点击下方扫描本机默认与便携目录，或手动添加客户端所在文件夹。
              </p>
              <div className="flex flex-col gap-1.5">
                <button
                  type="button"
                  onClick={() => void scanClients()}
                  disabled={scanning}
                  className="tga-primary-btn w-full rounded-lg px-2.5 py-1.5 text-xs font-medium cursor-pointer disabled:opacity-50"
                >
                  扫描本地客户端
                </button>
                <button
                  type="button"
                  onClick={() => void handleAddRoot()}
                  disabled={scanning}
                  className="tga-interactive w-full rounded-lg px-2.5 py-1.5 text-xs font-medium border cursor-pointer disabled:opacity-50"
                  style={{
                    backgroundColor: "var(--bg-content)",
                    borderColor: "var(--border-hairline)",
                    color: "var(--text-primary)",
                  }}
                >
                  添加扫描目录
                </button>
              </div>
            </div>
          ) : (
            clients.map((client) => {
              const isSelected = selectedClientId === client.id;
              const isThisSyncing = syncing && syncingClientId === client.id;
              const needsUnlock = client.passcode_locked && !client.passcode_unlocked;
              return (
                <div
                  key={client.id}
                  className="tga-card rounded-xl border p-2.5 space-y-2"
                  style={{
                    backgroundColor: isSelected ? "var(--bg-elevated)" : "var(--bg-content)",
                    borderColor: isSelected ? "var(--accent)" : "var(--border-hairline)",
                    boxShadow: isSelected ? "var(--shadow-card-selected)" : "none",
                  }}
                >
                  <button
                    type="button"
                    aria-pressed={isSelected}
                    onClick={() => setSelectedClientId(client.id)}
                    className="w-full text-left flex items-start justify-between gap-1.5 cursor-pointer rounded-md"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span
                          className={`w-2 h-2 rounded-full shrink-0 transition-colors duration-200 ${
                            client.running_pid ? "tga-status-running" : ""
                          }`}
                          style={{
                            backgroundColor: client.running_pid
                              ? "var(--success)"
                              : "var(--text-secondary)",
                          }}
                          title={
                            client.running_pid
                              ? `运行中 (PID ${client.running_pid})`
                              : "未运行"
                          }
                        />
                        <span className="text-xs font-semibold truncate">
                          {client.display_name}
                        </span>
                      </div>
                      <div
                        className="mt-0.5 text-[11px] truncate"
                        style={{ color: "var(--text-secondary)" }}
                      >
                        {PROXY_MODE_LABELS[client.proxy.mode]}
                        {client.running_pid ? ` · PID ${client.running_pid}` : ""}
                      </div>
                    </div>
                  </button>

                  <div className="flex flex-wrap items-center gap-1">
                    {isThisSyncing ? (
                      <button
                        type="button"
                        onClick={() => void cancelSync()}
                        disabled={cancellingSync}
                        className="tga-danger-btn inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium cursor-pointer disabled:opacity-60"
                      >
                        <Square className="w-2.5 h-2.5 fill-current" />
                        <span>{cancellingSync ? "取消中" : "取消同步"}</span>
                      </button>
                    ) : (
                      <button
                        type="button"
                        onClick={() => void syncClientDialogs(client.id)}
                        disabled={busy}
                        className="tga-interactive inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium border cursor-pointer disabled:opacity-50"
                        style={{
                          backgroundColor: "var(--bg-content)",
                          borderColor: "var(--border-hairline)",
                          color: "var(--text-primary)",
                        }}
                      >
                        <RefreshCw className="w-3 h-3" />
                        <span>同步</span>
                      </button>
                    )}

                    {needsUnlock ? (
                      <button
                        type="button"
                        aria-label="解锁"
                        title="输入本地密码解锁"
                        onClick={() => openPasscodeModal(client.id)}
                        disabled={busy}
                        className="tga-interactive inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium cursor-pointer disabled:opacity-50"
                        style={{
                          backgroundColor: "var(--bg-selected)",
                          color: "var(--accent-text)",
                        }}
                      >
                        <Unlock className="w-3 h-3" />
                        <span>解锁</span>
                      </button>
                    ) : client.passcode_locked && client.passcode_unlocked ? (
                      <button
                        type="button"
                        aria-label="锁定"
                        title="清除内存密码并重新锁定"
                        onClick={() => void lockClient(client.id)}
                        disabled={busy}
                        className="tga-interactive inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium border cursor-pointer disabled:opacity-50"
                        style={{
                          backgroundColor: "var(--bg-content)",
                          borderColor: "var(--border-hairline)",
                          color: "var(--text-secondary)",
                        }}
                      >
                        <Lock className="w-3 h-3" />
                        <span>锁定</span>
                      </button>
                    ) : null}

                    <button
                      type="button"
                      aria-label="设置"
                      title="客户端设置"
                      onClick={() => openSettingsModal(client.id)}
                      disabled={busy}
                      className="tga-interactive inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium border cursor-pointer disabled:opacity-50"
                      style={{
                        backgroundColor: "var(--bg-content)",
                        borderColor: "var(--border-hairline)",
                        color: "var(--text-primary)",
                      }}
                    >
                      <Settings className="w-3 h-3" />
                      <span>设置</span>
                    </button>
                  </div>

                  {needsUnlock ? (
                    <div
                      className="flex items-center gap-1.5 rounded-lg px-2 py-1.5 text-[11px]"
                      style={{
                        backgroundColor: "var(--bg-hover)",
                        color: "var(--text-secondary)",
                      }}
                    >
                      <KeyRound className="w-3 h-3 shrink-0" />
                      <span>已启用本地密码，请先解锁</span>
                    </div>
                  ) : client.accounts.length === 0 ? (
                    <div
                      className="px-1.5 py-1 text-[11px]"
                      style={{ color: "var(--text-secondary)" }}
                    >
                      暂无已识别账号槽位
                    </div>
                  ) : (
                    <div className="space-y-1 pt-0.5">
                      {client.accounts.map((acc) => {
                        const active = selectedAccountIds.includes(acc.id);
                        const label =
                          acc.display_name ||
                          (acc.username ? `@${acc.username}` : `账号 #${acc.slot_index + 1}`);
                        return (
                          <button
                            key={acc.id}
                            type="button"
                            aria-pressed={active}
                            onClick={() => void toggleAccountFilter(acc.id)}
                            className="tga-interactive relative w-full text-left rounded-lg pl-2.5 pr-2 py-1 text-xs flex items-center justify-between gap-1.5 cursor-pointer overflow-hidden"
                            style={{
                              backgroundColor: active ? "var(--bg-selected)" : "transparent",
                              color: active ? "var(--accent-text)" : "var(--text-primary)",
                            }}
                          >
                            {/* 左侧纤细状态竖条：选中时柔和滑展 */}
                            <span
                              aria-hidden="true"
                              className="absolute left-0.5 top-1.5 bottom-1.5 w-[2.5px] rounded-full transition-all duration-200"
                              style={{
                                backgroundColor: "var(--accent)",
                                opacity: active ? 1 : 0,
                                transform: active ? "scaleY(1)" : "scaleY(0.2)",
                              }}
                            />
                            <span className="truncate font-medium">{label}</span>
                            <span
                              className="text-[10px] shrink-0 tabular-nums"
                              style={{ color: "var(--text-secondary)" }}
                            >
                              DC{acc.dc_id}
                            </span>
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>
              );
            })
          )}
        </div>
      </div>

      <Collapsible open={Boolean(syncStatusText)} className="shrink-0">
        {displayStatusText && (
          <div
            className="px-3 py-2 border-t flex items-center justify-between gap-2 text-[11px]"
            style={{
              borderColor: "var(--border-hairline)",
              color: "var(--text-secondary)",
            }}
            title={displayStatusText}
          >
            <div className="flex items-center gap-1.5 min-w-0">
              {syncing && (
                <span
                  aria-hidden="true"
                  className="w-1.5 h-1.5 rounded-full shrink-0 animate-pulse"
                  style={{ backgroundColor: "var(--accent)" }}
                />
              )}
              <span className="truncate">{displayStatusText}</span>
            </div>
            {syncing && (
              <button
                type="button"
                onClick={() => void cancelSync()}
                disabled={cancellingSync}
                className="shrink-0 font-medium underline cursor-pointer disabled:opacity-50"
                style={{ color: "var(--danger)" }}
              >
                取消
              </button>
            )}
          </div>
        )}
      </Collapsible>
    </aside>
  );
}
