mod history;
mod media;
mod takeout;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use grammers_mtsender::InvocationError;
use grammers_session::types::{PeerId, PeerKind};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::db::Store;
use crate::discovery::{AcquireOptions, ProcessGuard, resolve_roaming_appdata_dir};
use crate::error::{AppError, AppResult};
use crate::formatter::{
    AttachmentStatus, BundleAttachment, BundleConfig, BundleDialogData, BundleDialogWindowOverride,
    BundleMessage, DialogBundleLayout, ExportBundleWriter, SpeakerInfo, sanitize_media_filename,
};
use crate::models::{
    AccountSlot, ChatType, ClientWithAccounts, DialogItem, DialogQueryFilter, ExportProgressEvent,
    ExportRunSummary, ExportTarget, ExportTaskRequest, ExportWatermark, MediaPolicy,
};

use super::client_factory::{
    DEFAULT_SHUTDOWN_TIMEOUT, SessionConnectOptions, TelegramSessionHandle, connect_from_session,
    run_cancellable,
};
use super::tdata_bridge::{PasscodeVault, TdataAccountSession, load_tdata_sessions};

use history::{ResolvedTargetPeer, collect_dialog_history, resolve_account_peers};
use media::{
    LiveMediaDownloader, MediaDownloadDriver, PendingMediaDownload, download_media_jobs_concurrent,
    inspect_message_media,
};
use takeout::{HistoryRpcDriver, LiveTelegramDriver, TakeoutSession};

pub use media::{MediaClass, is_complete_file_on_disk, should_download_media};

const HISTORY_PAGE_LIMIT: i32 = 100;
const REPLY_FETCH_CHUNK_SIZE: usize = 100;
const REPLY_SNIPPET_MAX_CHARS: usize = 80;
const MAX_FLOOD_WAIT_RETRY_SECS: u64 = 30;
const MAX_FLOOD_WAIT_ATTEMPTS: usize = 3;
const DEFAULT_MEDIA_CONCURRENCY: usize = 3;
const CANCEL_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(800);
const FINISH_TAKEOUT_TIMEOUT: Duration = Duration::from_millis(800);
const POST_DISCONNECT_DRAIN_DELAY: Duration = Duration::from_millis(300);
const MAX_ARCHIVE_DIALOGS_LIMIT: i32 = 100;

pub trait ExportProgressSink: Send + Sync {
    fn emit(&self, event: ExportProgressEvent);
}

#[derive(Debug, Default)]
pub struct NoopExportProgressSink;

impl ExportProgressSink for NoopExportProgressSink {
    fn emit(&self, _event: ExportProgressEvent) {}
}

#[derive(Debug, Default)]
pub struct VecExportProgressSink {
    events: Mutex<Vec<ExportProgressEvent>>,
}

impl VecExportProgressSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take_events(&self) -> Vec<ExportProgressEvent> {
        let mut guard = self
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *guard)
    }
}

impl ExportProgressSink for VecExportProgressSink {
    fn emit(&self, event: ExportProgressEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
    }
}

pub struct TauriChannelExportProgressSink(pub tauri::ipc::Channel<ExportProgressEvent>);

impl ExportProgressSink for TauriChannelExportProgressSink {
    fn emit(&self, event: ExportProgressEvent) {
        let _ = self.0.send(event);
    }
}


