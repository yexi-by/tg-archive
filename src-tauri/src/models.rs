use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    System,
    Direct,
    Custom,
}

impl ProxyMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Direct => "direct",
            Self::Custom => "custom",
        }
    }
}

impl FromStr for ProxyMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "system" => Ok(Self::System),
            "direct" => Ok(Self::Direct),
            "custom" => Ok(Self::Custom),
            other => Err(format!("未知的代理模式: {other}")),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyConfig {
    pub mode: ProxyMode,
    pub custom_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatType {
    PrivateGroup,
    Supergroup,
    BasicGroup,
    Channel,
    DirectMessage,
}

impl ChatType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PrivateGroup => "private_group",
            Self::Supergroup => "supergroup",
            Self::BasicGroup => "basic_group",
            Self::Channel => "channel",
            Self::DirectMessage => "direct_message",
        }
    }
}

impl fmt::Display for ChatType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ChatType {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "private_group" => Ok(Self::PrivateGroup),
            "supergroup" => Ok(Self::Supergroup),
            "basic_group" => Ok(Self::BasicGroup),
            "channel" => Ok(Self::Channel),
            "direct_message" => Ok(Self::DirectMessage),
            other => Err(format!("未知的会话类型: {other}")),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaPolicy {
    All,
    #[default]
    DocumentsAndImages,
    ImagesOnly,
    DocumentsOnly,
    MetadataOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSlot {
    pub id: String,
    pub client_id: String,
    pub slot_index: i32,
    pub user_id: i64,
    pub dc_id: i32,
    pub display_name: Option<String>,
    pub username: Option<String>,
    pub phone_masked: Option<String>,
    pub last_synced_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientWithAccounts {
    pub id: String,
    pub display_name: String,
    pub tdata_path: String,
    pub exe_path: Option<String>,
    pub launch_args: Vec<String>,
    pub proxy: ProxyConfig,
    pub auto_restart_client: bool,
    pub running_pid: Option<u32>,
    pub passcode_locked: bool,
    pub passcode_unlocked: bool,
    pub accounts: Vec<AccountSlot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogItem {
    pub account_id: String,
    pub peer_id: i64,
    pub title: String,
    pub username: Option<String>,
    pub chat_type: ChatType,
    pub folders: Vec<String>,
    pub last_message_at: i64,
    pub last_message_preview: String,
    pub unread_count: i32,
    pub synced_at: i64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogQueryFilter {
    pub account_ids: Vec<String>,
    pub start_ts: Option<i64>,
    pub end_ts: Option<i64>,
    pub chat_types: Vec<ChatType>,
    pub folder: Option<String>,
    pub keyword: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncDialogsRequest {
    pub client_id: String,
    pub account_ids: Vec<String>,
    pub start_ts: Option<i64>,
    pub end_ts: Option<i64>,
    pub chat_types: Vec<ChatType>,
    pub force_close_running: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportDateRangeOverride {
    #[serde(default)]
    pub start_ts: Option<i64>,
    #[serde(default)]
    pub end_ts: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportTargetOverrides {
    #[serde(default)]
    pub date_range: Option<ExportDateRangeOverride>,
    #[serde(default)]
    pub media_policy: Option<MediaPolicy>,
    #[serde(default)]
    pub max_file_size_mb: Option<u32>,
    #[serde(default)]
    pub incremental: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportTarget {
    pub account_id: String,
    pub peer_id: i64,
    #[serde(default)]
    pub overrides: Option<ExportTargetOverrides>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportTaskRequest {
    pub targets: Vec<ExportTarget>,
    pub start_ts: Option<i64>,
    pub end_ts: Option<i64>,
    pub incremental: bool,
    pub media_policy: MediaPolicy,
    pub max_file_size_mb: u32,
    pub export_markdown: bool,
    pub export_jsonl: bool,
    pub output_dir: String,
    pub timezone_offset_minutes: i32,
    pub force_close_running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportRunSummary {
    pub run_id: String,
    pub started_at: i64,
    pub finished_at: i64,
    pub output_dir: String,
    pub total_dialogs: usize,
    pub exported_dialogs: usize,
    pub failed_dialogs: usize,
    pub total_messages: u64,
    pub total_media: u64,
    pub status: String,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportWatermark {
    pub account_id: String,
    pub peer_id: i64,
    pub last_exported_msg_id: i32,
    pub last_exported_ts: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanRoot {
    pub id: i64,
    pub path: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SyncProgressEvent {
    Started {
        client_id: String,
        total_accounts: usize,
    },
    AccountStarted {
        account_id: String,
        display_name: Option<String>,
    },
    FetchingDialogs {
        account_id: String,
        scanned_count: usize,
        matched_count: usize,
    },
    AccountCompleted {
        account_id: String,
        dialog_count: usize,
    },
    Finished {
        client_id: String,
        total_dialogs: usize,
    },
    Failed {
        client_id: String,
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ExportProgressEvent {
    RunStarted {
        run_id: String,
        total_dialogs: usize,
    },
    ClientPreparing {
        client_id: String,
        display_name: String,
        closing_running: bool,
    },
    DialogStarted {
        run_id: String,
        account_id: String,
        peer_id: i64,
        title: String,
        index: usize,
        total_dialogs: usize,
    },
    DialogProgress {
        run_id: String,
        account_id: String,
        peer_id: i64,
        exported_messages: u64,
        exported_media: u64,
    },
    DialogCompleted {
        run_id: String,
        account_id: String,
        peer_id: i64,
        exported_messages: u64,
        exported_media: u64,
    },
    DialogFailed {
        run_id: String,
        account_id: String,
        peer_id: i64,
        error: String,
    },
    ClientRestored {
        client_id: String,
        relaunched: bool,
    },
    Cancelling {
        run_id: String,
    },
    RunFinished {
        summary: ExportRunSummary,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_events_serialize_with_event_tag() {
        let sync_evt = SyncProgressEvent::FetchingDialogs {
            account_id: "acc_1".to_string(),
            scanned_count: 10,
            matched_count: 4,
        };
        let sync_json = serde_json::to_value(&sync_evt).expect("serialize SyncProgressEvent");
        assert_eq!(sync_json["event"], "fetching_dialogs");
        assert_eq!(sync_json["account_id"], "acc_1");
        assert_eq!(sync_json["scanned_count"], 10);
        assert_eq!(sync_json["matched_count"], 4);

        let export_evt = ExportProgressEvent::Cancelling {
            run_id: "run_1".to_string(),
        };
        let export_json = serde_json::to_value(&export_evt).expect("serialize ExportProgressEvent");
        assert_eq!(export_json["event"], "cancelling");
        assert_eq!(export_json["run_id"], "run_1");
    }
}
