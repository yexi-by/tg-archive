use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use grammers_client::message::Message;
use grammers_client::peer::{Dialog, Peer};
use grammers_mtsender::InvocationError;
use grammers_session::types::PeerId;
use grammers_tl_types as tl;
use tokio_util::sync::CancellationToken;

use crate::db::{CachedDialogRecord, Store};
use crate::discovery::{AcquireOptions, ProcessGuard, resolve_roaming_appdata_dir};
use crate::error::{AppError, AppResult, sanitize_error_message};
use crate::models::{
    AccountSlot, ChatType, ClientWithAccounts, DialogItem, SyncDialogsRequest, SyncProgressEvent,
};

use super::client_factory::{
    SessionConnectOptions, TelegramSessionHandle, connect_from_session, run_cancellable,
};
use super::tdata_bridge::{PasscodeVault, load_tdata_sessions};

const MAX_ARCHIVE_DIALOGS_LIMIT: i32 = 100;
const MAX_FLOOD_WAIT_RETRY_SECS: u64 = 30;
const MAX_FLOOD_WAIT_ATTEMPTS: usize = 3;
const PREVIEW_MAX_CHARS: usize = 120;
const EARLY_STOP_CONSECUTIVE_OLDER: usize = 20;

/// Tracks consecutive non-pinned dialogs older than `start_ts` so dialog pagination
/// can terminate safely once past the active time window without missing pinned dialogs
/// or minor server-side timestamp jitter.
#[derive(Debug, Clone, Copy)]
pub struct NonPinnedEarlyStop {
    start_ts: Option<i64>,
    threshold: usize,
    consecutive_older: usize,
}

impl NonPinnedEarlyStop {
    pub fn new(start_ts: Option<i64>, threshold: usize) -> Self {
        Self {
            start_ts,
            threshold: threshold.max(1),
            consecutive_older: 0,
        }
    }

    /// Observes a single dialog and returns `true` when pagination should stop early.
    pub fn observe(&mut self, is_pinned: bool, last_msg_ts: i64) -> bool {
        let Some(bound) = self.start_ts else {
            return false;
        };
        if is_pinned || last_msg_ts <= 0 {
            return false;
        }
        if last_msg_ts < bound {
            self.consecutive_older += 1;
            self.consecutive_older >= self.threshold
        } else {
            self.consecutive_older = 0;
            false
        }
    }
}

