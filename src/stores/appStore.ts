import { create } from "zustand";
import {
  DEFAULT_DIALOG_OVERRIDE,
  dialogKey,
  hasDialogOverride,
  resolveDatePresetRange,
} from "../lib/format";
import {
  loadUiPreferences,
  saveUiPreferences,
  type UiPreferences,
} from "../lib/preferences";
import {
  addScanRoot,
  cancelActiveTask,
  getExportHistory,
  lockClientPasscode,
  openPathInExplorer,
  parseUiError,
  queryCachedDialogs,
  scanLocalClients,
  startExportTask,
  syncActiveDialogs,
  updateClientSettings,
} from "../lib/tauri";
import type {
  ActiveView,
  ChatType,
  ClientWithAccounts,
  DatePreset,
  DialogExportOverride,
  DialogItem,
  ExportProgressEvent,
  ExportRunSummary,
  ExportTarget,
  ExportTargetOverrides,
  MediaPolicy,
  ProxyConfig,
  SelectedDialogMeta,
  SyncProgressEvent,
  ThemeMode,
  UiError,
} from "../types/ipc";

export interface ExportLiveStats {
  runId: string;
  currentTitle: string;
  completedCount: number;
  totalCount: number;
  completedMessages: number;
  completedMedia: number;
  currentMessages: number;
  currentMedia: number;
  zeroBasedIndex: boolean;
  messages: number;
  media: number;
  statusText: string;
}

interface AppStoreState {
  activeView: ActiveView;
  themeMode: ThemeMode;

  clients: ClientWithAccounts[];
  scanning: boolean;
  selectedClientId: string | null;
  selectedAccountIds: string[];

  dialogs: DialogItem[];
  querying: boolean;
  keyword: string;
  datePreset: DatePreset;
  customStartDate: string;
  customEndDate: string;
  selectedChatTypes: ChatType[];
  selectedFolder: string | null;
  knownFolders: string[];
  selectedTargets: Record<string, ExportTarget>;
  selectedDialogMeta: Record<string, SelectedDialogMeta>;
  dialogOverrides: Record<string, DialogExportOverride>;

  syncing: boolean;
  syncingClientId: string | null;
  cancellingSync: boolean;
  syncStatusText: string | null;
  syncProgress: SyncProgressEvent | null;

  exportDatePreset: DatePreset;
  exportCustomStartDate: string;
  exportCustomEndDate: string;
  exportOutputDir: string;
  mediaPolicy: MediaPolicy;
  maxFileSizeMb: number;
  incremental: boolean;
  exportMarkdown: boolean;
  exportJsonl: boolean;
  forceCloseRunning: boolean;
  exporting: boolean;
  cancelling: boolean;
  exportProgress: ExportProgressEvent | null;
  exportLiveStats: ExportLiveStats | null;
  lastExportSummary: ExportRunSummary | null;

  exportHistory: ExportRunSummary[];
  historyLoading: boolean;
  historyLoaded: boolean;

  settingsClientId: string | null;
  passcodeClientId: string | null;
  bannerError: UiError | null;
  pendingRetryAction: (() => Promise<void>) | null;
  pendingRetryClientId: string | null;

  setActiveView: (view: ActiveView) => void;
  setThemeMode: (mode: ThemeMode) => void;
  setSelectedClientId: (clientId: string | null) => void;
  toggleAccountFilter: (accountId: string) => Promise<void>;
  clearAccountFilter: () => Promise<void>;

  setKeyword: (keyword: string) => Promise<void>;
  setDatePreset: (preset: DatePreset) => Promise<void>;
  setCustomDateRange: (start: string, end: string) => Promise<void>;
  toggleChatType: (chatType: ChatType) => Promise<void>;
  setSelectedFolder: (folder: string | null) => Promise<void>;

  toggleDialogSelection: (dialog: DialogItem) => void;
  selectAllFiltered: () => void;
  clearSelection: () => void;
  removeSelectedTarget: (key: string) => void;

  setExportDatePreset: (preset: DatePreset) => void;
  setExportCustomDateRange: (start: string, end: string) => void;
  setDialogOverride: (key: string, patch: Partial<DialogExportOverride>) => void;
  resetDialogOverride: (key: string) => void;
  resetAllDialogOverrides: () => void;

  setExportOutputDir: (dir: string) => void;
  setMediaPolicy: (policy: MediaPolicy) => void;
  setMaxFileSizeMb: (mb: number) => void;
  setIncremental: (val: boolean) => void;
  setExportMarkdown: (val: boolean) => void;
  setExportJsonl: (val: boolean) => void;
  setForceCloseRunning: (val: boolean) => void;

  openSettingsModal: (clientId: string | null) => void;
  openPasscodeModal: (clientId: string | null) => void;
  clearBannerError: () => void;
  reportError: (err: unknown) => void;
  openPath: (targetPath: string) => Promise<void>;
  retryPendingAction: () => Promise<void>;

