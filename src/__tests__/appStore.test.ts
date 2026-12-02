import { beforeEach, describe, expect, it, vi } from "vitest";
import { loadUiPreferences, saveUiPreferences } from "../lib/preferences";
import { dialogKey, formatDuration, resolveDatePresetRange } from "../lib/format";
import type { ClientWithAccounts, DialogItem, ExportRunSummary } from "../types/ipc";

const mockTauri = vi.hoisted(() => ({
  isTauriRuntimeAvailable: vi.fn(() => true),
  scanLocalClients: vi.fn<() => Promise<ClientWithAccounts[]>>(async () => []),
  addScanRoot: vi.fn<(path: string) => Promise<ClientWithAccounts[]>>(async () => []),
  updateClientSettings: vi.fn(),
  unlock_client_passcode: vi.fn(),
  unlockClientPasscode: vi.fn(),
  lockClientPasscode: vi.fn(async () => undefined),
  syncActiveDialogs: vi.fn(),
  queryCachedDialogs: vi.fn<() => Promise<DialogItem[]>>(async () => []),
  startExportTask: vi.fn(),
  cancelActiveTask: vi.fn(async () => undefined),
  getExportHistory: vi.fn<() => Promise<ExportRunSummary[]>>(async () => []),
  openPathInExplorer: vi.fn<(p: string) => Promise<void>>(async () => undefined),
  pickDirectory: vi.fn(async () => null),
}));

vi.mock("../lib/tauri", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/tauri")>();
  return {
    ...actual,
    ...mockTauri,
  };
});

import { useAppStore } from "../stores/appStore";

function sampleClient(id: string, accountId: string, locked = false): ClientWithAccounts {
  return {
    id,
    display_name: `客户端 ${id}`,
    tdata_path: `D:\\portable\\${id}\\tdata`,
    exe_path: null,
    launch_args: [],
    proxy: { mode: "system", custom_url: null },
    auto_restart_client: false,
    running_pid: null,
    passcode_locked: locked,
    passcode_unlocked: !locked,
    accounts: locked
      ? []
      : [
          {
            id: accountId,
            client_id: id,
            slot_index: 0,
            user_id: 10001,
            dc_id: 2,
            display_name: "Alice",
            username: "alice_dev",
            phone_masked: null,
            last_synced_at: 1_764_500_000,
          },
        ],
  };
}

function sampleDialog(accountId: string, peerId: number, title: string): DialogItem {
  return {
    account_id: accountId,
    peer_id: peerId,
    title,
    username: null,
    chat_type: "private_group",
    folders: ["项目归档"],
    last_message_at: 1_764_500_100,
    last_message_preview: "测试消息",
    unread_count: 1,
    synced_at: 1_764_500_200,
  };
}

function resetStore() {
  window.localStorage.clear();
  useAppStore.setState({
    activeView: "workspace",
    themeMode: "system",
    clients: [],
    scanning: false,
    selectedClientId: null,
    selectedAccountIds: [],
    dialogs: [],
    querying: false,
    keyword: "",
    datePreset: "all",
    customStartDate: "",
    customEndDate: "",
    selectedChatTypes: [],
    selectedFolder: null,
    knownFolders: [],
    selectedTargets: {},
    syncing: false,
    syncingClientId: null,
    cancellingSync: false,
    syncStatusText: null,
    syncProgress: null,
    exportOutputDir: "",
    mediaPolicy: "documents_and_images",
    maxFileSizeMb: 50,
    incremental: false,
    exportMarkdown: true,
    exportJsonl: true,
    forceCloseRunning: false,
    exporting: false,
    cancelling: false,
    exportProgress: null,
    exportLiveStats: null,
    lastExportSummary: null,
    exportHistory: [],
    historyLoading: false,
    historyLoaded: false,
    settingsClientId: null,
    passcodeClientId: null,
    bannerError: null,
    pendingRetryAction: null,
    pendingRetryClientId: null,
  });
}

describe("preferences & format helpers", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("persists valid UI preferences and gracefully recovers from corrupt JSON", () => {
    saveUiPreferences({
      themeMode: "dark",
      exportOutputDir: "D:\\exports",
      mediaPolicy: "images_only",
      maxFileSizeMb: 128,
      incremental: true,
      exportMarkdown: true,
      exportJsonl: false,
      forceCloseRunning: true,
    });
    const loaded = loadUiPreferences();
    expect(loaded.themeMode).toBe("dark");
    expect(loaded.exportOutputDir).toBe("D:\\exports");
    expect(loaded.mediaPolicy).toBe("images_only");
    expect(loaded.maxFileSizeMb).toBe(128);
    expect(loaded.incremental).toBe(true);

    window.localStorage.setItem("tg-archive:ui-preferences:v1", "{bad-json");
    const fallback = loadUiPreferences();
    expect(fallback.themeMode).toBe("system");
    expect(fallback.maxFileSizeMb).toBe(50);
  });

  it("formats durations and resolves custom date ranges accurately", () => {
    expect(formatDuration(100, 145)).toBe("45 秒");
    expect(formatDuration(100, 225)).toBe("2 分 5 秒");
    expect(formatDuration(100, 220)).toBe("2 分");
    expect(dialogKey("acc_1", -100123)).toBe("acc_1:-100123");

    const range = resolveDatePresetRange("custom", "2026-01-01", "2026-01-31");
    expect(range.start_ts).not.toBeNull();
    expect(range.end_ts).not.toBeNull();
    expect(range.start_ts!).toBeLessThan(range.end_ts!);
  });
});

