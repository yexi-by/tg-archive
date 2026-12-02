import { useRef, useState, type FormEvent } from "react";
import { parseUiError, unlock_client_passcode } from "../lib/tauri";
import { useModalDialog } from "../lib/useModalDialog";
import { useAppStore } from "../stores/appStore";

export function PasscodeModal() {
  const passcodeClientId = useAppStore((s) => s.passcodeClientId);
  const clients = useAppStore((s) => s.clients);
  const openPasscodeModal = useAppStore((s) => s.openPasscodeModal);
  const applyUnlockedClient = useAppStore((s) => s.applyUnlockedClient);

  const client = clients.find((c) => c.id === passcodeClientId) ?? null;

  const [passcode, setPasscode] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const dialogRef = useRef<HTMLDivElement>(null);

  const handleClose = () => {
    if (submitting) {
      return;
    }
    setPasscode("");
    setErrorMsg(null);
    openPasscodeModal(null);
  };

  useModalDialog(dialogRef, handleClose, !submitting);

  if (!client) {
    return null;
  }

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setErrorMsg(null);
    setSubmitting(true);
    try {
      const updated = await unlock_client_passcode(client.id, passcode);
      setPasscode("");
      setSubmitting(false);
      applyUnlockedClient(updated);
    } catch (err) {
      const uiErr = parseUiError(err);
      setErrorMsg(uiErr.message);
      setSubmitting(false);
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
        aria-label="解锁本地密码"
        className="w-full max-w-sm rounded-2xl border p-5 shadow-xl space-y-4"
        style={{
          backgroundColor: "var(--bg-elevated)",
          borderColor: "var(--border-strong)",
          color: "var(--text-primary)",
        }}
      >
        <div>
          <h3 className="text-sm font-semibold">解锁本地密码</h3>
          <p className="text-xs mt-1" style={{ color: "var(--text-secondary)" }}>
            客户端「{client.display_name}」已启用本地密码，密码仅保存在内存中用于本次会话解密。
          </p>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="space-y-3">
          <input
            type="password"
            value={passcode}
            onChange={(e) => setPasscode(e.target.value)}
            disabled={submitting}
            autoFocus
            placeholder="请输入本地密码"
            aria-label="本地密码"
            className="w-full rounded-lg border px-3 py-2 text-xs"
            style={{
              backgroundColor: "var(--bg-content)",
              borderColor: "var(--border-hairline)",
              color: "var(--text-primary)",
            }}
          />

          {errorMsg && (
            <div
              role="alert"
              aria-live="assertive"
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
      </div>
    </div>
  );
}