fn is_dialog_pinned(raw: &tl::enums::Dialog) -> bool {
    matches!(raw, tl::enums::Dialog::Dialog(d) if d.pinned)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PruningDecision {
    Exclude,
    Include,
    ProbeBoundary,
}

/// Pure Stage 1-3 classification for bounded `[start_ts, end_ts]` windows.
pub fn classify_dialog_stage(last_msg_ts: i64, start_ts: i64, end_ts: i64) -> PruningDecision {
    if start_ts > end_ts {
        return PruningDecision::Exclude;
    }
    if last_msg_ts <= 0 || last_msg_ts < start_ts {
        PruningDecision::Exclude
    } else if last_msg_ts <= end_ts {
        PruningDecision::Include
    } else {
        PruningDecision::ProbeBoundary
    }
}

/// Optional-bound Stage 1-3 classification. Validates `start_ts <= end_ts` when both are set.
pub fn classify_dialog_stage_opt(
    last_msg_ts: i64,
    start_ts: Option<i64>,
    end_ts: Option<i64>,
) -> AppResult<PruningDecision> {
    if let (Some(s), Some(e)) = (start_ts, end_ts)
        && s > e
    {
        return Err(AppError::InvalidInput(format!(
            "start_ts ({s}) cannot exceed end_ts ({e})"
        )));
    }

    if let Some(s) = start_ts
        && (last_msg_ts <= 0 || last_msg_ts < s)
    {
        return Ok(PruningDecision::Exclude);
    }

    if let Some(e) = end_ts
        && last_msg_ts > e
    {
        return Ok(PruningDecision::ProbeBoundary);
    }

    Ok(PruningDecision::Include)
}

/// Evaluates minimal `GetHistory(offset_date = end_ts + 1, limit = 1)` timestamps.
pub fn evaluate_boundary_probe(probe_msg_dates: &[i64], start_ts: i64, end_ts: i64) -> bool {
    if start_ts > end_ts {
        return false;
    }
    probe_msg_dates
        .iter()
        .copied()
        .filter(|&d| d > 0 && d <= end_ts)
        .max()
        .is_some_and(|newest| newest >= start_ts)
}

/// Optional-bound variant of [`evaluate_boundary_probe`] returning the newest
/// in-window message timestamp when a boundary probe succeeds.
pub fn find_boundary_probe_match_ts(
    probe_msg_dates: &[i64],
    start_ts: Option<i64>,
    end_ts: Option<i64>,
) -> Option<i64> {
    if let (Some(s), Some(e)) = (start_ts, end_ts)
        && s > e
    {
        return None;
    }
    probe_msg_dates
        .iter()
        .copied()
        .filter(|&d| d > 0 && end_ts.is_none_or(|e| d <= e))
        .max()
        .filter(|&newest| start_ts.is_none_or(|s| newest >= s))
}

/// Optional-bound variant of [`evaluate_boundary_probe`].
pub fn evaluate_boundary_probe_opt(
    probe_msg_dates: &[i64],
    start_ts: Option<i64>,
    end_ts: Option<i64>,
) -> bool {
    find_boundary_probe_match_ts(probe_msg_dates, start_ts, end_ts).is_some()
}

/// Computes `messages.getHistory` `offset_date` safely.
///
/// In Telegram MTProto, `offset_date == 0` means "unbounded from newest".
/// Negative `end_ts` values cannot contain positive Unix-timestamp messages and short-circuit to `None`.
pub fn compute_boundary_probe_offset_date(end_ts: i64) -> Option<i32> {
    if end_ts < 0 {
        return None;
    }
    let clamped = end_ts.saturating_add(1).clamp(1, i64::from(i32::MAX));
    i32::try_from(clamped).ok()
}

/// Classifies a `grammers_client::peer::Peer` into one of the 5 `ChatType` variants
/// and returns its primary non-empty `@username` (without `@`).
pub fn classify_peer_chat_type(peer: &Peer) -> (ChatType, Option<String>) {
    let username = peer
        .username()
        .filter(|u| !u.is_empty())
        .or_else(|| peer.usernames().into_iter().find(|u| !u.is_empty()))
        .map(str::to_string);

    let chat_type = match peer {
        Peer::User(_) => ChatType::DirectMessage,
        Peer::Group(group) => match &group.raw {
            tl::enums::Chat::Empty(_)
            | tl::enums::Chat::Chat(_)
            | tl::enums::Chat::Forbidden(_) => ChatType::BasicGroup,
            tl::enums::Chat::Channel(_) => {
                if username.is_some() {
                    ChatType::Supergroup
                } else {
                    ChatType::PrivateGroup
                }
            }
            tl::enums::Chat::ChannelForbidden(_)
            | tl::enums::Chat::Community(_)
            | tl::enums::Chat::CommunityForbidden(_) => ChatType::PrivateGroup,
        },
        Peer::Channel(_) => ChatType::Channel,
        Peer::Community(_) => ChatType::PrivateGroup,
    };

    (chat_type, username)
}

fn classify_raw_chat(chat: &tl::enums::Chat) -> (ChatType, Option<String>, String) {
    match chat {
        tl::enums::Chat::Empty(c) => (ChatType::BasicGroup, None, format!("Group {}", c.id)),
        tl::enums::Chat::Chat(c) => (ChatType::BasicGroup, None, c.title.clone()),
        tl::enums::Chat::Forbidden(c) => (ChatType::BasicGroup, None, c.title.clone()),
        tl::enums::Chat::Channel(c) => {
            let username = c
                .username
                .as_deref()
                .filter(|u| !u.is_empty())
                .or_else(|| {
                    c.usernames
                        .as_deref()
                        .and_then(|list| list.iter().find_map(|u| match u {
                            tl::enums::Username::Username(item) if !item.username.is_empty() => {
                                Some(item.username.as_str())
                            }
                            _ => None,
                        }))
                })
                .map(str::to_string);
            let chat_type = if c.broadcast {
                ChatType::Channel
            } else if username.is_some() {
                ChatType::Supergroup
            } else {
                ChatType::PrivateGroup
            };
            (chat_type, username, c.title.clone())
        }
        tl::enums::Chat::ChannelForbidden(c) => {
            let chat_type = if c.broadcast {
                ChatType::Channel
            } else {
                ChatType::PrivateGroup
            };
            (chat_type, None, c.title.clone())
        }
        tl::enums::Chat::Community(c) => (ChatType::PrivateGroup, None, c.title.clone()),
        tl::enums::Chat::CommunityForbidden(c) => (ChatType::PrivateGroup, None, c.title.clone()),
    }
}

/// Converts a `tl::enums::InputPeer` to a Bot API dialog ID without panicking on `InputPeer::Empty`.
pub fn input_peer_to_bot_api_id(
    input_peer: &tl::enums::InputPeer,
    self_user_id: i64,
) -> Option<i64> {
    match input_peer {
        tl::enums::InputPeer::Empty => None,
        tl::enums::InputPeer::PeerSelf => (self_user_id > 0).then_some(self_user_id),
        tl::enums::InputPeer::User(u) => PeerId::user(u.user_id).and_then(PeerId::bot_api_dialog_id),
        tl::enums::InputPeer::UserFromMessage(u) => {
            PeerId::user(u.user_id).and_then(PeerId::bot_api_dialog_id)
        }
        tl::enums::InputPeer::Chat(c) => PeerId::chat(c.chat_id).and_then(PeerId::bot_api_dialog_id),
        tl::enums::InputPeer::Channel(c) => {
            PeerId::channel(c.channel_id).and_then(PeerId::bot_api_dialog_id)
        }
        tl::enums::InputPeer::ChannelFromMessage(c) => {
            PeerId::channel(c.channel_id).and_then(PeerId::bot_api_dialog_id)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSpec {
    pub id: i32,
    pub title: String,
    pub contacts: bool,
    pub non_contacts: bool,
    pub groups: bool,
    pub broadcasts: bool,
    pub bots: bool,
    pub exclude_muted: bool,
    pub exclude_read: bool,
    pub exclude_archived: bool,
    pub pinned_peers: HashSet<i64>,
    pub include_peers: HashSet<i64>,
    pub exclude_peers: HashSet<i64>,
    pub is_chatlist: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogMetadataForFolder {
    pub peer_id: i64,
    pub chat_type: ChatType,
    pub is_contact: bool,
    pub is_bot: bool,
    pub is_muted: bool,
    pub is_read: bool,
    pub is_archived: bool,
}

impl FolderSpec {
    pub fn from_tl(filter: &tl::enums::DialogFilter, self_user_id: i64) -> Option<Self> {
        match filter {
            tl::enums::DialogFilter::Default => None,
            tl::enums::DialogFilter::Filter(f) => {
                let title = extract_text_with_entities(&f.title).trim().to_string();
                if title.is_empty() {
                    return None;
                }
                let pinned_peers = f
                    .pinned_peers
                    .iter()
                    .filter_map(|p| input_peer_to_bot_api_id(p, self_user_id))
                    .collect();
                let include_peers = f
                    .include_peers
                    .iter()
                    .filter_map(|p| input_peer_to_bot_api_id(p, self_user_id))
                    .collect();
                let exclude_peers = f
                    .exclude_peers
                    .iter()
                    .filter_map(|p| input_peer_to_bot_api_id(p, self_user_id))
                    .collect();

                Some(Self {
                    id: f.id,
                    title,
                    contacts: f.contacts,
                    non_contacts: f.non_contacts,
                    groups: f.groups,
                    broadcasts: f.broadcasts,
                    bots: f.bots,
                    exclude_muted: f.exclude_muted,
                    exclude_read: f.exclude_read,
                    exclude_archived: f.exclude_archived,
                    pinned_peers,
                    include_peers,
                    exclude_peers,
                    is_chatlist: false,
                })
            }
            tl::enums::DialogFilter::Chatlist(c) => {
                let title = extract_text_with_entities(&c.title).trim().to_string();
                if title.is_empty() {
                    return None;
                }
                let pinned_peers = c
                    .pinned_peers
                    .iter()
                    .filter_map(|p| input_peer_to_bot_api_id(p, self_user_id))
                    .collect();
                let include_peers = c
                    .include_peers
                    .iter()
                    .filter_map(|p| input_peer_to_bot_api_id(p, self_user_id))
                    .collect();

                Some(Self {
                    id: c.id,
                    title,
                    contacts: false,
                    non_contacts: false,
                    groups: false,
                    broadcasts: false,
                    bots: false,
                    exclude_muted: false,
                    exclude_read: false,
                    exclude_archived: false,
                    pinned_peers,
                    include_peers,
                    exclude_peers: HashSet::new(),
                    is_chatlist: true,
                })
            }
        }
    }

    pub fn matches(&self, meta: &DialogMetadataForFolder) -> bool {
        if self.exclude_peers.contains(&meta.peer_id) {
            return false;
        }
        if self.pinned_peers.contains(&meta.peer_id) || self.include_peers.contains(&meta.peer_id) {
            return true;
        }
        if self.is_chatlist {
            return false;
        }
        if (self.exclude_muted && meta.is_muted)
            || (self.exclude_read && meta.is_read)
            || (self.exclude_archived && meta.is_archived)
        {
            return false;
        }

        match meta.chat_type {
            ChatType::DirectMessage => {
                if meta.is_bot {
                    self.bots
                } else if meta.is_contact {
                    self.contacts
                } else {
                    self.non_contacts
                }
            }
            ChatType::BasicGroup | ChatType::PrivateGroup | ChatType::Supergroup => self.groups,
            ChatType::Channel => self.broadcasts,
        }
    }
}

fn extract_text_with_entities(t: &tl::enums::TextWithEntities) -> &str {
    match t {
        tl::enums::TextWithEntities::Entities(inner) => &inner.text,
    }
}

pub fn match_dialog_folders(
    folders: &[FolderSpec],
    meta: &DialogMetadataForFolder,
) -> Vec<String> {
    let mut matched = Vec::new();
    let mut seen = HashSet::new();
    for folder in folders {
        let title = folder.title.trim();
        if !title.is_empty() && folder.matches(meta) && seen.insert(title.to_string()) {
            matched.push(title.to_string());
        }
    }
    matched
}

/// Deduplicates dialogs by `(account_id, peer_id)` before `Store::replace_account_dialogs`.
pub fn deduplicate_dialogs_by_peer(dialogs: Vec<DialogItem>) -> Vec<DialogItem> {
    let records = dialogs
        .into_iter()
        .map(|item| CachedDialogRecord {
            item,
            probed_message_at: None,
        })
        .collect();
    deduplicate_cached_dialogs_by_peer(records)
        .into_iter()
        .map(|rec| rec.item)
        .collect()
}

/// Deduplicates synced dialog records by `(account_id, peer_id)` while preserving
/// any boundary-probed in-window message timestamp.
pub fn deduplicate_cached_dialogs_by_peer(
    dialogs: Vec<CachedDialogRecord>,
) -> Vec<CachedDialogRecord> {
    let mut by_key: HashMap<(String, i64), CachedDialogRecord> =
        HashMap::with_capacity(dialogs.len());

    for record in dialogs {
        let key = (record.item.account_id.clone(), record.item.peer_id);
        match by_key.get_mut(&key) {
            Some(existing) => {
                let mut seen_folders: HashSet<String> =
                    existing.item.folders.iter().cloned().collect();
                for f in &record.item.folders {
                    let trimmed = f.trim();
                    if !trimmed.is_empty() && seen_folders.insert(trimmed.to_string()) {
                        existing.item.folders.push(trimmed.to_string());
                    }
                }
                existing.item.unread_count =
                    existing.item.unread_count.max(record.item.unread_count);
                let merged_probe = match (existing.probed_message_at, record.probed_message_at) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                if record.item.last_message_at > existing.item.last_message_at
                    || (record.item.last_message_at == existing.item.last_message_at
                        && record.item.synced_at > existing.item.synced_at)
                {
                    let merged_folders = std::mem::take(&mut existing.item.folders);
                    let max_unread = existing.item.unread_count;
                    existing.item = record.item;
                    existing.item.folders = merged_folders;
                    existing.item.unread_count = max_unread;
                }
                existing.probed_message_at = merged_probe;
            }
            None => {
                by_key.insert(key, record);
            }
        }
    }

    let mut out: Vec<CachedDialogRecord> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        b.item
            .last_message_at
            .cmp(&a.item.last_message_at)
            .then_with(|| a.item.peer_id.cmp(&b.item.peer_id))
            .then_with(|| a.item.account_id.cmp(&b.item.account_id))
    });
    out
}

/// Masks phone numbers so raw phone numbers are never stored in SQLite or sent to UI.
pub fn mask_phone_number(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_plus = trimmed.starts_with('+');
    let digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let prefix = if has_plus { "+" } else { "" };
    if digits.len() <= 4 {
        return Some(format!("{prefix}***{digits}"));
    }
    if digits.len() <= 7 {
        let tail = &digits[digits.len() - 4..];
        return Some(format!("{prefix}***{tail}"));
    }
    let head_len = if digits.len() >= 10 { 4 } else { 3 };
    let head = &digits[..head_len];
    let tail = &digits[digits.len() - 4..];
    Some(format!("{prefix}{head}***{tail}"))
}

pub fn format_last_message_preview(msg: Option<&Message>) -> String {
    let Some(message) = msg else {
        return String::new();
    };
    let text = normalize_preview_whitespace(message.text());
    if !text.is_empty() {
        return truncate_chars(&text, PREVIEW_MAX_CHARS);
    }
    if message.media().is_some() {
        return "[媒体消息]".to_string();
    }
    if message.action().is_some() {
        return "[系统消息]".to_string();
    }
    String::new()
}

pub fn format_raw_message_preview(msg: Option<&tl::enums::Message>) -> String {
    match msg {
        None | Some(tl::enums::Message::Empty(_)) => String::new(),
        Some(tl::enums::Message::Service(_)) => "[系统消息]".to_string(),
        Some(tl::enums::Message::Message(m)) => {
            let text = normalize_preview_whitespace(&m.message);
            if !text.is_empty() {
                truncate_chars(&text, PREVIEW_MAX_CHARS)
            } else if m.media.is_some() {
                "[媒体消息]".to_string()
            } else {
                String::new()
            }
        }
    }
}

fn normalize_preview_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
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

pub trait SyncProgressSink: Send + Sync {
    fn emit(&self, event: SyncProgressEvent);
}

#[derive(Debug, Default)]
pub struct NoopProgressSink;

impl SyncProgressSink for NoopProgressSink {
    fn emit(&self, _event: SyncProgressEvent) {}
}

#[derive(Debug, Default)]
pub struct VecProgressSink {
    events: Mutex<Vec<SyncProgressEvent>>,
}

impl VecProgressSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take_events(&self) -> Vec<SyncProgressEvent> {
        let mut guard = self
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *guard)
    }
}

impl SyncProgressSink for VecProgressSink {
    fn emit(&self, event: SyncProgressEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
    }
}

pub struct TauriChannelProgressSink(pub tauri::ipc::Channel<SyncProgressEvent>);

impl SyncProgressSink for TauriChannelProgressSink {
    fn emit(&self, event: SyncProgressEvent) {
        let _ = self.0.send(event);
    }
}

pub fn build_sync_acquire_options(
    client: &ClientWithAccounts,
    force_close: bool,
) -> AcquireOptions {
    AcquireOptions {
        client_id: client.id.clone(),
        tdata_path: PathBuf::from(&client.tdata_path),
        auto_restart: client.auto_restart_client,
        force_close,
        fallback_exe_path: client.exe_path.as_deref().map(PathBuf::from),
        fallback_launch_args: client.launch_args.clone(),
        appdata_dir: resolve_roaming_appdata_dir(),
    }
}

/// Synchronizes live dialogs & profiles for the requested client and account slots.
///
/// Order of operations:
/// 1. Validate date bounds (`start_ts <= end_ts`).
/// 2. Unlock `tdata` in memory BEFORE acquiring `ClientSessionLease` (fail fast on passcode error).
/// 3. Acquire `ClientSessionLease` (closes only matching running client if configured/confirmed).
/// 4. Connect each target account slot, sync `get_me()`, `GetDialogFilters`, and dialogs with
///    three-stage pruning (`< start_ts`, `[start_ts, end_ts]`, `> end_ts` `GetHistory` probe).
/// 5. Persist deduplicated dialogs and refreshed `AccountSlot` profile to SQLite.
/// 6. Always shut down `TelegramSessionHandle` and release `ClientSessionLease`.
pub async fn sync_client_active_dialogs(
    store: &Store,
    client: &ClientWithAccounts,
    passcode_vault: &PasscodeVault,
    process_guard: &ProcessGuard,
    req: &SyncDialogsRequest,
    sink: &dyn SyncProgressSink,
    cancel: CancellationToken,
) -> AppResult<Vec<DialogItem>> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    if let (Some(s), Some(e)) = (req.start_ts, req.end_ts)
        && s > e
    {
        return Err(AppError::InvalidInput(format!(
            "start_ts ({s}) cannot exceed end_ts ({e})"
        )));
    }

    let passcode = passcode_vault.get_passcode(&client.id);
    let sessions = load_tdata_sessions(
        &client.id,
        Path::new(&client.tdata_path),
        passcode.as_deref().map(String::as_str),
    )?;

    let target_sessions: Vec<_> = if req.account_ids.is_empty() {
        sessions
    } else {
        let requested: HashSet<&str> = req.account_ids.iter().map(String::as_str).collect();
        let filtered: Vec<_> = sessions
            .into_iter()
            .filter(|s| requested.contains(s.slot.id.as_str()))
            .collect();
        if filtered.is_empty() {
            return Err(AppError::NotFound(format!(
                "none of the requested account_ids matched client {}",
                client.id
            )));
        }
        filtered
    };

    let lease = process_guard
        .acquire(
            build_sync_acquire_options(client, req.force_close_running),
            cancel.clone(),
        )
        .await?;

    sink.emit(SyncProgressEvent::Started {
        client_id: client.id.clone(),
        total_accounts: target_sessions.len(),
    });

    let connect_opts = SessionConnectOptions {
        proxy: client.proxy.clone(),
        ..SessionConnectOptions::default()
    };

    let sync_result = async {
        let mut all_dialogs = Vec::new();
        for session in target_sessions {
            if cancel.is_cancelled() {
                return Err(AppError::Cancelled);
            }
            let handle = connect_from_session(session, &connect_opts, &cancel).await?;
            let account_res = sync_single_account(store, &handle, req, sink, &cancel).await;
            handle.shutdown().await;
            let account_dialogs = account_res?;
            all_dialogs.extend(account_dialogs);
        }
        Ok(all_dialogs)
    }
    .await;

    let release_res = lease.release().await;
    match sync_result {
        Ok(all_dialogs) => {
            if let Err(err) = release_res {
                sink.emit(SyncProgressEvent::Failed {
                    client_id: client.id.clone(),
                    error: sanitize_error_message(&err.to_string()),
                });
                return Err(err);
            }
            sink.emit(SyncProgressEvent::Finished {
                client_id: client.id.clone(),
                total_dialogs: all_dialogs.len(),
            });
            Ok(all_dialogs)
        }
        Err(err) => {
            let _ = release_res;
            sink.emit(SyncProgressEvent::Failed {
                client_id: client.id.clone(),
                error: sanitize_error_message(&err.to_string()),
            });
            Err(err)
        }
    }
}

