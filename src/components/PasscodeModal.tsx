import { useEffect, useRef, useState, type FormEvent } from "react";
import { parseUiError, unlock_client_passcode } from "../lib/tauri";
import { useModalDialog } from "../lib/useModalDialog";
import { useAppStore } from "../stores/appStore";
import type { ClientWithAccounts } from "../types/ipc";
import { Collapsible, ModalShell } from "./MotionPrimitives";

export function PasscodeModal() {
  const passcodeClientId = useAppStore((s) => s.passcodeClientId);
  const clients = useAppStore((s) => s.clients);
  const openPasscodeModal = useAppStore((s) => s.openPasscodeModal);
  const applyUnlockedClient = useAppStore((s) => s.applyUnlockedClient);

  const activeClient = clients.find((c) => c.id === passcodeClientId) ?? null;
  const lastClientRef = useRef<ClientWithAccounts | null>(null);
  if (activeClient) {
    lastClientRef.current = activeClient;
  }
  const displayClient = activeClient ?? lastClientRef.current;

  const [passcode, setPasscode] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [shakeCount, setShakeCount] = useState(0);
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
    setPasscode("");
    setSubmitting(false);
    setErrorMsg(null);
    setShakeCount(0);
  }, [activeClient?.id]);

  const handleClose = () => {
    if (submitting) {
      return;
    }
    setPasscode("");
    setErrorMsg(null);
    openPasscodeModal(null);
  };

  useModalDialog(dialogRef, handleClose, !submitting, isOpen);

  if (!displayClient) {
    return null;
  }

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    if (!activeClient) {
      return;
    }
    setErrorMsg(null);
    setSubmitting(true);
    try {
      const updated = await unlock_client_passcode(activeClient.id, passcode);
      setPasscode("");
      setSubmitting(false);
      applyUnlockedClient(updated);
    } catch (err) {
      const uiErr = parseUiError(err);
      setErrorMsg(uiErr.message);
      setShakeCount((n) => n + 1);
      setSubmitting(false);
    }
  };

  return (
    <ModalShell
      open={isOpen}
      onBackdropClose={handleClose}
      dialogRef={dialogRef}
      ariaLabel="解锁本地密码"
      maxWidthClass="max-w-sm"
    >
      <div>
        <h3 className="text-sm font-semibold">解锁本地密码</h3>
        <p className="text-xs mt-1" style={{ color: "var(--text-secondary)" }}>
          客户端「{displayClient.display_name}」已启用本地密码，密码仅保存在内存中用于本次会话解密。
        </p>
      </div>

      <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3">
        <div key={shakeCount} className={shakeCount > 0 ? "tga-shake" : ""}>
          <input
            type="password"
            value={passcode}
            onChange={(e) => setPasscode(e.target.value)}
            disabled={submitting}
            autoFocus
            placeholder="请输入本地密码"
            aria-label="本地密码"
            className="tga-field w-full rounded-lg border px-3 py-2 text-xs"
            style={{
              backgroundColor: "var(--bg-content)",
              borderColor: errorMsg ? "var(--danger)" : "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          />
        </div>

        <Collapsible open={Boolean(errorMsg)}>
          {displayedError && (
            <div
              role={errorMsg ? "alert" : undefined}
              aria-live={errorMsg ? "assertive" : undefined}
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
            disabled={submitting}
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
            disabled={submitting}
            className="tga-primary-btn rounded-lg px-3.5 py-1.5 text-xs font-semibold cursor-pointer disabled:opacity-50"
          >
            {submitting ? "解锁中..." : "解锁"}
          </button>
        </div>
      </form>
    </ModalShell>
  );
}