describe("appStore state transitions and bug regressions", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    resetStore();
  });

  it("clears pendingRetryAction when cancelling PasscodeModal and never cross-triggers another client", async () => {
    const clientA = sampleClient("client_a", "client_a:10001", true);
    const clientB = sampleClient("client_b", "client_b:20002", true);
    useAppStore.setState({ clients: [clientA, clientB] });

    mockTauri.syncActiveDialogs.mockRejectedValueOnce({
      code: "passcode_required",
      message: "该客户端已启用本地密码，请先解锁",
      detail: "client_id=client_a",
      retryable: true,
    });

    await useAppStore.getState().syncClientDialogs("client_a");
    expect(useAppStore.getState().passcodeClientId).toBe("client_a");
    expect(useAppStore.getState().pendingRetryClientId).toBe("client_a");
    expect(useAppStore.getState().pendingRetryAction).not.toBeNull();

    // Cancelling modal must discard pendingRetryAction for client_a
    useAppStore.getState().openPasscodeModal(null);
    expect(useAppStore.getState().passcodeClientId).toBeNull();
    expect(useAppStore.getState().pendingRetryAction).toBeNull();
    expect(useAppStore.getState().pendingRetryClientId).toBeNull();

    // Unlocking client_b afterwards must NOT invoke syncActiveDialogs for client_a
    useAppStore.getState().applyUnlockedClient({
      ...clientB,
      passcode_unlocked: true,
    });
    expect(mockTauri.syncActiveDialogs).toHaveBeenCalledTimes(1);
  });

  it("prevents export during active sync and clears exportLiveStats on non-cancel export errors", async () => {
    const dlg = sampleDialog("client_a:10001", 9001, "项目讨论群");
    useAppStore.setState({
      syncing: true,
      syncingClientId: "client_a",
      exportOutputDir: "D:\\exports",
      selectedTargets: {
        [dialogKey(dlg.account_id, dlg.peer_id)]: {
          account_id: dlg.account_id,
          peer_id: dlg.peer_id,
        },
      },
    });

    await useAppStore.getState().startExport();
    expect(mockTauri.startExportTask).not.toHaveBeenCalled();
    expect(useAppStore.getState().bannerError?.code).toBe("invalid_input");
    expect(useAppStore.getState().exportLiveStats).toBeNull();

    // Now test non-cancel export error clears exportLiveStats cleanly
    useAppStore.setState({ syncing: false, syncingClientId: null, bannerError: null });
    mockTauri.startExportTask.mockRejectedValueOnce({
      code: "telegram_error",
      message: "Telegram 网络通信异常",
      detail: "connection reset",
      retryable: true,
    });

    await useAppStore.getState().startExport();
    expect(useAppStore.getState().exporting).toBe(false);
    expect(useAppStore.getState().exportLiveStats).toBeNull();
    expect(useAppStore.getState().bannerError?.code).toBe("telegram_error");
  });

  it("resets cancelling flags cleanly if cancelActiveTask throws", async () => {
    mockTauri.cancelActiveTask.mockRejectedValueOnce(new Error("ipc offline"));
    useAppStore.setState({ exporting: true });
    await useAppStore.getState().cancelExport();
    expect(useAppStore.getState().cancelling).toBe(false);
    expect(useAppStore.getState().bannerError?.message).toBe("ipc offline");

    mockTauri.cancelActiveTask.mockRejectedValueOnce(new Error("ipc offline sync"));
    useAppStore.setState({ exporting: false, syncing: true, syncingClientId: "client_a" });
    await useAppStore.getState().cancelSync();
    expect(useAppStore.getState().cancellingSync).toBe(false);
    expect(useAppStore.getState().bannerError?.message).toBe("ipc offline sync");
  });

  it("reports openPath failures via bannerError instead of unhandled rejections", async () => {
    mockTauri.openPathInExplorer.mockRejectedValueOnce({
      code: "not_found",
      message: "未找到目标记录或路径",
      detail: "missing dir",
      retryable: false,
    });
    await useAppStore.getState().openPath("D:\\does_not_exist");
    expect(useAppStore.getState().bannerError?.code).toBe("not_found");
  });

  it("prunes stale account filters and selected targets on rescan", async () => {
    const c1 = sampleClient("client_a", "client_a:10001");
    useAppStore.setState({
      clients: [c1],
      selectedAccountIds: ["client_a:10001", "removed:99999"],
      selectedTargets: {
        "client_a:10001:10": { account_id: "client_a:10001", peer_id: 10 },
        "removed:99999:20": { account_id: "removed:99999", peer_id: 20 },
      },
    });
    mockTauri.scanLocalClients.mockResolvedValueOnce([c1]);

    await useAppStore.getState().scanClients();
    expect(useAppStore.getState().selectedAccountIds).toEqual(["client_a:10001"]);
    expect(Object.keys(useAppStore.getState().selectedTargets)).toEqual(["client_a:10001:10"]);
  });

  it("ignores out-of-order refreshDialogs responses using sequence guards", async () => {
    let resolveFirst!: (val: DialogItem[]) => void;
    let resolveSecond!: (val: DialogItem[]) => void;
    const firstPromise = new Promise<DialogItem[]>((r) => {
      resolveFirst = r;
    });
    const secondPromise = new Promise<DialogItem[]>((r) => {
      resolveSecond = r;
    });

    mockTauri.queryCachedDialogs
      .mockReturnValueOnce(firstPromise)
      .mockReturnValueOnce(secondPromise);

    const p1 = useAppStore.getState().setKeyword("old");
    const p2 = useAppStore.getState().setKeyword("new");

    resolveSecond([sampleDialog("client_a:10001", 2, "最新结果")]);
    await p2;
    resolveFirst([sampleDialog("client_a:10001", 1, "过期结果")]);
    await p1;

    expect(useAppStore.getState().dialogs.map((d) => d.title)).toEqual(["最新结果"]);
  });
});