pub trait DialogProbeDriver: Send + Sync {
    fn probe_history_dates(
        &self,
        peer: tl::enums::InputPeer,
        offset_date: i32,
        cancel: &CancellationToken,
    ) -> impl std::future::Future<Output = AppResult<Vec<i64>>> + Send;
}

struct LiveDialogProbeDriver<'a> {
    handle: &'a TelegramSessionHandle,
}

impl DialogProbeDriver for LiveDialogProbeDriver<'_> {
    async fn probe_history_dates(
        &self,
        peer: tl::enums::InputPeer,
        offset_date: i32,
        cancel: &CancellationToken,
    ) -> AppResult<Vec<i64>> {
        let client = self.handle.client();
        let req = tl::functions::messages::GetHistory {
            peer,
            offset_id: 0,
            offset_date,
            add_offset: 0,
            limit: 1,
            max_id: 0,
            min_id: 0,
            hash: 0,
        };

        match invoke_cancellable_flood(self.handle, cancel, || client.invoke(&req)).await {
            Ok(msgs) => Ok(extract_message_dates(&msgs)),
            Err(AppError::Telegram(msg)) if is_ignorable_dialog_probe_error(&msg) => {
                tracing::warn!(error = %msg, "skipping dialog after non-fatal boundary probe error");
                Ok(Vec::new())
            }
            Err(other) => Err(other),
        }
    }
}

pub async fn evaluate_dialog_record_with_probe<D: DialogProbeDriver>(
    driver: &D,
    item: DialogItem,
    input_peer: tl::enums::InputPeer,
    start_ts: Option<i64>,
    end_ts: Option<i64>,
    cancel: &CancellationToken,
) -> AppResult<Option<CachedDialogRecord>> {
    let decision = classify_dialog_stage_opt(item.last_message_at, start_ts, end_ts)?;
    match decision {
        PruningDecision::Exclude => Ok(None),
        PruningDecision::Include => Ok(Some(CachedDialogRecord {
            item,
            probed_message_at: None,
        })),
        PruningDecision::ProbeBoundary => {
            let Some(probed_ts) =
                probe_dialog_boundary_with_driver(driver, input_peer, start_ts, end_ts, cancel)
                    .await?
            else {
                return Ok(None);
            };
            Ok(Some(CachedDialogRecord {
                item,
                probed_message_at: Some(probed_ts),
            }))
        }
    }
}

pub fn persist_synced_account_dialogs(
    store: &Store,
    updated_slot: &AccountSlot,
    matched: Vec<CachedDialogRecord>,
    sink: &dyn SyncProgressSink,
) -> AppResult<Vec<DialogItem>> {
    let deduped = deduplicate_cached_dialogs_by_peer(matched);
    store.replace_account_dialogs_with_probes(&updated_slot.id, &deduped)?;
    store.update_account_profile(updated_slot)?;

    sink.emit(SyncProgressEvent::AccountCompleted {
        account_id: updated_slot.id.clone(),
        dialog_count: deduped.len(),
    });

    Ok(deduped.into_iter().map(|rec| rec.item).collect())
}

