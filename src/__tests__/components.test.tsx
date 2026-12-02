import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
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

import App from "../App";
import { useAppStore } from "../stores/appStore";

function makeClient(id: string, displayName: string, opts?: Partial<ClientWithAccounts>): ClientWithAccounts {
  return {
    id,
    display_name: displayName,
    tdata_path: `D:\\portable\\${id}\\tdata`,
    exe_path: null,
    launch_args: [],
    proxy: { mode: "system", custom_url: null },
    auto_restart_client: false,
    running_pid: null,
    passcode_locked: false,
    passcode_unlocked: true,
    accounts: [
      {
        id: `${id}:10001`,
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
    ...opts,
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

describe("UI components accessibility, cancellation, and error feedback", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockTauri.isTauriRuntimeAvailable.mockReturnValue(true);
    mockTauri.scanLocalClients.mockResolvedValue([]);
    mockTauri.queryCachedDialogs.mockResolvedValue([]);
    mockTauri.getExportHistory.mockResolvedValue([]);
    resetStore();
  });

  afterEach(() => {
    cleanup();
  });

  it("shows preview-mode status banner when running outside Tauri runtime", async () => {
    mockTauri.isTauriRuntimeAvailable.mockReturnValue(false);
    render(<App />);
    expect(await screen.findByText(/当前处于浏览器预览模式/)).toBeTruthy();
  });

  it("shows cancel-sync action on the actively syncing client and invokes cancel_active_task", async () => {
    const clientA = makeClient("client_a", "桌面客户端 A");
    const clientB = makeClient("client_b", "便携客户端 B");
    mockTauri.scanLocalClients.mockResolvedValue([clientA, clientB]);
    // Keep sync pending while testing cancel button
    mockTauri.syncActiveDialogs.mockImplementation(
      () => new Promise(() => undefined),
    );

    render(<App />);
    await screen.findByText("便携客户端 B");

    const syncButtons = screen.getAllByRole("button", { name: "同步" });
    expect(syncButtons).toHaveLength(2);

    // Click sync on client B while client A is selected
    fireEvent.click(syncButtons[1]);

    const cancelSyncBtn = await screen.findByRole("button", { name: "取消同步" });
    expect(cancelSyncBtn).toBeTruthy();
    // Start export must be disabled during sync
    const startExportBtn = screen.getByRole("button", { name: "开始导出" }) as HTMLButtonElement;
    expect(startExportBtn.disabled).toBe(true);

    fireEvent.click(cancelSyncBtn);
    await waitFor(() => {
      expect(mockTauri.cancelActiveTask).toHaveBeenCalledTimes(1);
    });
  });

  it("closes ClientSettingsModal on Escape and shows DPAPI hint for redacted credentials", async () => {
    const client = makeClient("client_proxy", "代理客户端", {
      proxy: { mode: "custom", custom_url: "socks5://***@127.0.0.1:1080" },
    });
    mockTauri.scanLocalClients.mockResolvedValue([client]);

    render(<App />);
    await screen.findByText("代理客户端");

    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(await screen.findByRole("dialog", { name: "客户端设置" })).toBeTruthy();
    expect(screen.getByText(/已通过系统 DPAPI 加密保护代理凭据/)).toBeTruthy();

    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => {
      expect(screen.queryByRole("dialog", { name: "客户端设置" })).toBeNull();
    });
  });

  it("triggers only a single get_export_history call when switching to HistoryView", async () => {
    mockTauri.getExportHistory.mockResolvedValue([
      {
        run_id: "run_test_1",
        started_at: 1_764_500_000,
        finished_at: 1_764_500_012,
        output_dir: "D:\\exports\\run_1",
        total_dialogs: 2,
        exported_dialogs: 2,
        failed_dialogs: 0,
        total_messages: 30,
        total_media: 4,
        status: "completed",
        errors: [],
      },
    ]);

    render(<App />);
    await waitFor(() => {
      expect(mockTauri.scanLocalClients).toHaveBeenCalledTimes(1);
    });

    fireEvent.click(screen.getByRole("button", { name: "导出历史" }));
    expect(await screen.findByText("run_test_1")).toBeTruthy();
    expect(mockTauri.getExportHistory).toHaveBeenCalledTimes(1);

    // Clicking open directory on missing path displays error banner safely
    mockTauri.openPathInExplorer.mockRejectedValueOnce({
      code: "not_found",
      message: "未找到目标记录或路径",
      detail: "D:\\exports\\run_1",
      retryable: false,
    });
    fireEvent.click(screen.getByRole("button", { name: "打开目录" }));
    expect(await screen.findByText("未找到目标记录或路径")).toBeTruthy();
  });
});
