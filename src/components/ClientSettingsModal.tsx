import { useRef, useState, type FormEvent } from "react";
import { parseUiError } from "../lib/tauri";
import { useModalDialog } from "../lib/useModalDialog";
import { useAppStore } from "../stores/appStore";
import type { ProxyMode } from "../types/ipc";

export function ClientSettingsModal() {
  const settingsClientId = useAppStore((s) => s.settingsClientId);
  const clients = useAppStore((s) => s.clients);
  const openSettingsModal = useAppStore((s) => s.openSettingsModal);
  const saveClientSettings = useAppStore((s) => s.saveClientSettings);

  const client = clients.find((c) => c.id === settingsClientId) ?? null;

  const [displayName, setDisplayName] = useState(client?.display_name ?? "");
  const [proxyMode, setProxyMode] = useState<ProxyMode>(
    client?.proxy.mode ?? "system",
  );
  const [customUrl, setCustomUrl] = useState(client?.proxy.custom_url ?? "");
  const [autoRestart, setAutoRestart] = useState(
    client?.auto_restart_client ?? false,
  );
  const [saving, setSaving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const dialogRef = useRef<HTMLDivElement>(null);

  const handleClose = () => {
    if (!saving) {
      openSettingsModal(null);
    }
  };

  useModalDialog(dialogRef, handleClose, !saving);

  if (!client) {
    return null;
  }

  const hasRedactedCredentials =
    proxyMode === "custom" && customUrl.includes("://***@");

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setErrorMsg(null);
    const trimmedName = displayName.trim();
    if (!trimmedName) {
      setErrorMsg("客户端显示名称不能为空");
      return;
    }
    if (proxyMode === "custom" && !customUrl.trim()) {
      setErrorMsg("自定义代理模式必须填写代理 URL");
      return;
    }

    setSaving(true);
    try {
      await saveClientSettings({
        clientId: client.id,
        displayName: trimmedName,
        proxy: {
          mode: proxyMode,
          custom_url: proxyMode === "custom" ? customUrl.trim() : null,
        },
        autoRestartClient: autoRestart,
      });
    } catch (err) {
      const uiErr = parseUiError(err);
      setErrorMsg(uiErr.detail ? `${uiErr.message}（${uiErr.detail}）` : uiErr.message);
      setSaving(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4"
      style={{ backgroundColor: "rgba(0, 0, 0, 0.42)" }}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) {
          handleClose();
        }
      }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label="客户端设置"
        className="w-full max-w-md rounded-2xl border p-5 shadow-xl space-y-4"
        style={{
          backgroundColor: "var(--bg-elevated)",
          borderColor: "var(--border-strong)",
          color: "var(--text-primary)",
        }}
      >
        <div>
          <h3 className="text-sm font-semibold">客户端设置</h3>
          <p
            className="text-xs mt-0.5 break-all"
            style={{ color: "var(--text-secondary)" }}
          >
            {client.tdata_path}
          </p>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3">
          <div className="space-y-1">
            <label
              htmlFor="client-display-name"
              className="block text-xs font-medium"
            >
              显示名称
            </label>
            <input
              id="client-display-name"
              type="text"
              autoFocus
              value={displayName}
              onChange={(e) => setDisplayName(e.target.value)}
              disabled={saving}
              className="w-full rounded-lg border px-3 py-1.5 text-xs"
              style={{
                backgroundColor: "var(--bg-content)",
                borderColor: "var(--border-hairline)",
                color: "var(--text-primary)",
              }}
            />
          </div>

          <div className="space-y-1">
            <label
              htmlFor="client-proxy-mode"
              className="block text-xs font-medium"
            >
              代理模式
            </label>
            <select
              id="client-proxy-mode"
              value={proxyMode}
              onChange={(e) => setProxyMode(e.target.value as ProxyMode)}
              disabled={saving}
              className="w-full rounded-lg border px-3 py-1.5 text-xs"
              style={{
                backgroundColor: "var(--bg-content)",
                borderColor: "var(--border-hairline)",
                color: "var(--text-primary)",
              }}
            >
              <option value="system">跟随系统代理</option>
              <option value="direct">直连 / TUN</option>
              <option value="custom">自定义代理</option>
            </select>
          </div>

          {proxyMode === "custom" && (
            <div className="space-y-1">
              <label
                htmlFor="client-custom-proxy-url"
                className="block text-xs font-medium"
              >
                自定义代理地址
              </label>
              <input
                id="client-custom-proxy-url"
                type="text"
                value={customUrl}
                onChange={(e) => setCustomUrl(e.target.value)}
                disabled={saving}
                placeholder="socks5://127.0.0.1:1080 或 http://127.0.0.1:8080"
                className="w-full rounded-lg border px-3 py-1.5 text-xs"
                style={{
                  backgroundColor: "var(--bg-content)",
                  borderColor: "var(--border-hairline)",
                  color: "var(--text-primary)",
                }}
              />
              {hasRedactedCredentials && (
                <p
                  className="text-[11px] leading-snug"
                  style={{ color: "var(--text-secondary)" }}
                >
                  已通过系统 DPAPI 加密保护代理凭据；保持当前值即可沿用原凭据，重新输入完整地址将覆盖更新。
                </p>
              )}
            </div>
          )}

          <label className="flex items-center gap-2 text-xs cursor-pointer">
            <input
              type="checkbox"
              checked={autoRestart}
              onChange={(e) => setAutoRestart(e.target.checked)}
              disabled={saving}
              className="accent-[#0a84ff]"
            />
            <span>同步与导出时免确认关闭并自动重启该客户端</span>
          </label>

          {errorMsg && (
            <div
              role="alert"
              className="rounded-lg border px-3 py-2 text-xs"
              style={{
                borderColor: "var(--danger)",
                color: "var(--danger)",
                backgroundColor: "var(--bg-content)",
              }}
            >
              {errorMsg}
            </div>
          )}

          <div className="flex items-center justify-end gap-2 pt-1">
            <button
              type="button"
              onClick={handleClose}
              disabled={saving}
              className="tga-interactive rounded-lg border px-3 py-1.5 text-xs font-medium cursor-pointer"
              style={{
                backgroundColor: "var(--bg-content)",
                borderColor: "var(--border-hairline)",
                color: "var(--text-primary)",
              }}
            >
              取消
            </button>
            <button
              type="submit"
              disabled={saving}
              className="tga-primary-btn rounded-lg px-3.5 py-1.5 text-xs font-semibold cursor-pointer disabled:opacity-50"
            >
              {saving ? "保存中..." : "保存"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