/// 按 `(account_id, peer_id)` 对导出目标去重并保留首次出现顺序。
pub fn deduplicate_export_targets(targets: &[ExportTarget]) -> Vec<ExportTarget> {
    let mut seen = HashSet::with_capacity(targets.len());
    let mut deduped = Vec::with_capacity(targets.len());
    for target in targets {
        if seen.insert((target.account_id.clone(), target.peer_id)) {
            deduped.push(target.clone());
        }
    }
    deduped
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedExportTarget {
    peer_id: i64,
    start_ts: Option<i64>,
    end_ts: Option<i64>,
    incremental: bool,
    media_policy: MediaPolicy,
    max_file_size_mb: u32,
}

impl ResolvedExportTarget {
    fn resolve(req: &ExportTaskRequest, target: &ExportTarget) -> AppResult<Self> {
        let overrides = target.overrides.as_ref();
        let (start_ts, end_ts) = match overrides.and_then(|o| o.date_range.as_ref()) {
            Some(range) => (range.start_ts, range.end_ts),
            None => (req.start_ts, req.end_ts),
        };
        if let (Some(s), Some(e)) = (start_ts, end_ts)
            && s > e
        {
            return Err(AppError::InvalidInput(format!(
                "会话 {} 的开始时间戳（{s}）不能晚于结束时间戳（{e}）",
                target.peer_id
            )));
        }
        Ok(Self {
            peer_id: target.peer_id,
            start_ts,
            end_ts,
            incremental: overrides.and_then(|o| o.incremental).unwrap_or(req.incremental),
            media_policy: overrides.and_then(|o| o.media_policy).unwrap_or(req.media_policy),
            max_file_size_mb: overrides
                .and_then(|o| o.max_file_size_mb)
                .unwrap_or(req.max_file_size_mb),
        })
    }
}

#[derive(Debug)]
struct AccountBatch {
    slot: AccountSlot,
    targets: Vec<ResolvedExportTarget>,
    session: Option<TdataAccountSession>,
}

#[derive(Debug)]
struct ClientBatch {
    client: ClientWithAccounts,
    accounts: Vec<AccountBatch>,
}

struct PlannedExportBatches {
    total_dialogs: usize,
    batches: Vec<ClientBatch>,
    cached_dialogs: HashMap<(String, i64), DialogItem>,
}

/// 校验导出请求参数，解析数据库中的客户端与账号记录，并按 `client_id` -> `account_id` 确定性分组。
fn plan_export_batches(store: &Store, req: &ExportTaskRequest) -> AppResult<PlannedExportBatches> {
    if req.targets.is_empty() {
        return Err(AppError::InvalidInput(
            "export targets cannot be empty".to_string(),
        ));
    }
    if req.output_dir.trim().is_empty() {
        return Err(AppError::InvalidInput(
            "output_dir cannot be empty".to_string(),
        ));
    }
    if let (Some(s), Some(e)) = (req.start_ts, req.end_ts)
        && s > e
    {
        return Err(AppError::InvalidInput(format!(
            "start_ts ({s}) cannot exceed end_ts ({e})"
        )));
    }
    if !(-1439..=1439).contains(&req.timezone_offset_minutes) {
        return Err(AppError::InvalidInput(format!(
            "timezone_offset_minutes ({}) must be within -1439..=1439",
            req.timezone_offset_minutes
        )));
    }

    let deduped = deduplicate_export_targets(&req.targets);
    let clients = store.list_clients()?;
    let clients_by_id: HashMap<String, ClientWithAccounts> =
        clients.into_iter().map(|c| (c.id.clone(), c)).collect();

    let mut accounts_by_id: HashMap<String, AccountSlot> = HashMap::new();
    for client in clients_by_id.values() {
        for acc in &client.accounts {
            accounts_by_id.insert(acc.id.clone(), acc.clone());
        }
    }

    let mut client_order: Vec<String> = Vec::new();
    let mut client_idx_map: HashMap<String, usize> = HashMap::new();
    let mut account_idx_by_client: HashMap<(String, String), usize> = HashMap::new();
    let mut batches: Vec<ClientBatch> = Vec::new();
    let mut distinct_account_ids: Vec<String> = Vec::new();
    let mut seen_account_ids: HashSet<String> = HashSet::new();

    for target in &deduped {
        let resolved_target = ResolvedExportTarget::resolve(req, target)?;
        let slot = accounts_by_id.get(&target.account_id).ok_or_else(|| {
            AppError::NotFound(format!("account {} not found in store", target.account_id))
        })?;
        let client = clients_by_id.get(&slot.client_id).ok_or_else(|| {
            AppError::NotFound(format!("client {} not found in store", slot.client_id))
        })?;

        if seen_account_ids.insert(slot.id.clone()) {
            distinct_account_ids.push(slot.id.clone());
        }

        let c_idx = match client_idx_map.get(&client.id) {
            Some(&idx) => idx,
            None => {
                let idx = batches.len();
                client_order.push(client.id.clone());
                client_idx_map.insert(client.id.clone(), idx);
                batches.push(ClientBatch {
                    client: client.clone(),
                    accounts: Vec::new(),
                });
                idx
            }
        };

        let acc_key = (client.id.clone(), slot.id.clone());
        let a_idx = match account_idx_by_client.get(&acc_key) {
            Some(&idx) => idx,
            None => {
                let idx = batches[c_idx].accounts.len();
                account_idx_by_client.insert(acc_key, idx);
                batches[c_idx].accounts.push(AccountBatch {
                    slot: slot.clone(),
                    targets: Vec::new(),
                    session: None,
                });
                idx
            }
        };

        batches[c_idx].accounts[a_idx].targets.push(resolved_target);
    }

    let cached_list = store.query_dialogs(&DialogQueryFilter {
        account_ids: distinct_account_ids,
        ..Default::default()
    })?;
    let cached_dialogs = cached_list
        .into_iter()
        .map(|d| ((d.account_id.clone(), d.peer_id), d))
        .collect();

    Ok(PlannedExportBatches {
        total_dialogs: deduped.len(),
        batches,
        cached_dialogs,
    })
}

pub fn build_export_acquire_options(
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

/// 在申请任何 `ClientSessionLease` 之前先在内存中解锁全部涉及的 `tdata` 目录，
/// 确保密码错误或缺失密钥文件时快速失败，不误关运行中的 Telegram Desktop 客户端。
async fn unlock_all_tdata_batches(
    batches: &mut [ClientBatch],
    passcode_vault: &PasscodeVault,
    cancel: &CancellationToken,
    on_unlock_started: Option<&Arc<tokio::sync::Notify>>,
) -> AppResult<()> {
    for batch in batches.iter_mut() {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let client_id = batch.client.id.clone();
        let tdata_path = PathBuf::from(&batch.client.tdata_path);
        let passcode = passcode_vault.get_passcode(&client_id);
        let notify = on_unlock_started.map(Arc::clone);

        let join_handle = tokio::task::spawn_blocking(move || {
            if let Some(n) = notify {
                n.notify_one();
            }
            load_tdata_sessions(
                &client_id,
                &tdata_path,
                passcode.as_deref(),
            )
        });

        let sessions = run_cancellable(cancel, async move {
            join_handle
                .await
                .map_err(|e| AppError::Internal(format!("tdata unlock task panicked: {e}")))?
        })
        .await?;

        let mut by_uid: HashMap<i64, TdataAccountSession> =
            sessions.into_iter().map(|s| (s.slot.user_id, s)).collect();

        for acc_batch in &mut batch.accounts {
            let session = by_uid.remove(&acc_batch.slot.user_id).ok_or_else(|| {
                AppError::NotFound(format!(
                    "account user_id={} not found in tdata for client {}",
                    acc_batch.slot.user_id, batch.client.id
                ))
            })?;
            acc_batch.session = Some(session);
        }
    }
    Ok(())
}

/// 执行跨客户端、多账号批量导出：包含快速失败 `tdata` 解锁、按客户端隔离的 `ProcessGuard` 租约、
/// `InitTakeoutSession` 到 `GetHistory` 自动降级、增量水位线、有界并发媒体下载及 3 秒内响应取消。
pub async fn export_batch(
    store: &Store,
    passcode_vault: &PasscodeVault,
    process_guard: &ProcessGuard,
    req: &ExportTaskRequest,
    sink: &dyn ExportProgressSink,
    cancel: CancellationToken,
) -> AppResult<ExportRunSummary> {
    export_batch_with_unlock_hook(store, passcode_vault, process_guard, req, sink, cancel, None).await
}

async fn export_batch_with_unlock_hook(
    store: &Store,
    passcode_vault: &PasscodeVault,
    process_guard: &ProcessGuard,
    req: &ExportTaskRequest,
    sink: &dyn ExportProgressSink,
    cancel: CancellationToken,
    on_unlock_started: Option<Arc<tokio::sync::Notify>>,
) -> AppResult<ExportRunSummary> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    let started_at = now_unix_ts();
    let run_suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let run_id = format!("run_{started_at}_{run_suffix:08x}");

    let PlannedExportBatches {
        total_dialogs,
        mut batches,
        cached_dialogs,
    } = plan_export_batches(store, req)?;

    let bundle_config = BundleConfig {
        run_id: run_id.clone(),
        started_at,
        start_ts: req.start_ts,
        end_ts: req.end_ts,
        incremental: req.incremental,
        media_policy: req.media_policy,
        max_file_size_mb: req.max_file_size_mb,
        export_markdown: req.export_markdown,
        export_jsonl: req.export_jsonl,
        output_dir: PathBuf::from(&req.output_dir),
        timezone_offset_minutes: req.timezone_offset_minutes,
    };
    let mut writer = ExportBundleWriter::new(bundle_config)?;

    // 在触碰任何运行中的 Telegram Desktop 进程之前先完成内存解锁校验。
    unlock_all_tdata_batches(&mut batches, passcode_vault, &cancel, on_unlock_started.as_ref())
        .await?;

    writer.ensure_bundle_root_dir()?;
    let bundle_root_str = writer.bundle_root().to_string_lossy().into_owned();

    sink.emit(ExportProgressEvent::RunStarted {
        run_id: run_id.clone(),
        total_dialogs,
    });

    let mut state = RunAccumulator {
        run_id: run_id.clone(),
        started_at,
        bundle_root_str,
        total_dialogs,
        exported_dialogs: 0,
        failed_dialogs: 0,
        total_messages: 0,
        total_media: 0,
        dialog_index: 0,
        errors: Vec::new(),
        cancelled: false,
    };

    for client_batch in batches {
        if cancel.is_cancelled() {
            state.cancelled = true;
            break;
        }

        sink.emit(ExportProgressEvent::ClientPreparing {
            client_id: client_batch.client.id.clone(),
            display_name: client_batch.client.display_name.clone(),
            closing_running: client_batch.client.running_pid.is_some(),
        });

        let lease = match process_guard
            .acquire(
                build_export_acquire_options(&client_batch.client, req.force_close_running),
                cancel.clone(),
            )
            .await
        {
            Ok(lease) => lease,
            Err(AppError::Cancelled) => {
                state.cancelled = true;
                break;
            }
            Err(err @ AppError::ClientRunningConfirmationRequired { .. })
                if state.exported_dialogs == 0 && state.failed_dialogs == 0 =>
            {
                let _ = std::fs::remove_dir(writer.bundle_root());
                return Err(err);
            }
            Err(err) => {
                let err_msg = err.to_string();
                state.errors.push(err_msg.clone());
                for acc_batch in &client_batch.accounts {
                    for target in &acc_batch.targets {
                        let peer_id = target.peer_id;
                        let dialog = fallback_dialog_item(&acc_batch.slot.id, peer_id, &cached_dialogs);
                        state.failed_dialogs += 1;
                        state.dialog_index += 1;
                        writer.record_dialog_failure(
                            &acc_batch.slot,
                            &dialog,
                            String::new(),
                            &err_msg,
                        );
                        sink.emit(ExportProgressEvent::DialogFailed {
                            run_id: run_id.clone(),
                            account_id: acc_batch.slot.id.clone(),
                            peer_id,
                            error: err_msg.clone(),
                        });
                    }
                }
                continue;
            }
        };

        let connect_opts = SessionConnectOptions {
            proxy: client_batch.client.proxy.clone(),
            ..SessionConnectOptions::default()
        };

        for acc_batch in client_batch.accounts {
            if cancel.is_cancelled() {
                state.cancelled = true;
                break;
            }
            let Some(session) = acc_batch.session else {
                let err_msg = format!("missing unlocked session for account {}", acc_batch.slot.id);
                state.errors.push(err_msg.clone());
                writer.record_run_error(&err_msg);
                for target in &acc_batch.targets {
                    let peer_id = target.peer_id;
                    let dialog = fallback_dialog_item(&acc_batch.slot.id, peer_id, &cached_dialogs);
                    state.failed_dialogs += 1;
                    state.dialog_index += 1;
                    writer.record_dialog_failure(
                        &acc_batch.slot,
                        &dialog,
                        String::new(),
                        &err_msg,
                    );
                    sink.emit(ExportProgressEvent::DialogFailed {
                        run_id: run_id.clone(),
                        account_id: acc_batch.slot.id.clone(),
                        peer_id,
                        error: err_msg.clone(),
                    });
                }
                continue;
            };

            let handle = match connect_from_session(session, &connect_opts, &cancel).await {
                Ok(h) => h,
                Err(AppError::Cancelled) => {
                    state.cancelled = true;
                    break;
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    state.errors.push(err_msg.clone());
                    for target in &acc_batch.targets {
                        let peer_id = target.peer_id;
                        let dialog =
                            fallback_dialog_item(&acc_batch.slot.id, peer_id, &cached_dialogs);
                        state.failed_dialogs += 1;
                        state.dialog_index += 1;
                        writer.record_dialog_failure(
                            &acc_batch.slot,
                            &dialog,
                            String::new(),
                            &err_msg,
                        );
                        sink.emit(ExportProgressEvent::DialogFailed {
                            run_id: run_id.clone(),
                            account_id: acc_batch.slot.id.clone(),
                            peer_id,
                            error: err_msg.clone(),
                        });
                    }
                    continue;
                }
            };

            let accounted_before = state.exported_dialogs + state.failed_dialogs;
            let res = export_account_dialogs(
                store,
                &handle,
                &acc_batch.slot,
                &acc_batch.targets,
                &cached_dialogs,
                &mut writer,
                &mut state,
                sink,
                &cancel,
            )
            .await;

            let shutdown_timeout = if cancel.is_cancelled() {
                CANCEL_SHUTDOWN_TIMEOUT
            } else {
                DEFAULT_SHUTDOWN_TIMEOUT
            };
            handle.shutdown_within(shutdown_timeout).await;

            if matches!(res, Err(AppError::Cancelled)) || cancel.is_cancelled() {
                state.cancelled = true;
                break;
            }
            if let Err(err) = res {
                let err_msg = err.to_string();
                state.errors.push(err_msg.clone());
                writer.record_run_error(&err_msg);
                let already_accounted = (state.exported_dialogs + state.failed_dialogs)
                    .saturating_sub(accounted_before);
                for target in acc_batch.targets.iter().skip(already_accounted) {
                    let peer_id = target.peer_id;
                    let dialog = fallback_dialog_item(&acc_batch.slot.id, peer_id, &cached_dialogs);
                    state.failed_dialogs += 1;
                    state.dialog_index += 1;
                    writer.record_dialog_failure(
                        &acc_batch.slot,
                        &dialog,
                        String::new(),
                        &err_msg,
                    );
                    sink.emit(ExportProgressEvent::DialogFailed {
                        run_id: run_id.clone(),
                        account_id: acc_batch.slot.id.clone(),
                        peer_id,
                        error: err_msg.clone(),
                    });
                }
            }
        }

        if lease.will_relaunch() {
            // 断开连接后留出短暂 TCP FIN 排空窗口，避免原客户端立刻重连触发 auth_key 冲突。
            tokio::time::sleep(POST_DISCONNECT_DRAIN_DELAY).await;
        }
        let relaunched = lease.release().unwrap_or(false);
        sink.emit(ExportProgressEvent::ClientRestored {
            client_id: client_batch.client.id,
            relaunched,
        });

        if state.cancelled {
            break;
        }
    }

    if state.cancelled || cancel.is_cancelled() {
        sink.emit(ExportProgressEvent::Cancelling {
            run_id: run_id.clone(),
        });
        let summary = state.into_summary("cancelled");
        let _ = writer.finalize_summary(&summary);
        let _ = store.insert_export_run(&summary);
        sink.emit(ExportProgressEvent::RunFinished { summary });
        return Err(AppError::Cancelled);
    }

    let status = if state.failed_dialogs == 0
        && state.errors.is_empty()
        && state.exported_dialogs == state.total_dialogs
    {
        "completed"
    } else if state.exported_dialogs > 0 {
        "partial"
    } else {
        "failed"
    };
    let summary = state.into_summary(status);
    writer.finalize_summary(&summary)?;
    store.insert_export_run(&summary)?;
    sink.emit(ExportProgressEvent::RunFinished {
        summary: summary.clone(),
    });
    Ok(summary)
}

struct RunAccumulator {
    run_id: String,
    started_at: i64,
    bundle_root_str: String,
    total_dialogs: usize,
    exported_dialogs: usize,
    failed_dialogs: usize,
    total_messages: u64,
    total_media: u64,
    dialog_index: usize,
    errors: Vec<String>,
    cancelled: bool,
}

impl RunAccumulator {
    fn into_summary(self, status: &str) -> ExportRunSummary {
        ExportRunSummary {
            run_id: self.run_id,
            started_at: self.started_at,
            finished_at: now_unix_ts(),
            output_dir: self.bundle_root_str,
            total_dialogs: self.total_dialogs,
            exported_dialogs: self.exported_dialogs,
            failed_dialogs: self.failed_dialogs,
            total_messages: self.total_messages,
            total_media: self.total_media,
            status: status.to_string(),
            errors: self.errors,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn export_account_dialogs(
    store: &Store,
    handle: &TelegramSessionHandle,
    slot: &AccountSlot,
    targets: &[ResolvedExportTarget],
    cached_dialogs: &HashMap<(String, i64), DialogItem>,
    writer: &mut ExportBundleWriter,
    state: &mut RunAccumulator,
    sink: &dyn ExportProgressSink,
    cancel: &CancellationToken,
) -> AppResult<()> {
    let peer_ids: Vec<i64> = targets.iter().map(|t| t.peer_id).collect();
    let resolved_peers =
        resolve_account_peers(handle, slot, &peer_ids, cached_dialogs, cancel).await?;
    let driver = LiveTelegramDriver { handle };
    let media_downloader = Arc::new(LiveMediaDownloader {
        client: handle.client().clone(),
    });
    let mut takeout = TakeoutSession::init(&driver, cancel).await?;
    let media_semaphore = Arc::new(Semaphore::new(DEFAULT_MEDIA_CONCURRENCY));
    let mut account_failed = 0usize;

    for target in targets {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }

        let peer_id = target.peer_id;
        state.dialog_index += 1;
        let current_idx = state.dialog_index;
        let resolved = resolved_peers.get(&peer_id);
        let dialog_meta = resolved
            .map(|r| r.dialog.clone())
            .unwrap_or_else(|| fallback_dialog_item(&slot.id, peer_id, cached_dialogs));

        sink.emit(ExportProgressEvent::DialogStarted {
            run_id: state.run_id.clone(),
            account_id: slot.id.clone(),
            peer_id,
            title: dialog_meta.title.clone(),
            index: current_idx,
            total_dialogs: state.total_dialogs,
        });

        let Some(peer_info) = resolved else {
            let err_msg = format!("invalid peer_id: {peer_id}");
            state.failed_dialogs += 1;
            account_failed += 1;
            state.errors.push(err_msg.clone());
            writer.record_dialog_failure(slot, &dialog_meta, String::new(), &err_msg);
            sink.emit(ExportProgressEvent::DialogFailed {
                run_id: state.run_id.clone(),
                account_id: slot.id.clone(),
                peer_id,
                error: err_msg,
            });
            continue;
        };

        let layout = match writer.allocate_dialog_layout(slot, &dialog_meta) {
            Ok(l) => l,
            Err(err) => {
                let err_msg = err.to_string();
                state.failed_dialogs += 1;
                account_failed += 1;
                state.errors.push(err_msg.clone());
                writer.record_dialog_failure(slot, &dialog_meta, String::new(), &err_msg);
                sink.emit(ExportProgressEvent::DialogFailed {
                    run_id: state.run_id.clone(),
                    account_id: slot.id.clone(),
                    peer_id,
                    error: err_msg,
                });
                continue;
            }
        };

        match export_single_dialog(
            store,
            &driver,
            &media_downloader,
            &mut takeout,
            slot,
            peer_info,
            target,
            &layout,
            &media_semaphore,
            writer,
            state,
            sink,
            cancel,
        )
        .await
        {
            Ok((exported_msgs, downloaded_media)) => {
                state.exported_dialogs += 1;
                state.total_messages += exported_msgs;
                state.total_media += downloaded_media;
                sink.emit(ExportProgressEvent::DialogCompleted {
                    run_id: state.run_id.clone(),
                    account_id: slot.id.clone(),
                    peer_id,
                    exported_messages: exported_msgs,
                    exported_media: downloaded_media,
                });
            }
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(err) => {
                let err_msg = err.to_string();
                state.failed_dialogs += 1;
                account_failed += 1;
                state.errors.push(err_msg.clone());
                writer.record_dialog_failure(slot, &dialog_meta, layout.rel_dir.clone(), &err_msg);
                sink.emit(ExportProgressEvent::DialogFailed {
                    run_id: state.run_id.clone(),
                    account_id: slot.id.clone(),
                    peer_id,
                    error: err_msg,
                });
            }
        }
    }

    if !cancel.is_cancelled() {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {},
            _ = takeout.finish(&driver, account_failed == 0) => {},
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn export_single_dialog<D: HistoryRpcDriver, M: MediaDownloadDriver + 'static>(
    store: &Store,
    driver: &D,
    media_downloader: &Arc<M>,
    takeout: &mut TakeoutSession,
    slot: &AccountSlot,
    peer_info: &ResolvedTargetPeer,
    target: &ResolvedExportTarget,
    layout: &DialogBundleLayout,
    media_semaphore: &Arc<Semaphore>,
    writer: &mut ExportBundleWriter,
    state: &RunAccumulator,
    sink: &dyn ExportProgressSink,
    cancel: &CancellationToken,
) -> AppResult<(u64, u64)> {
    let watermark_before = if target.incremental {
        store
            .get_watermark(&slot.id, peer_info.dialog.peer_id)?
            .map(|w| w.last_exported_msg_id)
            .filter(|&id| id > 0)
    } else {
        None
    };

    let progress_cb = |count: u64| {
        sink.emit(ExportProgressEvent::DialogProgress {
            run_id: state.run_id.clone(),
            account_id: slot.id.clone(),
            peer_id: peer_info.dialog.peer_id,
            exported_messages: count,
            exported_media: 0,
        });
    };

    let history = collect_dialog_history(
        driver,
        takeout,
        slot,
        &peer_info.dialog,
        peer_info.peer_ref,
        target.start_ts,
        target.end_ts,
        watermark_before,
        Some(&progress_cb),
        cancel,
    )
    .await?;

    let mut raw_messages = history.messages;
    let mut speakers = history.speakers;
    let mut media_jobs: Vec<PendingMediaDownload> = Vec::new();
    let mut used_media_names: HashSet<String> = HashSet::new();
    let mut all_attachments: Vec<BundleAttachment> = Vec::new();

    for (msg_idx, msg_item) in raw_messages.iter_mut().enumerate() {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let msg_id = msg_item.bundle.msg_id;
        let Some(raw_media) = msg_item.raw_media.take() else {
            continue;
        };

        if let Some(parsed) = inspect_message_media(raw_media) {
            match should_download_media(
                target.media_policy,
                parsed.class,
                parsed.size_bytes,
                target.max_file_size_mb,
            ) {
                Ok(()) => {
                    let safe_name = sanitize_media_filename(
                        parsed.original_filename.as_deref(),
                        msg_id,
                        parsed.default_ext,
                        layout.media_max_units,
                        &mut used_media_names,
                    );
                    let final_path = layout.media_dir.join(&safe_name);
                    let rel_path = format!("media/{safe_name}");

                    if is_complete_file_on_disk(&final_path, parsed.size_bytes) {
                        let att = BundleAttachment {
                            msg_id,
                            attachment_index: 0,
                            kind: parsed.kind_label.to_string(),
                            original_filename: parsed.original_filename,
                            mime_type: parsed.mime_type,
                            size_bytes: parsed.size_bytes,
                            status: AttachmentStatus::Downloaded,
                            reason: Some("skipped_existing".to_string()),
                            rel_path: Some(rel_path),
                        };
                        msg_item.bundle.attachments.push(att.clone());
                        all_attachments.push(att);
                    } else if let Some(downloadable) = parsed.downloadable {
                        let att_idx = msg_item.bundle.attachments.len();
                        let att = BundleAttachment {
                            msg_id,
                            attachment_index: att_idx,
                            kind: parsed.kind_label.to_string(),
                            original_filename: parsed.original_filename,
                            mime_type: parsed.mime_type,
                            size_bytes: parsed.size_bytes,
                            status: AttachmentStatus::Failed,
                            reason: Some("pending".to_string()),
                            rel_path: None,
                        };
                        let global_att_idx = all_attachments.len();
                        msg_item.bundle.attachments.push(att.clone());
                        all_attachments.push(att);

                        media_jobs.push(PendingMediaDownload {
                            msg_idx,
                            att_idx,
                            global_att_idx,
                            downloadable,
                            final_path,
                            rel_path,
                        });
                    } else {
                        let att = BundleAttachment {
                            msg_id,
                            attachment_index: 0,
                            kind: parsed.kind_label.to_string(),
                            original_filename: parsed.original_filename,
                            mime_type: parsed.mime_type,
                            size_bytes: parsed.size_bytes,
                            status: AttachmentStatus::MetadataOnly,
                            reason: Some("empty_media_location".to_string()),
                            rel_path: None,
                        };
                        msg_item.bundle.attachments.push(att.clone());
                        all_attachments.push(att);
                    }
                }
                Err(reason) => {
                    let status = if reason == "metadata_only" || reason == "non_downloadable" {
                        AttachmentStatus::MetadataOnly
                    } else {
                        AttachmentStatus::Skipped
                    };
                    let att = BundleAttachment {
                        msg_id,
                        attachment_index: 0,
                        kind: parsed.kind_label.to_string(),
                        original_filename: parsed.original_filename,
                        mime_type: parsed.mime_type,
                        size_bytes: parsed.size_bytes,
                        status,
                        reason: Some(reason.to_string()),
                        rel_path: None,
                    };
                    msg_item.bundle.attachments.push(att.clone());
                    all_attachments.push(att);
                }
            }
        }
    }

    if !media_jobs.is_empty() {
        tokio::fs::create_dir_all(&layout.media_dir).await?;
        let outcomes = download_media_jobs_concurrent(
            media_downloader,
            media_semaphore,
            &layout.media_dir,
            media_jobs,
            cancel,
            |downloaded_so_far| {
                sink.emit(ExportProgressEvent::DialogProgress {
                    run_id: state.run_id.clone(),
                    account_id: slot.id.clone(),
                    peer_id: peer_info.dialog.peer_id,
                    exported_messages: raw_messages.len() as u64,
                    exported_media: downloaded_so_far,
                });
            },
        )
        .await?;

        for outcome in outcomes {
            let (status, reason, rel_path) = match outcome.result {
                Ok(rel) => (AttachmentStatus::Downloaded, None, Some(rel)),
                Err(err_reason) => (AttachmentStatus::Failed, Some(err_reason), None),
            };
            if let Some(att) = raw_messages[outcome.msg_idx]
                .bundle
                .attachments
                .get_mut(outcome.att_idx)
            {
                att.status = status;
                att.reason = reason.clone();
                att.rel_path = rel_path.clone();
            }
            if let Some(att) = all_attachments.get_mut(outcome.global_att_idx) {
                att.status = status;
                att.reason = reason;
                att.rel_path = rel_path;
            }
        }
    }

    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    // 若存在己方发出的消息，确保发言人映射表包含当前账号信息。
    speakers.entry(slot.user_id).or_insert_with(|| SpeakerInfo {
        user_id: slot.user_id,
        name: slot
            .display_name
            .clone()
            .unwrap_or_else(|| format!("User {}", slot.user_id)),
        username: slot.username.clone(),
        is_bot: false,
        speaker_type: "user".to_string(),
        rank: None,
    });

    let bundle_messages: Vec<BundleMessage> = raw_messages.into_iter().map(|m| m.bundle).collect();
    let exported_msgs_count = bundle_messages.len() as u64;
    let downloaded_media_count = all_attachments
        .iter()
        .filter(|a| a.status == AttachmentStatus::Downloaded)
        .count() as u64;

    let watermark_after = history
        .max_exported_msg_id
        .or(watermark_before);

    let bundle_data = BundleDialogData {
        account: slot.clone(),
        dialog: peer_info.dialog.clone(),
        messages: bundle_messages,
        speakers,
        attachments: all_attachments,
        watermark_before_msg_id: watermark_before,
        watermark_after_msg_id: watermark_after,
        export_window: Some(BundleDialogWindowOverride {
            start_ts: target.start_ts,
            end_ts: target.end_ts,
            incremental: target.incremental,
        }),
    };

    writer.write_dialog_bundle(layout, &bundle_data)?;

    // 水位线提交规则：仅在归档文件写入成功且任务未被取消时推进水位线。
    if !cancel.is_cancelled()
        && let (Some(max_msg_id), Some(max_ts)) =
            (history.max_exported_msg_id, history.max_exported_ts)
        && max_msg_id > 0
    {
        store.upsert_watermark(&ExportWatermark {
            account_id: slot.id.clone(),
            peer_id: peer_info.dialog.peer_id,
            last_exported_msg_id: max_msg_id,
            last_exported_ts: max_ts,
            updated_at: now_unix_ts(),
        })?;
    }

    Ok((exported_msgs_count, downloaded_media_count))
}


async fn invoke_cancellable_flood<T, F, Fut>(
    handle: &TelegramSessionHandle,
    cancel: &CancellationToken,
    mut op: F,
) -> AppResult<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, InvocationError>>,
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
                    cancellable_sleep(Duration::from_secs(wait_secs.max(1)), cancel).await?;
                    continue;
                }
                return Err(AppError::Telegram(msg));
            }
            Err(other) => return Err(other),
        }
    }
}

async fn cancellable_sleep(duration: Duration, cancel: &CancellationToken) -> AppResult<()> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AppError::Cancelled),
        _ = tokio::time::sleep(duration) => Ok(()),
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

fn fallback_dialog_item(
    account_id: &str,
    peer_id: i64,
    cached_dialogs: &HashMap<(String, i64), DialogItem>,
) -> DialogItem {
    if let Some(existing) = cached_dialogs.get(&(account_id.to_string(), peer_id)) {
        return existing.clone();
    }
    let chat_type = match PeerId::from_bot_api_dialog_id(peer_id).map(PeerId::kind) {
        Some(PeerKind::User) => ChatType::DirectMessage,
        Some(PeerKind::Chat) => ChatType::BasicGroup,
        Some(PeerKind::Channel) | None => ChatType::PrivateGroup,
    };
    DialogItem {
        account_id: account_id.to_string(),
        peer_id,
        title: format!("Dialog {peer_id}"),
        username: None,
        chat_type,
        folders: Vec::new(),
        last_message_at: 0,
        last_message_preview: String::new(),
        unread_count: 0,
        synced_at: now_unix_ts(),
    }
}

fn now_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