pub async fn sync_candidates_with_probe_driver<D: DialogProbeDriver>(
    store: &Store,
    updated_slot: &AccountSlot,
    driver: &D,
    candidates: Vec<(DialogItem, tl::enums::InputPeer)>,
    req: &SyncDialogsRequest,
    sink: &dyn SyncProgressSink,
    cancel: &CancellationToken,
) -> AppResult<Vec<DialogItem>> {
    if let (Some(s), Some(e)) = (req.start_ts, req.end_ts)
        && s > e
    {
        return Err(AppError::InvalidInput(format!(
            "start_ts ({s}) cannot exceed end_ts ({e})"
        )));
    }
    let wanted_types: Option<HashSet<ChatType>> = (!req.chat_types.is_empty())
        .then(|| req.chat_types.iter().copied().collect());
    let mut matched = Vec::new();
    for (item, input_peer) in candidates {
        if let Some(allowed) = wanted_types.as_ref()
            && !allowed.contains(&item.chat_type)
        {
            continue;
        }
        if let Some(record) = evaluate_dialog_record_with_probe(
            driver,
            item,
            input_peer,
            req.start_ts,
            req.end_ts,
            cancel,
        )
        .await?
        {
            matched.push(record);
        }
    }
    persist_synced_account_dialogs(store, updated_slot, matched, sink)
}

async fn sync_single_account(
    store: &Store,
    handle: &TelegramSessionHandle,
    req: &SyncDialogsRequest,
    sink: &dyn SyncProgressSink,
    cancel: &CancellationToken,
) -> AppResult<Vec<DialogItem>> {
    let client = handle.client();
    let probe_driver = LiveDialogProbeDriver { handle };
    let now_ts = now_unix_ts();

    let me = invoke_cancellable_flood(handle, cancel, || client.get_me()).await?;
    let mut updated_slot = handle.slot().clone();
    let full_name = me.full_name().trim().to_string();
    updated_slot.display_name = (!full_name.is_empty()).then_some(full_name);
    updated_slot.username = me
        .username()
        .filter(|u| !u.is_empty())
        .or_else(|| me.usernames().into_iter().find(|u| !u.is_empty()))
        .map(str::to_string);
    updated_slot.phone_masked = me.phone().and_then(mask_phone_number);
    updated_slot.last_synced_at = Some(now_ts);

    store.update_account_profile(&updated_slot)?;

    sink.emit(SyncProgressEvent::AccountStarted {
        account_id: updated_slot.id.clone(),
        display_name: updated_slot.display_name.clone(),
    });

    let folder_specs = fetch_dialog_folders(handle, updated_slot.user_id, cancel).await?;
    let wanted_types: Option<HashSet<ChatType>> = (!req.chat_types.is_empty())
        .then(|| req.chat_types.iter().copied().collect());

    let mut matched: Vec<CachedDialogRecord> = Vec::new();
    let mut scanned_count = 0usize;
    let mut saw_archive_folder = false;
    let mut early_stop = NonPinnedEarlyStop::new(req.start_ts, EARLY_STOP_CONSECUTIVE_OLDER);

    let mut dialogs = client.iter_dialogs();
    loop {
        let mut flood_attempts = 0usize;
        let next_opt = loop {
            match run_cancellable(cancel, async {
                dialogs
                    .next()
                    .await
                    .map_err(|err| handle.map_invocation_error(err))
            })
            .await
            {
                Ok(val) => break val,
                Err(AppError::Telegram(msg)) if flood_attempts < MAX_FLOOD_WAIT_ATTEMPTS => {
                    if let Some(wait_secs) = parse_flood_wait_seconds(&msg)
                        && wait_secs <= MAX_FLOOD_WAIT_RETRY_SECS
                    {
                        flood_attempts += 1;
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Err(AppError::Cancelled),
                            _ = tokio::time::sleep(Duration::from_secs(wait_secs.max(1))) => {}
                        }
                        continue;
                    }
                    return Err(AppError::Telegram(msg));
                }
                Err(other) => return Err(other),
            }
        };
        let Some(dialog) = next_opt else {
            break;
        };

        if matches!(dialog.raw, tl::enums::Dialog::Folder(_)) {
            saw_archive_folder = true;
            continue;
        }

        scanned_count += 1;
        let dialog_pinned = is_dialog_pinned(&dialog.raw);
        let dialog_last_ts = dialog
            .last_message
            .as_ref()
            .map_or(0, |m| m.date().as_second().max(0));
        if let Some(record) = evaluate_live_dialog(
            &probe_driver,
            &updated_slot.id,
            &dialog,
            &folder_specs,
            wanted_types.as_ref(),
            req,
            now_ts,
            cancel,
        )
        .await?
        {
            matched.push(record);
        }

        if scanned_count.is_multiple_of(20) {
            sink.emit(SyncProgressEvent::FetchingDialogs {
                account_id: updated_slot.id.clone(),
                scanned_count,
                matched_count: matched.len(),
            });
        }

        if early_stop.observe(dialog_pinned, dialog_last_ts) {
            break;
        }
    }

    if saw_archive_folder {
        let archived_items = fetch_archived_dialogs(
            handle,
            &probe_driver,
            &updated_slot.id,
            &folder_specs,
            wanted_types.as_ref(),
            req,
            now_ts,
            &mut scanned_count,
            cancel,
        )
        .await?;
        matched.extend(archived_items);
    }

    sink.emit(SyncProgressEvent::FetchingDialogs {
        account_id: updated_slot.id.clone(),
        scanned_count,
        matched_count: matched.len(),
    });

    persist_synced_account_dialogs(store, &updated_slot, matched, sink)
}

