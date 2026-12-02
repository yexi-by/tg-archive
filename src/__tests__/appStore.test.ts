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

describe("本地偏好持久化与格式化工具", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("正常持久化有效界面偏好，并在存储 JSON 损坏时安全回退默认值", () => {
    saveUiPreferences({
      themeMode: "dark",
      exportDatePreset: "last_30_days",
      exportCustomStartDate: "2026-10-01",
      exportCustomEndDate: "2026-10-31",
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
    expect(loaded.exportDatePreset).toBe("last_30_days");
    expect(loaded.exportOutputDir).toBe("D:\\exports");
    expect(loaded.mediaPolicy).toBe("images_only");
    expect(loaded.maxFileSizeMb).toBe(128);
    expect(loaded.incremental).toBe(true);

    window.localStorage.setItem("tg-archive:ui-preferences:v1", "{bad-json");
    const fallback = loadUiPreferences();
    expect(fallback.themeMode).toBe("system");
    expect(fallback.exportDatePreset).toBe("all");
    expect(fallback.maxFileSizeMb).toBe(50);
  });

  it("准确格式化耗时并解析自定义日期区间", () => {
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

describe("appStore 状态流转与回归防护", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    resetStore();
  });

  it("关闭密码弹窗时清空待重试动作，且不会跨客户端误触发同步", async () => {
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

    // 取消密码弹窗必须清空 client_a 的待重试回调
    useAppStore.getState().openPasscodeModal(null);
    expect(useAppStore.getState().passcodeClientId).toBeNull();
    expect(useAppStore.getState().pendingRetryAction).toBeNull();
    expect(useAppStore.getState().pendingRetryClientId).toBeNull();

    // 随后解锁 client_b 时不应误触发 client_a 的 syncActiveDialogs
    useAppStore.getState().applyUnlockedClient({
      ...clientB,
      passcode_unlocked: true,
    });
    expect(mockTauri.syncActiveDialogs).toHaveBeenCalledTimes(1);
  });

  it("同步期间禁止发起导出，并在非取消类导出报错时清理实时统计状态", async () => {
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

    // 进一步验证非取消类导出错误会清空 exportLiveStats
    useAppStore.setState({ syncing: false, syncingClientId: null, bannerError: null });
    mockTauri.startExportTask.mockRejectedValueOnce({
      code: "telegram_error",
      message: "Telegram 网络通信异常",
      detail: "连接被对端重置",
      retryable: true,
    });

    await useAppStore.getState().startExport();
    expect(useAppStore.getState().exporting).toBe(false);
    expect(useAppStore.getState().exportLiveStats).toBeNull();
    expect(useAppStore.getState().bannerError?.code).toBe("telegram_error");
  });

  it("cancelActiveTask 抛错时正确复位取消中状态标记", async () => {
    mockTauri.cancelActiveTask.mockRejectedValueOnce(new Error("桌面运行时未连接"));
    useAppStore.setState({ exporting: true });
    await useAppStore.getState().cancelExport();
    expect(useAppStore.getState().cancelling).toBe(false);
    expect(useAppStore.getState().bannerError?.message).toBe("桌面运行时未连接");

    mockTauri.cancelActiveTask.mockRejectedValueOnce(new Error("取消同步调用失败"));
    useAppStore.setState({ exporting: false, syncing: true, syncingClientId: "client_a" });
    await useAppStore.getState().cancelSync();
    expect(useAppStore.getState().cancellingSync).toBe(false);
    expect(useAppStore.getState().bannerError?.message).toBe("取消同步调用失败");
  });

  it("openPath 调用失败时写入横幅错误而非产生未捕获 Promise 异常", async () => {
    mockTauri.openPathInExplorer.mockRejectedValueOnce({
      code: "not_found",
      message: "未找到目标记录或路径",
      detail: "目录不存在",
      retryable: false,
    });
    await useAppStore.getState().openPath("D:\\does_not_exist");
    expect(useAppStore.getState().bannerError?.code).toBe("not_found");
  });

  it("重新扫描客户端后自动裁剪已失效的账号筛选与目标勾选", async () => {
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

  it("通过请求序号守卫忽略乱序返回的 refreshDialogs 旧结果", async () => {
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

  it("列表活跃日期筛选与导出消息日期范围解耦，且支持单会话独立策略覆盖与校验", async () => {
    const dlgA = sampleDialog("client_a:10001", 9001, "技术交流群");
    const dlgB = sampleDialog("client_a:10001", 9002, "日常水群");
    useAppStore.setState({
      datePreset: "this_month", // 列表仅筛选本月活跃会话
      exportDatePreset: "all", // 导出默认仍应为全部时间
      exportOutputDir: "D:\\exports",
      dialogs: [dlgA, dlgB],
    });
    useAppStore.getState().toggleDialogSelection(dlgA);
    useAppStore.getState().toggleDialogSelection(dlgB);

    const keyA = dialogKey(dlgA.account_id, dlgA.peer_id);
    // 先验证单会话非法自定义日期会在前端提前拦截并提示具体群名
    useAppStore.getState().setDialogOverride(keyA, {
      datePreset: "custom",
      customStartDate: "2026-12-31",
      customEndDate: "2026-11-01",
    });
    await useAppStore.getState().startExport();
    expect(mockTauri.startExportTask).not.toHaveBeenCalled();
    expect(useAppStore.getState().bannerError?.message).toContain("技术交流群");

    // 修正为合法的单会话独立策略：限定时间段 + 仅图片 + 不限体积 + 开启增量
    useAppStore.getState().setDialogOverride(keyA, {
      datePreset: "custom",
      customStartDate: "2026-11-01",
      customEndDate: "2026-11-30",
      mediaPolicy: "images_only",
      maxFileSizeMb: 0,
      incremental: true,
    });

    mockTauri.startExportTask.mockResolvedValueOnce({
      run_id: "run_ovr_1",
      started_at: 100,
      finished_at: 105,
      output_dir: "D:\\exports\\run_ovr_1",
      total_dialogs: 2,
      exported_dialogs: 2,
      failed_dialogs: 0,
      total_messages: 10,
      total_media: 2,
      status: "completed",
      errors: [],
    });

    await useAppStore.getState().startExport();
    expect(mockTauri.startExportTask).toHaveBeenCalledTimes(1);
    const reqArg = mockTauri.startExportTask.mock.calls[0][0];
    // 列表筛选为“本月”，但导出全局范围保持“全部时间”
    expect(reqArg.start_ts).toBeNull();
    expect(reqArg.end_ts).toBeNull();
    expect(reqArg.targets).toHaveLength(2);
    expect(reqArg.targets[0].peer_id).toBe(9001);
    expect(reqArg.targets[0].overrides?.media_policy).toBe("images_only");
    expect(reqArg.targets[0].overrides?.max_file_size_mb).toBe(0);
    expect(reqArg.targets[0].overrides?.incremental).toBe(true);
    expect(reqArg.targets[0].overrides?.date_range?.start_ts).not.toBeNull();
    expect(reqArg.targets[0].overrides?.date_range?.end_ts).not.toBeNull();
    // 群 B 未设置覆写，不携带多余 overrides 字段
    expect(reqArg.targets[1]).toEqual({
      account_id: "client_a:10001",
      peer_id: 9002,
    });
  });
});
