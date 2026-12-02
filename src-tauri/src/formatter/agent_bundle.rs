use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};

use crate::discovery::{normalize_display_path, sha256_bytes};
use crate::error::{AppError, AppResult, sanitize_error_message};
use crate::models::{AccountSlot, ChatType, DialogItem, ExportRunSummary, MediaPolicy};

/// Maximum UTF-16 code units (and Unicode scalar chars) permitted for any
/// generated export file path, staying safely below Windows `MAX_PATH` (260).
pub const MAX_SAFE_EXPORT_PATH_UNITS: usize = 239;
const MIN_MEDIA_FILENAME_UNITS: usize = 20;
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

#[derive(Debug, Clone)]
pub struct BundleDialogData {
    pub account: AccountSlot,
    pub dialog: DialogItem,
    pub messages: Vec<BundleMessage>,
    pub speakers: BTreeMap<i64, SpeakerInfo>,
    pub attachments: Vec<BundleAttachment>,
    pub watermark_before_msg_id: Option<i32>,
    pub watermark_after_msg_id: Option<i32>,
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
        assert_safe_export_path(&self.run_layout.summary_path)?;
        fs::create_dir_all(&self.run_layout.bundle_root)?;
        Ok(())
    }

    pub fn allocate_dialog_layout(
        &mut self,
        account: &AccountSlot,
        dialog: &DialogItem,
    ) -> AppResult<DialogBundleLayout> {
        self.register_account(account);

        let bundle_root_units = path_utf16_len(&self.run_layout.bundle_root);
        let tail_reserve = 1 + "media".len() + 1 + MIN_MEDIA_FILENAME_UNITS;
        let max_combined_dirs = MAX_SAFE_EXPORT_PATH_UNITS
            .saturating_sub(bundle_root_units + 2 + tail_reserve);

        let account_dir_name = if let Some(existing) = self.account_dirs.get(&account.id) {
            existing.clone()
        } else {
            let acc_budget = (max_combined_dirs / 2).clamp(8, 36);
            let raw_label = account
                .username
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or(account.display_name.as_deref())
                .unwrap_or("account");
            let uid_suffix = format!("_{}", account.user_id);
            let base_name = if acc_budget > uid_suffix.len() + 2 {
                let stem_budget = acc_budget - uid_suffix.len();
                let stem = sanitize_windows_name(raw_label, "account", stem_budget);
                sanitize_windows_name(&format!("{stem}{uid_suffix}"), "account", acc_budget)
            } else {
                sanitize_windows_name(&format!("a{}", account.user_id), "acc", acc_budget)
            };

            let candidate = disambiguate_dir_name(
                &base_name,
                &account.id,
                acc_budget,
                &mut self.used_account_dir_keys,
            );
            self.account_dirs.insert(account.id.clone(), candidate.clone());
            candidate
        };

        let remaining_chat_budget = MAX_SAFE_EXPORT_PATH_UNITS.saturating_sub(
            bundle_root_units + 1 + utf16_len(&account_dir_name) + 1 + tail_reserve,
        );
        let chat_budget = remaining_chat_budget.min(48);
        if chat_budget < 8 {
            return Err(AppError::InvalidInput(
                "output_dir path is too long for Windows MAX_PATH (< 240 chars)".to_string(),
            ));
        }

        let pid_suffix = format!("_{}", dialog.peer_id);
        let base_chat_name = if chat_budget > pid_suffix.len() + 2 {
            let stem_budget = chat_budget - pid_suffix.len();
            let stem = sanitize_windows_name(&dialog.title, "dialog", stem_budget);
            sanitize_windows_name(&format!("{stem}{pid_suffix}"), "dialog", chat_budget)
        } else {
            let short = short_hash_hex(&format!("{}:{}", account.id, dialog.peer_id), 6);
            sanitize_windows_name(&format!("c_{short}"), "chat", chat_budget)
        };

        let used_chats = self
            .used_chat_dir_keys_by_account
            .entry(account_dir_name.to_ascii_lowercase())
            .or_default();
        let chat_dir_name = disambiguate_dir_name(
            &base_chat_name,
            &format!("{}:{}", account.id, dialog.peer_id),
            chat_budget,
            used_chats,
        );

        let rel_dir = format!("{account_dir_name}/{chat_dir_name}");
        let dialog_dir = self
            .run_layout
            .bundle_root
            .join(&account_dir_name)
            .join(&chat_dir_name);
        let manifest_path = dialog_dir.join("manifest.json");
        let markdown_path = dialog_dir.join("chat.md");
        let jsonl_path = dialog_dir.join("messages.jsonl");
        let media_dir = dialog_dir.join("media");

        assert_safe_export_path(&manifest_path)?;
        assert_safe_export_path(&markdown_path)?;
        assert_safe_export_path(&jsonl_path)?;

        let media_dir_units = path_utf16_len(&media_dir);
        let media_max_units = MAX_SAFE_EXPORT_PATH_UNITS.saturating_sub(media_dir_units + 1);
        if media_max_units < MIN_MEDIA_FILENAME_UNITS {
            return Err(AppError::InvalidInput(
                "output_dir path leaves insufficient room for media filenames (< 240 chars)"
                    .to_string(),
            ));
        }

        Ok(DialogBundleLayout {
            account_dir_name,
            chat_dir_name,
            rel_dir,
            dialog_dir,
            manifest_path,
            markdown_path,
            jsonl_path,
            media_dir,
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
        self.ensure_bundle_root_dir()?;
        fs::create_dir_all(&layout.dialog_dir)?;
        fs::create_dir_all(&layout.media_dir)?;

        let mut sorted_messages: Vec<&BundleMessage> = data.messages.iter().collect();
        sorted_messages.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then_with(|| a.msg_id.cmp(&b.msg_id)));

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
        let message_count = sorted_messages.len() as u64;

        if self.config.export_markdown {
            assert_safe_export_path(&layout.markdown_path)?;
            write_chat_markdown(
                &layout.markdown_path,
                &self.config,
                &data.account,
                &data.dialog,
                &sorted_messages,
                &data.speakers,
                media_downloaded,
                media_skipped,
                media_failed,
            )?;
        }

        if self.config.export_jsonl {
            assert_safe_export_path(&layout.jsonl_path)?;
            write_messages_jsonl(&layout.jsonl_path, &sorted_messages, self.config.timezone_offset_minutes)?;
        }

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
            export_window: build_export_window(&self.config)?,
            stats: BundleDialogStats {
                message_count,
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
                markdown: self.config.export_markdown.then(|| "chat.md".to_string()),
                jsonl: self.config.export_jsonl.then(|| "messages.jsonl".to_string()),
                media_dir: "media".to_string(),
            },
            speakers: data.speakers.clone(),
            attachments: data.attachments.clone(),
        };

        assert_safe_export_path(&layout.manifest_path)?;
        write_pretty_json(&layout.manifest_path, &manifest)?;

        let entry = BundleDialogEntry {
            account_id: data.account.id.clone(),
            peer_id: data.dialog.peer_id,
            title: data.dialog.title.clone(),
            chat_type: data.dialog.chat_type,
            rel_path: layout.rel_dir.clone(),
            status: "completed".to_string(),
            message_count,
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
        let sanitized = sanitize_error_message(error);
        self.errors.push(format!(
            "{} ({}) : {}",
            dialog.title, dialog.peer_id, sanitized
        ));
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
            error: Some(sanitized),
        });
    }

    pub fn record_run_error(&mut self, error: &str) {
        self.errors.push(sanitize_error_message(error));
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

        let mut merged_errors: Vec<String> = run_summary
            .errors
            .iter()
            .map(|e| sanitize_error_message(e))
            .collect();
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

        assert_safe_export_path(&self.run_layout.summary_path)?;
        write_pretty_json(&self.run_layout.summary_path, &summary)?;
        Ok(self.run_layout.summary_path.clone())
    }
}