async fn fetch_dialog_folders(
    handle: &TelegramSessionHandle,
    self_user_id: i64,
    cancel: &CancellationToken,
) -> AppResult<Vec<FolderSpec>> {
    let client = handle.client();
    let res = invoke_cancellable_flood(handle, cancel, || {
        client.invoke(&tl::functions::messages::GetDialogFilters {})
    })
    .await?;

    let tl::enums::messages::DialogFilters::Filters(inner) = res;
    Ok(inner
        .filters
        .iter()
        .filter_map(|f| FolderSpec::from_tl(f, self_user_id))
        .collect())
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_live_dialog<D: DialogProbeDriver>(
    probe_driver: &D,
    account_id: &str,
    dialog: &Dialog,
    folder_specs: &[FolderSpec],
    wanted_types: Option<&HashSet<ChatType>>,
    req: &SyncDialogsRequest,
    now_ts: i64,
    cancel: &CancellationToken,
) -> AppResult<Option<CachedDialogRecord>> {
    let peer = dialog.peer();
    let (chat_type, username) = classify_peer_chat_type(peer);
    if let Some(allowed) = wanted_types
        && !allowed.contains(&chat_type)
    {
        return Ok(None);
    }

    let Some(peer_id) = dialog.peer_id().bot_api_dialog_id() else {
        return Ok(None);
    };

    let last_msg_ts = dialog
        .last_message
        .as_ref()
        .map_or(0, |m| m.date().as_second().max(0));

    let (is_contact, is_bot) = match peer {
        Peer::User(u) => (u.contact(), u.is_bot()),
        _ => (false, false),
    };
    let (is_muted, is_read, is_archived, unread_count) = extract_dialog_flags(&dialog.raw, now_ts);

    let folders = match_dialog_folders(
        folder_specs,
        &DialogMetadataForFolder {
            peer_id,
            chat_type,
            is_contact,
            is_bot,
            is_muted,
            is_read,
            is_archived,
        },
    );

    let title = peer_display_title(peer, peer_id);
    let last_message_preview = format_last_message_preview(dialog.last_message.as_ref());
    let input_peer: tl::enums::InputPeer = dialog.peer_ref().into();

    let item = DialogItem {
        account_id: account_id.to_string(),
        peer_id,
        title,
        username,
        chat_type,
        folders,
        last_message_at: last_msg_ts,
        last_message_preview,
        unread_count,
        synced_at: now_ts,
    };

    evaluate_dialog_record_with_probe(
        probe_driver,
        item,
        input_peer,
        req.start_ts,
        req.end_ts,
        cancel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_archived_dialogs<D: DialogProbeDriver>(
    handle: &TelegramSessionHandle,
    probe_driver: &D,
    account_id: &str,
    folder_specs: &[FolderSpec],
    wanted_types: Option<&HashSet<ChatType>>,
    req: &SyncDialogsRequest,
    now_ts: i64,
    scanned_count: &mut usize,
    cancel: &CancellationToken,
) -> AppResult<Vec<CachedDialogRecord>> {
    let client = handle.client();
    let mut results = Vec::new();
    let mut offset_date: i32 = 0;
    let mut offset_id: i32 = 0;
    let mut offset_peer = tl::enums::InputPeer::Empty;
    let mut early_stop = NonPinnedEarlyStop::new(req.start_ts, EARLY_STOP_CONSECUTIVE_OLDER);

    loop {
        let request = tl::functions::messages::GetDialogs {
            exclude_pinned: false,
            folder_id: Some(1),
            offset_date,
            offset_id,
            offset_peer: offset_peer.clone(),
            limit: MAX_ARCHIVE_DIALOGS_LIMIT,
            hash: 0,
        };

        let resp = invoke_cancellable_flood(handle, cancel, || client.invoke(&request)).await?;
        let (dialogs, messages, users, chats, is_last_chunk) = match resp {
            tl::enums::messages::Dialogs::Dialogs(d) => {
                (d.dialogs, d.messages, d.users, d.chats, true)
            }
            tl::enums::messages::Dialogs::Slice(d) => {
                let last = d.dialogs.len() < usize::try_from(MAX_ARCHIVE_DIALOGS_LIMIT).unwrap_or(100);
                (d.dialogs, d.messages, d.users, d.chats, last)
            }
            tl::enums::messages::Dialogs::NotModified(_) => break,
        };

        if dialogs.is_empty() {
            break;
        }

        let user_map: HashMap<i64, tl::enums::User> =
            users.into_iter().map(|u| (u.id(), u)).collect();
        let chat_map: HashMap<i64, tl::enums::Chat> =
            chats.into_iter().map(|c| (c.id(), c)).collect();
        let mut msg_by_peer_and_id: HashMap<(i64, i32), tl::enums::Message> =
            HashMap::with_capacity(messages.len());
        for m in messages {
            if let Some(pid) = message_bot_api_peer_id(&m) {
                msg_by_peer_and_id.insert((pid, m.id()), m);
            }
        }

        let mut next_offset_date = 0i32;
        let mut next_offset_id = 0i32;
        let mut next_offset_peer = tl::enums::InputPeer::Empty;
        let mut stopped_early = false;

        for raw_dialog in &dialogs {
            let tl::enums::Dialog::Dialog(d) = raw_dialog else {
                continue;
            };
            *scanned_count += 1;

            let Some((peer_id, chat_type, title, username, is_contact, is_bot, input_peer)) =
                resolve_raw_dialog_peer(&d.peer, &user_map, &chat_map)
            else {
                continue;
            };

            let msg_opt = msg_by_peer_and_id.get(&(peer_id, d.top_message));
            let msg_date = msg_opt.map_or(0, raw_message_date);
            if msg_date > 0 {
                next_offset_date = i32::try_from(msg_date).unwrap_or(next_offset_date);
                next_offset_id = d.top_message;
                next_offset_peer = input_peer.clone();
            }

            let last_msg_ts = msg_date.max(0);
            if let Some(allowed) = wanted_types
                && !allowed.contains(&chat_type)
            {
                if early_stop.observe(d.pinned, last_msg_ts) {
                    stopped_early = true;
                    break;
                }
                continue;
            }
            let (is_muted, is_read, _is_archived, unread_count) =
                extract_dialog_flags(raw_dialog, now_ts);
            let folders = match_dialog_folders(
                folder_specs,
                &DialogMetadataForFolder {
                    peer_id,
                    chat_type,
                    is_contact,
                    is_bot,
                    is_muted,
                    is_read,
                    is_archived: true,
                },
            );

            let item = DialogItem {
                account_id: account_id.to_string(),
                peer_id,
                title,
                username,
                chat_type,
                folders,
                last_message_at: last_msg_ts,
                last_message_preview: format_raw_message_preview(msg_opt),
                unread_count,
                synced_at: now_ts,
            };

            if let Some(record) = evaluate_dialog_record_with_probe(
                probe_driver,
                item,
                input_peer,
                req.start_ts,
                req.end_ts,
                cancel,
            )
            .await?
            {
                results.push(record);
            }

            if early_stop.observe(d.pinned, last_msg_ts) {
                stopped_early = true;
                break;
            }
        }

        if stopped_early || is_last_chunk || next_offset_date == 0 {
            break;
        }
        offset_date = next_offset_date;
        offset_id = next_offset_id;
        offset_peer = next_offset_peer;
    }

    Ok(results)
}

async fn probe_dialog_boundary_with_driver<D: DialogProbeDriver>(
    driver: &D,
    peer: tl::enums::InputPeer,
    start_ts: Option<i64>,
    end_ts: Option<i64>,
    cancel: &CancellationToken,
) -> AppResult<Option<i64>> {
    let Some(end_bound) = end_ts else {
        return Ok(None);
    };
    let Some(offset_date) = compute_boundary_probe_offset_date(end_bound) else {
        return Ok(None);
    };

    let dates = driver.probe_history_dates(peer, offset_date, cancel).await?;
    Ok(find_boundary_probe_match_ts(&dates, start_ts, end_ts))
}

fn is_ignorable_dialog_probe_error(msg: &str) -> bool {
    msg.contains("CHAT_ID_INVALID")
        || msg.contains("CHANNEL_PRIVATE")
        || msg.contains("CHANNEL_INVALID")
        || msg.contains("PEER_ID_INVALID")
        || msg.contains("USER_ID_INVALID")
}

fn extract_message_dates(msgs: &tl::enums::messages::Messages) -> Vec<i64> {
    let raw_messages: &[tl::enums::Message] = match msgs {
        tl::enums::messages::Messages::Messages(m) => &m.messages,
        tl::enums::messages::Messages::Slice(m) => &m.messages,
        tl::enums::messages::Messages::ChannelMessages(m) => &m.messages,
        tl::enums::messages::Messages::NotModified(_) => &[],
    };
    raw_messages.iter().map(raw_message_date).collect()
}

fn raw_message_date(msg: &tl::enums::Message) -> i64 {
    match msg {
        tl::enums::Message::Empty(_) => 0,
        tl::enums::Message::Message(m) => i64::from(m.date),
        tl::enums::Message::Service(m) => i64::from(m.date),
    }
}

fn message_bot_api_peer_id(msg: &tl::enums::Message) -> Option<i64> {
    let peer = match msg {
        tl::enums::Message::Empty(m) => m.peer_id.as_ref()?,
        tl::enums::Message::Message(m) => &m.peer_id,
        tl::enums::Message::Service(m) => &m.peer_id,
    };
    tl_peer_to_bot_api_id(peer)
}

fn tl_peer_to_bot_api_id(peer: &tl::enums::Peer) -> Option<i64> {
    match peer {
        tl::enums::Peer::User(u) => PeerId::user(u.user_id).and_then(PeerId::bot_api_dialog_id),
        tl::enums::Peer::Chat(c) => PeerId::chat(c.chat_id).and_then(PeerId::bot_api_dialog_id),
        tl::enums::Peer::Channel(c) => {
            PeerId::channel(c.channel_id).and_then(PeerId::bot_api_dialog_id)
        }
    }
}

#[allow(clippy::type_complexity)]
fn resolve_raw_dialog_peer(
    peer: &tl::enums::Peer,
    users: &HashMap<i64, tl::enums::User>,
    chats: &HashMap<i64, tl::enums::Chat>,
) -> Option<(
    i64,
    ChatType,
    String,
    Option<String>,
    bool,
    bool,
    tl::enums::InputPeer,
)> {
    match peer {
        tl::enums::Peer::User(u) => {
            let bot_id = PeerId::user(u.user_id).and_then(PeerId::bot_api_dialog_id)?;
            let user = users.get(&u.user_id)?;
            match user {
                tl::enums::User::Empty(e) => Some((
                    bot_id,
                    ChatType::DirectMessage,
                    format!("User {}", e.id),
                    None,
                    false,
                    false,
                    tl::enums::InputPeer::User(tl::types::InputPeerUser {
                        user_id: e.id,
                        access_hash: 0,
                    }),
                )),
                tl::enums::User::User(inner) => {
                    let first = inner.first_name.as_deref().unwrap_or("");
                    let last = inner.last_name.as_deref().unwrap_or("");
                    let title = match (first.trim(), last.trim()) {
                        ("", "") => format!("User {}", inner.id),
                        (f, "") => f.to_string(),
                        ("", l) => l.to_string(),
                        (f, l) => format!("{f} {l}"),
                    };
                    let username = inner.username.as_deref().filter(|s| !s.is_empty()).map(str::to_string);
                    let input_peer = tl::enums::InputPeer::User(tl::types::InputPeerUser {
                        user_id: inner.id,
                        access_hash: inner.access_hash.unwrap_or(0),
                    });
                    Some((
                        bot_id,
                        ChatType::DirectMessage,
                        title,
                        username,
                        inner.contact,
                        inner.bot,
                        input_peer,
                    ))
                }
            }
        }
        tl::enums::Peer::Chat(c) => {
            let bot_id = PeerId::chat(c.chat_id).and_then(PeerId::bot_api_dialog_id)?;
            let chat = chats.get(&c.chat_id)?;
            let (chat_type, username, title) = classify_raw_chat(chat);
            let input_peer = tl::enums::InputPeer::Chat(tl::types::InputPeerChat {
                chat_id: c.chat_id,
            });
            Some((bot_id, chat_type, title, username, false, false, input_peer))
        }
        tl::enums::Peer::Channel(c) => {
            let bot_id = PeerId::channel(c.channel_id).and_then(PeerId::bot_api_dialog_id)?;
            let chat = chats.get(&c.channel_id)?;
            let (chat_type, username, title) = classify_raw_chat(chat);
            let access_hash = match chat {
                tl::enums::Chat::Channel(ch) => ch.access_hash.unwrap_or(0),
                tl::enums::Chat::ChannelForbidden(ch) => ch.access_hash,
                _ => 0,
            };
            let input_peer = tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                channel_id: c.channel_id,
                access_hash,
            });
            Some((bot_id, chat_type, title, username, false, false, input_peer))
        }
    }
}

fn extract_dialog_flags(raw: &tl::enums::Dialog, now_ts: i64) -> (bool, bool, bool, i32) {
    match raw {
        tl::enums::Dialog::Dialog(d) => {
            let is_archived = d.folder_id == Some(1);
            let is_read = d.unread_count <= 0 && !d.unread_mark;
            let tl::enums::PeerNotifySettings::Settings(settings) = &d.notify_settings;
            let is_muted = settings
                .mute_until
                .is_some_and(|until| i64::from(until) > now_ts);
            (is_muted, is_read, is_archived, d.unread_count)
        }
        tl::enums::Dialog::Folder(f) => {
            let is_read = f.unread_muted_messages_count <= 0 && f.unread_unmuted_messages_count <= 0;
            (
                false,
                is_read,
                true,
                f.unread_muted_messages_count.saturating_add(f.unread_unmuted_messages_count),
            )
        }
        tl::enums::Dialog::Community(c) => {
            let tl::enums::PeerNotifySettings::Settings(settings) = &c.notify_settings;
            let is_muted = settings
                .mute_until
                .is_some_and(|until| i64::from(until) > now_ts);
            (is_muted, true, false, 0)
        }
    }
}

fn peer_display_title(peer: &Peer, peer_id: i64) -> String {
    match peer {
        Peer::User(u) => {
            let full = u.full_name();
            let trimmed = full.trim();
            if trimmed.is_empty() {
                format!("User {peer_id}")
            } else {
                trimmed.to_string()
            }
        }
        _ => {
            let name = peer.name().unwrap_or("").trim();
            if name.is_empty() {
                format!("Chat {peer_id}")
            } else {
                name.to_string()
            }
        }
    }
}

async fn invoke_cancellable_flood<T, F, Fut>(
    handle: &TelegramSessionHandle,
    cancel: &CancellationToken,
    mut op: F,
) -> AppResult<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, InvocationError>>,
{
    let mut flood_attempts = 0usize;
    loop {
        match run_cancellable(cancel, async {
            op().await.map_err(|err| handle.map_invocation_error(err))
        })
        .await
        {
            Ok(val) => return Ok(val),
            Err(AppError::Telegram(msg)) if flood_attempts < MAX_FLOOD_WAIT_ATTEMPTS => {
                if let Some(wait_secs) = parse_flood_wait_seconds(&msg)
                    && wait_secs <= MAX_FLOOD_WAIT_RETRY_SECS
                {
                    flood_attempts += 1;
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(AppError::Cancelled),
                        _ = tokio::time::sleep(Duration::from_secs(wait_secs.max(1))) => {}
                    }
                    continue;
                }
                return Err(AppError::Telegram(msg));
            }
            Err(other) => return Err(other),
        }
    }
}

