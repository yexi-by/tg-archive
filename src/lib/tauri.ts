import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import type {
  ClientWithAccounts,
  DialogItem,
  DialogQueryFilter,
  ExportProgressEvent,
  ExportRunSummary,
  ExportTaskRequest,
  ProxyConfig,
  SyncDialogsRequest,
  SyncProgressEvent,
  UiError,
  UiErrorCode,
} from "../types/ipc";

export function isTauriRuntimeAvailable(): boolean {
  if (typeof window === "undefined") {
    return false;
  }
  const win = window as unknown as { __TAURI_INTERNALS__?: unknown };
  return isTauri() || Boolean(win.__TAURI_INTERNALS__);
}

function hasTauriRuntime(): boolean {
  return isTauriRuntimeAvailable();
}

function ensureRuntimeAvailable(): void {
  if (!hasTauriRuntime()) {
    throw {
      code: "internal_error",
      message: "当前处于纯浏览器预览模式，桌面 IPC 运行时不可用",
      detail: null,
      retryable: false,
    } satisfies UiError;
  }
}

export async function scanLocalClients(): Promise<ClientWithAccounts[]> {
  if (!hasTauriRuntime()) {
    return [];
  }
  return invoke<ClientWithAccounts[]>("scan_local_clients");
}

export async function addScanRoot(path: string): Promise<ClientWithAccounts[]> {
  ensureRuntimeAvailable();
  return invoke<ClientWithAccounts[]>("add_scan_root", { path });
}

export async function updateClientSettings(params: {
  clientId: string;
  displayName: string;
  proxy: ProxyConfig;
  autoRestartClient: boolean;
}): Promise<ClientWithAccounts> {
  ensureRuntimeAvailable();
  return invoke<ClientWithAccounts>("update_client_settings", params);
}

export async function unlock_client_passcode(
  clientId: string,
  passcode: string,
): Promise<ClientWithAccounts> {
  ensureRuntimeAvailable();
  return invoke<ClientWithAccounts>("unlock_client_passcode", {
    clientId,
    passcode,
  });
}

export const unlockClientPasscode = unlock_client_passcode;

export async function lockClientPasscode(clientId: string): Promise<void> {
  ensureRuntimeAvailable();
  return invoke<void>("lock_client_passcode", { clientId });
}

export async function syncActiveDialogs(
  req: SyncDialogsRequest,
  onEvent: (event: SyncProgressEvent) => void,
): Promise<DialogItem[]> {
  ensureRuntimeAvailable();
  const onProgress = new Channel<SyncProgressEvent>(onEvent);
  return invoke<DialogItem[]>("sync_active_dialogs", { req, onProgress });
}

export async function queryCachedDialogs(
  filter: DialogQueryFilter,
): Promise<DialogItem[]> {
  if (!hasTauriRuntime()) {
    return [];
  }
  return invoke<DialogItem[]>("query_cached_dialogs", { filter });
}

export async function startExportTask(
  req: ExportTaskRequest,
  onEvent: (event: ExportProgressEvent) => void,
): Promise<ExportRunSummary> {
  ensureRuntimeAvailable();
  const onProgress = new Channel<ExportProgressEvent>(onEvent);
  return invoke<ExportRunSummary>("start_export_task", { req, onProgress });
}

export async function cancelActiveTask(): Promise<void> {
  ensureRuntimeAvailable();
  return invoke<void>("cancel_active_task");
}

export async function getExportHistory(): Promise<ExportRunSummary[]> {
  if (!hasTauriRuntime()) {
    return [];
  }
  return invoke<ExportRunSummary[]>("get_export_history");
}

export async function openPathInExplorer(path: string): Promise<void> {
  ensureRuntimeAvailable();
  return invoke<void>("open_path_in_explorer", { path });
}

export async function pickDirectory(defaultPath?: string): Promise<string | null> {
  if (!hasTauriRuntime()) {
    return null;
  }
  const selected = await open({
    directory: true,
    multiple: false,
    defaultPath: defaultPath?.trim() || undefined,
    title: "选择目录",
  });
  if (typeof selected === "string") {
    return selected;
  }
  if (Array.isArray(selected) && typeof selected[0] === "string") {
    return selected[0];
  }
  return null;
}

const KNOWN_CODES: ReadonlySet<string> = new Set<UiErrorCode>([
  "io_error",
  "database_error",
  "serialization_error",
  "invalid_input",
  "not_found",
  "passcode_required",
  "invalid_passcode",
  "key_file_not_found",
  "no_accounts",
  "client_running_confirmation_required",
  "process_guard_error",
  "proxy_config_error",
  "telegram_error",
  "cancelled",
  "internal_error",
]);

export function parseUiError(err: unknown): UiError {
  if (err && typeof err === "object") {
    const candidate = err as Partial<UiError>;
    if (
      typeof candidate.code === "string" &&
      typeof candidate.message === "string"
    ) {
      return {
        code: (KNOWN_CODES.has(candidate.code)
          ? candidate.code
          : "internal_error") as UiErrorCode,
        message: candidate.message,
        detail: typeof candidate.detail === "string" ? candidate.detail : null,
        retryable: Boolean(candidate.retryable),
      };
    }
  }
  if (err instanceof Error) {
    return {
      code: "internal_error",
      message: err.message || "发生未知错误",
      detail: null,
      retryable: false,
    };
  }
  return {
    code: "internal_error",
    message: typeof err === "string" && err.trim() ? err : "发生未知错误",
    detail: null,
    retryable: false,
  };
}