  initialize: () => Promise<void>;
  scanClients: () => Promise<void>;
  addScanRootDir: (path: string) => Promise<void>;
  saveClientSettings: (params: {
    clientId: string;
    displayName: string;
    proxy: ProxyConfig;
    autoRestartClient: boolean;
  }) => Promise<ClientWithAccounts>;
  applyUnlockedClient: (client: ClientWithAccounts) => void;
  lockClient: (clientId: string) => Promise<void>;
  refreshDialogs: () => Promise<void>;
  syncClientDialogs: (clientId: string, forceCloseOverride?: boolean) => Promise<void>;
  cancelSync: () => Promise<void>;
  startExport: (forceCloseOverride?: boolean) => Promise<void>;
  cancelExport: () => Promise<void>;
  loadHistory: () => Promise<void>;
}

let latestQuerySeq = 0;
let latestScanSeq = 0;
let latestHistorySeq = 0;

function sanitizeMaxFileSizeMb(val: number): number {
  if (!Number.isFinite(val) || val <= 0) {
    return 0;
  }
  return Math.min(0xffffffff, Math.trunc(val));
}

function extractClientIdFromError(err: UiError): string | null {
  if (!err.detail) {
    return null;
  }
  const match = /client_id=([^\s,]+)/.exec(err.detail);
  return match ? match[1] : null;
}

function collectSortedFolders(dialogs: DialogItem[]): string[] {
  const set = new Set<string>();
  for (const d of dialogs) {
    for (const f of d.folders) {
      const trimmed = f.trim();
      if (trimmed) {
        set.add(trimmed);
      }
    }
  }
  return Array.from(set).sort((a, b) => a.localeCompare(b, "zh-CN"));
}

function mergeSortedFolders(existing: string[], dialogs: DialogItem[]): string[] {
  const set = new Set(existing);
  for (const d of dialogs) {
    for (const f of d.folders) {
      const trimmed = f.trim();
      if (trimmed) {
        set.add(trimmed);
      }
    }
  }
  return Array.from(set).sort((a, b) => a.localeCompare(b, "zh-CN"));
}

function pruneAccountReferences(
  clients: ClientWithAccounts[],
  selectedAccountIds: string[],
  selectedTargets: Record<string, ExportTarget>,
  selectedDialogMeta: Record<string, SelectedDialogMeta>,
  dialogOverrides: Record<string, DialogExportOverride>,
): {
  selectedAccountIds: string[];
  selectedTargets: Record<string, ExportTarget>;
  selectedDialogMeta: Record<string, SelectedDialogMeta>;
  dialogOverrides: Record<string, DialogExportOverride>;
} {
  const validAccounts = new Set<string>();
  for (const client of clients) {
    for (const acc of client.accounts) {
      validAccounts.add(acc.id);
    }
  }

  // 仅在检测到账号或客户端已完全移除时才裁剪筛选条件；
  // 处于本地密码锁定状态的客户端在解锁前账号列表可能暂时为空。
  const hasLockedClients = clients.some((c) => c.passcode_locked && !c.passcode_unlocked);
  if (hasLockedClients && validAccounts.size === 0) {
    return { selectedAccountIds, selectedTargets, selectedDialogMeta, dialogOverrides };
  }

  const nextAccountIds = selectedAccountIds.filter((id) => validAccounts.has(id));
  let targetsChanged = false;
  const nextTargets: Record<string, ExportTarget> = {};
  const nextMeta: Record<string, SelectedDialogMeta> = {};
  const nextOverrides: Record<string, DialogExportOverride> = {};
  for (const [key, target] of Object.entries(selectedTargets)) {
    if (validAccounts.has(target.account_id)) {
      nextTargets[key] = target;
      if (selectedDialogMeta[key]) {
        nextMeta[key] = selectedDialogMeta[key];
      }
      if (dialogOverrides[key]) {
        nextOverrides[key] = dialogOverrides[key];
      }
    } else {
      targetsChanged = true;
    }
  }

  return {
    selectedAccountIds:
      nextAccountIds.length === selectedAccountIds.length
        ? selectedAccountIds
        : nextAccountIds,
    selectedTargets: targetsChanged ? nextTargets : selectedTargets,
    selectedDialogMeta: targetsChanged ? nextMeta : selectedDialogMeta,
    dialogOverrides: targetsChanged ? nextOverrides : dialogOverrides,
  };
}

function persistPrefsFromState(state: AppStoreState): void {
  const prefs: UiPreferences = {
    themeMode: state.themeMode,
    exportDatePreset: state.exportDatePreset,
    exportCustomStartDate: state.exportCustomStartDate,
    exportCustomEndDate: state.exportCustomEndDate,
    exportOutputDir: state.exportOutputDir,
    mediaPolicy: state.mediaPolicy,
    maxFileSizeMb: state.maxFileSizeMb,
    incremental: state.incremental,
    exportMarkdown: state.exportMarkdown,
    exportJsonl: state.exportJsonl,
    forceCloseRunning: state.forceCloseRunning,
  };
  saveUiPreferences(prefs);
}