fn parse_flood_wait_seconds(msg: &str) -> Option<u64> {
    let idx = msg.find("FLOOD_WAIT")?;
    let tail = &msg[idx + "FLOOD_WAIT".len()..];
    let digits: String = tail
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

fn now_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_text(text: &str) -> tl::enums::TextWithEntities {
        tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
            text: text.to_string(),
            entities: Vec::new(),
        })
    }

    fn make_dialog(account_id: &str, peer_id: i64, title: &str, last_msg_ts: i64, folders: Vec<&str>) -> DialogItem {
        DialogItem {
            account_id: account_id.to_string(),
            peer_id,
            title: title.to_string(),
            username: Some(format!("chat_{peer_id}")),
            chat_type: ChatType::Supergroup,
            folders: folders.into_iter().map(str::to_string).collect(),
            last_message_at: last_msg_ts,
            last_message_preview: "Message".to_string(),
            unread_count: 0,
            synced_at: 1_700_000_000,
        }
    }

    #[test]
    fn three_stage_pruning_classifies_all_boundaries() {
        let start = 1_700_000_000;
        let end = 1_700_100_000;

        assert_eq!(classify_dialog_stage(0, start, end), PruningDecision::Exclude);
        assert_eq!(classify_dialog_stage(-10, start, end), PruningDecision::Exclude);
        assert_eq!(
            classify_dialog_stage(start - 1, start, end),
            PruningDecision::Exclude
        );
        assert_eq!(classify_dialog_stage(start, start, end), PruningDecision::Include);
        assert_eq!(
            classify_dialog_stage(start + 50_000, start, end),
            PruningDecision::Include
        );
        assert_eq!(classify_dialog_stage(end, start, end), PruningDecision::Include);
        assert_eq!(
            classify_dialog_stage(end + 1, start, end),
            PruningDecision::ProbeBoundary
        );
        assert_eq!(
            classify_dialog_stage(start, end, start),
            PruningDecision::Exclude
        );

        assert_eq!(
            classify_dialog_stage_opt(end + 10, None, Some(end)).unwrap(),
            PruningDecision::ProbeBoundary
        );
        assert_eq!(
            classify_dialog_stage_opt(start - 1, Some(start), None).unwrap(),
            PruningDecision::Exclude
        );
        assert_eq!(
            classify_dialog_stage_opt(start, None, None).unwrap(),
            PruningDecision::Include
        );
        assert!(matches!(
            classify_dialog_stage_opt(start, Some(end), Some(start)),
            Err(AppError::InvalidInput(_))
        ));
    }

    #[test]
    fn evaluate_boundary_probe_and_offset_date_handle_edge_cases() {
        let start = 1_700_000_000;
        let end = 1_700_100_000;

        assert!(!evaluate_boundary_probe(&[], start, end));
        assert!(!evaluate_boundary_probe(&[0], start, end));
        assert!(!evaluate_boundary_probe(&[start - 1], start, end));
        assert!(evaluate_boundary_probe(&[start], start, end));
        assert!(evaluate_boundary_probe(&[end], start, end));
        assert!(!evaluate_boundary_probe(&[end + 1], start, end));
        assert!(evaluate_boundary_probe(&[start - 5, start + 50, end + 10], start, end));
        assert!(!evaluate_boundary_probe(&[start], end, start));

        assert!(!evaluate_boundary_probe_opt(&[1_700_050_000], Some(1_700_000_000), Some(-1)));
        assert_eq!(compute_boundary_probe_offset_date(-1), None);
        assert_eq!(compute_boundary_probe_offset_date(0), Some(1));
        assert_eq!(compute_boundary_probe_offset_date(end), Some(1_700_100_001));
        assert_eq!(compute_boundary_probe_offset_date(i64::MAX), Some(i32::MAX));
    }

    #[test]
    fn folder_spec_evaluates_all_five_chat_types_and_flags() {
        let self_uid = 999_001;
        let alice_uid = 100_001;
        let bob_uid = 100_002;
        let bot_uid = 100_003;
        let basic_peer_id = -555_001;
        let private_peer_id = -1_000_000_777_001;
        let supergroup_peer_id = -1_000_000_777_002;
        let channel_peer_id = -1_000_000_777_003;

        let filter = tl::enums::DialogFilter::Filter(tl::types::DialogFilter {
            contacts: true,
            non_contacts: false,
            groups: true,
            broadcasts: false,
            bots: false,
            exclude_muted: true,
            exclude_read: false,
            exclude_archived: true,
            title_noanimate: false,
            id: 2,
            title: make_text("项目协作"),
            emoticon: None,
            color: None,
            pinned_peers: vec![tl::enums::InputPeer::User(tl::types::InputPeerUser {
                user_id: bot_uid,
                access_hash: 0,
            })],
            include_peers: vec![tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                channel_id: 777_003,
                access_hash: 0,
            })],
            exclude_peers: vec![tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                channel_id: 777_002,
                access_hash: 0,
            })],
        });

        let spec = FolderSpec::from_tl(&filter, self_uid).expect("build FolderSpec");
        assert_eq!(spec.title, "项目协作");

        // 1. Contact DirectMessage matches `contacts: true`
        assert!(spec.matches(&DialogMetadataForFolder {
            peer_id: alice_uid,
            chat_type: ChatType::DirectMessage,
            is_contact: true,
            is_bot: false,
            is_muted: false,
            is_read: true,
            is_archived: false,
        }));

        // 2. Non-contact DirectMessage rejected because `non_contacts: false`
        assert!(!spec.matches(&DialogMetadataForFolder {
            peer_id: bob_uid,
            chat_type: ChatType::DirectMessage,
            is_contact: false,
            is_bot: false,
            is_muted: false,
            is_read: false,
            is_archived: false,
        }));

        // 3. Bot in `pinned_peers` overrides `bots: false`, `exclude_muted`, and `exclude_archived`
        assert!(spec.matches(&DialogMetadataForFolder {
            peer_id: bot_uid,
            chat_type: ChatType::DirectMessage,
            is_contact: false,
            is_bot: true,
            is_muted: true,
            is_read: true,
            is_archived: true,
        }));

        // 4. BasicGroup matches `groups: true`, blocked if muted or archived
        assert!(spec.matches(&DialogMetadataForFolder {
            peer_id: basic_peer_id,
            chat_type: ChatType::BasicGroup,
            is_contact: false,
            is_bot: false,
            is_muted: false,
            is_read: false,
            is_archived: false,
        }));
        assert!(!spec.matches(&DialogMetadataForFolder {
            peer_id: basic_peer_id,
            chat_type: ChatType::BasicGroup,
            is_contact: false,
            is_bot: false,
            is_muted: true,
            is_read: false,
            is_archived: false,
        }));
        assert!(!spec.matches(&DialogMetadataForFolder {
            peer_id: basic_peer_id,
            chat_type: ChatType::BasicGroup,
            is_contact: false,
            is_bot: false,
            is_muted: false,
            is_read: false,
            is_archived: true,
        }));

        // 5. PrivateGroup matches `groups: true`
        assert!(spec.matches(&DialogMetadataForFolder {
            peer_id: private_peer_id,
            chat_type: ChatType::PrivateGroup,
            is_contact: false,
            is_bot: false,
            is_muted: false,
            is_read: true,
            is_archived: false,
        }));

        // 6. Supergroup in `exclude_peers` is excluded even though `groups: true`
        assert!(!spec.matches(&DialogMetadataForFolder {
            peer_id: supergroup_peer_id,
            chat_type: ChatType::Supergroup,
            is_contact: false,
            is_bot: false,
            is_muted: false,
            is_read: false,
            is_archived: false,
        }));

        // 7. Channel in `include_peers` is included even though `broadcasts: false`
        assert!(spec.matches(&DialogMetadataForFolder {
            peer_id: channel_peer_id,
            chat_type: ChatType::Channel,
            is_contact: false,
            is_bot: false,
            is_muted: true,
            is_read: true,
            is_archived: true,
        }));

        // 8. `exclude_read` check
        let unread_only = FolderSpec {
            exclude_read: true,
            ..spec.clone()
        };
        assert!(!unread_only.matches(&DialogMetadataForFolder {
            peer_id: private_peer_id,
            chat_type: ChatType::PrivateGroup,
            is_contact: false,
            is_bot: false,
            is_muted: false,
            is_read: true,
            is_archived: false,
        }));

        // 9. `DialogFilterChatlist` evaluates explicit peers only
        let chatlist = tl::enums::DialogFilter::Chatlist(tl::types::DialogFilterChatlist {
            has_my_invites: false,
            title_noanimate: false,
            id: 3,
            title: make_text("研发同步"),
            emoticon: None,
            color: None,
            pinned_peers: vec![],
            include_peers: vec![tl::enums::InputPeer::Chat(tl::types::InputPeerChat {
                chat_id: 555_001,
            })],
        });
        let chatlist_spec = FolderSpec::from_tl(&chatlist, self_uid).expect("chatlist spec");
        assert!(chatlist_spec.is_chatlist);
        assert!(chatlist_spec.matches(&DialogMetadataForFolder {
            peer_id: basic_peer_id,
            chat_type: ChatType::BasicGroup,
            is_contact: false,
            is_bot: false,
            is_muted: false,
            is_read: true,
            is_archived: false,
        }));
        assert!(!chatlist_spec.matches(&DialogMetadataForFolder {
            peer_id: private_peer_id,
            chat_type: ChatType::PrivateGroup,
            is_contact: false,
            is_bot: false,
            is_muted: false,
            is_read: true,
            is_archived: false,
        }));

        assert_eq!(
            match_dialog_folders(
                &[spec, chatlist_spec],
                &DialogMetadataForFolder {
                    peer_id: basic_peer_id,
                    chat_type: ChatType::BasicGroup,
                    is_contact: false,
                    is_bot: false,
                    is_muted: false,
                    is_read: false,
                    is_archived: false,
                }
            ),
            vec!["项目协作".to_string(), "研发同步".to_string()]
        );
    }

    #[test]
    fn input_peer_to_bot_api_id_handles_all_variants_without_panicking() {
        assert_eq!(input_peer_to_bot_api_id(&tl::enums::InputPeer::Empty, 42), None);
        assert_eq!(
            input_peer_to_bot_api_id(&tl::enums::InputPeer::PeerSelf, 42),
            Some(42)
        );
        assert_eq!(
            input_peer_to_bot_api_id(
                &tl::enums::InputPeer::User(tl::types::InputPeerUser {
                    user_id: 12345,
                    access_hash: 0,
                }),
                42
            ),
            Some(12345)
        );
        assert_eq!(
            input_peer_to_bot_api_id(
                &tl::enums::InputPeer::Chat(tl::types::InputPeerChat { chat_id: 6789 }),
                42
            ),
            Some(-6789)
        );
        assert_eq!(
            input_peer_to_bot_api_id(
                &tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                    channel_id: 100,
                    access_hash: 0,
                }),
                42
            ),
            Some(-1_000_000_000_100)
        );
    }

    #[test]
    fn deduplicate_dialogs_merges_folders_and_keeps_newest_entry() {
        let d1 = make_dialog("acc_1", -1001, "项目讨论群", 1_700_000_100, vec!["项目协作"]);
        let mut d2 = make_dialog("acc_1", -1001, "项目讨论群 (更新)", 1_700_000_500, vec!["研发同步", "项目协作"]);
        d2.unread_count = 3;
        let d3 = make_dialog("acc_1", -1002, "研发同步群", 1_700_000_300, vec!["研发同步"]);

        let deduped = deduplicate_dialogs_by_peer(vec![d1, d2, d3]);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].peer_id, -1001);
        assert_eq!(deduped[0].title, "项目讨论群 (更新)");
        assert_eq!(deduped[0].unread_count, 3);
        assert_eq!(
            deduped[0].folders,
            vec!["项目协作".to_string(), "研发同步".to_string()]
        );
        assert_eq!(deduped[1].peer_id, -1002);
    }

    #[test]
    fn masks_phone_numbers_and_formats_raw_previews_with_neutral_labels() {
        assert_eq!(mask_phone_number("+14155550132").as_deref(), Some("+1415***0132"));
        assert_eq!(mask_phone_number("123456").as_deref(), Some("***3456"));
        assert_eq!(mask_phone_number("  "), None);

        let raw_text = tl::enums::Message::Message(tl::types::Message {
            out: false,
            mentioned: false,
            media_unread: false,
            silent: false,
            post: false,
            from_scheduled: false,
            legacy: false,
            edit_hide: false,
            pinned: false,
            noforwards: false,
            invert_media: false,
            offline: false,
            video_processing_pending: false,
            paid_suggested_post_stars: false,
            paid_suggested_post_ton: false,
            id: 1,
            from_id: None,
            from_boosts_applied: None,
            from_rank: None,
            saved_peer_id: None,
            peer_id: tl::enums::Peer::Chat(tl::types::PeerChat { chat_id: 1 }),
            fwd_from: None,
            via_bot_id: None,
            via_business_bot_id: None,
            guestchat_via_from: None,
            reply_to: None,
            date: 1_700_000_000,
            message: "  Alice:\n  最新同步状态   ".to_string(),
            media: None,
            reply_markup: None,
            entities: None,
            views: None,
            forwards: None,
            replies: None,
            edit_date: None,
            post_author: None,
            grouped_id: None,
            reactions: None,
            restriction_reason: None,
            ttl_period: None,
            quick_reply_shortcut_id: None,
            effect: None,
            factcheck: None,
            report_delivery_until_date: None,
            paid_message_stars: None,
            suggested_post: None,
            schedule_repeat_period: None,
            summary_from_language: None,
            rich_message: None,
        });
        assert_eq!(format_raw_message_preview(Some(&raw_text)), "Alice: 最新同步状态");

        let sink = VecProgressSink::new();
        sink.emit(SyncProgressEvent::Started {
            client_id: "c1".into(),
            total_accounts: 1,
        });
        assert_eq!(sink.take_events().len(), 1);
        assert!(sink.take_events().is_empty());
    }

    #[tokio::test]
    async fn sync_client_active_dialogs_fails_fast_on_passcode_and_invalid_dates() {
        use crate::models::ProxyConfig;
        use crate::telegram::tdata_bridge::tests::SyntheticTdataBuilder;

        let dir = SyntheticTdataBuilder::new()
            .passcode("local-pass-123")
            .add_account(0, 2, 100_001, [0x42u8; 256])
            .build();

        let store = Store::open_in_memory().expect("open store");
        let vault = PasscodeVault::new();
        let guard = ProcessGuard::new();
        let sink = VecProgressSink::new();
        let client = ClientWithAccounts {
            id: "client_locked".to_string(),
            display_name: "Desktop".to_string(),
            tdata_path: dir.path().to_string_lossy().into_owned(),
            exe_path: None,
            launch_args: Vec::new(),
            proxy: ProxyConfig::default(),
            auto_restart_client: false,
            running_pid: None,
            passcode_locked: true,
            passcode_unlocked: false,
            accounts: Vec::new(),
        };

        let bad_dates = SyncDialogsRequest {
            client_id: client.id.clone(),
            account_ids: Vec::new(),
            start_ts: Some(1_700_200_000),
            end_ts: Some(1_700_100_000),
            chat_types: Vec::new(),
            force_close_running: false,
        };
        let err_dates = sync_client_active_dialogs(
            &store,
            &client,
            &vault,
            &guard,
            &bad_dates,
            &sink,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err_dates, AppError::InvalidInput(_)));

        let valid_req = SyncDialogsRequest {
            start_ts: Some(1_700_000_000),
            end_ts: Some(1_700_100_000),
            ..bad_dates
        };
        let err_pass = sync_client_active_dialogs(
            &store,
            &client,
            &vault,
            &guard,
            &valid_req,
            &sink,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err_pass, AppError::PasscodeRequired { .. }));
        assert!(sink.take_events().is_empty());
    }

    #[tokio::test]
    async fn sync_does_not_emit_started_if_acquire_fails_and_folder_unread_saturates() {
        use crate::models::ProxyConfig;
        use crate::telegram::tdata_bridge::tests::SyntheticTdataBuilder;

        let dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x42u8; 256])
            .build();
        let store = Store::open_in_memory().expect("open store");
        let vault = PasscodeVault::new();
        let guard = ProcessGuard::new();
        let sink = VecProgressSink::new();
        let client = ClientWithAccounts {
            id: "client_cancel_before_acquire".to_string(),
            display_name: "Desktop".to_string(),
            tdata_path: dir.path().to_string_lossy().into_owned(),
            exe_path: None,
            launch_args: Vec::new(),
            proxy: ProxyConfig::default(),
            auto_restart_client: false,
            running_pid: None,
            passcode_locked: false,
            passcode_unlocked: true,
            accounts: Vec::new(),
        };
        let req = SyncDialogsRequest {
            client_id: client.id.clone(),
            account_ids: Vec::new(),
            start_ts: None,
            end_ts: None,
            chat_types: Vec::new(),
            force_close_running: false,
        };
        let cancelled = CancellationToken::new();
        cancelled.cancel();

        let err = sync_client_active_dialogs(&store, &client, &vault, &guard, &req, &sink, cancelled)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Cancelled));
        assert!(
            sink.take_events().is_empty(),
            "Started must not be emitted before process_guard.acquire succeeds"
        );

        let folder = tl::enums::Dialog::Folder(tl::types::DialogFolder {
            pinned: false,
            folder: tl::enums::Folder::Folder(tl::types::Folder {
                autofill_new_broadcasts: false,
                autofill_public_groups: false,
                autofill_new_correspondents: false,
                id: 1,
                title: "Archive".to_string(),
                photo: None,
            }),
            peer: tl::enums::Peer::User(tl::types::PeerUser { user_id: 1 }),
            top_message: 1,
            unread_muted_peers_count: 0,
            unread_unmuted_peers_count: 0,
            unread_muted_messages_count: i32::MAX,
            unread_unmuted_messages_count: 50,
        });
        let (_, _, is_archived, unread) = extract_dialog_flags(&folder, 1_700_000_000);
        assert!(is_archived);
        assert_eq!(unread, i32::MAX);
    }

    #[test]
    fn build_sync_acquire_options_populates_roaming_appdata_dir() {
        use crate::models::ProxyConfig;

        let client = ClientWithAccounts {
            id: "client_default".to_string(),
            display_name: "Desktop".to_string(),
            tdata_path: r"D:\synthetic\Roaming\Telegram Desktop\tdata".to_string(),
            exe_path: Some(r"D:\synthetic\ProgramFiles\Telegram Desktop\Telegram.exe".to_string()),
            launch_args: Vec::new(),
            proxy: ProxyConfig::default(),
            auto_restart_client: true,
            running_pid: None,
            passcode_locked: false,
            passcode_unlocked: false,
            accounts: Vec::new(),
        };
        let opts = build_sync_acquire_options(&client, false);
        assert_eq!(opts.appdata_dir, resolve_roaming_appdata_dir());
        if cfg!(windows) {
            assert!(opts.appdata_dir.is_some());
        }
    }

    struct MockProbeDriver {
        dates_by_channel_id: HashMap<i64, Vec<i64>>,
    }

    impl DialogProbeDriver for MockProbeDriver {
        async fn probe_history_dates(
            &self,
            peer: tl::enums::InputPeer,
            _offset_date: i32,
            _cancel: &CancellationToken,
        ) -> AppResult<Vec<i64>> {
            let key = match peer {
                tl::enums::InputPeer::Channel(c) => c.channel_id,
                tl::enums::InputPeer::Chat(c) => c.chat_id,
                tl::enums::InputPeer::User(u) => u.user_id,
                _ => 0,
            };
            Ok(self.dates_by_channel_id.get(&key).cloned().unwrap_or_default())
        }
    }

    #[tokio::test]
    async fn sync_candidates_with_probe_driver_keeps_probe_boundary_visible_in_store_query() {
        use crate::models::{DialogQueryFilter, ProxyConfig};

        let store = Store::open_in_memory().expect("open store");
        let slot = AccountSlot {
            id: "c_sync:100001".to_string(),
            client_id: "c_sync".to_string(),
            slot_index: 0,
            user_id: 100_001,
            dc_id: 2,
            display_name: Some("Alice".to_string()),
            username: Some("alice_dev".to_string()),
            phone_masked: None,
            last_synced_at: None,
        };
        store
            .upsert_clients(&[ClientWithAccounts {
                id: "c_sync".to_string(),
                display_name: "Client Sync".to_string(),
                tdata_path: "portable/tdata".to_string(),
                exe_path: None,
                launch_args: Vec::new(),
                proxy: ProxyConfig::default(),
                auto_restart_client: false,
                running_pid: None,
                passcode_locked: false,
                passcode_unlocked: true,
                accounts: vec![slot.clone()],
            }])
            .expect("upsert client");
        store
            .upsert_accounts("c_sync", std::slice::from_ref(&slot))
            .expect("upsert account");

        let start_ts = 1_764_500_000_i64;
        let end_ts = 1_764_547_200_i64;
        let probed_in_window_ts = 1_764_525_000_i64;

        let mut dates_by_channel_id = HashMap::new();
        dates_by_channel_id.insert(2002_i64, vec![probed_in_window_ts]);
        dates_by_channel_id.insert(2003_i64, vec![start_ts - 10]);
        let driver = MockProbeDriver {
            dates_by_channel_id,
        };

        let candidates = vec![
            (
                make_dialog("c_sync:100001", -1_000_000_002_001, "窗口内会话", end_ts - 100, vec!["常用群组"]),
                tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                    channel_id: 2001,
                    access_hash: 0,
                }),
            ),
            (
                make_dialog("c_sync:100001", -1_000_000_002_002, "边界后命中会话", end_ts + 3600, vec!["常用群组"]),
                tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                    channel_id: 2002,
                    access_hash: 0,
                }),
            ),
            (
                make_dialog("c_sync:100001", -1_000_000_002_003, "边界后未命中会话", end_ts + 7200, vec!["常用群组"]),
                tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                    channel_id: 2003,
                    access_hash: 0,
                }),
            ),
        ];

        let req = SyncDialogsRequest {
            client_id: "c_sync".to_string(),
            account_ids: vec![slot.id.clone()],
            start_ts: Some(start_ts),
            end_ts: Some(end_ts),
            chat_types: Vec::new(),
            force_close_running: false,
        };
        let sink = VecProgressSink::new();
        let synced = sync_candidates_with_probe_driver(
            &store,
            &slot,
            &driver,
            candidates,
            &req,
            &sink,
            &CancellationToken::new(),
        )
        .await
        .expect("sync candidates");

        assert_eq!(synced.len(), 2);
        let probe_hit_synced = synced
            .iter()
            .find(|d| d.peer_id == -1_000_000_002_002)
            .expect("probe boundary dialog synced");
        assert_eq!(probe_hit_synced.last_message_at, end_ts + 3600);

        // Immediately simulate appStore.refreshDialogs() -> Store::query_dialogs(start_ts, end_ts)
        let queried = store
            .query_dialogs(&DialogQueryFilter {
                account_ids: vec![slot.id.clone()],
                start_ts: Some(start_ts),
                end_ts: Some(end_ts),
                ..DialogQueryFilter::default()
            })
            .expect("post-sync query_dialogs");
        assert_eq!(queried.len(), 2);
        let visible_probe_hit = queried
            .iter()
            .find(|d| d.peer_id == -1_000_000_002_002)
            .expect("ProbeBoundary dialog must remain visible in post-sync query_dialogs");
        assert_eq!(visible_probe_hit.last_message_at, end_ts + 3600);
    }

    #[test]
    fn non_pinned_early_stop_ignores_pinned_and_resets_on_in_window_dialogs() {
        let mut unbounded = NonPinnedEarlyStop::new(None, 3);
        for _ in 0..10 {
            assert!(!unbounded.observe(false, 100));
        }

        let mut tracker = NonPinnedEarlyStop::new(Some(1_000), 3);
        // Old pinned dialogs must never trigger early stop
        for _ in 0..5 {
            assert!(!tracker.observe(true, 100));
        }
        // Two old non-pinned dialogs, then one in-window resets consecutive counter
        assert!(!tracker.observe(false, 999));
        assert!(!tracker.observe(false, 500));
        assert!(!tracker.observe(false, 1_000));
        // Zero timestamp dialogs are ignored
        assert!(!tracker.observe(false, 0));
        // Now 3 consecutive non-pinned dialogs older than start_ts trigger early stop
        assert!(!tracker.observe(false, 950));
        assert!(!tracker.observe(false, 900));
        assert!(tracker.observe(false, 850));
    }
}
