import { useEffect, useRef, useState, type FormEvent } from "react";
import { parseUiError } from "../lib/tauri";
import { useModalDialog } from "../lib/useModalDialog";
import { useAppStore } from "../stores/appStore";
import type { ClientWithAccounts, ProxyMode } from "../types/ipc";
import { Collapsible, ModalShell } from "./MotionPrimitives";

export function ClientSettingsModal() {
  const settingsClientId = useAppStore((s) => s.settingsClientId);
  const clients = useAppStore((s) => s.clients);
  const openSettingsModal = useAppStore((s) => s.openSettingsModal);
  const saveClientSettings = useAppStore((s) => s.saveClientSettings);

  const activeClient = clients.find((c) => c.id === settingsClientId) ?? null;
  const lastClientRef = useRef<ClientWithAccounts | null>(null);
  if (activeClient) {
    lastClientRef.current = activeClient;
  }
  const displayClient = activeClient ?? lastClientRef.current;

  const [displayName, setDisplayName] = useState("");
  const [proxyMode, setProxyMode] = useState<ProxyMode>("system");
  const [customUrl, setCustomUrl] = useState("");
  const [autoRestart, setAutoRestart] = useState(false);
  const [saving, setSaving] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const lastErrorRef = useRef<string | null>(null);
  if (errorMsg) {
    lastErrorRef.current = errorMsg;
  }
  const displayedError = errorMsg ?? lastErrorRef.current;

  const dialogRef = useRef<HTMLDivElement>(null);
  const isOpen = activeClient !== null;

  useEffect(() => {
    if (!activeClient) {
      return;
    }
    setDisplayName(activeClient.display_name);
    setProxyMode(activeClient.proxy.mode);
    setCustomUrl(activeClient.proxy.custom_url ?? "");
    setAutoRestart(activeClient.auto_restart_client);
    setSaving(false);
    setErrorMsg(null);
  }, [activeClient?.id]);

  const handleClose = () => {
    if (!saving) {
      openSettingsModal(null);
    }
  };

  useModalDialog(dialogRef, handleClose, !saving, isOpen);

  if (!displayClient) {
    return null;
  }

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (!activeClient) {
      return;
    }
    setErrorMsg(null);
    const trimmedName = displayName.trim();
    if (!trimmedName) {
      setErrorMsg("客户端显示名称不能为空");
      return;
    }
    if (proxyMode === "custom" && !customUrl.trim()) {
      setErrorMsg("自定义代理模式必须填写代理地址");
      return;
    }

    setSaving(true);
    try {
      await saveClientSettings({
        clientId: activeClient.id,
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
    <ModalShell
      open={isOpen}
      onBackdropClose={handleClose}
      dialogRef={dialogRef}
      ariaLabel="客户端设置"
      maxWidthClass="max-w-md"
    >
      <div>
        <h3 className="text-sm font-semibold">客户端设置</h3>
        <p
          className="text-xs mt-0.5 break-all"
          style={{ color: "var(--text-secondary)" }}
        >
          {displayClient.tdata_path}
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
            className="tga-field w-full rounded-lg border px-3 py-1.5 text-xs"
            style={{
              backgroundColor: "var(--bg-content)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          />
        </div>

        <div>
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
              className="tga-field w-full rounded-lg border px-3 py-1.5 text-xs"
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

          <Collapsible open={proxyMode === "custom"} innerClassName="pt-3">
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
                className="tga-field w-full rounded-lg border px-3 py-1.5 text-xs"
                style={{
                  backgroundColor: "var(--bg-content)",
                  borderColor: "var(--border-hairline)",
                  color: "var(--text-primary)",
                }}
              />
            </div>
          </Collapsible>
        </div>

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

        <Collapsible open={Boolean(errorMsg)}>
          {displayedError && (
            <div
              role={errorMsg ? "alert" : undefined}
              className="rounded-lg border px-3 py-2 text-xs"
              style={{
                borderColor: "var(--danger)",
                color: "var(--danger)",
                backgroundColor: "var(--bg-content)",
              }}
            >
              {displayedError}
            </div>
          )}
        </Collapsible>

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
    </ModalShell>
  );
}