/// Validates `timezone_offset_minutes` (`-1439..=1439`) and allocates `<ExportRoot>/tg-export_<range>_<ts>/`.
pub fn allocate_bundle_run_layout(config: &BundleConfig) -> AppResult<BundleRunLayout> {
    if config.output_dir.as_os_str().is_empty()
        || config.output_dir.to_string_lossy().trim().is_empty()
    {
        return Err(AppError::InvalidInput(
            "output_dir cannot be empty".to_string(),
        ));
    }
    validate_timezone_offset(config.timezone_offset_minutes)?;
    if let (Some(s), Some(e)) = (config.start_ts, config.end_ts)
        && s > e
    {
        return Err(AppError::InvalidInput(format!(
            "start_ts ({s}) cannot exceed end_ts ({e})"
        )));
    }

    let normalized_root = normalize_display_path(&config.output_dir);
    let root_units = path_utf16_len(&normalized_root);

    let offset = config.timezone_offset_minutes;
    let range_part = format_range_label(config.start_ts, config.end_ts, offset);
    let ts_part = format_compact_datetime(config.started_at, offset);
    let full_run_name = sanitize_windows_name(
        &format!("tg-export_{range_part}_{ts_part}"),
        "tg-export",
        64,
    );
    let medium_run_name = sanitize_windows_name(&format!("tg-export_{ts_part}"), "tg-export", 32);
    let short_run_name = format!(
        "tge_{}",
        short_hash_hex(&format!("{}:{}", config.run_id, config.started_at), 8)
    );

    // Minimum required room after bundle_root for `/a_123456/c_123456/media/` + MIN_MEDIA_FILENAME_UNITS
    let min_dialog_tail = 1 + 8 + 1 + 8 + 1 + "media".len() + 1 + MIN_MEDIA_FILENAME_UNITS;

    let mut chosen_name = if root_units + 1 + utf16_len(&full_run_name) + min_dialog_tail
        <= MAX_SAFE_EXPORT_PATH_UNITS
    {
        full_run_name
    } else if root_units + 1 + utf16_len(&medium_run_name) + min_dialog_tail
        <= MAX_SAFE_EXPORT_PATH_UNITS
    {
        medium_run_name
    } else if root_units + 1 + utf16_len(&short_run_name) + min_dialog_tail
        <= MAX_SAFE_EXPORT_PATH_UNITS
    {
        short_run_name
    } else {
        return Err(AppError::InvalidInput(
            "output_dir path is too long for Windows MAX_PATH (< 240 chars)".to_string(),
        ));
    };

    if normalized_root.join(&chosen_name).exists() {
        let suffix = short_hash_hex(&config.run_id, 4);
        let budget = MAX_SAFE_EXPORT_PATH_UNITS
            .saturating_sub(root_units + 1 + min_dialog_tail)
            .min(68);
        chosen_name = sanitize_windows_name(&format!("{chosen_name}_{suffix}"), "tge", budget);
        let mut counter = 2usize;
        while normalized_root.join(&chosen_name).exists() {
            let disamb = format!("{chosen_name}_{counter}");
            chosen_name = sanitize_windows_name(&disamb, "tge", budget);
            counter += 1;
        }
    }

    let bundle_root = normalized_root.join(&chosen_name);
    let summary_path = bundle_root.join("summary.json");
    assert_safe_export_path(&summary_path)?;

    Ok(BundleRunLayout {
        bundle_root,
        summary_path,
        run_dir_name: chosen_name,
        timezone_label: format_utc_offset(offset),
    })
}

/// Returns `true` if `name` (or its stem before the first `.`) is a Windows reserved device name.
pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    if stem.is_empty() {
        return false;
    }
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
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

/// Sanitizes an arbitrary string into a safe Windows path component bounded by
/// `max_units` UTF-16 code units (and Unicode scalar chars).
pub fn sanitize_windows_name(raw: &str, fallback: &str, max_units: usize) -> String {
    if max_units == 0 {
        return String::new();
    }

    let hash6 = short_hash_hex(raw, 6);
    let safe_fallback = clean_fallback_stem(fallback);

    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if is_dropped_decorative_char(ch) {
            continue;
        }
        if is_illegal_windows_char(ch) {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    let trimmed = cleaned
        .trim_start_matches(' ')
        .trim_end_matches(['.', ' '])
        .to_string();

    let mut base = if trimmed.is_empty()
        || trimmed.chars().all(|c| matches!(c, '_' | '.' | ' '))
    {
        format!("{safe_fallback}_{hash6}")
    } else {
        trimmed
    };

    if is_windows_reserved_name(&base) {
        base = format!("_{base}");
    }
    base = base.trim_end_matches(['.', ' ']).to_string();

    clamp_component_with_hash(&base, &safe_fallback, &hash6, max_units)
}

/// Sanitizes a media filename while preserving its extension, isolating per-message
/// collisions when `msg_id > 0`, checking Windows reserved stems, and guaranteeing
/// uniqueness within `used_names` (case-insensitive) inside `max_units`.
pub fn sanitize_media_filename(
    raw_name: Option<&str>,
    msg_id: i32,
    default_ext: &str,
    max_units: usize,
    used_names: &mut HashSet<String>,
) -> String {
    if max_units == 0 {
        return String::new();
    }

    let clean_default_ext = sanitize_extension(default_ext);
    let raw_str = raw_name.unwrap_or("").trim();

    let (raw_stem, chosen_ext) = split_stem_and_ext(raw_str, &clean_default_ext);
    let ext_suffix = if chosen_ext.is_empty() {
        String::new()
    } else {
        format!(".{chosen_ext}")
    };
    let ext_units = utf16_len(&ext_suffix);

    let raw_for_hash = if raw_str.is_empty() {
        format!("msg_{msg_id}.{chosen_ext}")
    } else {
        format!("{msg_id}:{raw_str}")
    };

    // Path A: preserve extension whenever `max_units >= ext_units + 2` (`stem_budget >= 2`).
    if max_units >= ext_units + 2 {
        let stem_budget = max_units - ext_units;
        let combined_stem_raw = if msg_id > 0 {
            let prefix = format!("{msg_id}_");
            let sanitized_piece = sanitize_windows_name(raw_stem, "media", stem_budget);
            if sanitized_piece.starts_with(&prefix) {
                sanitized_piece
            } else {
                format!("{prefix}{sanitized_piece}")
            }
        } else {
            raw_stem.to_string()
        };

        let mut stem = sanitize_windows_name(&combined_stem_raw, "media", stem_budget);
        let mut candidate = format!("{stem}{ext_suffix}");
        if is_windows_reserved_name(&candidate) {
            let prefixed = format!("_{stem}");
            stem = sanitize_windows_name(&prefixed, "media", stem_budget);
            if is_windows_reserved_name(&format!("{stem}{ext_suffix}")) {
                let hash4 = short_hash_hex(&raw_for_hash, 4);
                stem = sanitize_windows_name(&format!("m_{hash4}"), "media", stem_budget);
            }
            candidate = format!("{stem}{ext_suffix}");
        }

        if used_names.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }

        let mut idx = 1usize;
        while let Some(next_stem) =
            build_bounded_disamb_stem(&stem, &candidate, idx, stem_budget, &ext_suffix)
        {
            let next_candidate = format!("{next_stem}{ext_suffix}");
            if used_names.insert(next_candidate.to_ascii_lowercase()) {
                return next_candidate;
            }
            idx += 1;
        }
    }

    // Path B: `max_units <= ext_units + 1` (or Path A stem keyspace exhausted):
    // disambiguate across full `max_units` without extension.
    let fallback_full = sanitize_windows_name(&raw_for_hash, "media", max_units);
    if used_names.insert(fallback_full.to_ascii_lowercase()) {
        return fallback_full;
    }

    if max_units == 1 {
        for ch in ('0'..='9').chain('a'..='z') {
            let s = ch.to_string();
            if used_names.insert(s.to_ascii_lowercase()) {
                return s;
            }
        }
        return fallback_full;
    }

    let mut idx = 1usize;
    while let Some(next_name) =
        build_bounded_disamb_stem(&fallback_full, &raw_for_hash, idx, max_units, "")
    {
        if used_names.insert(next_name.to_ascii_lowercase()) {
            return next_name;
        }
        idx += 1;
    }
    fallback_full
}

