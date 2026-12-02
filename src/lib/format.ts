import type {
  ChatType,
  DatePreset,
  DialogExportOverride,
  MediaPolicy,
  ProxyMode,
} from "../types/ipc";

export const DATE_PRESET_OPTIONS: ReadonlyArray<{
  value: DatePreset;
  label: string;
}> = [
  { value: "all", label: "全部时间" },
  { value: "this_month", label: "本月" },
  { value: "last_month", label: "上月" },
  { value: "last_7_days", label: "近 7 天" },
  { value: "last_30_days", label: "近 30 天" },
  { value: "custom", label: "自定义日期区间" },
];

export const DATE_PRESET_SHORT_LABELS: Record<DatePreset, string> = {
  all: "全部时间",
  this_month: "本月",
  last_month: "上月",
  last_7_days: "近 7 天",
  last_30_days: "近 30 天",
  custom: "自定义",
};

export const CHAT_TYPE_LABELS: Record<ChatType, string> = {
  private_group: "私有群组",
  supergroup: "超级群组",
  basic_group: "普通群组",
  channel: "频道",
  direct_message: "私聊",
};

export const CHAT_TYPE_ORDER: ReadonlyArray<ChatType> = [
  "private_group",
  "supergroup",
  "basic_group",
  "channel",
  "direct_message",
];

export const MEDIA_POLICY_OPTIONS: ReadonlyArray<{
  value: MediaPolicy;
  label: string;
}> = [
  { value: "documents_and_images", label: "图片与文档" },
  { value: "all", label: "全部媒体" },
  { value: "images_only", label: "仅图片" },
  { value: "documents_only", label: "仅文档" },
  { value: "metadata_only", label: "仅文本元数据" },
];

export const MEDIA_POLICY_SHORT_LABELS: Record<MediaPolicy, string> = {
  documents_and_images: "图片与文档",
  all: "全部媒体",
  images_only: "仅图片",
  documents_only: "仅文档",
  metadata_only: "仅文本",
};

export const DEFAULT_DIALOG_OVERRIDE: Readonly<DialogExportOverride> = Object.freeze({
  datePreset: "inherit",
  customStartDate: "",
  customEndDate: "",
  mediaPolicy: "inherit",
  maxFileSizeMb: null,
  incremental: null,
});

export function hasDialogOverride(
  override: DialogExportOverride | undefined,
): boolean {
  if (!override) {
    return false;
  }
  return (
    override.datePreset !== "inherit" ||
    override.mediaPolicy !== "inherit" ||
    override.maxFileSizeMb !== null ||
    override.incremental !== null
  );
}

export function formatOverrideSummary(
  override: DialogExportOverride | undefined,
): string {
  if (!override || !hasDialogOverride(override)) {
    return "跟随默认";
  }
  const parts: string[] = [];
  if (override.datePreset !== "inherit") {
    if (override.datePreset === "custom") {
      const start = override.customStartDate.trim();
      const end = override.customEndDate.trim();
      if (start && end) {
        parts.push(`${start} ~ ${end}`);
      } else if (start) {
        parts.push(`${start} 起`);
      } else if (end) {
        parts.push(`至 ${end}`);
      } else {
        parts.push("自定义时间");
      }
    } else {
      parts.push(DATE_PRESET_SHORT_LABELS[override.datePreset]);
    }
  }
  if (override.mediaPolicy !== "inherit") {
    parts.push(MEDIA_POLICY_SHORT_LABELS[override.mediaPolicy]);
  }
  if (override.maxFileSizeMb !== null) {
    parts.push(
      override.maxFileSizeMb === 0 ? "体积不限" : `≤${override.maxFileSizeMb}MB`,
    );
  }
  if (override.incremental !== null) {
    parts.push(override.incremental ? "增量" : "全量");
  }
  return parts.join(" · ");
}

export const PROXY_MODE_LABELS: Record<ProxyMode, string> = {
  system: "系统代理",
  direct: "直连 / TUN",
  custom: "自定义代理",
};

function parseLocalDateBoundary(dateStr: string | undefined, endOfDay: boolean): number | null {
  if (!dateStr) {
    return null;
  }
  const trimmed = dateStr.trim();
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(trimmed);
  if (!match) {
    return null;
  }
  const year = Number(match[1]);
  const month = Number(match[2]) - 1;
  const day = Number(match[3]);
  if (month < 0 || month > 11 || day < 1 || day > 31) {
    return null;
  }
  const dt = endOfDay
    ? new Date(year, month, day, 23, 59, 59, 999)
    : new Date(year, month, day, 0, 0, 0, 0);
  if (
    Number.isNaN(dt.getTime()) ||
    dt.getFullYear() !== year ||
    dt.getMonth() !== month ||
    dt.getDate() !== day
  ) {
    return null;
  }
  return Math.floor(dt.getTime() / 1000);
}

export function resolveDatePresetRange(
  preset: DatePreset,
  customStartDate?: string,
  customEndDate?: string,
): { start_ts: number | null; end_ts: number | null } {
  const now = new Date();
  const nowSec = Math.floor(now.getTime() / 1000);

  switch (preset) {
    case "this_month": {
      const start = new Date(now.getFullYear(), now.getMonth(), 1, 0, 0, 0, 0);
      return {
        start_ts: Math.floor(start.getTime() / 1000),
        end_ts: nowSec,
      };
    }
    case "last_month": {
      const start = new Date(now.getFullYear(), now.getMonth() - 1, 1, 0, 0, 0, 0);
      const end = new Date(now.getFullYear(), now.getMonth(), 0, 23, 59, 59, 999);
      return {
        start_ts: Math.floor(start.getTime() / 1000),
        end_ts: Math.floor(end.getTime() / 1000),
      };
    }
    case "last_7_days":
      return {
        start_ts: nowSec - 7 * 86400,
        end_ts: nowSec,
      };
    case "last_30_days":
      return {
        start_ts: nowSec - 30 * 86400,
        end_ts: nowSec,
      };
    case "custom":
      return {
        start_ts: parseLocalDateBoundary(customStartDate, false),
        end_ts: parseLocalDateBoundary(customEndDate, true),
      };
    case "all":
    default:
      return { start_ts: null, end_ts: null };
  }
}

export function formatTimestamp(ts: number | null | undefined): string {
  if (typeof ts !== "number" || !Number.isFinite(ts) || ts <= 0) {
    return "—";
  }
  const date = new Date(ts * 1000);
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  return `${y}-${m}-${d} ${hh}:${mm}`;
}

export function formatDuration(startedAt: number, finishedAt: number): string {
  const diff = Math.max(0, finishedAt - startedAt);
  if (diff < 60) {
    return `${diff} 秒`;
  }
  const mins = Math.floor(diff / 60);
  const secs = diff % 60;
  return secs > 0 ? `${mins} 分 ${secs} 秒` : `${mins} 分`;
}

export function formatStatusLabel(status: string): string {
  switch (status.toLowerCase()) {
    case "completed":
      return "已完成";
    case "cancelled":
      return "已取消";
    case "partial":
      return "部分失败";
    case "failed":
    default:
      return "失败";
  }
}

export function dialogKey(accountId: string, peerId: number): string {
  return `${accountId}:${peerId}`;
}
