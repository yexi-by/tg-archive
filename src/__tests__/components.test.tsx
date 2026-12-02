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
    selectedDialogMeta: {},
    dialogOverrides: {},
    syncing: false,
    syncingClientId: null,
    cancellingSync: false,
    syncStatusText: null,
    syncProgress: null,
    exportDatePreset: "all",
    exportCustomStartDate: "",
    exportCustomEndDate: "",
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

describe("界面组件无障碍、取消同步与错误反馈", () => {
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

  it("在非 Tauri 浏览器环境中显示预览模式提示条", async () => {
    mockTauri.isTauriRuntimeAvailable.mockReturnValue(false);
    render(<App />);
    expect(await screen.findByText(/当前处于浏览器预览模式/)).toBeTruthy();
  });

  it("在正在同步的客户端行展示取消同步按钮并调用 cancel_active_task", async () => {
    const clientA = makeClient("client_a", "桌面客户端 A");
    const clientB = makeClient("client_b", "便携客户端 B");
    mockTauri.scanLocalClients.mockResolvedValue([clientA, clientB]);
    // 让同步请求保持挂起，便于断言取消同步按钮与导出禁用态
    mockTauri.syncActiveDialogs.mockImplementation(
      () => new Promise(() => undefined),
    );

    render(<App />);
    await screen.findByText("便携客户端 B");

    const syncButtons = screen.getAllByRole("button", { name: "同步" });
    expect(syncButtons).toHaveLength(2);

    // 选中客户端 A 时触发客户端 B 的同步操作
    fireEvent.click(syncButtons[1]);

    const cancelSyncBtn = await screen.findByRole("button", { name: "取消同步" });
    expect(cancelSyncBtn).toBeTruthy();
    // 同步进行中顶部应展示防双开警示条，提醒勿手动打开同一客户端
    expect(screen.getByText(/期间请勿手动打开同一个 Telegram 客户端/)).toBeTruthy();
    // 同步进行中必须禁用“开始导出”按钮
    const startExportBtn = screen.getByRole("button", { name: "开始导出" }) as HTMLButtonElement;
    expect(startExportBtn.disabled).toBe(true);

    fireEvent.click(cancelSyncBtn);
    await waitFor(() => {
      expect(mockTauri.cancelActiveTask).toHaveBeenCalledTimes(1);
    });
  });

  it("客户端设置弹窗支持按 Escape 关闭并回显自定义代理地址", async () => {
    const client = makeClient("client_proxy", "代理客户端", {
      proxy: { mode: "custom", custom_url: "socks5://127.0.0.1:1080" },
    });
    mockTauri.scanLocalClients.mockResolvedValue([client]);

    render(<App />);
    await screen.findByText("代理客户端");

    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(await screen.findByRole("dialog", { name: "客户端设置" })).toBeTruthy();
    expect(screen.getByDisplayValue("socks5://127.0.0.1:1080")).toBeTruthy();

    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => {
      expect(screen.queryByRole("dialog", { name: "客户端设置" })).toBeNull();
    });
  });

  it("切换至导出历史视图仅触发一次 get_export_history，并安全承接目录打开错误", async () => {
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

    // 点击打开不存在的目录时，应安全展示顶部错误横幅
    mockTauri.openPathInExplorer.mockRejectedValueOnce({
      code: "not_found",
      message: "未找到目标记录或路径",
      detail: "D:\\exports\\run_1",
      retryable: false,
    });
    fireEvent.click(screen.getByRole("button", { name: "打开目录" }));
    expect(await screen.findByText("未找到目标记录或路径")).toBeTruthy();
  });

  it("右侧导出配置默认全部时间，并支持展开已选会话单独覆写与重置策略", async () => {
    const client = makeClient("client_a", "桌面客户端 A");
    mockTauri.scanLocalClients.mockResolvedValue([client]);
    mockTauri.queryCachedDialogs.mockResolvedValue([
      {
        account_id: "client_a:10001",
        peer_id: 9001,
        title: "核心研发群",
        username: "core_dev",
        chat_type: "supergroup",
        folders: [],
        last_message_at: 1_764_500_100,
        last_message_preview: "讨论新版本",
        unread_count: 0,
        synced_at: 1_764_500_200,
      },
    ]);

    render(<App />);
    await waitFor(() => {
      expect(mockTauri.queryCachedDialogs).toHaveBeenCalled();
    });

    // 右侧默认消息日期范围应为“全部时间”
    const defaultDateSelect = screen.getByLabelText("默认消息日期范围") as HTMLSelectElement;
    expect(defaultDateSelect.value).toBe("all");

    // 勾选会话后，右侧「已选会话策略」中应出现该会话并支持手风琴展开设置独立策略
    useAppStore.getState().toggleDialogSelection(useAppStore.getState().dialogs[0]);
    const dialogAccordionBtn = await screen.findByRole("button", {
      name: /核心研发群/,
      expanded: false,
    });
    fireEvent.click(dialogAccordionBtn);

    const perDialogDateSelect = screen.getByLabelText("核心研发群 日期范围") as HTMLSelectElement;
    fireEvent.change(perDialogDateSelect, { target: { value: "last_7_days" } });

    const perDialogMediaSelect = screen.getByLabelText("核心研发群 媒体策略") as HTMLSelectElement;
    fireEvent.change(perDialogMediaSelect, { target: { value: "metadata_only" } });

    expect(await screen.findByText("1 项自定义")).toBeTruthy();
    expect(screen.getByText("近 7 天 · 仅文本")).toBeTruthy();

    // 点击“重置全部”后恢复跟随默认
    fireEvent.click(screen.getByRole("button", { name: "重置全部" }));
    await waitFor(() => {
      expect(screen.queryByText("1 项自定义")).toBeNull();
    });
    expect(perDialogDateSelect.value).toBe("inherit");
    expect(perDialogMediaSelect.value).toBe("inherit");
    expect(screen.getByRole("button", { name: /核心研发群.*跟随默认/ })).toBeTruthy();
  });
});