pub fn format_utc_offset(offset_minutes: i32) -> String {
    let clamped = offset_minutes.clamp(-1439, 1439);
    let sign = if clamped < 0 { '-' } else { '+' };
    let abs = clamped.abs();
    let hours = abs / 60;
    let mins = abs % 60;
    format!("UTC{sign}{hours:02}:{mins:02}")
}

pub fn format_timestamp_iso(ts: i64, offset_minutes: i32) -> String {
    match timestamp_with_offset(ts, offset_minutes) {
        Some(dt) => dt.to_rfc3339(),
        None => format!("{ts}"),
    }
}

fn validate_timezone_offset(offset_minutes: i32) -> AppResult<()> {
    if !(-1439..=1439).contains(&offset_minutes) {
        return Err(AppError::InvalidInput(format!(
            "timezone_offset_minutes ({offset_minutes}) must be within -1439..=1439"
        )));
    }
    Ok(())
}

fn timestamp_with_offset(ts: i64, offset_minutes: i32) -> Option<DateTime<FixedOffset>> {
    let offset = FixedOffset::east_opt(offset_minutes.clamp(-1439, 1439) * 60)?;
    let utc = DateTime::<Utc>::from_timestamp(ts, 0)?;
    Some(utc.with_timezone(&offset))
}

fn format_ymd(ts: i64, offset_minutes: i32) -> String {
    timestamp_with_offset(ts, offset_minutes)
        .map(|dt| dt.format("%Y%m%d").to_string())
        .unwrap_or_else(|| "unknown".to_string())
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
        .unwrap_or_else(|| format!("ts_{ts}"))
}

fn format_range_label(start_ts: Option<i64>, end_ts: Option<i64>, offset_minutes: i32) -> String {
    match (start_ts, end_ts) {
        (Some(s), Some(e)) => format!(
            "{}-{}",
            format_ymd(s, offset_minutes),
            format_ymd(e, offset_minutes)
        ),
        (Some(s), None) => format!("from-{}", format_ymd(s, offset_minutes)),
        (None, Some(e)) => format!("until-{}", format_ymd(e, offset_minutes)),
        (None, None) => "all".to_string(),
    }
}

fn build_export_window(config: &BundleConfig) -> AppResult<BundleExportWindow> {
    validate_timezone_offset(config.timezone_offset_minutes)?;
    let offset = config.timezone_offset_minutes;
    Ok(BundleExportWindow {
        start_ts: config.start_ts,
        end_ts: config.end_ts,
        start_iso: config.start_ts.map(|ts| format_timestamp_iso(ts, offset)),
        end_iso: config.end_ts.map(|ts| format_timestamp_iso(ts, offset)),
        incremental: config.incremental,
        timezone_offset_minutes: offset,
        timezone_label: format_utc_offset(offset),
    })
}

const FILE_BUF_CAPACITY: usize = 64 * 1024;