const initialPrefs = loadUiPreferences();

export const useAppStore = create<AppStoreState>()((set, get) => ({
  activeView: "workspace",
  themeMode: initialPrefs.themeMode,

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

  exportDatePreset: initialPrefs.exportDatePreset,
  exportCustomStartDate: initialPrefs.exportCustomStartDate,
  exportCustomEndDate: initialPrefs.exportCustomEndDate,
  exportOutputDir: initialPrefs.exportOutputDir,
  mediaPolicy: initialPrefs.mediaPolicy,
  maxFileSizeMb: initialPrefs.maxFileSizeMb,
  incremental: initialPrefs.incremental,
  exportMarkdown: initialPrefs.exportMarkdown,
  exportJsonl: initialPrefs.exportJsonl,
  forceCloseRunning: initialPrefs.forceCloseRunning,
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

  setActiveView: (view) => {
    const prev = get().activeView;
    set({ activeView: view });
    if (view === "history" && (prev !== "history" || !get().historyLoaded)) {
      void get().loadHistory();
    }
  },

  setThemeMode: (themeMode) => {
    set({ themeMode });
    persistPrefsFromState(get());
  },

  setSelectedClientId: (clientId) => set({ selectedClientId: clientId }),

  toggleAccountFilter: async (accountId) => {
    const cur = get().selectedAccountIds;
    const next = cur.includes(accountId)
      ? cur.filter((id) => id !== accountId)
      : [...cur, accountId];
    set({ selectedAccountIds: next });
    await get().refreshDialogs();
  },

  clearAccountFilter: async () => {
    if (get().selectedAccountIds.length === 0) {
      return;
    }
    set({ selectedAccountIds: [] });
    await get().refreshDialogs();
  },

  setKeyword: async (keyword) => {
    if (get().keyword === keyword) {
      return;
    }
    set({ keyword });
    await get().refreshDialogs();
  },

  setDatePreset: async (datePreset) => {
    set({ datePreset });
    await get().refreshDialogs();
  },

  setCustomDateRange: async (customStartDate, customEndDate) => {
    set({ customStartDate, customEndDate, datePreset: "custom" });
    await get().refreshDialogs();
  },

  toggleChatType: async (chatType) => {
    const cur = get().selectedChatTypes;
    const next = cur.includes(chatType)
      ? cur.filter((t) => t !== chatType)
      : [...cur, chatType];
    set({ selectedChatTypes: next });
    await get().refreshDialogs();
  },

  setSelectedFolder: async (selectedFolder) => {
    set({ selectedFolder });
    await get().refreshDialogs();
  },

  toggleDialogSelection: (dialog) => {
    const key = dialogKey(dialog.account_id, dialog.peer_id);
    const prev = get().selectedTargets;
    const nextTargets = { ...prev };
    const nextMeta = { ...get().selectedDialogMeta };
    const nextOverrides = { ...get().dialogOverrides };
    if (nextTargets[key]) {
      delete nextTargets[key];
      delete nextMeta[key];
      delete nextOverrides[key];
    } else {
      nextTargets[key] = { account_id: dialog.account_id, peer_id: dialog.peer_id };
      nextMeta[key] = { title: dialog.title, chatType: dialog.chat_type };
    }
    set({
      selectedTargets: nextTargets,
      selectedDialogMeta: nextMeta,
      dialogOverrides: nextOverrides,
    });
  },

  selectAllFiltered: () => {
    const { dialogs, selectedTargets, selectedDialogMeta } = get();
    const nextTargets = { ...selectedTargets };
    const nextMeta = { ...selectedDialogMeta };
    for (const d of dialogs) {
      const key = dialogKey(d.account_id, d.peer_id);
      nextTargets[key] = { account_id: d.account_id, peer_id: d.peer_id };
      nextMeta[key] = { title: d.title, chatType: d.chat_type };
    }
    set({ selectedTargets: nextTargets, selectedDialogMeta: nextMeta });
  },

  clearSelection: () =>
    set({ selectedTargets: {}, selectedDialogMeta: {}, dialogOverrides: {} }),

  removeSelectedTarget: (key) => {
    const prevTargets = get().selectedTargets;
    if (!prevTargets[key]) {
      return;
    }
    const nextTargets = { ...prevTargets };
    const nextMeta = { ...get().selectedDialogMeta };
    const nextOverrides = { ...get().dialogOverrides };
    delete nextTargets[key];
    delete nextMeta[key];
    delete nextOverrides[key];
    set({
      selectedTargets: nextTargets,
      selectedDialogMeta: nextMeta,
      dialogOverrides: nextOverrides,
    });
  },

  setExportDatePreset: (exportDatePreset) => {
    set({ exportDatePreset });
    persistPrefsFromState(get());
  },

  setExportCustomDateRange: (exportCustomStartDate, exportCustomEndDate) => {
    set({
      exportCustomStartDate,
      exportCustomEndDate,
      exportDatePreset: "custom",
    });
    persistPrefsFromState(get());
  },

  setDialogOverride: (key, patch) => {
    const prev = get().dialogOverrides;
    const current: DialogExportOverride = prev[key] ?? { ...DEFAULT_DIALOG_OVERRIDE };
    const merged: DialogExportOverride = {
      ...current,
      ...patch,
      maxFileSizeMb:
        patch.maxFileSizeMb === undefined
          ? current.maxFileSizeMb
          : patch.maxFileSizeMb === null
            ? null
            : sanitizeMaxFileSizeMb(patch.maxFileSizeMb),
    };
    const next = { ...prev };
    if (hasDialogOverride(merged)) {
      next[key] = merged;
    } else {
      delete next[key];
    }
    set({ dialogOverrides: next });
  },

  resetDialogOverride: (key) => {
    const prev = get().dialogOverrides;
    if (!prev[key]) {
      return;
    }
    const next = { ...prev };
    delete next[key];
    set({ dialogOverrides: next });
  },

  resetAllDialogOverrides: () => set({ dialogOverrides: {} }),

  setExportOutputDir: (exportOutputDir) => {
    set({ exportOutputDir });
    persistPrefsFromState(get());
  },
  setMediaPolicy: (mediaPolicy) => {
    set({ mediaPolicy });
    persistPrefsFromState(get());
  },
  setMaxFileSizeMb: (maxFileSizeMb) => {
    set({ maxFileSizeMb: sanitizeMaxFileSizeMb(maxFileSizeMb) });
    persistPrefsFromState(get());
  },
  setIncremental: (incremental) => {
    set({ incremental });
    persistPrefsFromState(get());
  },
  setExportMarkdown: (exportMarkdown) => {
    set({ exportMarkdown });
    persistPrefsFromState(get());
  },
  setExportJsonl: (exportJsonl) => {
    set({ exportJsonl });
    persistPrefsFromState(get());
  },
  setForceCloseRunning: (forceCloseRunning) => {
    set({ forceCloseRunning });
    persistPrefsFromState(get());
  },

  openSettingsModal: (settingsClientId) => set({ settingsClientId }),

  openPasscodeModal: (passcodeClientId) => {
    if (passcodeClientId === null) {
      set((state) => {
        const shouldClearPending =
          state.pendingRetryClientId !== null &&
          state.pendingRetryClientId === state.passcodeClientId;
        return {
          passcodeClientId: null,
          pendingRetryAction: shouldClearPending ? null : state.pendingRetryAction,
          pendingRetryClientId: shouldClearPending ? null : state.pendingRetryClientId,
        };
      });
    } else {
      set({ passcodeClientId });
    }
  },

  clearBannerError: () =>
    set({ bannerError: null, pendingRetryAction: null, pendingRetryClientId: null }),

  reportError: (err) => set({ bannerError: parseUiError(err) }),

  openPath: async (targetPath) => {
    try {
      await openPathInExplorer(targetPath);
    } catch (err) {
      set({ bannerError: parseUiError(err) });
    }
  },

  retryPendingAction: async () => {
    const action = get().pendingRetryAction;
    set({ bannerError: null, pendingRetryAction: null, pendingRetryClientId: null });
    if (action) {
      await action();
    }
  },

  initialize: async () => {
    await get().scanClients();
    await get().refreshDialogs();
  },

  scanClients: async () => {
    const seq = ++latestScanSeq;
    set({ scanning: true });
    try {
      const clients = await scanLocalClients();
      if (seq !== latestScanSeq) {
        return;
      }
      set((state) => {
        const stillExists =
          state.selectedClientId &&
          clients.some((c) => c.id === state.selectedClientId);
        const pruned = pruneAccountReferences(
          clients,
          state.selectedAccountIds,
          state.selectedTargets,
          state.selectedDialogMeta,
          state.dialogOverrides,
        );
        return {
          clients,
          scanning: false,
          selectedClientId: stillExists
            ? state.selectedClientId
            : (clients[0]?.id ?? null),
          selectedAccountIds: pruned.selectedAccountIds,
          selectedTargets: pruned.selectedTargets,
          selectedDialogMeta: pruned.selectedDialogMeta,
          dialogOverrides: pruned.dialogOverrides,
        };
      });
    } catch (err) {
      if (seq === latestScanSeq) {
        set({ scanning: false, bannerError: parseUiError(err) });
      }
    }
  },

  addScanRootDir: async (path) => {
    const seq = ++latestScanSeq;
    set({ scanning: true, bannerError: null });
    try {
      const clients = await addScanRoot(path);
      if (seq !== latestScanSeq) {
        return;
      }
      set((state) => {
        const pruned = pruneAccountReferences(
          clients,
          state.selectedAccountIds,
          state.selectedTargets,
          state.selectedDialogMeta,
          state.dialogOverrides,
        );
        return {
          clients,
          scanning: false,
          selectedClientId: state.selectedClientId ?? (clients[0]?.id ?? null),
          selectedAccountIds: pruned.selectedAccountIds,
          selectedTargets: pruned.selectedTargets,
          selectedDialogMeta: pruned.selectedDialogMeta,
          dialogOverrides: pruned.dialogOverrides,
        };
      });
    } catch (err) {
      if (seq === latestScanSeq) {
        set({ scanning: false, bannerError: parseUiError(err) });
      }
    }
  },

  saveClientSettings: async (params) => {
    const updated = await updateClientSettings(params);
    set((state) => ({
      clients: state.clients.map((c) => (c.id === updated.id ? updated : c)),
      settingsClientId: null,
    }));
    return updated;
  },

  applyUnlockedClient: (updated) => {
    const { pendingRetryAction, pendingRetryClientId } = get();
    const shouldTriggerRetry =
      pendingRetryAction !== null &&
      (pendingRetryClientId === null || pendingRetryClientId === updated.id);

    set((state) => ({
      clients: state.clients.map((c) => (c.id === updated.id ? updated : c)),
      passcodeClientId: null,
      bannerError:
        state.bannerError?.code === "passcode_required"
          ? null
          : state.bannerError,
      pendingRetryAction: shouldTriggerRetry ? null : state.pendingRetryAction,
      pendingRetryClientId: shouldTriggerRetry ? null : state.pendingRetryClientId,
    }));

    if (shouldTriggerRetry && pendingRetryAction) {
      void pendingRetryAction();
    }
  },

  lockClient: async (clientId) => {
    try {
      await lockClientPasscode(clientId);
      set((state) => ({
        clients: state.clients.map((c) =>
          c.id === clientId ? { ...c, passcode_unlocked: false } : c,
        ),
      }));
    } catch (err) {
      set({ bannerError: parseUiError(err) });
    }
  },

  refreshDialogs: async () => {
    const seq = ++latestQuerySeq;
    const {
      selectedAccountIds,
      datePreset,
      customStartDate,
      customEndDate,
      selectedChatTypes,
      selectedFolder,
      keyword,
    } = get();
    const { start_ts, end_ts } = resolveDatePresetRange(
      datePreset,
      customStartDate,
      customEndDate,
    );
    if (start_ts !== null && end_ts !== null && start_ts > end_ts) {
      set({
        querying: false,
        bannerError: {
          code: "invalid_input",
          message: "开始日期不能晚于结束日期",
          detail: null,
          retryable: false,
        },
      });
      return;
    }

    set((state) => ({
      querying: true,
      bannerError:
        state.bannerError?.code === "invalid_input" ? null : state.bannerError,
    }));
    const isUnfiltered =
      selectedAccountIds.length === 0 &&
      start_ts === null &&
      end_ts === null &&
      selectedChatTypes.length === 0 &&
      !(selectedFolder?.trim()) &&
      !keyword.trim();
    try {
      const dialogs = await queryCachedDialogs({
        account_ids: selectedAccountIds,
        start_ts,
        end_ts,
        chat_types: selectedChatTypes,
        folder: selectedFolder?.trim() || null,
        keyword: keyword.trim() || null,
      });
      if (seq === latestQuerySeq) {
        set((state) => {
          let metaChanged = false;
          const nextMeta = { ...state.selectedDialogMeta };
          for (const d of dialogs) {
            const key = dialogKey(d.account_id, d.peer_id);
            if (state.selectedTargets[key]) {
              const cur = nextMeta[key];
              if (!cur || cur.title !== d.title || cur.chatType !== d.chat_type) {
                nextMeta[key] = { title: d.title, chatType: d.chat_type };
                metaChanged = true;
              }
            }
          }
          return {
            dialogs,
            querying: false,
            selectedDialogMeta: metaChanged ? nextMeta : state.selectedDialogMeta,
            knownFolders: isUnfiltered
              ? collectSortedFolders(dialogs)
              : mergeSortedFolders(state.knownFolders, dialogs),
          };
        });
      }
    } catch (err) {
      if (seq === latestQuerySeq) {
        set({ querying: false, bannerError: parseUiError(err) });
      }
    }
  },

  syncClientDialogs: async (clientId, forceCloseOverride) => {
    const {
      clients,
      selectedAccountIds,
      datePreset,
      customStartDate,
      customEndDate,
      selectedChatTypes,
      forceCloseRunning,
      syncing,
      exporting,
    } = get();
    if (syncing || exporting) {
      set({
        bannerError: {
          code: "invalid_input",
          message: "当前已有任务正在执行，请等待完成或先取消",
          detail: null,
          retryable: false,
        },
      });
      return;
    }

    const targetClient = clients.find((c) => c.id === clientId);
    const clientAccountSet = new Set(
      (targetClient?.accounts ?? []).map((a) => a.id),
    );
    const accountIds = selectedAccountIds.filter((id) =>
      clientAccountSet.has(id),
    );
    const { start_ts, end_ts } = resolveDatePresetRange(
      datePreset,
      customStartDate,
      customEndDate,
    );
    if (start_ts !== null && end_ts !== null && start_ts > end_ts) {
      set({
        syncing: false,
        syncingClientId: null,
        cancellingSync: false,
        syncStatusText: null,
        bannerError: {
          code: "invalid_input",
          message: "开始日期不能晚于结束日期",
          detail: null,
          retryable: false,
        },
      });
      return;
    }

    set({
      syncing: true,
      syncingClientId: clientId,
      cancellingSync: false,
      syncStatusText: "正在连接并同步活跃会话...",
      syncProgress: null,
      bannerError: null,
      pendingRetryAction: null,
      pendingRetryClientId: null,
    });

    try {
      const syncedDialogs = await syncActiveDialogs(
        {
          client_id: clientId,
          account_ids: accountIds,
          start_ts,
          end_ts,
          chat_types: selectedChatTypes,
          force_close_running: forceCloseOverride ?? forceCloseRunning,
        },
        (evt) => {
          let statusText = get().syncStatusText;
          if (evt.event === "started") {
            statusText = `正在同步 ${evt.total_accounts} 个账号...`;
          } else if (evt.event === "account_started") {
            statusText = `正在拉取账号 ${evt.display_name || evt.account_id} 的会话...`;
          } else if (evt.event === "fetching_dialogs") {
            statusText = `已扫描 ${evt.scanned_count} 个会话，匹配 ${evt.matched_count} 个`;
          } else if (evt.event === "account_completed") {
            statusText = `账号 ${evt.account_id} 同步完成，共 ${evt.dialog_count} 个会话`;
          } else if (evt.event === "finished") {
            statusText = `同步完成，共 ${evt.total_dialogs} 个活跃会话`;
          } else if (evt.event === "failed") {
            statusText = `同步失败: ${evt.error}`;
          }
          set({ syncProgress: evt, syncStatusText: statusText });
        },
      );

      set((state) => ({
        syncing: false,
        syncingClientId: null,
        cancellingSync: false,
        knownFolders: mergeSortedFolders(state.knownFolders, syncedDialogs),
      }));
      await get().scanClients();
      await get().refreshDialogs();
    } catch (err) {
      const uiErr = parseUiError(err);
      if (uiErr.code === "cancelled") {
        set({
          syncing: false,
          syncingClientId: null,
          cancellingSync: false,
          syncStatusText: "同步已取消",
        });
        return;
      }
      if (uiErr.code === "passcode_required") {
        const targetCid = extractClientIdFromError(uiErr) ?? clientId;
        set({
          syncing: false,
          syncingClientId: null,
          cancellingSync: false,
          syncStatusText: null,
          passcodeClientId: targetCid,
          pendingRetryClientId: targetCid,
          pendingRetryAction: () => get().syncClientDialogs(clientId, forceCloseOverride),
        });
        return;
      }
      if (uiErr.code === "client_running_confirmation_required") {
        set({
          syncing: false,
          syncingClientId: null,
          cancellingSync: false,
          syncStatusText: null,
          bannerError: uiErr,
          pendingRetryClientId: null,
          pendingRetryAction: () => get().syncClientDialogs(clientId, true),
        });
        return;
      }
      set({
        syncing: false,
        syncingClientId: null,
        cancellingSync: false,
        syncStatusText: null,
        bannerError: uiErr,
      });
    }
  },

  cancelSync: async () => {
    set({
      cancellingSync: true,
      syncStatusText: "正在取消同步并恢复客户端...",
    });
    try {
      await cancelActiveTask();
    } catch (err) {
      set({
        cancellingSync: false,
        bannerError: parseUiError(err),
      });
    }
  },

  startExport: async (forceCloseOverride) => {
    const state = get();
    if (state.syncing || state.exporting) {
      set({
        bannerError: {
          code: "invalid_input",
          message: "当前已有同步或导出任务正在执行，请等待完成或先取消",
          detail: null,
          retryable: false,
        },
      });
      return;
    }

    const targetEntries = Object.entries(state.selectedTargets);
    if (targetEntries.length === 0) {
      set({
        bannerError: {
          code: "invalid_input",
          message: "请至少选择一个会话后再开始导出",
          detail: null,
          retryable: false,
        },
      });
      return;
    }
    if (!state.exportOutputDir.trim()) {
      set({
        bannerError: {
          code: "invalid_input",
          message: "请先指定或选择导出目录",
          detail: null,
          retryable: false,
        },
      });
      return;
    }

    const { start_ts, end_ts } = resolveDatePresetRange(
      state.exportDatePreset,
      state.exportCustomStartDate,
      state.exportCustomEndDate,
    );
    if (start_ts !== null && end_ts !== null && start_ts > end_ts) {
      set({
        bannerError: {
          code: "invalid_input",
          message: "默认导出开始日期不能晚于结束日期",
          detail: null,
          retryable: false,
        },
      });
      return;
    }

    const targets: ExportTarget[] = [];
    for (const [key, baseTarget] of targetEntries) {
      const override = state.dialogOverrides[key];
      if (!override || !hasDialogOverride(override)) {
        targets.push({
          account_id: baseTarget.account_id,
          peer_id: baseTarget.peer_id,
        });
        continue;
      }

      const payloadOverrides: ExportTargetOverrides = {};
      if (override.datePreset !== "inherit") {
        const range = resolveDatePresetRange(
          override.datePreset,
          override.customStartDate,
          override.customEndDate,
        );
        if (
          range.start_ts !== null &&
          range.end_ts !== null &&
          range.start_ts > range.end_ts
        ) {
          const title =
            state.selectedDialogMeta[key]?.title ??
            state.dialogs.find((d) => dialogKey(d.account_id, d.peer_id) === key)
              ?.title ??
            String(baseTarget.peer_id);
          set({
            bannerError: {
              code: "invalid_input",
              message: `会话「${title}」的自定义开始日期不能晚于结束日期`,
              detail: null,
              retryable: false,
            },
          });
          return;
        }
        payloadOverrides.date_range = {
          start_ts: range.start_ts,
          end_ts: range.end_ts,
        };
      }
      if (override.mediaPolicy !== "inherit") {
        payloadOverrides.media_policy = override.mediaPolicy;
      }
      if (override.maxFileSizeMb !== null) {
        payloadOverrides.max_file_size_mb = sanitizeMaxFileSizeMb(
          override.maxFileSizeMb,
        );
      }
      if (override.incremental !== null) {
        payloadOverrides.incremental = override.incremental;
      }

      targets.push({
        account_id: baseTarget.account_id,
        peer_id: baseTarget.peer_id,
        overrides: payloadOverrides,
      });
    }

    set({
      exporting: true,
      cancelling: false,
      exportProgress: null,
      lastExportSummary: null,
      bannerError: null,
      pendingRetryAction: null,
      pendingRetryClientId: null,
      exportLiveStats: {
        runId: "",
        currentTitle: "正在准备导出任务...",
        completedCount: 0,
        totalCount: targets.length,
        completedMessages: 0,
        completedMedia: 0,
        currentMessages: 0,
        currentMedia: 0,
        zeroBasedIndex: false,
        messages: 0,
        media: 0,
        statusText: "正在启动导出任务...",
      },
    });

    try {
      const summary = await startExportTask(
        {
          targets,
          start_ts,
          end_ts,
          incremental: state.incremental,
          media_policy: state.mediaPolicy,
          max_file_size_mb: sanitizeMaxFileSizeMb(state.maxFileSizeMb),
          export_markdown: state.exportMarkdown,
          export_jsonl: state.exportJsonl,
          output_dir: state.exportOutputDir.trim(),
          timezone_offset_minutes: -new Date().getTimezoneOffset() || 0,
          force_close_running: forceCloseOverride ?? state.forceCloseRunning,
        },
        (evt) => {
          const prev = get().exportLiveStats ?? {
            runId: "",
            currentTitle: "",
            completedCount: 0,
            totalCount: targets.length,
            completedMessages: 0,
            completedMedia: 0,
            currentMessages: 0,
            currentMedia: 0,
            zeroBasedIndex: false,
            messages: 0,
            media: 0,
            statusText: "正在导出...",
          };
          let nextStats: ExportLiveStats = { ...prev };
          let nextSummary = get().lastExportSummary;

          switch (evt.event) {
            case "run_started":
              nextStats = {
                ...prev,
                runId: evt.run_id,
                totalCount: evt.total_dialogs,
                completedCount: 0,
                completedMessages: 0,
                completedMedia: 0,
                currentMessages: 0,
                currentMedia: 0,
                zeroBasedIndex: false,
                messages: 0,
                media: 0,
                statusText: `正在导出 0 / ${evt.total_dialogs} 个会话`,
              };
              break;
            case "client_preparing":
              nextStats = {
                ...prev,
                statusText: evt.closing_running
                  ? `正在安全关闭 ${evt.display_name} 以准备只读连接...`
                  : `正在连接客户端 ${evt.display_name}...`,
              };
              break;
            case "dialog_started": {
              const zeroBasedIndex = prev.zeroBasedIndex || evt.index === 0;
              const displayIndex = zeroBasedIndex ? evt.index + 1 : evt.index;
              nextStats = {
                ...prev,
                currentTitle: evt.title,
                totalCount: evt.total_dialogs,
                currentMessages: 0,
                currentMedia: 0,
                zeroBasedIndex,
                messages: prev.completedMessages,
                media: prev.completedMedia,
                statusText: `正在导出 (${displayIndex}/${evt.total_dialogs}): ${evt.title}`,
              };
              break;
            }
            case "dialog_progress": {
              const currentMessages = evt.exported_messages;
              const currentMedia = evt.exported_media;
              nextStats = {
                ...prev,
                currentMessages,
                currentMedia,
                messages: prev.completedMessages + currentMessages,
                media: prev.completedMedia + currentMedia,
              };
              break;
            }
            case "dialog_completed": {
              const completedCount = prev.completedCount + 1;
              const completedMessages =
                prev.completedMessages + evt.exported_messages;
              const completedMedia = prev.completedMedia + evt.exported_media;
              nextStats = {
                ...prev,
                completedCount,
                completedMessages,
                completedMedia,
                currentMessages: 0,
                currentMedia: 0,
                messages: completedMessages,
                media: completedMedia,
                statusText: `已完成 ${completedCount} / ${prev.totalCount} 个会话`,
              };
              break;
            }
            case "dialog_failed": {
              const completedCount = prev.completedCount + 1;
              nextStats = {
                ...prev,
                completedCount,
                currentMessages: 0,
                currentMedia: 0,
                messages: prev.completedMessages,
                media: prev.completedMedia,
                statusText: `会话处理失败 (${completedCount}/${prev.totalCount}): ${evt.error}`,
              };
              break;
            }
            case "client_restored":
              nextStats = {
                ...prev,
                statusText: evt.relaunched
                  ? "已自动恢复原桌面客户端"
                  : prev.statusText,
              };
              break;
            case "cancelling":
              nextStats = {
                ...prev,
                statusText: "正在取消并恢复客户端...",
              };
              break;
            case "run_finished":
              nextSummary = evt.summary;
              nextStats = {
                ...prev,
                completedCount:
                  evt.summary.exported_dialogs + evt.summary.failed_dialogs,
                totalCount: evt.summary.total_dialogs,
                completedMessages: evt.summary.total_messages,
                completedMedia: evt.summary.total_media,
                currentMessages: 0,
                currentMedia: 0,
                messages: evt.summary.total_messages,
                media: evt.summary.total_media,
                statusText:
                  evt.summary.status === "cancelled"
                    ? "导出已取消"
                    : evt.summary.status === "completed"
                      ? "导出已完成"
                      : "导出结束（含异常）",
              };
              break;
          }

          set({
            exportProgress: evt,
            exportLiveStats: nextStats,
            lastExportSummary: nextSummary,
          });
        },
      );

      set({
        exporting: false,
        cancelling: false,
        lastExportSummary: summary,
      });
      await get().loadHistory();
    } catch (err) {
      const uiErr = parseUiError(err);
      if (uiErr.code === "cancelled") {
        set((s) => ({
          exporting: false,
          cancelling: false,
          exportLiveStats: s.exportLiveStats
            ? { ...s.exportLiveStats, statusText: "导出已取消" }
            : null,
        }));
        await get().loadHistory();
        return;
      }
      if (uiErr.code === "passcode_required") {
        const cid = extractClientIdFromError(uiErr) ?? state.selectedClientId;
        set({
          exporting: false,
          cancelling: false,
          exportLiveStats: null,
          passcodeClientId: cid,
          pendingRetryClientId: cid,
          pendingRetryAction: () => get().startExport(forceCloseOverride),
        });
        return;
      }
      if (uiErr.code === "client_running_confirmation_required") {
        set({
          exporting: false,
          cancelling: false,
          exportLiveStats: null,
          bannerError: uiErr,
          pendingRetryClientId: null,
          pendingRetryAction: () => get().startExport(true),
        });
        return;
      }
      set({
        exporting: false,
        cancelling: false,
        exportLiveStats: null,
        bannerError: uiErr,
      });
    }
  },

  cancelExport: async () => {
    set((s) => ({
      cancelling: true,
      exportLiveStats: s.exportLiveStats
        ? { ...s.exportLiveStats, statusText: "正在取消..." }
        : null,
    }));
    try {
      await cancelActiveTask();
    } catch (err) {
      set({
        cancelling: false,
        bannerError: parseUiError(err),
      });
    }
  },

  loadHistory: async () => {
    const seq = ++latestHistorySeq;
    set({ historyLoading: true });
    try {
      const exportHistory = await getExportHistory();
      if (seq === latestHistorySeq) {
        set({ exportHistory, historyLoading: false, historyLoaded: true });
      }
    } catch (err) {
      if (seq === latestHistorySeq) {
        set({ historyLoading: false, bannerError: parseUiError(err) });
      }
    }
  },
}));
