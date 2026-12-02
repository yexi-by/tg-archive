use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};

use crate::discovery::normalize_display_path;
use crate::error::{AppError, AppResult};
use crate::models::{AccountSlot, ChatType, DialogItem, ExportRunSummary, MediaPolicy};

/// 导出路径最大长度上限（保持在 Windows MAX_PATH 安全范围内）。
pub const MAX_SAFE_EXPORT_PATH_UNITS: usize = 239;
const BUNDLE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct BundleConfig {
    pub run_id: String,
    pub started_at: i64,
    pub start_ts: Option<i64>,
    pub end_ts: Option<i64>,
    pub incremental: bool,
    pub media_policy: MediaPolicy,
    pub max_file_size_mb: u32,
    pub export_markdown: bool,
    pub export_jsonl: bool,
    pub output_dir: PathBuf,
    pub timezone_offset_minutes: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerInfo {
    pub user_id: i64,
    pub name: String,
    pub username: Option<String>,
    pub is_bot: bool,
    pub speaker_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentStatus {
    Downloaded,
    Skipped,
    Failed,
    MetadataOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleAttachment {
    pub msg_id: i32,
    pub attachment_index: usize,
    pub kind: String,
    pub original_filename: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<u64>,
    pub status: AttachmentStatus,
    pub reason: Option<String>,
    pub rel_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleMessage {
    pub msg_id: i32,
    pub timestamp: i64,
    pub sender_id: Option<i64>,
    pub sender_name: Option<String>,
    pub sender_username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_rank: Option<String>,
    pub reply_to_msg_id: Option<i32>,
    pub reply_snippet: Option<String>,
    pub fwd_from: Option<String>,
    pub edited_at: Option<i64>,
    pub topic_id: Option<i32>,
    pub topic_title: Option<String>,
    pub text: String,
    pub is_service: bool,
    pub service_action: Option<String>,
    pub attachments: Vec<BundleAttachment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleDialogWindowOverride {
    pub start_ts: Option<i64>,
    pub end_ts: Option<i64>,
    pub incremental: bool,
}

#[derive(Debug, Clone)]
pub struct BundleDialogData {
    pub account: AccountSlot,
    pub dialog: DialogItem,
    pub messages: Vec<BundleMessage>,
    pub speakers: BTreeMap<i64, SpeakerInfo>,
    pub attachments: Vec<BundleAttachment>,
    pub watermark_before_msg_id: Option<i32>,
    pub watermark_after_msg_id: Option<i32>,
    pub export_window: Option<BundleDialogWindowOverride>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleManifestAccount {
    pub id: String,
    pub client_id: String,
    pub user_id: i64,
    pub display_name: Option<String>,
    pub username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleManifestDialog {
    pub peer_id: i64,
    pub title: String,
    pub username: Option<String>,
    pub chat_type: ChatType,
    pub folders: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleExportWindow {
    pub start_ts: Option<i64>,
    pub end_ts: Option<i64>,
    pub start_iso: Option<String>,
    pub end_iso: Option<String>,
    pub incremental: bool,
    pub timezone_offset_minutes: i32,
    pub timezone_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleDialogStats {
    pub message_count: u64,
    pub media_total: u64,
    pub media_downloaded: u64,
    pub media_skipped: u64,
    pub media_failed: u64,
    pub first_message_at: Option<i64>,
    pub last_message_at: Option<i64>,
    pub watermark_before_msg_id: Option<i32>,
    pub watermark_after_msg_id: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleManifestFiles {
    pub markdown: Option<String>,
    pub jsonl: Option<String>,
    pub media_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleManifest {
    pub schema_version: u32,
    pub run_id: String,
    pub account: BundleManifestAccount,
    pub dialog: BundleManifestDialog,
    pub export_window: BundleExportWindow,
    pub stats: BundleDialogStats,
    pub files: BundleManifestFiles,
    pub speakers: BTreeMap<i64, SpeakerInfo>,
    pub attachments: Vec<BundleAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleAccountEntry {
    pub account_id: String,
    pub client_id: String,
    pub user_id: i64,
    pub display_name: Option<String>,
    pub username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleDialogEntry {
    pub account_id: String,
    pub peer_id: i64,
    pub title: String,
    pub chat_type: ChatType,
    pub rel_path: String,
    pub status: String,
    pub message_count: u64,
    pub media_downloaded: u64,
    pub media_skipped: u64,
    pub media_failed: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleSummaryTotals {
    pub total_dialogs: usize,
    pub exported_dialogs: usize,
    pub failed_dialogs: usize,
    pub total_messages: u64,
    pub total_media_downloaded: u64,
    pub total_media_skipped: u64,
    pub total_media_failed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleSummary {
    pub schema_version: u32,
    pub run_id: String,
    pub status: String,
    pub started_at: i64,
    pub started_at_iso: String,
    pub finished_at: i64,
    pub finished_at_iso: String,
    pub timezone_offset_minutes: i32,
    pub timezone_label: String,
    pub export_window: BundleExportWindow,
    pub media_policy: MediaPolicy,
    pub max_file_size_mb: u32,
    pub export_markdown: bool,
    pub export_jsonl: bool,
    pub accounts: Vec<BundleAccountEntry>,
    pub dialogs: Vec<BundleDialogEntry>,
    pub totals: BundleSummaryTotals,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct JsonlMessageRecord<'a> {
    msg_id: i32,
    timestamp: i64,
    datetime: String,
    sender_id: Option<i64>,
    sender_name: Option<&'a str>,
    sender_username: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sender_rank: Option<&'a str>,
    reply_to_msg_id: Option<i32>,
    reply_snippet: Option<&'a str>,
    fwd_from: Option<&'a str>,
    edited_at: Option<i64>,
    topic_id: Option<i32>,
    topic_title: Option<&'a str>,
    text: &'a str,
    is_service: bool,
    service_action: Option<&'a str>,
    attachments: &'a [BundleAttachment],
}

#[derive(Debug, Clone)]
pub struct BundleRunLayout {
    pub bundle_root: PathBuf,
    pub summary_path: PathBuf,
    pub run_dir_name: String,
    pub timezone_label: String,
}

#[derive(Debug, Clone)]
pub struct DialogBundleLayout {
    pub account_dir_name: String,
    pub chat_dir_name: String,
    pub rel_dir: String,
    pub dialog_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub markdown_path: PathBuf,
    pub jsonl_path: PathBuf,
    pub media_dir: PathBuf,
    pub media_max_units: usize,
}

/// 负责分配归档目录并写入 `summary.json`、`manifest.json`、`chat.md` 与 `messages.jsonl`。
pub struct ExportBundleWriter {
    config: BundleConfig,
    run_layout: BundleRunLayout,
    account_dirs: HashMap<String, String>,
    used_account_dir_keys: HashSet<String>,
    used_chat_dir_keys_by_account: HashMap<String, HashSet<String>>,
    accounts: BTreeMap<String, BundleAccountEntry>,
    dialogs: Vec<BundleDialogEntry>,
    errors: Vec<String>,
}

impl ExportBundleWriter {
    pub fn new(config: BundleConfig) -> AppResult<Self> {
        let run_layout = allocate_bundle_run_layout(&config)?;
        Ok(Self {
            config,
            run_layout,
            account_dirs: HashMap::new(),
            used_account_dir_keys: HashSet::new(),
            used_chat_dir_keys_by_account: HashMap::new(),
            accounts: BTreeMap::new(),
            dialogs: Vec::new(),
            errors: Vec::new(),
        })
    }

    pub fn run_layout(&self) -> &BundleRunLayout {
        &self.run_layout
    }

    pub fn bundle_root(&self) -> &Path {
        &self.run_layout.bundle_root
    }

    pub fn config(&self) -> &BundleConfig {
        &self.config
    }

    pub fn ensure_bundle_root_dir(&self) -> AppResult<()> {
        fs::create_dir_all(&self.run_layout.bundle_root)?;
        Ok(())
    }

    pub fn allocate_dialog_layout(
        &mut self,
        account: &AccountSlot,
        dialog: &DialogItem,
    ) -> AppResult<DialogBundleLayout> {
        self.register_account(account);

        let account_dir_name = if let Some(existing) = self.account_dirs.get(&account.id) {
            existing.clone()
        } else {
            let label = format_account_label(account);
            let candidate = format!("{}_{}", sanitize_windows_name(&label, "account", 32), account.user_id);
            let unique = dedup_name(&candidate, &mut self.used_account_dir_keys);
            self.account_dirs.insert(account.id.clone(), unique.clone());
            unique
        };

        let chat_base = format!(
            "{}_{}",
            sanitize_windows_name(&dialog.title, "dialog", 48),
            dialog.peer_id
        );
        let used_chats = self
            .used_chat_dir_keys_by_account
            .entry(account.id.clone())
            .or_default();
        let chat_dir_name = dedup_name(&chat_base, used_chats);

        let dialog_dir = self
            .run_layout
            .bundle_root
            .join(&account_dir_name)
            .join(&chat_dir_name);
        let media_dir = dialog_dir.join("media");
        let media_dir_len = media_dir.to_string_lossy().chars().count();
        let media_max_units = MAX_SAFE_EXPORT_PATH_UNITS
            .saturating_sub(media_dir_len + 1)
            .clamp(24, 96);

        Ok(DialogBundleLayout {
            rel_dir: format!("{account_dir_name}/{chat_dir_name}"),
            manifest_path: dialog_dir.join("manifest.json"),
            markdown_path: dialog_dir.join("chat.md"),
            jsonl_path: dialog_dir.join("messages.jsonl"),
            media_dir,
            dialog_dir,
            account_dir_name,
            chat_dir_name,
            media_max_units,
        })
    }

    pub fn register_account(&mut self, account: &AccountSlot) {
        self.accounts
            .entry(account.id.clone())
            .or_insert_with(|| BundleAccountEntry {
                account_id: account.id.clone(),
                client_id: account.client_id.clone(),
                user_id: account.user_id,
                display_name: account.display_name.clone(),
                username: account.username.clone(),
            });
    }

    pub fn write_dialog_bundle(
        &mut self,
        layout: &DialogBundleLayout,
        data: &BundleDialogData,
    ) -> AppResult<BundleDialogEntry> {
        self.register_account(&data.account);
        fs::create_dir_all(&layout.dialog_dir)?;
        fs::create_dir_all(&layout.media_dir)?;

        let mut sorted_messages: Vec<&BundleMessage> = data.messages.iter().collect();
        sorted_messages.sort_by_key(|m| (m.timestamp, m.msg_id));

        let mut media_downloaded = 0u64;
        let mut media_skipped = 0u64;
        let mut media_failed = 0u64;
        for att in &data.attachments {
            match att.status {
                AttachmentStatus::Downloaded => media_downloaded += 1,
                AttachmentStatus::Skipped | AttachmentStatus::MetadataOnly => media_skipped += 1,
                AttachmentStatus::Failed => media_failed += 1,
            }
        }

        let first_message_at = sorted_messages.first().map(|m| m.timestamp);
        let last_message_at = sorted_messages.last().map(|m| m.timestamp);

        let effective_window = build_dialog_export_window(&self.config, data.export_window)?;
        let markdown_file = if self.config.export_markdown {
            write_chat_markdown(
                &layout.markdown_path,
                &data.dialog,
                &sorted_messages,
                &data.speakers,
                &effective_window,
            )?;
            Some("chat.md".to_string())
        } else {
            None
        };

        let jsonl_file = if self.config.export_jsonl {
            write_messages_jsonl(
                &layout.jsonl_path,
                &sorted_messages,
                self.config.timezone_offset_minutes,
            )?;
            Some("messages.jsonl".to_string())
        } else {
            None
        };

        let manifest = BundleManifest {
            schema_version: BUNDLE_SCHEMA_VERSION,
            run_id: self.config.run_id.clone(),
            account: BundleManifestAccount {
                id: data.account.id.clone(),
                client_id: data.account.client_id.clone(),
                user_id: data.account.user_id,
                display_name: data.account.display_name.clone(),
                username: data.account.username.clone(),
            },
            dialog: BundleManifestDialog {
                peer_id: data.dialog.peer_id,
                title: data.dialog.title.clone(),
                username: data.dialog.username.clone(),
                chat_type: data.dialog.chat_type,
                folders: data.dialog.folders.clone(),
            },
            export_window: effective_window,
            stats: BundleDialogStats {
                message_count: sorted_messages.len() as u64,
                media_total: data.attachments.len() as u64,
                media_downloaded,
                media_skipped,
                media_failed,
                first_message_at,
                last_message_at,
                watermark_before_msg_id: data.watermark_before_msg_id,
                watermark_after_msg_id: data.watermark_after_msg_id,
            },
            files: BundleManifestFiles {
                markdown: markdown_file,
                jsonl: jsonl_file,
                media_dir: "media".to_string(),
            },
            speakers: data.speakers.clone(),
            attachments: data.attachments.clone(),
        };
        write_pretty_json(&layout.manifest_path, &manifest)?;

        let entry = BundleDialogEntry {
            account_id: data.account.id.clone(),
            peer_id: data.dialog.peer_id,
            title: data.dialog.title.clone(),
            chat_type: data.dialog.chat_type,
            rel_path: layout.rel_dir.clone(),
            status: "completed".to_string(),
            message_count: sorted_messages.len() as u64,
            media_downloaded,
            media_skipped,
            media_failed,
            error: None,
        };
        self.dialogs.push(entry.clone());
        Ok(entry)
    }

    pub fn record_dialog_failure(
        &mut self,
        account: &AccountSlot,
        dialog: &DialogItem,
        rel_dir: String,
        error: &str,
    ) {
        self.register_account(account);
        self.errors
            .push(format!("{} ({}) : {error}", dialog.title, dialog.peer_id));
        self.dialogs.push(BundleDialogEntry {
            account_id: account.id.clone(),
            peer_id: dialog.peer_id,
            title: dialog.title.clone(),
            chat_type: dialog.chat_type,
            rel_path: rel_dir,
            status: "failed".to_string(),
            message_count: 0,
            media_downloaded: 0,
            media_skipped: 0,
            media_failed: 0,
            error: Some(error.to_string()),
        });
    }

    pub fn record_run_error(&mut self, error: &str) {
        self.errors.push(error.to_string());
    }

    pub fn finalize_summary(&self, run_summary: &ExportRunSummary) -> AppResult<PathBuf> {
        self.ensure_bundle_root_dir()?;

        let mut total_media_downloaded = 0u64;
        let mut total_media_skipped = 0u64;
        let mut total_media_failed = 0u64;
        for d in &self.dialogs {
            total_media_downloaded += d.media_downloaded;
            total_media_skipped += d.media_skipped;
            total_media_failed += d.media_failed;
        }

        let mut merged_errors = run_summary.errors.clone();
        for err in &self.errors {
            if !merged_errors.contains(err) {
                merged_errors.push(err.clone());
            }
        }

        let offset = self.config.timezone_offset_minutes;
        let summary = BundleSummary {
            schema_version: BUNDLE_SCHEMA_VERSION,
            run_id: run_summary.run_id.clone(),
            status: run_summary.status.clone(),
            started_at: run_summary.started_at,
            started_at_iso: format_timestamp_iso(run_summary.started_at, offset),
            finished_at: run_summary.finished_at,
            finished_at_iso: format_timestamp_iso(run_summary.finished_at, offset),
            timezone_offset_minutes: offset,
            timezone_label: format_utc_offset(offset),
            export_window: build_export_window(&self.config)?,
            media_policy: self.config.media_policy,
            max_file_size_mb: self.config.max_file_size_mb,
            export_markdown: self.config.export_markdown,
            export_jsonl: self.config.export_jsonl,
            accounts: self.accounts.values().cloned().collect(),
            dialogs: self.dialogs.clone(),
            totals: BundleSummaryTotals {
                total_dialogs: run_summary.total_dialogs,
                exported_dialogs: run_summary.exported_dialogs,
                failed_dialogs: run_summary.failed_dialogs,
                total_messages: run_summary.total_messages,
                total_media_downloaded,
                total_media_skipped,
                total_media_failed,
            },
            errors: merged_errors,
        };

        write_pretty_json(&self.run_layout.summary_path, &summary)?;
        Ok(self.run_layout.summary_path.clone())
    }
}

/// 校验配置并计算本次导出的根目录 `<output_dir>/tg-export_<range>_<timestamp>/`。
pub fn allocate_bundle_run_layout(config: &BundleConfig) -> AppResult<BundleRunLayout> {
    if config.output_dir.as_os_str().is_empty()
        || config.output_dir.to_string_lossy().trim().is_empty()
    {
        return Err(AppError::InvalidInput("导出目录路径不能为空".to_string()));
    }
    if let (Some(s), Some(e)) = (config.start_ts, config.end_ts)
        && s > e
    {
        return Err(AppError::InvalidInput(format!(
            "开始时间戳（{s}）不能晚于结束时间戳（{e}）"
        )));
    }
    validate_timezone_offset(config.timezone_offset_minutes)?;

    let base_dir = normalize_display_path(&config.output_dir);
    let range_label = format_range_label(config.start_ts, config.end_ts, config.timezone_offset_minutes);
    let ts_label = format_compact_datetime(config.started_at, config.timezone_offset_minutes);
    let run_dir_name = format!("tg-export_{range_label}_{ts_label}");
    let bundle_root = base_dir.join(&run_dir_name);
    let summary_path = bundle_root.join("summary.json");

    Ok(BundleRunLayout {
        bundle_root,
        summary_path,
        run_dir_name,
        timezone_label: format_utc_offset(config.timezone_offset_minutes),
    })
}

/// 判断名称（或其扩展名前的主干）是否为 Windows 保留设备名。
pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name
        .trim()
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// 将任意标题清洗为安全的 Windows 文件/目录名片段。
pub fn sanitize_windows_name(raw: &str, fallback: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches([' ', '.', '_']);

    let mut name = if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(max_chars.max(1)).collect()
    };
    name = name.trim_matches([' ', '.']).to_string();
    if name.is_empty() {
        name = fallback.to_string();
    }
    if is_windows_reserved_name(&name) {
        name = format!("_{name}");
    }
    name
}

/// 清洗媒体文件名并保留扩展名，在 `used_names` 内自动添加序号后缀避免大小写冲突。
pub fn sanitize_media_filename(
    raw_name: Option<&str>,
    msg_id: i32,
    default_ext: &str,
    max_chars: usize,
    used_names: &mut HashSet<String>,
) -> String {
    let ext = raw_name
        .and_then(|n| Path::new(n).extension().and_then(|e| e.to_str()))
        .map(|e| {
            e.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(12)
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|e| !e.is_empty())
        .or_else(|| {
            let d = default_ext.trim_start_matches('.').to_ascii_lowercase();
            (!d.is_empty()).then_some(d)
        });

    let raw_stem = raw_name
        .and_then(|n| Path::new(n).file_stem().and_then(|s| s.to_str()))
        .unwrap_or("media");
    let stem_budget = max_chars
        .saturating_sub(ext.as_ref().map_or(0, |e| e.len() + 1) + 12)
        .max(8);
    let safe_stem = sanitize_windows_name(raw_stem, "media", stem_budget);

    let prefixed_stem = if msg_id > 0 {
        format!("{msg_id}_{safe_stem}")
    } else {
        safe_stem
    };

    let build = |stem: &str| match &ext {
        Some(e) => format!("{stem}.{e}"),
        None => stem.to_string(),
    };

    let mut candidate = build(&prefixed_stem);
    let mut seq = 2usize;
    while !used_names.insert(candidate.to_ascii_lowercase()) {
        candidate = build(&format!("{prefixed_stem}_{seq}"));
        seq += 1;
    }
    candidate
}

pub fn format_utc_offset(offset_minutes: i32) -> String {
    let sign = if offset_minutes >= 0 { '+' } else { '-' };
    let abs = offset_minutes.unsigned_abs();
    format!("UTC{sign}{:02}:{:02}", abs / 60, abs % 60)
}

pub fn format_timestamp_iso(ts: i64, offset_minutes: i32) -> String {
    match timestamp_with_offset(ts, offset_minutes) {
        Some(dt) => dt.to_rfc3339(),
        None => ts.to_string(),
    }
}

fn validate_timezone_offset(offset_minutes: i32) -> AppResult<()> {
    if !(-1439..=1439).contains(&offset_minutes) {
        return Err(AppError::InvalidInput(format!(
            "时区偏移分钟数（{offset_minutes}）必须在 -1439..=1439 之间"
        )));
    }
    Ok(())
}

fn timestamp_with_offset(ts: i64, offset_minutes: i32) -> Option<DateTime<FixedOffset>> {
    let offset = FixedOffset::east_opt(offset_minutes.saturating_mul(60))?;
    DateTime::<Utc>::from_timestamp(ts, 0).map(|dt| dt.with_timezone(&offset))
}

fn format_ymd(ts: i64, offset_minutes: i32) -> String {
    timestamp_with_offset(ts, offset_minutes)
        .map(|dt| dt.format("%Y%m%d").to_string())
        .unwrap_or_else(|| "00000000".to_string())
}

fn format_ymd_dash(ts: i64, offset_minutes: i32) -> String {
    timestamp_with_offset(ts, offset_minutes)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".to_string())
}

fn format_hms(ts: i64, offset_minutes: i32) -> String {
    timestamp_with_offset(ts, offset_minutes)
        .map(|dt| dt.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "00:00:00".to_string())
}

fn format_compact_datetime(ts: i64, offset_minutes: i32) -> String {
    timestamp_with_offset(ts, offset_minutes)
        .map(|dt| dt.format("%Y%m%d_%H%M%S").to_string())
        .unwrap_or_else(|| "00000000_000000".to_string())
}

fn format_range_label(start_ts: Option<i64>, end_ts: Option<i64>, offset_minutes: i32) -> String {
    match (start_ts, end_ts) {
        (Some(s), Some(e)) => format!("{}-{}", format_ymd(s, offset_minutes), format_ymd(e, offset_minutes)),
        (Some(s), None) => format!("from-{}", format_ymd(s, offset_minutes)),
        (None, Some(e)) => format!("until-{}", format_ymd(e, offset_minutes)),
        (None, None) => "all".to_string(),
    }
}

fn build_export_window(config: &BundleConfig) -> AppResult<BundleExportWindow> {
    build_dialog_export_window(config, None)
}

fn build_dialog_export_window(
    config: &BundleConfig,
    override_window: Option<BundleDialogWindowOverride>,
) -> AppResult<BundleExportWindow> {
    validate_timezone_offset(config.timezone_offset_minutes)?;
    let (start_ts, end_ts, incremental) = match override_window {
        Some(win) => (win.start_ts, win.end_ts, win.incremental),
        None => (config.start_ts, config.end_ts, config.incremental),
    };
    Ok(BundleExportWindow {
        start_ts,
        end_ts,
        start_iso: start_ts.map(|ts| format_timestamp_iso(ts, config.timezone_offset_minutes)),
        end_iso: end_ts.map(|ts| format_timestamp_iso(ts, config.timezone_offset_minutes)),
        incremental,
        timezone_offset_minutes: config.timezone_offset_minutes,
        timezone_label: format_utc_offset(config.timezone_offset_minutes),
    })
}

fn write_chat_markdown(
    path: &Path,
    dialog: &DialogItem,
    messages: &[&BundleMessage],
    speakers: &BTreeMap<i64, SpeakerInfo>,
    export_window: &BundleExportWindow,
) -> AppResult<()> {
    let mut writer = BufWriter::with_capacity(64 * 1024, File::create(path)?);
    let offset = export_window.timezone_offset_minutes;
    let tz_label = &export_window.timezone_label;

    writeln!(writer, "# {}", sanitize_inline_text(&dialog.title))?;
    writeln!(writer)?;
    writeln!(writer, "- 会话 ID (`peer_id`): `{}`", dialog.peer_id)?;
    writeln!(writer, "- 会话类型: `{}`", dialog.chat_type)?;
    if let Some(username) = &dialog.username {
        writeln!(writer, "- 用户名: `@{}`", sanitize_inline_text(username))?;
    }
    writeln!(writer, "- 时区: `{tz_label}`")?;
    writeln!(
        writer,
        "- 时间范围: `{}`",
        format_range_label(export_window.start_ts, export_window.end_ts, offset)
    )?;
    writeln!(writer, "- 消息总数: `{}`", messages.len())?;
    writeln!(writer)?;

    let mut current_date = String::new();
    for msg in messages {
        let date_str = format_ymd_dash(msg.timestamp, offset);
        if date_str != current_date {
            writeln!(writer, "## {date_str}")?;
            writeln!(writer)?;
            current_date = date_str;
        }

        let time_str = format_hms(msg.timestamp, offset);
        let speaker = format_speaker_label(msg, speakers);
        write!(writer, "- `[{time_str}]` `#{}` **{speaker}**", msg.msg_id)?;

        if let Some(topic) = &msg.topic_title {
            write!(writer, " `[话题: {}]`", sanitize_inline_text(topic))?;
        }
        if let Some(fwd) = &msg.fwd_from {
            write!(writer, " `[转发自: {}]`", sanitize_inline_text(fwd))?;
        }
        if let Some(reply_id) = msg.reply_to_msg_id {
            if let Some(snippet) = &msg.reply_snippet {
                let short = truncate_chars(&sanitize_inline_text(snippet), 60);
                write!(writer, " `(↩ #{reply_id}: {short})`")?;
            } else {
                write!(writer, " `(↩ #{reply_id})`")?;
            }
        }

        let body = msg.text.trim();
        if msg.is_service {
            let action = msg.service_action.as_deref().unwrap_or(body);
            if action.is_empty() {
                writeln!(writer, ": [系统消息]")?;
            } else {
                writeln!(writer, ": [系统消息: {}]", sanitize_inline_text(action))?;
            }
        } else if body.is_empty() {
            writeln!(writer)?;
        } else if !body.contains('\n') {
            writeln!(writer, ": {body}")?;
        } else {
            writeln!(writer, ":")?;
            for line in body.lines() {
                writeln!(writer, "  > {}", line.trim_end())?;
            }
        }

        for att in &msg.attachments {
            writeln!(writer, "  - {}", format_markdown_attachment(att))?;
        }
    }

    writer.flush()?;
    Ok(())
}

fn write_messages_jsonl(
    path: &Path,
    messages: &[&BundleMessage],
    offset_minutes: i32,
) -> AppResult<()> {
    let mut writer = BufWriter::with_capacity(64 * 1024, File::create(path)?);
    for msg in messages {
        let rec = JsonlMessageRecord {
            msg_id: msg.msg_id,
            timestamp: msg.timestamp,
            datetime: format_timestamp_iso(msg.timestamp, offset_minutes),
            sender_id: msg.sender_id,
            sender_name: msg.sender_name.as_deref(),
            sender_username: msg.sender_username.as_deref(),
            sender_rank: msg.sender_rank.as_deref(),
            reply_to_msg_id: msg.reply_to_msg_id,
            reply_snippet: msg.reply_snippet.as_deref(),
            fwd_from: msg.fwd_from.as_deref(),
            edited_at: msg.edited_at,
            topic_id: msg.topic_id,
            topic_title: msg.topic_title.as_deref(),
            text: &msg.text,
            is_service: msg.is_service,
            service_action: msg.service_action.as_deref(),
            attachments: &msg.attachments,
        };
        serde_json::to_writer(&mut writer, &rec)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    Ok(())
}

fn write_pretty_json<T: Serialize>(path: &Path, value: &T) -> AppResult<()> {
    let mut writer = BufWriter::with_capacity(64 * 1024, File::create(path)?);
    serde_json::to_writer_pretty(&mut writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn format_markdown_attachment(att: &BundleAttachment) -> String {
    let label = att
        .original_filename
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&att.kind);
    let size_suffix = att
        .size_bytes
        .map(|b| format!(" ({})", format_byte_size(b)))
        .unwrap_or_default();

    match att.status {
        AttachmentStatus::Downloaded => {
            if let Some(rel) = &att.rel_path {
                format!("[附件: {}]({}){size_suffix}", sanitize_inline_text(label), rel)
            } else {
                format!("[附件: {}]{size_suffix}", sanitize_inline_text(label))
            }
        }
        AttachmentStatus::Skipped | AttachmentStatus::MetadataOnly => {
            let reason = att.reason.as_deref().unwrap_or("skipped");
            format!(
                "[附件已跳过: {}]{size_suffix} ({reason})",
                sanitize_inline_text(label)
            )
        }
        AttachmentStatus::Failed => {
            let reason = att.reason.as_deref().unwrap_or("download_failed");
            format!(
                "[附件下载失败: {}]{size_suffix} ({reason})",
                sanitize_inline_text(label)
            )
        }
    }
}

fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_account_label(account: &AccountSlot) -> String {
    account
        .username
        .as_deref()
        .or(account.display_name.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("account")
        .to_string()
}

fn format_speaker_label(msg: &BundleMessage, speakers: &BTreeMap<i64, SpeakerInfo>) -> String {
    let base = msg
        .sender_name
        .as_deref()
        .or_else(|| msg.sender_id.and_then(|id| speakers.get(&id).map(|s| s.name.as_str())))
        .unwrap_or("未知发言人");
    let username = msg
        .sender_username
        .as_deref()
        .or_else(|| msg.sender_id.and_then(|id| speakers.get(&id).and_then(|s| s.username.as_deref())));

    match username {
        Some(u) if !u.trim().is_empty() => {
            format!("{} (@{})", sanitize_inline_text(base), sanitize_inline_text(u))
        }
        _ => sanitize_inline_text(base),
    }
}

fn sanitize_inline_text(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ").trim().to_string()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let taken: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{taken}...")
    } else {
        taken
    }
}

fn dedup_name(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_ascii_lowercase()) {
        return base.to_string();
    }
    let mut seq = 2usize;
    loop {
        let candidate = format!("{base}_{seq}");
        if used.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
        seq += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_windows_names_and_deduplicates_media_filenames() {
        assert!(is_windows_reserved_name("CON"));
        assert!(is_windows_reserved_name("nul.txt"));
        assert_eq!(sanitize_windows_name("CON", "dialog", 32), "_CON");
        assert_eq!(sanitize_windows_name("A/B:C*D? ", "dialog", 32), "A_B_C_D");

        let mut used = HashSet::new();
        let a = sanitize_media_filename(Some("report.pdf"), 10, "bin", 64, &mut used);
        let b = sanitize_media_filename(Some("REPORT.PDF"), 10, "bin", 64, &mut used);
        assert_eq!(a, "10_report.pdf");
        assert_eq!(b, "10_REPORT_2.pdf");
    }

    #[test]
    fn writes_sorted_markdown_jsonl_manifest_and_summary() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = BundleConfig {
            run_id: "run_1".into(),
            started_at: 1_764_500_000,
            start_ts: Some(1_764_400_000),
            end_ts: Some(1_764_500_000),
            incremental: false,
            media_policy: MediaPolicy::DocumentsAndImages,
            max_file_size_mb: 50,
            export_markdown: true,
            export_jsonl: true,
            output_dir: tmp.path().to_path_buf(),
            timezone_offset_minutes: 480,
        };
        let mut writer = ExportBundleWriter::new(cfg).unwrap();
        let acc = AccountSlot {
            id: "c1:100".into(),
            client_id: "c1".into(),
            slot_index: 0,
            user_id: 100,
            dc_id: 2,
            display_name: Some("Alice".into()),
            username: Some("alice".into()),
            phone_masked: None,
            last_synced_at: None,
        };
        let dlg = DialogItem {
            account_id: acc.id.clone(),
            peer_id: -1001,
            title: "项目群".into(),
            username: None,
            chat_type: ChatType::Supergroup,
            folders: vec![],
            last_message_at: 1_764_450_000,
            last_message_preview: String::new(),
            unread_count: 0,
            synced_at: 1_764_500_000,
        };
        let layout = writer.allocate_dialog_layout(&acc, &dlg).unwrap();
        let data = BundleDialogData {
            account: acc,
            dialog: dlg,
            messages: vec![
                BundleMessage {
                    msg_id: 2,
                    timestamp: 1_764_450_020,
                    sender_id: Some(100),
                    sender_name: Some("Alice".into()),
                    sender_username: Some("alice".into()),
                    sender_rank: None,
                    reply_to_msg_id: Some(1),
                    reply_snippet: Some("第一条".into()),
                    fwd_from: None,
                    edited_at: None,
                    topic_id: None,
                    topic_title: None,
                    text: "第二条".into(),
                    is_service: false,
                    service_action: None,
                    attachments: vec![],
                },
                BundleMessage {
                    msg_id: 1,
                    timestamp: 1_764_450_010,
                    sender_id: Some(100),
                    sender_name: Some("Alice".into()),
                    sender_username: Some("alice".into()),
                    sender_rank: None,
                    reply_to_msg_id: None,
                    reply_snippet: None,
                    fwd_from: None,
                    edited_at: None,
                    topic_id: None,
                    topic_title: None,
                    text: "第一条".into(),
                    is_service: false,
                    service_action: None,
                    attachments: vec![],
                },
            ],
            speakers: BTreeMap::new(),
            attachments: vec![],
            watermark_before_msg_id: None,
            watermark_after_msg_id: Some(2),
            export_window: None,
        };
        writer.write_dialog_bundle(&layout, &data).unwrap();
        let summary_path = writer
            .finalize_summary(&ExportRunSummary {
                run_id: "run_1".into(),
                started_at: 1_764_500_000,
                finished_at: 1_764_500_010,
                output_dir: writer.bundle_root().display().to_string(),
                total_dialogs: 1,
                exported_dialogs: 1,
                failed_dialogs: 0,
                total_messages: 2,
                total_media: 0,
                status: "completed".into(),
                errors: vec![],
            })
            .unwrap();

        let md = fs::read_to_string(&layout.markdown_path).unwrap();
        assert!(md.find("第一条").unwrap() < md.find("第二条").unwrap());
        assert!(md.contains("↩ #1"));
        assert!(summary_path.exists());
        assert!(layout.manifest_path.exists());
        assert!(layout.jsonl_path.exists());
    }
}