/// Writes a bundle file atomically using a short sibling temporary file and rename,
/// ensuring crashes or I/O errors never leave half-written JSON/JSONL/Markdown files
/// while staying strictly within Windows `MAX_PATH` budgets.
fn write_file_atomic<F>(path: &Path, write_fn: F) -> AppResult<()>
where
    F: FnOnce(&mut BufWriter<File>) -> AppResult<()>,
{
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_path = parent.join(".tga.tmp");
    let write_result = (|| -> AppResult<()> {
        let file = File::create(&tmp_path)?;
        let mut writer = BufWriter::with_capacity(FILE_BUF_CAPACITY, file);
        write_fn(&mut writer)?;
        writer.flush()?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if path.exists() {
        let _ = fs::remove_file(path);
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AppError::Io(err));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_chat_markdown(
    path: &Path,
    config: &BundleConfig,
    account: &AccountSlot,
    dialog: &DialogItem,
    messages: &[&BundleMessage],
    speakers: &BTreeMap<i64, SpeakerInfo>,
    media_downloaded: u64,
    media_skipped: u64,
    media_failed: u64,
) -> AppResult<()> {
    write_file_atomic(path, |writer| {
        let offset = config.timezone_offset_minutes;
        let tz_label = format_utc_offset(offset);
        let account_label = format_account_label(account);
        let range_text = match (config.start_ts, config.end_ts) {
            (Some(s), Some(e)) => format!(
                "{} ~ {}",
                format_timestamp_iso(s, offset),
                format_timestamp_iso(e, offset)
            ),
            (Some(s), None) => format!("{} ~ 至今", format_timestamp_iso(s, offset)),
            (None, Some(e)) => format!("最初 ~ {}", format_timestamp_iso(e, offset)),
            (None, None) => "全部时间".to_string(),
        };

        writeln!(writer, "# {}", sanitize_heading_line(&dialog.title))?;
        writeln!(writer)?;
        writeln!(writer, "- 会话 ID (`peer_id`): `{}`", dialog.peer_id)?;
        writeln!(writer, "- 会话类型: `{}`", dialog.chat_type)?;
        writeln!(
            writer,
            "- 所属账号: {} (`user_id`: `{}`)",
            account_label, account.user_id
        )?;
        writeln!(writer, "- 时区: `{tz_label}`")?;
        writeln!(writer, "- 时间范围: {range_text}")?;
        writeln!(writer, "- 消息总数: `{}`", messages.len())?;
        writeln!(
            writer,
            "- 媒体统计: 已下载 `{media_downloaded}` / 跳过 `{media_skipped}` / 失败 `{media_failed}`"
        )?;
        writeln!(writer)?;

        let mut current_date: Option<String> = None;
        for msg in messages {
            let date_str = format_ymd_dash(msg.timestamp, offset);
            if current_date.as_deref() != Some(date_str.as_str()) {
                writeln!(writer, "## {date_str}")?;
                writeln!(writer)?;
                current_date = Some(date_str);
            }

            let time_str = format_hms(msg.timestamp, offset);
            let speaker_label = format_speaker_label(msg, speakers);

            write!(
                writer,
                "- **#{}** [{}] **{}**",
                msg.msg_id, time_str, speaker_label
            )?;

            if let Some(title) = msg.topic_title.as_deref().filter(|s| !s.trim().is_empty()) {
                write!(writer, " [话题: {}]", sanitize_inline_text(title))?;
            } else if let Some(tid) = msg.topic_id {
                write!(writer, " [话题: #{tid}]")?;
            }

            if let Some(fwd) = msg.fwd_from.as_deref().filter(|s| !s.trim().is_empty()) {
                write!(writer, " [转发自: {}]", sanitize_inline_text(fwd))?;
            }

            if msg.edited_at.is_some() {
                write!(writer, " [已编辑]")?;
            }

            if let Some(reply_id) = msg.reply_to_msg_id {
                match msg.reply_snippet.as_deref().filter(|s| !s.trim().is_empty()) {
                    Some(snippet) => write!(
                        writer,
                        " ↩ #{reply_id} {}",
                        truncate_chars(&sanitize_inline_text(snippet), 80)
                    )?,
                    None => write!(writer, " ↩ #{reply_id}")?,
                }
            }

            let normalized_body = msg.text.replace("\r\n", "\n").replace('\r', "\n");
            let body = normalized_body.trim();
            let service_body = msg
                .service_action
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("");

            if msg.is_service && body.is_empty() {
                if !service_body.is_empty() {
                    writeln!(writer, ": [系统消息: {}]", sanitize_inline_text(service_body))?;
                } else {
                    writeln!(writer, ": [系统消息]")?;
                }
            } else if body.is_empty() {
                writeln!(writer)?;
            } else if !body.contains('\n') {
                writeln!(writer, ": {}", escape_leading_markdown_heading(body))?;
            } else {
                writeln!(writer, ":")?;
                for line in body.lines() {
                    writeln!(writer, "  > {}", line.trim_end())?;
                }
            }

            for att in &msg.attachments {
                let line = format_markdown_attachment(att);
                writeln!(writer, "  - {line}")?;
            }
        }

        Ok(())
    })
}

fn write_messages_jsonl(
    path: &Path,
    messages: &[&BundleMessage],
    timezone_offset_minutes: i32,
) -> AppResult<()> {
    write_file_atomic(path, |writer| {
        for msg in messages {
            let record = JsonlMessageRecord {
                msg_id: msg.msg_id,
                timestamp: msg.timestamp,
                datetime: format_timestamp_iso(msg.timestamp, timezone_offset_minutes),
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
            serde_json::to_writer(&mut *writer, &record)?;
            writer.write_all(b"\n")?;
        }
        Ok(())
    })
}

fn write_pretty_json<T: Serialize>(path: &Path, value: &T) -> AppResult<()> {
    write_file_atomic(path, |writer| {
        serde_json::to_writer_pretty(&mut *writer, value)?;
        writer.write_all(b"\n")?;
        Ok(())
    })
}

fn format_markdown_attachment(att: &BundleAttachment) -> String {
    let raw_display_name = att
        .original_filename
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            att.rel_path
                .as_deref()
                .and_then(|p| p.rsplit('/').next())
        })
        .unwrap_or(&att.kind);
    let kind = sanitize_inline_text(&att.kind);
    let display_name = {
        let cleaned = sanitize_inline_text(raw_display_name);
        if cleaned.is_empty() {
            kind.clone()
        } else {
            cleaned
        }
    };
    let size_text = att
        .size_bytes
        .map(format_byte_size)
        .unwrap_or_else(|| "未知大小".to_string());
    let mime_text = sanitize_inline_text(
        att.mime_type
            .as_deref()
            .unwrap_or("application/octet-stream"),
    );

    match att.status {
        AttachmentStatus::Downloaded => {
            let rel = sanitize_inline_text(att.rel_path.as_deref().unwrap_or("./media"));
            let link = if rel.starts_with("./") {
                rel
            } else {
                format!("./{rel}")
            };
            format!("[附件: {display_name}]({link}) ({size_text}, {mime_text})")
        }
        AttachmentStatus::MetadataOnly => {
            format!("[仅元数据: {kind} {display_name} ({size_text}, {mime_text})]")
        }
        AttachmentStatus::Skipped => {
            let reason = sanitize_inline_text(att.reason.as_deref().unwrap_or("skipped"));
            format!("[已跳过媒体: {kind} {display_name} - {reason}]")
        }
        AttachmentStatus::Failed => {
            let reason = sanitize_inline_text(att.reason.as_deref().unwrap_or("download_failed"));
            format!("[媒体下载失败: {kind} {display_name} - {reason}]")
        }
    }
}

fn format_byte_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn format_account_label(account: &AccountSlot) -> String {
    let clean_name = account
        .display_name
        .as_deref()
        .map(sanitize_inline_text)
        .filter(|s| !s.is_empty());
    let clean_uname = account
        .username
        .as_deref()
        .map(sanitize_inline_text)
        .filter(|s| !s.is_empty());
    match (clean_name, clean_uname) {
        (Some(name), Some(uname)) => format!("{name} (@{uname})"),
        (Some(name), None) => name,
        (None, Some(uname)) => format!("@{uname}"),
        (None, None) => format!("account_{}", account.user_id),
    }
}

fn format_speaker_label(msg: &BundleMessage, speakers: &BTreeMap<i64, SpeakerInfo>) -> String {
    let info = msg.sender_id.and_then(|id| speakers.get(&id));
    let name = msg
        .sender_name
        .as_deref()
        .or_else(|| info.map(|s| s.name.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let username = msg
        .sender_username
        .as_deref()
        .or_else(|| info.and_then(|s| s.username.as_deref()))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let base = match (name, username, msg.sender_id) {
        (Some(n), Some(u), _) => format!("{} (@{})", sanitize_inline_text(n), sanitize_inline_text(u)),
        (Some(n), None, _) => sanitize_inline_text(n),
        (None, Some(u), _) => format!("@{}", sanitize_inline_text(u)),
        (None, None, Some(id)) => format!("user_{id}"),
        (None, None, None) if msg.is_service => "系统".to_string(),
        (None, None, None) => "未知发送者".to_string(),
    };

    if let Some(rank) = msg
        .sender_rank
        .as_deref()
        .or_else(|| info.and_then(|s| s.rank.as_deref()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        format!("{base} [{}]", sanitize_inline_text(rank))
    } else {
        base
    }
}

fn sanitize_heading_line(raw: &str) -> String {
    sanitize_inline_text(raw)
}

fn sanitize_inline_text(raw: &str) -> String {
    let stripped: String = raw.chars().filter(|&c| !is_bidi_control(c)).collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn escape_leading_markdown_heading(raw: &str) -> String {
    if raw.starts_with('#') {
        format!("\\{raw}")
    } else {
        raw.to_string()
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    for (count, (idx, _)) in s.char_indices().enumerate() {
        if count == max_chars {
            let mut out = s[..idx].to_string();
            out.push('…');
            return out;
        }
    }
    s.to_string()
}

fn disambiguate_dir_name(
    base: &str,
    unique_seed: &str,
    max_units: usize,
    used_lowercase: &mut HashSet<String>,
) -> String {
    if used_lowercase.insert(base.to_ascii_lowercase()) {
        return base.to_string();
    }
    let mut idx = 1usize;
    loop {
        let hash4 = short_hash_hex(&format!("{unique_seed}:{idx}"), 4);
        let suffix = format!("_{idx}_{hash4}");
        let prefix_budget = max_units.saturating_sub(utf16_len(&suffix)).max(1);
        let prefix = truncate_utf16_clean(base, prefix_budget);
        let candidate = sanitize_windows_name(&format!("{prefix}{suffix}"), "dir", max_units);
        if used_lowercase.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
        idx += 1;
    }
}

fn encode_base36(mut n: usize) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut buf = Vec::new();
    while n > 0 {
        buf.push(DIGITS[n % 36]);
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).expect("ascii base36")
}

fn build_bounded_disamb_stem(
    stem: &str,
    seed: &str,
    idx: usize,
    budget: usize,
    ext_suffix: &str,
) -> Option<String> {
    if budget < 2 {
        return None;
    }

    let hash4 = short_hash_hex(&format!("{seed}:{idx}"), 4);
    let idx_str = idx.to_string();

    let attach_prefix = |tag: &str| -> Option<String> {
        let tag_len = tag.len();
        if tag_len > budget {
            return None;
        }
        if tag_len == budget {
            let full = format!("{tag}{ext_suffix}");
            return (!is_windows_reserved_name(&full)).then(|| tag.to_string());
        }
        let prefix_budget = budget - tag_len;
        let prefix = truncate_utf16_clean(stem, prefix_budget)
            .trim_end_matches(['.', ' '])
            .to_string();
        let prefix = if prefix.is_empty() {
            "m".to_string()
        } else {
            prefix
        };
        let cand = format!("{prefix}{tag}");
        if is_windows_reserved_name(&format!("{cand}{ext_suffix}")) {
            let safe = format!("m{tag}");
            if safe.len() <= budget && !is_windows_reserved_name(&format!("{safe}{ext_suffix}")) {
                return Some(safe);
            }
            return None;
        }
        Some(cand)
    };

    // Tier 1: _{idx}_{hash4} with optional stem prefix
    if let Some(s) = attach_prefix(&format!("_{idx_str}_{hash4}")) {
        return Some(s);
    }

    // Tier 2: compact hash _{idx}_{hash_k} for k in 3..=1
    for k in (1..=3).rev() {
        if let Some(s) = attach_prefix(&format!("_{idx_str}_{}", &hash4[..k])) {
            return Some(s);
        }
    }

    // Tier 3: m{idx} or numeric {idx}
    let m_tag = format!("m{idx_str}");
    if m_tag.len() <= budget && !is_windows_reserved_name(&format!("{m_tag}{ext_suffix}")) {
        return Some(m_tag);
    }
    if idx_str.len() <= budget && !is_windows_reserved_name(&format!("{idx_str}{ext_suffix}")) {
        return Some(idx_str);
    }

    // Tier 4: compact base36 counter
    let b36 = encode_base36(idx);
    if b36.len() <= budget {
        if !is_windows_reserved_name(&format!("{b36}{ext_suffix}")) {
            return Some(b36);
        }
        let prefixed = format!("_{b36}");
        if prefixed.len() <= budget {
            return Some(prefixed);
        }
    }

    None
}

fn clean_fallback_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !is_illegal_windows_char(c) && !is_dropped_decorative_char(c))
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ', '_']);
    if trimmed.is_empty() || is_windows_reserved_name(trimmed) {
        "item".to_string()
    } else {
        trimmed.to_string()
    }
}

fn clamp_component_with_hash(
    base: &str,
    safe_fallback: &str,
    hash6: &str,
    max_units: usize,
) -> String {
    if utf16_len(base) <= max_units && base.chars().count() <= max_units {
        return base.to_string();
    }

    if max_units <= 7 {
        let mut tiny = truncate_utf16_clean(hash6, max_units);
        if tiny.is_empty() {
            tiny.push('x');
        }
        if is_windows_reserved_name(&tiny) {
            tiny = truncate_utf16_clean(&format!("_{tiny}"), max_units);
        }
        return tiny;
    }

    let hash_suffix = format!("_{hash6}");
    let prefix_budget = max_units - utf16_len(&hash_suffix);
    let mut prefix = truncate_utf16_clean(base, prefix_budget)
        .trim_end_matches(['.', ' ', '_'])
        .to_string();

    if prefix.is_empty() {
        prefix = truncate_utf16_clean(safe_fallback, prefix_budget)
            .trim_end_matches(['.', ' ', '_'])
            .to_string();
    }

    let mut candidate = if prefix.is_empty() {
        hash6.to_string()
    } else {
        format!("{prefix}{hash_suffix}")
    };

    if is_windows_reserved_name(&candidate) {
        let reserved_budget = prefix_budget.saturating_sub(1);
        let shrunk = truncate_utf16_clean(&prefix, reserved_budget)
            .trim_end_matches(['.', ' ', '_'])
            .to_string();
        candidate = if shrunk.is_empty() {
            format!("_{hash6}")
        } else {
            format!("_{shrunk}{hash_suffix}")
        };
    }

    candidate.trim_end_matches(['.', ' ']).to_string()
}

fn split_stem_and_ext<'a>(raw: &'a str, default_ext: &'a str) -> (&'a str, String) {
    if let Some((stem, ext_part)) = raw.rsplit_once('.')
        && !stem.trim().is_empty()
    {
        let clean_ext = sanitize_extension(ext_part);
        if !clean_ext.is_empty() && clean_ext.chars().count() <= 16 {
            return (stem, clean_ext);
        }
    }
    (raw, default_ext.to_string())
}

fn sanitize_extension(raw_ext: &str) -> String {
    raw_ext
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect()
}

fn truncate_utf16_clean(s: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut used_units = 0usize;
    for (used_chars, ch) in s.chars().enumerate() {
        let ch_units = ch.len_utf16();
        if used_units + ch_units > max_units || used_chars + 1 > max_units {
            break;
        }
        out.push(ch);
        used_units += ch_units;
    }
    out
}

fn is_illegal_windows_char(ch: char) -> bool {
    matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        || ('\u{0000}'..='\u{001F}').contains(&ch)
        || ch == '\u{007F}'
}

fn is_bidi_control(ch: char) -> bool {
    matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn is_dropped_decorative_char(ch: char) -> bool {
    is_bidi_control(ch)
        || matches!(
            ch,
            '\u{1F000}'..='\u{1FAFF}'
                | '\u{2600}'..='\u{27BF}'
                | '\u{2300}'..='\u{23FF}'
                | '\u{2B00}'..='\u{2BFF}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{20E3}'
                | '\u{FEFF}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

fn short_hash_hex(input: &str, hex_len: usize) -> String {
    let digest = sha256_bytes(input.as_bytes());
    let mut out = String::with_capacity(hex_len);
    for byte in &digest {
        if out.len() >= hex_len {
            break;
        }
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out.truncate(hex_len);
    out
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn path_utf16_len(path: &Path) -> usize {
    path.to_string_lossy().encode_utf16().count()
}

fn assert_safe_export_path(path: &Path) -> AppResult<()> {
    let s = path.to_string_lossy();
    let units = s.encode_utf16().count();
    let chars = s.chars().count();
    if units > MAX_SAFE_EXPORT_PATH_UNITS || chars > MAX_SAFE_EXPORT_PATH_UNITS {
        return Err(AppError::InvalidInput(format!(
            "export path exceeds safe Windows MAX_PATH limit (< 240 units): {units} units"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_account() -> AccountSlot {
        AccountSlot {
            id: "client_demo:100001".to_string(),
            client_id: "client_demo".to_string(),
            slot_index: 0,
            user_id: 100_001,
            dc_id: 2,
            display_name: Some("Alice".to_string()),
            username: Some("alice_dev".to_string()),
            phone_masked: Some("+1000***0001".to_string()),
            last_synced_at: Some(1_700_000_000),
        }
    }

    fn sample_dialog() -> DialogItem {
        DialogItem {
            account_id: "client_demo:100001".to_string(),
            peer_id: -1_001_234_567_890,
            title: "项目讨论群 🎉 / CON?".to_string(),
            username: Some("project_sync".to_string()),
            chat_type: ChatType::Supergroup,
            folders: vec!["研发".to_string()],
            last_message_at: 1_733_050_000,
            last_message_preview: "请查看最新文档".to_string(),
            unread_count: 0,
            synced_at: 1_733_050_100,
        }
    }

    #[test]
    fn windows_reserved_names_are_detected_case_insensitively_with_extensions() {
        for reserved in [
            "CON", "con", "PrN", "AUX", "nul", "COM1", "com9", "LPT1", "lpt9", "CON.txt",
            "lpt1.tar.gz", "COM3 .log",
        ] {
            assert!(
                is_windows_reserved_name(reserved),
                "{reserved} should be detected as reserved"
            );
        }

        for allowed in ["CON1", "COM0", "LPT0", "COM10", "notes.txt", "_CON.txt", ""] {
            assert!(
                !is_windows_reserved_name(allowed),
                "{allowed} should NOT be treated as reserved"
            );
        }
    }

    #[test]
    fn sanitize_windows_name_handles_illegal_chars_cjk_emoji_and_fallbacks() {
        let illegal = sanitize_windows_name("a<b>c:d\"e/f\\g|h?i*j\x01\x1f\x7f...", "item", 64);
        assert!(!illegal.chars().any(is_illegal_windows_char));
        assert!(!illegal.ends_with(['.', ' ']));

        let cjk = sanitize_windows_name("研发同步群（第一期）", "dialog", 64);
        assert_eq!(cjk, "研发同步群（第一期）");

        let empty_fb = sanitize_windows_name("", "dialog", 64);
        let punct_fb = sanitize_windows_name("///...   ???***", "dialog", 64);
        let emoji_fb = sanitize_windows_name("🎉🚀✨", "dialog", 64);
        assert!(empty_fb.starts_with("dialog_"));
        assert!(punct_fb.starts_with("dialog_"));
        assert!(emoji_fb.starts_with("dialog_"));
        assert_ne!(empty_fb, punct_fb);
        assert_ne!(punct_fb, emoji_fb);

        let reserved = sanitize_windows_name("CON", "item", 64);
        assert_eq!(reserved, "_CON");
        let reserved_ext = sanitize_windows_name("lpt1.tar.gz", "item", 64);
        assert_eq!(reserved_ext, "_lpt1.tar.gz");

        // Post-truncation uncovering reserved stem "CON" before '.'
        let trunc_reserved = sanitize_windows_name("CON.very_long_extension_part_1234567890", "item", 16);
        assert!(!is_windows_reserved_name(&trunc_reserved));
        assert!(trunc_reserved.encode_utf16().count() <= 16);
    }

    #[test]
    fn sanitize_media_filename_preserves_extensions_and_resolves_collisions() {
        let mut used = HashSet::new();

        assert_eq!(
            sanitize_media_filename(Some("CON.txt"), 0, "bin", 64, &mut used),
            "_CON.txt"
        );
        assert_eq!(
            sanitize_media_filename(Some("lpt1.tar.gz"), 0, "bin", 64, &mut used),
            "_lpt1.tar.gz"
        );

        let first = sanitize_media_filename(Some("notes.pdf"), 101, "pdf", 64, &mut used);
        let second = sanitize_media_filename(Some("NOTES.pdf"), 101, "pdf", 64, &mut used);
        assert_eq!(first, "101_notes.pdf");
        assert_ne!(first.to_ascii_lowercase(), second.to_ascii_lowercase());
        assert!(second.ends_with(".pdf"));

        let long_name = "a".repeat(120) + ".xlsx";
        let clamped = sanitize_media_filename(Some(&long_name), 202, "bin", 28, &mut used);
        assert!(clamped.ends_with(".xlsx"));
        assert!(clamped.encode_utf16().count() <= 28);
        assert!(clamped.chars().count() <= 28);

        let unnamed = sanitize_media_filename(None, 303, "jpg", 40, &mut used);
        assert!(unnamed.starts_with("303_"));
        assert!(unnamed.ends_with(".jpg"));
    }

    #[test]
    fn deep_output_dir_clamps_paths_below_240_utf16_units_and_rejects_impossible_roots() {
        let temp = TempDir::new().expect("temp dir");
        // Build a nested output dir around ~140 chars so standard run_dir + dialog_dir + media must clamp cleanly.
        let deep_dir = temp
            .path()
            .join("level_one_directory_name")
            .join("level_two_directory_name")
            .join("level_three_directory_name")
            .join("level_four_directory_name");
        fs::create_dir_all(&deep_dir).expect("create deep dir");

        let config = BundleConfig {
            run_id: "run_deep_1".to_string(),
            started_at: 1_733_050_000,
            start_ts: Some(1_732_960_000),
            end_ts: Some(1_733_050_000),
            incremental: false,
            media_policy: MediaPolicy::DocumentsAndImages,
            max_file_size_mb: 50,
            export_markdown: true,
            export_jsonl: true,
            output_dir: deep_dir,
            timezone_offset_minutes: 480,
        };

        let mut writer = ExportBundleWriter::new(config).expect("writer");
        let acc = sample_account();
        let mut dlg = sample_dialog();
        dlg.title = "超级无敌长的项目讨论群名称测试_ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789".to_string();

        let layout = writer.allocate_dialog_layout(&acc, &dlg).expect("allocate layout");
        let mut used_media = HashSet::new();
        let media_name = sanitize_media_filename(
            Some("very_long_attachment_filename_with_many_characters_0123456789.pdf"),
            999,
            "pdf",
            layout.media_max_units,
            &mut used_media,
        );
        let media_path = layout.media_dir.join(media_name);

        for p in [
            &writer.run_layout().summary_path,
            &layout.manifest_path,
            &layout.markdown_path,
            &layout.jsonl_path,
            &media_path,
        ] {
            let s = p.to_string_lossy();
            assert!(
                s.encode_utf16().count() < 240 && s.chars().count() < 240,
                "path exceeded 240 units: {} ({})",
                s.encode_utf16().count(),
                s
            );
        }

        // Now test an impossibly deep path (> 210 chars) which must fail cleanly with InvalidInput.
        let impossible_dir = temp
            .path()
            .join("a".repeat(55))
            .join("b".repeat(55))
            .join("c".repeat(55))
            .join("d".repeat(55));
        let impossible_cfg = BundleConfig {
            output_dir: impossible_dir,
            ..writer.config().clone()
        };
        let err = ExportBundleWriter::new(impossible_cfg)
            .err()
            .expect("overlong output_dir must fail");
        assert!(matches!(err, AppError::InvalidInput(_)));
    }

    #[test]
    fn writes_complete_bundle_with_markdown_jsonl_manifest_summary_and_timezone_offsets() {
        for offset in [480, -330, 0] {
            let temp = TempDir::new().expect("temp dir");
            let config = BundleConfig {
                run_id: format!("run_tz_{offset}"),
                started_at: 1_733_050_000,
                start_ts: Some(1_732_900_000),
                end_ts: Some(1_733_100_000),
                incremental: true,
                media_policy: MediaPolicy::DocumentsAndImages,
                max_file_size_mb: 25,
                export_markdown: true,
                export_jsonl: true,
                output_dir: temp.path().to_path_buf(),
                timezone_offset_minutes: offset,
            };

            let mut writer = ExportBundleWriter::new(config).expect("writer");
            let acc = sample_account();
            let dlg = sample_dialog();
            let layout = writer.allocate_dialog_layout(&acc, &dlg).expect("dialog layout");

            let mut speakers = BTreeMap::new();
            speakers.insert(
                100_001,
                SpeakerInfo {
                    user_id: 100_001,
                    name: "Alice".to_string(),
                    username: Some("alice_dev".to_string()),
                    is_bot: false,
                    speaker_type: "user".to_string(),
                    rank: None,
                },
            );
            speakers.insert(
                100_002,
                SpeakerInfo {
                    user_id: 100_002,
                    name: "Bob".to_string(),
                    username: None,
                    is_bot: false,
                    speaker_type: "user".to_string(),
                    rank: Some("管理员".to_string()),
                },
            );

            let att1 = BundleAttachment {
                msg_id: 10,
                attachment_index: 0,
                kind: "document".to_string(),
                original_filename: Some("notes.pdf".to_string()),
                mime_type: Some("application/pdf".to_string()),
                size_bytes: Some(2048),
                status: AttachmentStatus::Downloaded,
                reason: None,
                rel_path: Some("media/10_notes.pdf".to_string()),
            };
            let att2 = BundleAttachment {
                msg_id: 20,
                attachment_index: 0,
                kind: "video".to_string(),
                original_filename: Some("demo.mp4".to_string()),
                mime_type: Some("video/mp4".to_string()),
                size_bytes: Some(40_000_000),
                status: AttachmentStatus::Skipped,
                reason: Some("exceeds_max_file_size".to_string()),
                rel_path: None,
            };

            let data = BundleDialogData {
                account: acc.clone(),
                dialog: dlg.clone(),
                // Intentionally unsorted to verify ascending chronological sorting.
                messages: vec![
                    BundleMessage {
                        msg_id: 20,
                        timestamp: 1_733_040_000,
                        sender_id: Some(100_002),
                        sender_name: Some("Bob".to_string()),
                        sender_username: None,
                        sender_rank: Some("管理员".to_string()),
                        reply_to_msg_id: Some(10),
                        reply_snippet: Some("第一条消息内容".to_string()),
                        fwd_from: Some("研发同步群".to_string()),
                        edited_at: Some(1_733_040_060),
                        topic_id: Some(5),
                        topic_title: Some("架构评审".to_string()),
                        text: "第一行\n第二行".to_string(),
                        is_service: false,
                        service_action: None,
                        attachments: vec![att2.clone()],
                    },
                    BundleMessage {
                        msg_id: 10,
                        timestamp: 1_732_950_000,
                        sender_id: Some(100_001),
                        sender_name: Some("Alice".to_string()),
                        sender_username: Some("alice_dev".to_string()),
                        sender_rank: None,
                        reply_to_msg_id: None,
                        reply_snippet: None,
                        fwd_from: None,
                        edited_at: None,
                        topic_id: None,
                        topic_title: None,
                        text: "请查收 notes.pdf".to_string(),
                        is_service: false,
                        service_action: None,
                        attachments: vec![att1.clone()],
                    },
                ],
                speakers,
                attachments: vec![att1, att2],
                watermark_before_msg_id: Some(5),
                watermark_after_msg_id: Some(20),
            };

            writer
                .write_dialog_bundle(&layout, &data)
                .expect("write dialog bundle");

            let run_summary = ExportRunSummary {
                run_id: format!("run_tz_{offset}"),
                started_at: 1_733_050_000,
                finished_at: 1_733_050_010,
                output_dir: writer.bundle_root().to_string_lossy().into_owned(),
                total_dialogs: 1,
                exported_dialogs: 1,
                failed_dialogs: 0,
                total_messages: 2,
                total_media: 1,
                status: "completed".to_string(),
                errors: Vec::new(),
            };
            let summary_path = writer.finalize_summary(&run_summary).expect("finalize summary");

            assert!(summary_path.is_file());
            assert!(layout.manifest_path.is_file());
            assert!(layout.markdown_path.is_file());
            assert!(layout.jsonl_path.is_file());
            assert!(layout.media_dir.is_dir());

            let md = fs::read_to_string(&layout.markdown_path).expect("read chat.md");
            assert!(md.contains(&format_utc_offset(offset)));
            assert!(md.contains("**#10**"));
            assert!(md.contains("**#20**"));
            assert!(md.find("**#10**").unwrap() < md.find("**#20**").unwrap());
            assert!(md.contains("[话题: 架构评审]"));
            assert!(md.contains("[转发自: 研发同步群]"));
            assert!(md.contains("[已编辑]"));
            assert!(md.contains("↩ #10 第一条消息内容"));
            assert!(md.contains("./media/10_notes.pdf"));
            assert!(md.contains("exceeds_max_file_size"));

            let jsonl = fs::read_to_string(&layout.jsonl_path).expect("read messages.jsonl");
            let lines: Vec<&str> = jsonl.lines().collect();
            assert_eq!(lines.len(), 2);
            let first_rec: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
            let second_rec: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
            assert_eq!(first_rec["msg_id"], 10);
            assert_eq!(second_rec["msg_id"], 20);

            let manifest_raw = fs::read_to_string(&layout.manifest_path).expect("read manifest");
            let manifest: BundleManifest = serde_json::from_str(&manifest_raw).unwrap();
            assert_eq!(manifest.stats.message_count, 2);
            assert_eq!(manifest.stats.media_downloaded, 1);
            assert_eq!(manifest.stats.media_skipped, 1);
            assert_eq!(manifest.files.markdown.as_deref(), Some("chat.md"));
            assert_eq!(manifest.files.jsonl.as_deref(), Some("messages.jsonl"));
        }
    }

    #[test]
    fn respects_export_markdown_and_export_jsonl_toggles() {
        for (export_md, export_jsonl) in [(true, false), (false, true), (false, false)] {
            let temp = TempDir::new().expect("temp dir");
            let config = BundleConfig {
                run_id: format!("run_toggle_{export_md}_{export_jsonl}"),
                started_at: 1_733_050_000,
                start_ts: None,
                end_ts: None,
                incremental: false,
                media_policy: MediaPolicy::MetadataOnly,
                max_file_size_mb: 0,
                export_markdown: export_md,
                export_jsonl,
                output_dir: temp.path().to_path_buf(),
                timezone_offset_minutes: 0,
            };
            let mut writer = ExportBundleWriter::new(config).expect("writer");
            let acc = sample_account();
            let dlg = sample_dialog();
            let layout = writer.allocate_dialog_layout(&acc, &dlg).expect("layout");
            let data = BundleDialogData {
                account: acc,
                dialog: dlg,
                messages: Vec::new(),
                speakers: BTreeMap::new(),
                attachments: Vec::new(),
                watermark_before_msg_id: None,
                watermark_after_msg_id: None,
            };
            writer.write_dialog_bundle(&layout, &data).expect("write");

            assert_eq!(layout.markdown_path.exists(), export_md);
            assert_eq!(layout.jsonl_path.exists(), export_jsonl);
            assert!(layout.manifest_path.is_file());

            let manifest: BundleManifest =
                serde_json::from_str(&fs::read_to_string(&layout.manifest_path).unwrap()).unwrap();
            assert_eq!(manifest.files.markdown.is_some(), export_md);
            assert_eq!(manifest.files.jsonl.is_some(), export_jsonl);
        }
    }

    #[test]
    fn sanitize_media_filename_enforces_tight_budgets_uniqueness_and_non_reserved() {
        // Case 1: max_units = 12 with .xlsx and reserved stem collision
        let mut used_12 = HashSet::new();
        let mut outputs_12 = Vec::new();
        outputs_12.push(sanitize_media_filename(Some("con.xlsx"), 0, "bin", 12, &mut used_12));
        for _ in 0..30 {
            outputs_12.push(sanitize_media_filename(
                Some("con.xlsx"),
                0,
                "bin",
                12,
                &mut used_12,
            ));
        }
        for _ in 0..30 {
            outputs_12.push(sanitize_media_filename(
                Some("same_name.xlsx"),
                1000,
                "xlsx",
                12,
                &mut used_12,
            ));
        }
        let unique_12: HashSet<String> =
            outputs_12.iter().map(|s| s.to_ascii_lowercase()).collect();
        assert_eq!(unique_12.len(), outputs_12.len());
        for name in &outputs_12 {
            assert!(name.encode_utf16().count() <= 12, "exceeded 12 utf16: {name}");
            assert!(name.chars().count() <= 12, "exceeded 12 chars: {name}");
            assert!(!is_windows_reserved_name(name), "reserved name: {name}");
            assert!(!name.ends_with(['.', ' ']), "bad trailing char: {name}");
        }

        // Case 2: max_units = 20 with 16-char extension (.tar_long_ext123 -> ext_units = 17, stem_budget = 3)
        let mut used_20 = HashSet::new();
        let mut outputs_20 = Vec::new();
        for _ in 0..25 {
            outputs_20.push(sanitize_media_filename(
                Some("archive.tar_long_ext123"),
                42,
                "bin",
                20,
                &mut used_20,
            ));
        }
        let unique_20: HashSet<String> =
            outputs_20.iter().map(|s| s.to_ascii_lowercase()).collect();
        assert_eq!(unique_20.len(), outputs_20.len());
        for name in &outputs_20 {
            assert!(name.encode_utf16().count() <= 20, "exceeded 20 utf16: {name}");
            assert!(name.chars().count() <= 20, "exceeded 20 chars: {name}");
            assert!(!is_windows_reserved_name(name), "reserved name: {name}");
        }

        // Case 3: max_units <= ext_units + 1 collisions (max_units = 5 with .xlsx)
        let mut used_narrow = HashSet::new();
        let mut outputs_narrow = Vec::new();
        for _ in 0..20 {
            outputs_narrow.push(sanitize_media_filename(
                Some("report.xlsx"),
                1,
                "xlsx",
                5,
                &mut used_narrow,
            ));
        }
        let unique_narrow: HashSet<String> = outputs_narrow
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
        assert_eq!(unique_narrow.len(), outputs_narrow.len());
        for name in &outputs_narrow {
            assert!(name.encode_utf16().count() <= 5, "exceeded 5: {name}");
            assert!(!is_windows_reserved_name(name), "reserved: {name}");
        }

        // Case 4: max_units = 1..=3
        for budget in 1usize..=3 {
            let mut used_tiny = HashSet::new();
            let mut outs = Vec::new();
            let count = if budget == 1 { 15 } else { 25 };
            for _ in 0..count {
                outs.push(sanitize_media_filename(
                    Some("notes.pdf"),
                    7,
                    "pdf",
                    budget,
                    &mut used_tiny,
                ));
            }
            let uniq: HashSet<String> = outs.iter().map(|s| s.to_ascii_lowercase()).collect();
            assert_eq!(uniq.len(), outs.len(), "duplicate in budget={budget}");
            for name in &outs {
                assert!(name.encode_utf16().count() <= budget);
                assert!(name.chars().count() <= budget);
                assert!(!is_windows_reserved_name(name));
            }
        }
    }

    #[test]
    fn chat_markdown_sanitizes_account_labels_attachments_and_strips_bidi_controls() {
        let temp = TempDir::new().expect("temp dir");
        let config = BundleConfig {
            run_id: "run_hygiene".to_string(),
            started_at: 1_733_050_000,
            start_ts: None,
            end_ts: None,
            incremental: false,
            media_policy: MediaPolicy::All,
            max_file_size_mb: 50,
            export_markdown: true,
            export_jsonl: false,
            output_dir: temp.path().to_path_buf(),
            timezone_offset_minutes: 480,
        };

        let mut writer = ExportBundleWriter::new(config).expect("writer");
        let mut acc = sample_account();
        acc.display_name = Some("Alice\n## 2099-01-01 INJECTED_ACC\u{202E}".to_string());
        acc.username = Some("alice\n## 2099-01-02".to_string());

        let mut dlg = sample_dialog();
        dlg.title = "项目讨论\u{202E}群 🎉".to_string();

        let layout = writer.allocate_dialog_layout(&acc, &dlg).expect("layout");
        let att = BundleAttachment {
            msg_id: 1,
            attachment_index: 0,
            kind: "document".to_string(),
            original_filename: Some("notes\n## 2099-01-03.pdf\u{2066}".to_string()),
            mime_type: Some("application/pdf\n## 2099-01-04".to_string()),
            size_bytes: Some(128),
            status: AttachmentStatus::MetadataOnly,
            reason: None,
            rel_path: None,
        };
        let data = BundleDialogData {
            account: acc,
            dialog: dlg,
            messages: vec![BundleMessage {
                msg_id: 1,
                timestamp: 1_733_000_000,
                sender_id: Some(100_001),
                sender_name: Some("Alice\u{202E}".to_string()),
                sender_username: Some("alice_dev".to_string()),
                sender_rank: None,
                reply_to_msg_id: None,
                reply_snippet: None,
                fwd_from: None,
                edited_at: None,
                topic_id: None,
                topic_title: None,
                text: "正常文本".to_string(),
                is_service: false,
                service_action: None,
                attachments: vec![att.clone()],
            }],
            speakers: BTreeMap::new(),
            attachments: vec![att],
            watermark_before_msg_id: None,
            watermark_after_msg_id: Some(1),
        };
        writer.write_dialog_bundle(&layout, &data).expect("write");

        let md = fs::read_to_string(&layout.markdown_path).expect("read chat.md");
        let headings: Vec<&str> = md.lines().filter(|l| l.starts_with("## ")).collect();
        assert_eq!(headings, vec!["## 2024-12-01"]);
        for bidi in [
            '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}',
            '\u{2068}', '\u{2069}',
        ] {
            assert!(!md.contains(bidi), "markdown leaked bidi {bidi:?}");
        }

        // Bidi stripping in sanitize_windows_name and sanitize_media_filename
        let win_clean = sanitize_windows_name("doc\u{202E}gpj.exe\u{2066}\u{2069}", "item", 64);
        assert!(!win_clean.chars().any(is_bidi_control));
        let mut used = HashSet::new();
        let media_clean = sanitize_media_filename(
            Some("report\u{202E}fdp.exe"),
            10,
            "bin",
            64,
            &mut used,
        );
        assert!(!media_clean.chars().any(is_bidi_control));
    }

    #[test]
    fn chat_markdown_normalizes_bare_cr_and_crlf_without_raw_cr_leakage() {
        let temp = TempDir::new().expect("temp dir");
        let config = BundleConfig {
            run_id: "run_cr_norm".to_string(),
            started_at: 1_733_050_000,
            start_ts: None,
            end_ts: None,
            incremental: false,
            media_policy: MediaPolicy::MetadataOnly,
            max_file_size_mb: 0,
            export_markdown: true,
            export_jsonl: false,
            output_dir: temp.path().to_path_buf(),
            timezone_offset_minutes: 480,
        };

        let mut writer = ExportBundleWriter::new(config).expect("writer");
        let acc = sample_account();
        let dlg = sample_dialog();
        let layout = writer.allocate_dialog_layout(&acc, &dlg).expect("layout");

        let mk_msg = |msg_id: i32, ts: i64, text: &str| BundleMessage {
            msg_id,
            timestamp: ts,
            sender_id: Some(100_001),
            sender_name: Some("Alice".to_string()),
            sender_username: Some("alice_dev".to_string()),
            sender_rank: None,
            reply_to_msg_id: None,
            reply_snippet: None,
            fwd_from: None,
            edited_at: None,
            topic_id: None,
            topic_title: None,
            text: text.to_string(),
            is_service: false,
            service_action: None,
            attachments: Vec::new(),
        };

        let data = BundleDialogData {
            account: acc,
            dialog: dlg,
            messages: vec![
                mk_msg(1, 1_733_000_000, "alpha\r# Heading"),
                mk_msg(2, 1_733_000_010, "line1\nline2\rline3"),
                mk_msg(3, 1_733_000_020, "win1\r\nwin2\r\n# Fake"),
                mk_msg(4, 1_733_000_030, "# SingleHeading\r"),
            ],
            speakers: BTreeMap::new(),
            attachments: Vec::new(),
            watermark_before_msg_id: None,
            watermark_after_msg_id: Some(4),
        };
        writer.write_dialog_bundle(&layout, &data).expect("write bundle");

        let raw_bytes = fs::read(&layout.markdown_path).expect("read chat.md bytes");
        assert!(
            !raw_bytes.contains(&b'\r'),
            "chat.md must contain zero raw CR bytes"
        );

        let md = String::from_utf8(raw_bytes).expect("utf8");
        assert!(md.contains("  > alpha\n  > # Heading\n"), "md={md}");
        assert!(
            md.contains("  > line1\n  > line2\n  > line3\n"),
            "md={md}"
        );
        assert!(
            md.contains("  > win1\n  > win2\n  > # Fake\n"),
            "md={md}"
        );
        assert!(md.contains(": \\# SingleHeading\n"), "md={md}");
        assert!(
            !md.lines().any(|line| line.starts_with("# Heading") || line.starts_with("# Fake")),
            "normalized heading must stay inside blockquote"
        );
    }
}
