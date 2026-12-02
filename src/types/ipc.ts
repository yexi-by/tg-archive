export type ProxyMode = "system" | "direct" | "custom";

export interface ProxyConfig {
  mode: ProxyMode;
  custom_url: string | null;
}

export type ChatType =
  | "private_group"
  | "supergroup"
  | "basic_group"
  | "channel"
  | "direct_message";

export type MediaPolicy =
  | "all"
  | "documents_and_images"
  | "images_only"
  | "documents_only"
  | "metadata_only";

export interface AccountSlot {
  id: string;
  client_id: string;
  slot_index: number;
  user_id: number;
  dc_id: number;
  display_name: string | null;
  username: string | null;
  phone_masked: string | null;
  last_synced_at: number | null;
}

export interface ClientWithAccounts {
  id: string;
  display_name: string;
  tdata_path: string;
  exe_path: string | null;
  launch_args: string[];
  proxy: ProxyConfig;
  auto_restart_client: boolean;
  running_pid: number | null;
  passcode_locked: boolean;
  passcode_unlocked: boolean;
  accounts: AccountSlot[];
}

export interface DialogItem {
  account_id: string;
  peer_id: number;
  title: string;
  username: string | null;
  chat_type: ChatType;
  folders: string[];
  last_message_at: number;
  last_message_preview: string;
  unread_count: number;
  synced_at: number;
}

export interface DialogQueryFilter {
  account_ids: string[];
  start_ts: number | null;
  end_ts: number | null;
  chat_types: ChatType[];
  folder: string | null;
  keyword: string | null;
}

export interface SyncDialogsRequest {
  client_id: string;
  account_ids: string[];
  start_ts: number | null;
  end_ts: number | null;
  chat_types: ChatType[];
  force_close_running: boolean;
}

export interface ExportDateRangeOverride {
  start_ts: number | null;
  end_ts: number | null;
}

export interface ExportTargetOverrides {
  date_range?: ExportDateRangeOverride | null;
  media_policy?: MediaPolicy | null;
  max_file_size_mb?: number | null;
  incremental?: boolean | null;
}

export interface ExportTarget {
  account_id: string;
  peer_id: number;
  overrides?: ExportTargetOverrides | null;
}

export interface ExportTaskRequest {
  targets: ExportTarget[];
  start_ts: number | null;
  end_ts: number | null;
  incremental: boolean;
  media_policy: MediaPolicy;
  max_file_size_mb: number;
  export_markdown: boolean;
  export_jsonl: boolean;
  output_dir: string;
  timezone_offset_minutes: number;
  force_close_running: boolean;
}

export interface ExportRunSummary {
  run_id: string;
  started_at: number;
  finished_at: number;
  output_dir: string;
  total_dialogs: number;
  exported_dialogs: number;
  failed_dialogs: number;
  total_messages: number;
  total_media: number;
  status: string;
  errors: string[];
}

export type SyncProgressEvent =
  | {
      event: "started";
      client_id: string;
      total_accounts: number;
    }
  | {
      event: "account_started";
      account_id: string;
      display_name: string | null;
    }
  | {
      event: "fetching_dialogs";
      account_id: string;
      scanned_count: number;
      matched_count: number;
    }
  | {
      event: "account_completed";
      account_id: string;
      dialog_count: number;
    }
  | {
      event: "finished";
      client_id: string;
      total_dialogs: number;
    }
  | {
      event: "failed";
      client_id: string;
      error: string;
    };

export type ExportProgressEvent =
  | {
      event: "run_started";
      run_id: string;
      total_dialogs: number;
    }
  | {
      event: "client_preparing";
      client_id: string;
      display_name: string;
      closing_running: boolean;
    }
  | {
      event: "dialog_started";
      run_id: string;
      account_id: string;
      peer_id: number;
      title: string;
      index: number;
      total_dialogs: number;
    }
  | {
      event: "dialog_progress";
      run_id: string;
      account_id: string;
      peer_id: number;
      exported_messages: number;
      exported_media: number;
    }
  | {
      event: "dialog_completed";
      run_id: string;
      account_id: string;
      peer_id: number;
      exported_messages: number;
      exported_media: number;
    }
  | {
      event: "dialog_failed";
      run_id: string;
      account_id: string;
      peer_id: number;
      error: string;
    }
  | {
      event: "client_restored";
      client_id: string;
      relaunched: boolean;
    }
  | {
      event: "cancelling";
      run_id: string;
    }
  | {
      event: "run_finished";
      summary: ExportRunSummary;
    };

export type UiErrorCode =
  | "io_error"
  | "database_error"
  | "serialization_error"
  | "invalid_input"
  | "not_found"
  | "passcode_required"
  | "invalid_passcode"
  | "key_file_not_found"
  | "no_accounts"
  | "client_running_confirmation_required"
  | "process_guard_error"
  | "proxy_config_error"
  | "telegram_error"
  | "cancelled"
  | "internal_error";

export interface UiError {
  code: UiErrorCode;
  message: string;
  detail: string | null;
  retryable: boolean;
}

export type ThemeMode = "system" | "light" | "dark";

export type DatePreset =
  | "this_month"
  | "last_month"
  | "last_7_days"
  | "last_30_days"
  | "custom"
  | "all";

export type OverrideDatePreset = DatePreset | "inherit";
export type OverrideMediaPolicy = MediaPolicy | "inherit";

export interface DialogExportOverride {
  datePreset: OverrideDatePreset;
  customStartDate: string;
  customEndDate: string;
  mediaPolicy: OverrideMediaPolicy;
  maxFileSizeMb: number | null;
  incremental: boolean | null;
}

export interface SelectedDialogMeta {
  title: string;
  chatType: ChatType;
}

export type ActiveView = "workspace" | "history";
