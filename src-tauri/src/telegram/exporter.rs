use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use grammers_client::Client;
use grammers_client::media::Media;
use grammers_mtsender::{InvocationError, RpcError};
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};
use grammers_tl_types as tl;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::db::Store;
use crate::discovery::{AcquireOptions, ProcessGuard, resolve_roaming_appdata_dir};
use crate::error::{AppError, AppResult, sanitize_error_message};
use crate::formatter::{
    AttachmentStatus, BundleAttachment, BundleConfig, BundleDialogData, BundleMessage,
    DialogBundleLayout, ExportBundleWriter, SpeakerInfo, sanitize_media_filename,
};
use crate::models::{
    AccountSlot, ChatType, ClientWithAccounts, DialogItem, DialogQueryFilter, ExportProgressEvent,
    ExportRunSummary, ExportTarget, ExportTaskRequest, ExportWatermark, MediaPolicy,
};

use super::active_filter::{classify_peer_chat_type, compute_boundary_probe_offset_date};
use super::client_factory::{
    DEFAULT_SHUTDOWN_TIMEOUT, SessionConnectOptions, TelegramSessionHandle, connect_from_session,
    run_cancellable,
};
use super::tdata_bridge::{PasscodeVault, TdataAccountSession, load_tdata_sessions};

const HISTORY_PAGE_LIMIT: i32 = 100;
const REPLY_FETCH_CHUNK_SIZE: usize = 100;
const REPLY_SNIPPET_MAX_CHARS: usize = 80;
const MAX_FLOOD_WAIT_RETRY_SECS: u64 = 30;
const DEFAULT_MEDIA_CONCURRENCY: usize = 3;
const CANCEL_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(800);
const FINISH_TAKEOUT_TIMEOUT: Duration = Duration::from_millis(800);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaClass {
    Photo,
    ImageDocument,
    DocumentFile,
    Video,
    Audio,
    Sticker,
    NonDownloadable,
}

/// Evaluates whether a media attachment should be downloaded under `policy` and `max_file_size_mb`.
pub fn should_download_media(
    policy: MediaPolicy,
    class: MediaClass,
    size_bytes: Option<u64>,
    max_file_size_mb: u32,
) -> Result<(), &'static str> {
    if class == MediaClass::NonDownloadable {
        return Err("non_downloadable");
    }
    if policy == MediaPolicy::MetadataOnly {
        return Err("metadata_only");
    }

    let allowed = match policy {
        MediaPolicy::All => true,
        MediaPolicy::DocumentsAndImages => {
            matches!(
                class,
                MediaClass::Photo | MediaClass::ImageDocument | MediaClass::DocumentFile
            )
        }
        MediaPolicy::ImagesOnly => {
            matches!(class, MediaClass::Photo | MediaClass::ImageDocument)
        }
        MediaPolicy::DocumentsOnly => {
            matches!(class, MediaClass::DocumentFile | MediaClass::ImageDocument)
        }
        MediaPolicy::MetadataOnly => false,
    };
    if !allowed {
        return Err("policy_excluded");
    }

    if max_file_size_mb > 0 {
        let max_bytes = u64::from(max_file_size_mb).saturating_mul(1024 * 1024);
        if size_bytes.is_some_and(|s| s > max_bytes) {
            return Err("exceeds_max_file_size");
        }
    }

    Ok(())
}

/// Deduplicates `ExportTarget` items by `(account_id, peer_id)` preserving first-seen order.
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

#[derive(Debug)]
struct AccountBatch {
    slot: AccountSlot,
    peer_ids: Vec<i64>,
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

/// Validates request parameters, resolves stored client/account records, groups targets
/// deterministically by `client_id` -> `account_id`.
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
                    peer_ids: Vec::new(),
                    session: None,
                });
                idx
            }
        };

        batches[c_idx].accounts[a_idx].peer_ids.push(target.peer_id);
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

/// Unlocks ALL involved `tdata` directories in memory BEFORE acquiring any `ClientSessionLease`
/// so passcode errors or missing key files fail fast without closing running Telegram Desktop clients.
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
                passcode.as_deref().map(String::as_str),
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

/// Executes a multi-client, multi-account batch export with fail-fast `tdata` unlock,
/// per-client `ProcessGuard` leases, `InitTakeoutSession` -> `GetHistory` fallback,
/// incremental watermarks, bounded concurrent media downloads, and `< 3s` cancellation.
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
    let run_id = format!("run_{started_at}_{:08x}", rand::random::<u32>());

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

    // Fail-fast in-memory unlock BEFORE touching any running Telegram Desktop process.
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
                let err_msg = sanitize_error_message(&err.to_string());
                state.errors.push(err_msg.clone());
                for acc_batch in &client_batch.accounts {
                    for &peer_id in &acc_batch.peer_ids {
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
                for &peer_id in &acc_batch.peer_ids {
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
                    let err_msg = sanitize_error_message(&err.to_string());
                    state.errors.push(err_msg.clone());
                    for &peer_id in &acc_batch.peer_ids {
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
                &acc_batch.peer_ids,
                &cached_dialogs,
                req,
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
                let err_msg = sanitize_error_message(&err.to_string());
                state.errors.push(err_msg.clone());
                writer.record_run_error(&err_msg);
                let already_accounted = (state.exported_dialogs + state.failed_dialogs)
                    .saturating_sub(accounted_before);
                for &peer_id in acc_batch.peer_ids.iter().skip(already_accounted) {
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

        let relaunched = lease.release().await.unwrap_or(false);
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
    peer_ids: &[i64],
    cached_dialogs: &HashMap<(String, i64), DialogItem>,
    req: &ExportTaskRequest,
    writer: &mut ExportBundleWriter,
    state: &mut RunAccumulator,
    sink: &dyn ExportProgressSink,
    cancel: &CancellationToken,
) -> AppResult<()> {
    let resolved_peers =
        resolve_account_peers(handle, slot, peer_ids, cached_dialogs, cancel).await?;
    let driver = LiveTelegramDriver { handle };
    let media_downloader = Arc::new(LiveMediaDownloader {
        client: handle.client().clone(),
    });
    let mut takeout = TakeoutSession::init(&driver, cancel).await?;
    let media_semaphore = Arc::new(Semaphore::new(DEFAULT_MEDIA_CONCURRENCY));
    let mut account_failed = 0usize;

    for &peer_id in peer_ids {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }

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
                let err_msg = sanitize_error_message(&err.to_string());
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
            req,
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
                let err_msg = sanitize_error_message(&err.to_string());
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
    req: &ExportTaskRequest,
    layout: &DialogBundleLayout,
    media_semaphore: &Arc<Semaphore>,
    writer: &mut ExportBundleWriter,
    state: &RunAccumulator,
    sink: &dyn ExportProgressSink,
    cancel: &CancellationToken,
) -> AppResult<(u64, u64)> {
    let watermark_before = if req.incremental {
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
        req.start_ts,
        req.end_ts,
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
                req.media_policy,
                parsed.class,
                parsed.size_bytes,
                req.max_file_size_mb,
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

    // Ensure self speaker is present if any outgoing messages exist.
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
    };

    writer.write_dialog_bundle(layout, &bundle_data)?;

    // Watermark Commit Rule: ONLY advance watermark after bundle write succeeds AND !cancel.is_cancelled().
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

#[derive(Debug, Clone)]
struct ResolvedTargetPeer {
    peer_ref: PeerRef,
    dialog: DialogItem,
}

async fn resolve_account_peers(
    handle: &TelegramSessionHandle,
    slot: &AccountSlot,
    peer_ids: &[i64],
    cached_dialogs: &HashMap<(String, i64), DialogItem>,
    cancel: &CancellationToken,
) -> AppResult<HashMap<i64, ResolvedTargetPeer>> {
    let client = handle.client();
    let mut resolved: HashMap<i64, ResolvedTargetPeer> = HashMap::new();
    let mut pending: HashMap<i64, PeerId> = HashMap::new();

    for &raw_id in peer_ids {
        let Some(pid) = PeerId::from_bot_api_dialog_id(raw_id) else {
            continue;
        };
        if raw_id == slot.user_id {
            resolved.insert(
                raw_id,
                ResolvedTargetPeer {
                    peer_ref: PeerRef {
                        id: PeerId::self_user(),
                        auth: PeerAuth::default(),
                    },
                    dialog: cached_dialogs
                        .get(&(slot.id.clone(), raw_id))
                        .cloned()
                        .unwrap_or_else(|| DialogItem {
                            account_id: slot.id.clone(),
                            peer_id: raw_id,
                            title: slot
                                .display_name
                                .clone()
                                .unwrap_or_else(|| format!("User {raw_id}")),
                            username: slot.username.clone(),
                            chat_type: ChatType::DirectMessage,
                            folders: Vec::new(),
                            last_message_at: 0,
                            last_message_preview: String::new(),
                            unread_count: 0,
                            synced_at: now_unix_ts(),
                        }),
                },
            );
        } else if pid.kind() == PeerKind::Chat {
            resolved.insert(
                raw_id,
                ResolvedTargetPeer {
                    peer_ref: pid.to_ambient_ref(),
                    dialog: fallback_dialog_item(&slot.id, raw_id, cached_dialogs),
                },
            );
        } else {
            pending.insert(raw_id, pid);
        }
    }

    if pending.is_empty() {
        return Ok(resolved);
    }

    let mut saw_archive_folder = false;
    let mut dialogs_iter = client.iter_dialogs();
    while !pending.is_empty() {
        let mut retried_flood = false;
        let next_opt = loop {
            match run_cancellable(cancel, async {
                dialogs_iter
                    .next()
                    .await
                    .map_err(|err| handle.map_invocation_error(err))
            })
            .await
            {
                Ok(val) => break val,
                Err(AppError::Telegram(msg)) if !retried_flood => {
                    if let Some(wait_secs) = parse_flood_wait_seconds(&msg)
                        && wait_secs <= MAX_FLOOD_WAIT_RETRY_SECS
                    {
                        retried_flood = true;
                        cancellable_sleep(Duration::from_secs(wait_secs.max(1)), cancel).await?;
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

        if let Some(bot_id) = dialog.peer_id().bot_api_dialog_id()
            && pending.remove(&bot_id).is_some()
        {
            let (chat_type, username) = classify_peer_chat_type(dialog.peer());
            let title = {
                let raw_name = dialog.peer().name().unwrap_or("").trim();
                if raw_name.is_empty() {
                    cached_dialogs
                        .get(&(slot.id.clone(), bot_id))
                        .map(|d| d.title.clone())
                        .unwrap_or_else(|| format!("Dialog {bot_id}"))
                } else {
                    raw_name.to_string()
                }
            };
            let existing = cached_dialogs.get(&(slot.id.clone(), bot_id));
            let item = DialogItem {
                account_id: slot.id.clone(),
                peer_id: bot_id,
                title,
                username: username.or_else(|| existing.and_then(|d| d.username.clone())),
                chat_type,
                folders: existing.map(|d| d.folders.clone()).unwrap_or_default(),
                last_message_at: existing.map_or(0, |d| d.last_message_at),
                last_message_preview: existing
                    .map(|d| d.last_message_preview.clone())
                    .unwrap_or_default(),
                unread_count: existing.map_or(0, |d| d.unread_count),
                synced_at: now_unix_ts(),
            };
            resolved.insert(
                bot_id,
                ResolvedTargetPeer {
                    peer_ref: dialog.peer_ref(),
                    dialog: item,
                },
            );
        }
    }

    if !pending.is_empty() && saw_archive_folder {
        resolve_from_archived_dialogs(
            handle,
            slot,
            &mut pending,
            &mut resolved,
            cached_dialogs,
            cancel,
        )
        .await?;
    }

    // Last-resort ambient PeerRef for contacts/public peers not returned by iter_dialogs.
    for (bot_id, pid) in pending {
        resolved.insert(
            bot_id,
            ResolvedTargetPeer {
                peer_ref: pid.to_ambient_ref(),
                dialog: fallback_dialog_item(&slot.id, bot_id, cached_dialogs),
            },
        );
    }

    Ok(resolved)
}

async fn resolve_from_archived_dialogs(
    handle: &TelegramSessionHandle,
    slot: &AccountSlot,
    pending: &mut HashMap<i64, PeerId>,
    resolved: &mut HashMap<i64, ResolvedTargetPeer>,
    cached_dialogs: &HashMap<(String, i64), DialogItem>,
    cancel: &CancellationToken,
) -> AppResult<()> {
    let client = handle.client();
    let mut offset_date = 0i32;
    let mut offset_id = 0i32;
    let mut offset_peer = tl::enums::InputPeer::Empty;

    while !pending.is_empty() {
        let req = tl::functions::messages::GetDialogs {
            exclude_pinned: false,
            folder_id: Some(1),
            offset_date,
            offset_id,
            offset_peer: offset_peer.clone(),
            limit: MAX_ARCHIVE_DIALOGS_LIMIT,
            hash: 0,
        };
        let resp = invoke_cancellable_flood(handle, cancel, || client.invoke(&req)).await?;
        let (dialogs, messages, users, chats, is_last_chunk) = match resp {
            tl::enums::messages::Dialogs::Dialogs(d) => {
                (d.dialogs, d.messages, d.users, d.chats, true)
            }
            tl::enums::messages::Dialogs::Slice(d) => {
                let last = d.dialogs.len()
                    < usize::try_from(MAX_ARCHIVE_DIALOGS_LIMIT).unwrap_or(100);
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
        let msg_dates: HashMap<(i64, i32), i32> = messages
            .iter()
            .filter_map(|m| {
                let pid = match m {
                    tl::enums::Message::Empty(e) => e.peer_id.as_ref()?,
                    tl::enums::Message::Message(msg) => &msg.peer_id,
                    tl::enums::Message::Service(svc) => &svc.peer_id,
                };
                let bot_id = tl_peer_to_bot_api_id(pid)?;
                let date = match m {
                    tl::enums::Message::Empty(_) => 0,
                    tl::enums::Message::Message(msg) => msg.date,
                    tl::enums::Message::Service(svc) => svc.date,
                };
                Some(((bot_id, m.id()), date))
            })
            .collect();

        let mut next_offset_date = 0i32;
        let mut next_offset_id = 0i32;
        let mut next_offset_peer = tl::enums::InputPeer::Empty;

        for raw_dialog in &dialogs {
            let tl::enums::Dialog::Dialog(d) = raw_dialog else {
                continue;
            };
            let Some(bot_id) = tl_peer_to_bot_api_id(&d.peer) else {
                continue;
            };

            let input_peer_opt = match &d.peer {
                tl::enums::Peer::User(u) => user_map.get(&u.user_id).map(|usr| {
                    let pref = PeerRef::from(usr);
                    let inp: tl::enums::InputPeer = pref.into();
                    (pref, inp, user_display_name(usr), user_username(usr), ChatType::DirectMessage)
                }),
                tl::enums::Peer::Chat(c) => chat_map.get(&c.chat_id).map(|ch| {
                    let pref = PeerRef::from(ch);
                    let inp: tl::enums::InputPeer = pref.into();
                    let (title, uname, ctype) = chat_display_info(ch);
                    (pref, inp, title, uname, ctype)
                }),
                tl::enums::Peer::Channel(c) => chat_map.get(&c.channel_id).map(|ch| {
                    let pref = PeerRef::from(ch);
                    let inp: tl::enums::InputPeer = pref.into();
                    let (title, uname, ctype) = chat_display_info(ch);
                    (pref, inp, title, uname, ctype)
                }),
            };

            if let Some((pref, inp, title, uname, ctype)) = input_peer_opt {
                if let Some(&date) = msg_dates.get(&(bot_id, d.top_message))
                    && date > 0
                {
                    next_offset_date = date;
                    next_offset_id = d.top_message;
                    next_offset_peer = inp;
                }

                if pending.remove(&bot_id).is_some() {
                    let existing = cached_dialogs.get(&(slot.id.clone(), bot_id));
                    resolved.insert(
                        bot_id,
                        ResolvedTargetPeer {
                            peer_ref: pref,
                            dialog: DialogItem {
                                account_id: slot.id.clone(),
                                peer_id: bot_id,
                                title,
                                username: uname.or_else(|| existing.and_then(|e| e.username.clone())),
                                chat_type: ctype,
                                folders: existing.map(|e| e.folders.clone()).unwrap_or_default(),
                                last_message_at: existing.map_or(0, |e| e.last_message_at),
                                last_message_preview: existing
                                    .map(|e| e.last_message_preview.clone())
                                    .unwrap_or_default(),
                                unread_count: existing.map_or(0, |e| e.unread_count),
                                synced_at: now_unix_ts(),
                            },
                        },
                    );
                }
            }
        }

        if is_last_chunk || next_offset_date == 0 {
            break;
        }
        offset_date = next_offset_date;
        offset_id = next_offset_id;
        offset_peer = next_offset_peer;
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TakeoutMode {
    Active(i64),
    FallbackDirect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TakeoutReject {
    TakeoutError(String),
}

#[derive(Debug, Clone, Copy)]
struct HistoryPageParams {
    peer_ref: PeerRef,
    offset_id: i32,
    offset_date: i32,
    limit: i32,
    min_id: i32,
}

trait HistoryRpcDriver: Send + Sync {
    async fn init_takeout(&self, cancel: &CancellationToken) -> AppResult<Result<i64, String>>;

    async fn finish_takeout(&self, success: bool);

    async fn get_history(
        &self,
        takeout_id: Option<i64>,
        params: HistoryPageParams,
        cancel: &CancellationToken,
    ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>>;

    async fn get_messages_by_ids(
        &self,
        takeout_id: Option<i64>,
        peer_ref: PeerRef,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>>;
}

struct TakeoutSession {
    mode: TakeoutMode,
}

impl TakeoutSession {
    async fn init<D: HistoryRpcDriver>(driver: &D, cancel: &CancellationToken) -> AppResult<Self> {
        match driver.init_takeout(cancel).await? {
            Ok(id) => Ok(Self {
                mode: TakeoutMode::Active(id),
            }),
            Err(reason) => {
                tracing::warn!(reason = %reason, "InitTakeoutSession unavailable; falling back to direct GetHistory");
                Ok(Self {
                    mode: TakeoutMode::FallbackDirect,
                })
            }
        }
    }

    fn current_takeout_id(&self) -> Option<i64> {
        match self.mode {
            TakeoutMode::Active(id) => Some(id),
            TakeoutMode::FallbackDirect => None,
        }
    }

    async fn get_history<D: HistoryRpcDriver>(
        &mut self,
        driver: &D,
        params: HistoryPageParams,
        cancel: &CancellationToken,
    ) -> AppResult<tl::enums::messages::Messages> {
        if let Some(tid) = self.current_takeout_id() {
            match driver.get_history(Some(tid), params, cancel).await? {
                Ok(msgs) => return Ok(msgs),
                Err(TakeoutReject::TakeoutError(reason)) => {
                    tracing::warn!(reason = %reason, "InvokeWithTakeout rejected; switching to direct GetHistory");
                    self.mode = TakeoutMode::FallbackDirect;
                }
            }
        }

        match driver.get_history(None, params, cancel).await? {
            Ok(msgs) => Ok(msgs),
            Err(TakeoutReject::TakeoutError(reason)) => Err(AppError::Telegram(reason)),
        }
    }

    async fn get_messages_by_ids<D: HistoryRpcDriver>(
        &mut self,
        driver: &D,
        peer_ref: PeerRef,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> AppResult<tl::enums::messages::Messages> {
        if let Some(tid) = self.current_takeout_id() {
            match driver
                .get_messages_by_ids(Some(tid), peer_ref, ids, cancel)
                .await?
            {
                Ok(msgs) => return Ok(msgs),
                Err(TakeoutReject::TakeoutError(reason)) => {
                    tracing::warn!(reason = %reason, "InvokeWithTakeout GetMessages rejected; switching to direct GetMessages");
                    self.mode = TakeoutMode::FallbackDirect;
                }
            }
        }

        match driver
            .get_messages_by_ids(None, peer_ref, ids, cancel)
            .await?
        {
            Ok(msgs) => Ok(msgs),
            Err(TakeoutReject::TakeoutError(reason)) => Err(AppError::Telegram(reason)),
        }
    }

    async fn finish<D: HistoryRpcDriver>(&mut self, driver: &D, success: bool) {
        if matches!(self.mode, TakeoutMode::Active(_)) {
            driver.finish_takeout(success).await;
            self.mode = TakeoutMode::FallbackDirect;
        }
    }
}

struct LiveTelegramDriver<'a> {
    handle: &'a TelegramSessionHandle,
}

impl<'a> HistoryRpcDriver for LiveTelegramDriver<'a> {
    async fn init_takeout(&self, cancel: &CancellationToken) -> AppResult<Result<i64, String>> {
        let client = self.handle.client();
        // CRITICAL Layer 233 TL rule: `files` and `file_max_size` share `flags.5`.
        // Always set `files: false, file_max_size: None` so bit 5 is never serialized without an i64 payload.
        let req = tl::functions::account::InitTakeoutSession {
            contacts: false,
            message_users: true,
            message_chats: true,
            message_megagroups: true,
            message_channels: true,
            files: false,
            file_max_size: None,
        };

        let mut retried_flood = false;
        loop {
            match run_cancellable(cancel, async { Ok(client.invoke(&req).await) }).await? {
                Ok(tl::enums::account::Takeout::Takeout(t)) => return Ok(Ok(t.id)),
                Err(err) => {
                    if let Some(relay_err) = self.handle.last_relay_error() {
                        return Err(AppError::ProxyConfig(relay_err));
                    }
                    if let InvocationError::Rpc(ref rpc) = err {
                        if !retried_flood
                            && rpc.name == "FLOOD_WAIT"
                            && let Some(secs) = rpc.value
                            && u64::from(secs) <= MAX_FLOOD_WAIT_RETRY_SECS
                        {
                            retried_flood = true;
                            cancellable_sleep(Duration::from_secs(u64::from(secs).max(1)), cancel)
                                .await?;
                            continue;
                        }
                        return Ok(Err(sanitize_error_message(&err.to_string())));
                    }
                    return Err(self.handle.map_invocation_error(err));
                }
            }
        }
    }

    async fn finish_takeout(&self, success: bool) {
        let client = self.handle.client();
        let req = tl::functions::account::FinishTakeoutSession { success };
        let _ = tokio::time::timeout(FINISH_TAKEOUT_TIMEOUT, client.invoke(&req)).await;
    }

    async fn get_history(
        &self,
        takeout_id: Option<i64>,
        params: HistoryPageParams,
        cancel: &CancellationToken,
    ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>> {
        let client = self.handle.client();
        let input_peer: tl::enums::InputPeer = params.peer_ref.into();
        let query = tl::functions::messages::GetHistory {
            peer: input_peer,
            offset_id: params.offset_id,
            offset_date: params.offset_date,
            add_offset: 0,
            limit: params.limit,
            max_id: 0,
            min_id: params.min_id,
            hash: 0,
        };

        let mut retried_flood = false;
        loop {
            let res = match takeout_id {
                Some(tid) => {
                    let wrapped = tl::functions::InvokeWithTakeout {
                        takeout_id: tid,
                        query: query.clone(),
                    };
                    run_cancellable(cancel, async { Ok(client.invoke(&wrapped).await) }).await?
                }
                None => run_cancellable(cancel, async { Ok(client.invoke(&query).await) }).await?,
            };

            match res {
                Ok(msgs) => return Ok(Ok(msgs)),
                Err(err) => {
                    if let Some(relay_err) = self.handle.last_relay_error() {
                        return Err(AppError::ProxyConfig(relay_err));
                    }
                    if let InvocationError::Rpc(ref rpc) = err {
                        if !retried_flood
                            && rpc.name == "FLOOD_WAIT"
                            && let Some(secs) = rpc.value
                            && u64::from(secs) <= MAX_FLOOD_WAIT_RETRY_SECS
                        {
                            retried_flood = true;
                            cancellable_sleep(Duration::from_secs(u64::from(secs).max(1)), cancel)
                                .await?;
                            continue;
                        }
                        if takeout_id.is_some() && is_takeout_rpc_error(rpc) {
                            return Ok(Err(TakeoutReject::TakeoutError(rpc.name.clone())));
                        }
                    }
                    return Err(self.handle.map_invocation_error(err));
                }
            }
        }
    }

    async fn get_messages_by_ids(
        &self,
        takeout_id: Option<i64>,
        peer_ref: PeerRef,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>> {
        let client = self.handle.client();
        let input_ids: Vec<tl::enums::InputMessage> = ids
            .iter()
            .map(|&id| tl::enums::InputMessage::Id(tl::types::InputMessageId { id }))
            .collect();

        let mut retried_flood = false;
        loop {
            let res = if peer_ref.id.kind() == PeerKind::Channel {
                let query = tl::functions::channels::GetMessages {
                    channel: peer_ref.into(),
                    id: input_ids.clone(),
                };
                match takeout_id {
                    Some(tid) => {
                        let wrapped = tl::functions::InvokeWithTakeout {
                            takeout_id: tid,
                            query,
                        };
                        run_cancellable(cancel, async { Ok(client.invoke(&wrapped).await) }).await?
                    }
                    None => {
                        run_cancellable(cancel, async { Ok(client.invoke(&query).await) }).await?
                    }
                }
            } else {
                let query = tl::functions::messages::GetMessages {
                    id: input_ids.clone(),
                };
                match takeout_id {
                    Some(tid) => {
                        let wrapped = tl::functions::InvokeWithTakeout {
                            takeout_id: tid,
                            query,
                        };
                        run_cancellable(cancel, async { Ok(client.invoke(&wrapped).await) }).await?
                    }
                    None => {
                        run_cancellable(cancel, async { Ok(client.invoke(&query).await) }).await?
                    }
                }
            };

            match res {
                Ok(msgs) => return Ok(Ok(msgs)),
                Err(err) => {
                    if let Some(relay_err) = self.handle.last_relay_error() {
                        return Err(AppError::ProxyConfig(relay_err));
                    }
                    if let InvocationError::Rpc(ref rpc) = err {
                        if !retried_flood
                            && rpc.name == "FLOOD_WAIT"
                            && let Some(secs) = rpc.value
                            && u64::from(secs) <= MAX_FLOOD_WAIT_RETRY_SECS
                        {
                            retried_flood = true;
                            cancellable_sleep(Duration::from_secs(u64::from(secs).max(1)), cancel)
                                .await?;
                            continue;
                        }
                        if takeout_id.is_some() && is_takeout_rpc_error(rpc) {
                            return Ok(Err(TakeoutReject::TakeoutError(rpc.name.clone())));
                        }
                    }
                    return Err(self.handle.map_invocation_error(err));
                }
            }
        }
    }
}

fn is_takeout_rpc_error(rpc: &RpcError) -> bool {
    rpc.name.starts_with("TAKEOUT_")
}

struct CollectedMessage {
    bundle: BundleMessage,
    raw_media: Option<tl::enums::MessageMedia>,
}

struct CollectedHistory {
    messages: Vec<CollectedMessage>,
    speakers: BTreeMap<i64, SpeakerInfo>,
    max_exported_msg_id: Option<i32>,
    max_exported_ts: Option<i64>,
}

#[derive(Default)]
struct PeerDirectory {
    users: HashMap<i64, tl::enums::User>,
    chats: HashMap<i64, tl::enums::Chat>,
    speakers: BTreeMap<i64, SpeakerInfo>,
    topics: HashMap<i32, String>,
}

impl PeerDirectory {
    fn seed_dialog_context(&mut self, slot: &AccountSlot, dialog: &DialogItem) {
        self.speakers.entry(slot.user_id).or_insert_with(|| SpeakerInfo {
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

        self.speakers
            .entry(dialog.peer_id)
            .or_insert_with(|| SpeakerInfo {
                user_id: dialog.peer_id,
                name: dialog.title.clone(),
                username: dialog.username.clone(),
                is_bot: false,
                speaker_type: match dialog.chat_type {
                    ChatType::DirectMessage => "user",
                    ChatType::Channel => "channel",
                    _ => "chat",
                }
                .to_string(),
                rank: None,
            });
    }

    fn ingest(
        &mut self,
        users: Vec<tl::enums::User>,
        chats: Vec<tl::enums::Chat>,
        topics: Vec<tl::enums::ForumTopic>,
    ) {
        for user in users {
            let uid = user.id();
            if let Some(bot_id) = PeerId::user(uid).and_then(PeerId::bot_api_dialog_id) {
                let is_bot = matches!(&user, tl::enums::User::User(u) if u.bot);
                self.speakers.insert(
                    bot_id,
                    SpeakerInfo {
                        user_id: bot_id,
                        name: user_display_name(&user),
                        username: user_username(&user),
                        is_bot,
                        speaker_type: "user".to_string(),
                        rank: None,
                    },
                );
            }
            self.users.insert(uid, user);
        }

        for chat in chats {
            let cid = chat.id();
            let bot_id_opt = match &chat {
                tl::enums::Chat::Channel(_)
                | tl::enums::Chat::ChannelForbidden(_)
                | tl::enums::Chat::Community(_)
                | tl::enums::Chat::CommunityForbidden(_) => {
                    PeerId::channel(cid).and_then(PeerId::bot_api_dialog_id)
                }
                _ => PeerId::chat(cid).and_then(PeerId::bot_api_dialog_id),
            };
            if let Some(bot_id) = bot_id_opt {
                let (title, uname, ctype) = chat_display_info(&chat);
                self.speakers.insert(
                    bot_id,
                    SpeakerInfo {
                        user_id: bot_id,
                        name: title,
                        username: uname,
                        is_bot: false,
                        speaker_type: match ctype {
                            ChatType::Channel => "channel",
                            _ => "chat",
                        }
                        .to_string(),
                        rank: None,
                    },
                );
            }
            self.chats.insert(cid, chat);
        }

        for topic in topics {
            if let tl::enums::ForumTopic::Topic(t) = topic {
                self.topics.insert(t.id, t.title);
            }
        }
    }

    fn resolve_peer_label(&self, peer: &tl::enums::Peer) -> Option<(i64, String, Option<String>)> {
        let bot_id = tl_peer_to_bot_api_id(peer)?;
        if let Some(info) = self.speakers.get(&bot_id) {
            return Some((bot_id, info.name.clone(), info.username.clone()));
        }
        Some((bot_id, format!("Peer {bot_id}"), None))
    }
}

#[allow(clippy::too_many_arguments)]
async fn collect_dialog_history<D: HistoryRpcDriver>(
    driver: &D,
    takeout: &mut TakeoutSession,
    slot: &AccountSlot,
    dialog: &DialogItem,
    peer_ref: PeerRef,
    start_ts: Option<i64>,
    end_ts: Option<i64>,
    watermark_msg_id: Option<i32>,
    progress_cb: Option<&(dyn Fn(u64) + Send + Sync)>,
    cancel: &CancellationToken,
) -> AppResult<CollectedHistory> {
    if end_ts.is_some_and(|e| e < 0) {
        let mut dir = PeerDirectory::default();
        dir.seed_dialog_context(slot, dialog);
        return Ok(CollectedHistory {
            messages: Vec::new(),
            speakers: dir.speakers,
            max_exported_msg_id: None,
            max_exported_ts: None,
        });
    }

    let mut dir = PeerDirectory::default();
    dir.seed_dialog_context(slot, dialog);

    let mut offset_date = end_ts
        .and_then(compute_boundary_probe_offset_date)
        .unwrap_or(0);
    let mut offset_id = 0i32;
    let min_id = watermark_msg_id.unwrap_or(0);

    let mut raw_collected: Vec<tl::enums::Message> = Vec::new();
    let mut max_exported_msg_id: Option<i32> = None;
    let mut max_exported_ts: Option<i64> = None;

    loop {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }

        let resp = takeout
            .get_history(
                driver,
                HistoryPageParams {
                    peer_ref,
                    offset_id,
                    offset_date,
                    limit: HISTORY_PAGE_LIMIT,
                    min_id,
                },
                cancel,
            )
            .await?;

        let (messages, topics, chats, users, is_last_chunk) = unpack_messages_response(resp);
        dir.ingest(users, chats, topics);

        if messages.is_empty() {
            break;
        }

        let mut oldest_id_in_page: Option<i32> = None;
        let mut stop = false;

        for msg in messages {
            let msg_id = msg.id();
            oldest_id_in_page = Some(match oldest_id_in_page {
                Some(prev) => prev.min(msg_id),
                None => msg_id,
            });

            if matches!(msg, tl::enums::Message::Empty(_)) {
                continue;
            }

            let msg_date = raw_message_timestamp(&msg);
            if end_ts.is_some_and(|e| msg_date > e) {
                continue;
            }
            if watermark_msg_id.is_some_and(|wm| msg_id <= wm) {
                stop = true;
                break;
            }
            if start_ts.is_some_and(|s| msg_date < s) {
                stop = true;
                break;
            }

            max_exported_msg_id = Some(max_exported_msg_id.map_or(msg_id, |prev| prev.max(msg_id)));
            max_exported_ts = Some(max_exported_ts.map_or(msg_date, |prev| prev.max(msg_date)));
            raw_collected.push(msg);

            if let Some(cb) = progress_cb
                && raw_collected.len().is_multiple_of(100)
            {
                cb(raw_collected.len() as u64);
            }
        }

        let Some(oldest_id) = oldest_id_in_page else {
            break;
        };
        if stop
            || is_last_chunk
            || oldest_id <= 1
            || (offset_id > 0 && oldest_id >= offset_id)
        {
            break;
        }

        offset_id = oldest_id;
        // CRITICAL: Reset `offset_date` to 0 after page 1 so same-second messages are never skipped.
        offset_date = 0;
    }

    // Reverse descending RPC order into chronological ascending order (oldest -> newest).
    raw_collected.reverse();

    // First pass: map raw messages -> CollectedMessage + in-range snippet index.
    let mut in_range_snippets: HashMap<i32, String> = HashMap::with_capacity(raw_collected.len());
    let mut collected: Vec<CollectedMessage> = Vec::with_capacity(raw_collected.len());
    let mut missing_reply_ids: Vec<i32> = Vec::new();
    let mut seen_missing_replies: HashSet<i32> = HashSet::new();

    for raw in raw_collected {
        let converted = convert_raw_message(raw, slot, dialog, &dir);
        in_range_snippets.insert(converted.item.bundle.msg_id, converted.snippet_for_replies.clone());
        if let Some(reply_id) = converted.item.bundle.reply_to_msg_id
            && converted.item.bundle.reply_snippet.is_none()
            && !in_range_snippets.contains_key(&reply_id)
            && seen_missing_replies.insert(reply_id)
        {
            missing_reply_ids.push(reply_id);
        }
        collected.push(converted.item);
    }

    // Filter out any missing_reply_ids that actually appeared later in the ascending pass.
    missing_reply_ids.retain(|id| !in_range_snippets.contains_key(id));

    let mut external_snippets: HashMap<i32, String> = HashMap::new();
    for chunk in missing_reply_ids.chunks(REPLY_FETCH_CHUNK_SIZE) {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        match takeout
            .get_messages_by_ids(driver, peer_ref, chunk, cancel)
            .await
        {
            Ok(resp) => {
                let (msgs, topics, chats, users, _) = unpack_messages_response(resp);
                dir.ingest(users, chats, topics);
                for m in msgs {
                    if !matches!(m, tl::enums::Message::Empty(_)) {
                        let snippet = format_reply_snippet(&m);
                        if !snippet.is_empty() {
                            external_snippets.insert(m.id(), snippet);
                        }
                    }
                }
            }
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(err) => {
                tracing::warn!(
                    peer_id = dialog.peer_id,
                    error = %err,
                    "failed to resolve out-of-range reply context batch; continuing without snippets"
                );
            }
        }
    }

    for item in &mut collected {
        if item.bundle.reply_snippet.is_none()
            && let Some(reply_id) = item.bundle.reply_to_msg_id
        {
            if let Some(snippet) = in_range_snippets.get(&reply_id) {
                if !snippet.is_empty() {
                    item.bundle.reply_snippet = Some(snippet.clone());
                }
            } else if let Some(snippet) = external_snippets.get(&reply_id)
                && !snippet.is_empty()
            {
                item.bundle.reply_snippet = Some(snippet.clone());
            }
        }
    }

    Ok(CollectedHistory {
        messages: collected,
        speakers: dir.speakers,
        max_exported_msg_id,
        max_exported_ts,
    })
}

struct ConvertedMessage {
    item: CollectedMessage,
    snippet_for_replies: String,
}

fn convert_raw_message(
    raw: tl::enums::Message,
    slot: &AccountSlot,
    dialog: &DialogItem,
    dir: &PeerDirectory,
) -> ConvertedMessage {
    match raw {
        tl::enums::Message::Message(m) => {
            let (sender_id, sender_name, sender_username) = resolve_message_sender(
                m.from_id.as_ref(),
                m.out,
                m.post,
                m.post_author.as_deref(),
                slot,
                dialog,
                dir,
            );
            let (reply_to_msg_id, quote_snippet, topic_id, topic_title) =
                extract_reply_and_topic(m.reply_to.as_ref(), &dir.topics);
            let fwd_from = m
                .fwd_from
                .as_ref()
                .and_then(|f| extract_fwd_from(f, dir));

            let snippet_for_replies = if !m.message.trim().is_empty() {
                truncate_chars(&collapse_ws(&m.message), REPLY_SNIPPET_MAX_CHARS)
            } else if m.media.is_some() {
                "[媒体消息]".to_string()
            } else {
                String::new()
            };

            let bundle = BundleMessage {
                msg_id: m.id,
                timestamp: i64::from(m.date),
                sender_id,
                sender_name,
                sender_username,
                sender_rank: m.from_rank.filter(|r| !r.trim().is_empty()),
                reply_to_msg_id,
                reply_snippet: quote_snippet,
                fwd_from,
                edited_at: m.edit_date.map(i64::from),
                topic_id,
                topic_title,
                text: m.message,
                is_service: false,
                service_action: None,
                attachments: Vec::new(),
            };

            ConvertedMessage {
                item: CollectedMessage {
                    bundle,
                    raw_media: m.media,
                },
                snippet_for_replies,
            }
        }
        tl::enums::Message::Service(s) => {
            let (sender_id, sender_name, sender_username) = resolve_message_sender(
                s.from_id.as_ref(),
                s.out,
                s.post,
                None,
                slot,
                dialog,
                dir,
            );
            let (reply_to_msg_id, quote_snippet, topic_id, topic_title) =
                extract_reply_and_topic(s.reply_to.as_ref(), &dir.topics);
            let action_label = format_service_action(&s.action);

            let bundle = BundleMessage {
                msg_id: s.id,
                timestamp: i64::from(s.date),
                sender_id,
                sender_name,
                sender_username,
                sender_rank: None,
                reply_to_msg_id,
                reply_snippet: quote_snippet,
                fwd_from: None,
                edited_at: None,
                topic_id,
                topic_title,
                text: String::new(),
                is_service: true,
                service_action: Some(action_label),
                attachments: Vec::new(),
            };

            ConvertedMessage {
                item: CollectedMessage {
                    bundle,
                    raw_media: None,
                },
                snippet_for_replies: "[系统消息]".to_string(),
            }
        }
        tl::enums::Message::Empty(e) => ConvertedMessage {
            item: CollectedMessage {
                bundle: BundleMessage {
                    msg_id: e.id,
                    timestamp: 0,
                    sender_id: None,
                    sender_name: None,
                    sender_username: None,
                    sender_rank: None,
                    reply_to_msg_id: None,
                    reply_snippet: None,
                    fwd_from: None,
                    edited_at: None,
                    topic_id: None,
                    topic_title: None,
                    text: String::new(),
                    is_service: false,
                    service_action: None,
                    attachments: Vec::new(),
                },
                raw_media: None,
            },
            snippet_for_replies: String::new(),
        },
    }
}

fn resolve_message_sender(
    from_id: Option<&tl::enums::Peer>,
    out: bool,
    post: bool,
    post_author: Option<&str>,
    slot: &AccountSlot,
    dialog: &DialogItem,
    dir: &PeerDirectory,
) -> (Option<i64>, Option<String>, Option<String>) {
    if let Some(peer) = from_id
        && let Some((bot_id, mut name, uname)) = dir.resolve_peer_label(peer)
    {
        if let Some(author) = post_author.map(str::trim).filter(|s| !s.is_empty()) {
            name = format!("{name} ({author})");
        }
        return (Some(bot_id), Some(name), uname);
    }

    if post {
        let mut name = dialog.title.clone();
        if let Some(author) = post_author.map(str::trim).filter(|s| !s.is_empty()) {
            name = format!("{name} ({author})");
        }
        return (Some(dialog.peer_id), Some(name), dialog.username.clone());
    }

    if dialog.chat_type == ChatType::DirectMessage {
        if out {
            return (
                Some(slot.user_id),
                slot.display_name
                    .clone()
                    .or_else(|| Some(format!("User {}", slot.user_id))),
                slot.username.clone(),
            );
        }
        return (
            Some(dialog.peer_id),
            Some(dialog.title.clone()),
            dialog.username.clone(),
        );
    }

    (
        Some(dialog.peer_id),
        Some(dialog.title.clone()),
        dialog.username.clone(),
    )
}

fn extract_reply_and_topic(
    reply_to: Option<&tl::enums::MessageReplyHeader>,
    topics: &HashMap<i32, String>,
) -> (Option<i32>, Option<String>, Option<i32>, Option<String>) {
    let Some(tl::enums::MessageReplyHeader::Header(h)) = reply_to else {
        return (None, None, None, None);
    };

    let topic_id = if h.forum_topic {
        h.reply_to_top_id.or(h.reply_to_msg_id)
    } else {
        None
    };
    let topic_title = topic_id.and_then(|tid| topics.get(&tid).cloned());
    let quote_snippet = h
        .quote_text
        .as_deref()
        .map(collapse_ws)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(&s, REPLY_SNIPPET_MAX_CHARS));

    (h.reply_to_msg_id, quote_snippet, topic_id, topic_title)
}

fn extract_fwd_from(fwd: &tl::enums::MessageFwdHeader, dir: &PeerDirectory) -> Option<String> {
    let tl::enums::MessageFwdHeader::Header(h) = fwd;
    let base = if let Some(ref from_peer) = h.from_id
        && let Some((_id, name, uname)) = dir.resolve_peer_label(from_peer)
    {
        match uname {
            Some(u) => format!("{name} (@{u})"),
            None => name,
        }
    } else if let Some(ref from_name) = h.from_name
        && !from_name.trim().is_empty()
    {
        from_name.trim().to_string()
    } else {
        return None;
    };

    if let Some(ref author) = h.post_author
        && !author.trim().is_empty()
    {
        Some(format!("{base} ({})", author.trim()))
    } else {
        Some(base)
    }
}

fn format_service_action(action: &tl::enums::MessageAction) -> String {
    match action {
        tl::enums::MessageAction::ChatCreate(a) => format!("创建群组: {}", a.title),
        tl::enums::MessageAction::ChatEditTitle(a) => format!("修改群名称为: {}", a.title),
        tl::enums::MessageAction::ChatEditPhoto(_) => "更新群头像".to_string(),
        tl::enums::MessageAction::ChatDeletePhoto => "移除群头像".to_string(),
        tl::enums::MessageAction::ChatAddUser(_) => "成员加入".to_string(),
        tl::enums::MessageAction::ChatDeleteUser(_) => "成员离开或被移除".to_string(),
        tl::enums::MessageAction::ChatJoinedByLink(_) => "通过邀请链接加入".to_string(),
        tl::enums::MessageAction::ChannelCreate(a) => format!("创建频道: {}", a.title),
        tl::enums::MessageAction::ChatMigrateTo(_) => "群组升级为超级群".to_string(),
        tl::enums::MessageAction::ChannelMigrateFrom(a) => {
            format!("从基础群组迁移: {}", a.title)
        }
        tl::enums::MessageAction::PinMessage => "置顶消息".to_string(),
        tl::enums::MessageAction::TopicCreate(a) => format!("创建话题: {}", a.title),
        tl::enums::MessageAction::TopicEdit(a) => match a.title.as_deref() {
            Some(t) => format!("编辑话题: {t}"),
            None => "更新话题设置".to_string(),
        },
        _ => "系统事件".to_string(),
    }
}

fn format_reply_snippet(msg: &tl::enums::Message) -> String {
    match msg {
        tl::enums::Message::Empty(_) => String::new(),
        tl::enums::Message::Service(_) => "[系统消息]".to_string(),
        tl::enums::Message::Message(m) => {
            let collapsed = collapse_ws(&m.message);
            if !collapsed.is_empty() {
                truncate_chars(&collapsed, REPLY_SNIPPET_MAX_CHARS)
            } else if m.media.is_some() {
                "[媒体消息]".to_string()
            } else {
                String::new()
            }
        }
    }
}

fn unpack_messages_response(
    resp: tl::enums::messages::Messages,
) -> (
    Vec<tl::enums::Message>,
    Vec<tl::enums::ForumTopic>,
    Vec<tl::enums::Chat>,
    Vec<tl::enums::User>,
    bool,
) {
    match resp {
        tl::enums::messages::Messages::Messages(m) => {
            (m.messages, m.topics, m.chats, m.users, true)
        }
        tl::enums::messages::Messages::Slice(m) => {
            let is_last = m.messages.is_empty();
            (m.messages, m.topics, m.chats, m.users, is_last)
        }
        tl::enums::messages::Messages::ChannelMessages(m) => {
            let is_last = m.messages.is_empty();
            (m.messages, m.topics, m.chats, m.users, is_last)
        }
        tl::enums::messages::Messages::NotModified(_) => {
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), true)
        }
    }
}

struct ParsedMediaInfo {
    class: MediaClass,
    kind_label: &'static str,
    original_filename: Option<String>,
    mime_type: Option<String>,
    size_bytes: Option<u64>,
    default_ext: &'static str,
    downloadable: Option<Media>,
}

fn inspect_message_media(raw: tl::enums::MessageMedia) -> Option<ParsedMediaInfo> {
    let media = Media::from_raw(raw)?;
    match &media {
        Media::Photo(photo) => {
            let valid = matches!(photo.raw.photo, Some(tl::enums::Photo::Photo(_)));
            let size_bytes = photo.size().map(|s| s as u64);
            Some(ParsedMediaInfo {
                class: MediaClass::Photo,
                kind_label: "photo",
                original_filename: None,
                mime_type: Some("image/jpeg".to_string()),
                size_bytes,
                default_ext: "jpg",
                downloadable: valid.then_some(media),
            })
        }
        Media::Sticker(sticker) => {
            let info = extract_document_metadata(&sticker.document);
            Some(ParsedMediaInfo {
                class: MediaClass::Sticker,
                kind_label: "sticker",
                original_filename: info.filename,
                mime_type: info.mime_type,
                size_bytes: info.size_bytes,
                default_ext: if info.is_animated { "tgs" } else { "webp" },
                downloadable: info.valid.then_some(media),
            })
        }
        Media::Document(doc) => {
            let info = extract_document_metadata(doc);
            let mime_lower = info
                .mime_type
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let class = if info.is_animated || info.has_video {
                MediaClass::Video
            } else if info.has_audio || info.has_voice {
                MediaClass::Audio
            } else if mime_lower.starts_with("image/") {
                MediaClass::ImageDocument
            } else {
                MediaClass::DocumentFile
            };
            let kind_label = match class {
                MediaClass::Video => "video",
                MediaClass::Audio => "audio",
                MediaClass::ImageDocument => "image",
                _ => "document",
            };
            let default_ext = default_ext_for_mime(&mime_lower, class);
            Some(ParsedMediaInfo {
                class,
                kind_label,
                original_filename: info.filename,
                mime_type: info.mime_type,
                size_bytes: info.size_bytes,
                default_ext,
                downloadable: info.valid.then_some(media),
            })
        }
        Media::WebPage(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "webpage",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "txt",
            downloadable: None,
        }),
        Media::Contact(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "contact",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "vcf",
            downloadable: None,
        }),
        Media::Poll(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "poll",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "json",
            downloadable: None,
        }),
        Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "location",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "json",
            downloadable: None,
        }),
        Media::Dice(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "dice",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "txt",
            downloadable: None,
        }),
        _ => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "other",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "bin",
            downloadable: None,
        }),
    }
}

struct DocumentMetadata {
    valid: bool,
    filename: Option<String>,
    mime_type: Option<String>,
    size_bytes: Option<u64>,
    is_animated: bool,
    has_video: bool,
    has_audio: bool,
    has_voice: bool,
}

fn extract_document_metadata(doc: &grammers_client::media::Document) -> DocumentMetadata {
    let Some(tl::enums::Document::Document(raw_doc)) = doc.raw.document.as_ref() else {
        return DocumentMetadata {
            valid: false,
            filename: None,
            mime_type: None,
            size_bytes: None,
            is_animated: false,
            has_video: false,
            has_audio: false,
            has_voice: false,
        };
    };

    let mut filename = None;
    let mut is_animated = false;
    let mut has_video = false;
    let mut has_audio = false;
    let mut has_voice = false;

    for attr in &raw_doc.attributes {
        match attr {
            tl::enums::DocumentAttribute::Filename(f) if !f.file_name.trim().is_empty() => {
                filename = Some(f.file_name.clone());
            }
            tl::enums::DocumentAttribute::Animated => is_animated = true,
            tl::enums::DocumentAttribute::Video(_) => has_video = true,
            tl::enums::DocumentAttribute::Audio(a) => {
                if a.voice {
                    has_voice = true;
                } else {
                    has_audio = true;
                }
            }
            _ => {}
        }
    }

    DocumentMetadata {
        valid: true,
        filename,
        mime_type: (!raw_doc.mime_type.is_empty()).then(|| raw_doc.mime_type.clone()),
        size_bytes: u64::try_from(raw_doc.size).ok(),
        is_animated,
        has_video,
        has_audio,
        has_voice,
    }
}

fn default_ext_for_mime(mime_lower: &str, class: MediaClass) -> &'static str {
    match mime_lower {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        "video/mp4" => "mp4",
        "audio/ogg" => "ogg",
        "audio/mpeg" => "mp3",
        "text/plain" => "txt",
        _ => match class {
            MediaClass::Photo | MediaClass::ImageDocument => "jpg",
            MediaClass::Video => "mp4",
            MediaClass::Audio => "ogg",
            MediaClass::Sticker => "webp",
            _ => "bin",
        },
    }
}

pub fn is_complete_file_on_disk(path: &Path, expected_size: Option<u64>) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    match expected_size {
        Some(exp) => meta.len() == exp,
        None => meta.len() > 0,
    }
}

struct PendingMediaDownload {
    msg_idx: usize,
    att_idx: usize,
    global_att_idx: usize,
    downloadable: Media,
    final_path: PathBuf,
    rel_path: String,
}

struct MediaDownloadOutcome {
    msg_idx: usize,
    att_idx: usize,
    global_att_idx: usize,
    result: Result<String, String>,
}

trait MediaDownloadDriver: Send + Sync {
    fn download_media_to_path(
        &self,
        media: &Media,
        part_path: &Path,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

struct LiveMediaDownloader {
    client: Client,
}

impl MediaDownloadDriver for LiveMediaDownloader {
    async fn download_media_to_path(&self, media: &Media, part_path: &Path) -> Result<(), String> {
        self.client
            .download_media(media, part_path)
            .await
            .map_err(|e| sanitize_error_message(&e.to_string()))
    }
}

async fn download_media_jobs_concurrent<M, F>(
    downloader: &Arc<M>,
    semaphore: &Arc<Semaphore>,
    media_dir: &Path,
    jobs: Vec<PendingMediaDownload>,
    cancel: &CancellationToken,
    mut on_downloaded: F,
) -> AppResult<Vec<MediaDownloadOutcome>>
where
    M: MediaDownloadDriver + 'static,
    F: FnMut(u64),
{
    let mut join_set = JoinSet::new();
    let mut part_paths = Vec::with_capacity(jobs.len());

    for job in jobs {
        let sem = Arc::clone(semaphore);
        let downloader_clone = Arc::clone(downloader);
        let cancel_clone = cancel.clone();
        let part_path = media_dir.join(format!("p{:x}.part", job.global_att_idx));
        part_paths.push(part_path.clone());

        join_set.spawn(async move {
            let permit = tokio::select! {
                biased;
                _ = cancel_clone.cancelled() => return Err(AppError::Cancelled),
                res = sem.acquire_owned() => match res {
                    Ok(p) => p,
                    Err(_) => return Err(AppError::Internal("media semaphore closed".to_string())),
                }
            };
            let _permit = permit;

            if cancel_clone.is_cancelled() {
                return Err(AppError::Cancelled);
            }

            let mut retried_flood = false;
            let download_res = loop {
                match run_cancellable(&cancel_clone, async {
                    downloader_clone
                        .download_media_to_path(&job.downloadable, &part_path)
                        .await
                        .map_err(AppError::Telegram)
                })
                .await
                {
                    Ok(()) => break Ok(()),
                    Err(AppError::Cancelled) => {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        return Err(AppError::Cancelled);
                    }
                    Err(AppError::Telegram(msg)) if !retried_flood => {
                        if let Some(secs) = parse_flood_wait_seconds(&msg)
                            && secs <= MAX_FLOOD_WAIT_RETRY_SECS
                        {
                            retried_flood = true;
                            cancellable_sleep(Duration::from_secs(secs.max(1)), &cancel_clone)
                                .await?;
                            continue;
                        }
                        break Err(msg);
                    }
                    Err(other) => break Err(sanitize_error_message(&other.to_string())),
                }
            };

            let outcome_result = match download_res {
                Ok(()) => {
                    if job.final_path.exists() {
                        let _ = tokio::fs::remove_file(&job.final_path).await;
                    }
                    match tokio::fs::rename(&part_path, &job.final_path).await {
                        Ok(()) => Ok(job.rel_path),
                        Err(e) => {
                            let _ = tokio::fs::remove_file(&part_path).await;
                            Err(format!("download_failed: {}", sanitize_error_message(&e.to_string())))
                        }
                    }
                }
                Err(err_msg) => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    Err(format!("download_failed: {err_msg}"))
                }
            };

            Ok(MediaDownloadOutcome {
                msg_idx: job.msg_idx,
                att_idx: job.att_idx,
                global_att_idx: job.global_att_idx,
                result: outcome_result,
            })
        });
    }

    let mut outcomes = Vec::new();
    let mut downloaded_count = 0u64;

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                join_set.abort_all();
                while join_set.join_next().await.is_some() {}
                for p in &part_paths {
                    let _ = tokio::fs::remove_file(p).await;
                }
                return Err(AppError::Cancelled);
            }
            next = join_set.join_next() => {
                let Some(joined) = next else {
                    break;
                };
                match joined {
                    Ok(Ok(outcome)) => {
                        if outcome.result.is_ok() {
                            downloaded_count += 1;
                            on_downloaded(downloaded_count);
                        }
                        outcomes.push(outcome);
                    }
                    Ok(Err(AppError::Cancelled)) => {
                        join_set.abort_all();
                        while join_set.join_next().await.is_some() {}
                        for p in &part_paths {
                            let _ = tokio::fs::remove_file(p).await;
                        }
                        return Err(AppError::Cancelled);
                    }
                    Ok(Err(err)) => return Err(err),
                    Err(join_err) if !join_err.is_cancelled() => {
                        return Err(AppError::Internal(format!("media task panicked: {join_err}")));
                    }
                    Err(_) => {}
                }
            }
        }
    }

    Ok(outcomes)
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
    let mut retried_flood = false;
    loop {
        match run_cancellable(cancel, async {
            op().await.map_err(|err| handle.map_invocation_error(err))
        })
        .await
        {
            Ok(val) => return Ok(val),
            Err(AppError::Telegram(msg)) if !retried_flood => {
                if let Some(wait_secs) = parse_flood_wait_seconds(&msg)
                    && wait_secs <= MAX_FLOOD_WAIT_RETRY_SECS
                {
                    retried_flood = true;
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

fn tl_peer_to_bot_api_id(peer: &tl::enums::Peer) -> Option<i64> {
    match peer {
        tl::enums::Peer::User(u) => PeerId::user(u.user_id).and_then(PeerId::bot_api_dialog_id),
        tl::enums::Peer::Chat(c) => PeerId::chat(c.chat_id).and_then(PeerId::bot_api_dialog_id),
        tl::enums::Peer::Channel(c) => {
            PeerId::channel(c.channel_id).and_then(PeerId::bot_api_dialog_id)
        }
    }
}

fn raw_message_timestamp(msg: &tl::enums::Message) -> i64 {
    match msg {
        tl::enums::Message::Empty(_) => 0,
        tl::enums::Message::Message(m) => i64::from(m.date),
        tl::enums::Message::Service(s) => i64::from(s.date),
    }
}

fn user_display_name(user: &tl::enums::User) -> String {
    match user {
        tl::enums::User::Empty(e) => format!("User {}", e.id),
        tl::enums::User::User(u) => {
            let first = u.first_name.as_deref().unwrap_or("").trim();
            let last = u.last_name.as_deref().unwrap_or("").trim();
            match (first, last) {
                ("", "") => format!("User {}", u.id),
                (f, "") => f.to_string(),
                ("", l) => l.to_string(),
                (f, l) => format!("{f} {l}"),
            }
        }
    }
}

fn user_username(user: &tl::enums::User) -> Option<String> {
    match user {
        tl::enums::User::Empty(_) => None,
        tl::enums::User::User(u) => u
            .username
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    }
}

fn chat_display_info(chat: &tl::enums::Chat) -> (String, Option<String>, ChatType) {
    match chat {
        tl::enums::Chat::Empty(c) => (format!("Group {}", c.id), None, ChatType::BasicGroup),
        tl::enums::Chat::Chat(c) => (c.title.clone(), None, ChatType::BasicGroup),
        tl::enums::Chat::Forbidden(c) => (c.title.clone(), None, ChatType::BasicGroup),
        tl::enums::Chat::Channel(c) => {
            let uname = c
                .username
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let ctype = if c.broadcast {
                ChatType::Channel
            } else if uname.is_some() {
                ChatType::Supergroup
            } else {
                ChatType::PrivateGroup
            };
            (c.title.clone(), uname, ctype)
        }
        tl::enums::Chat::ChannelForbidden(c) => {
            let ctype = if c.broadcast {
                ChatType::Channel
            } else {
                ChatType::PrivateGroup
            };
            (c.title.clone(), None, ctype)
        }
        tl::enums::Chat::Community(c) => (c.title.clone(), None, ChatType::PrivateGroup),
        tl::enums::Chat::CommunityForbidden(c) => (c.title.clone(), None, ChatType::PrivateGroup),
    }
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

fn collapse_ws(raw: &str) -> String {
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

fn now_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;
    use tempfile::TempDir;

    use crate::discovery::process_guard::{
        ProcessGuardConfig, ProcessInspector, ProcessLauncher, RelaunchSpec, WindowCloser,
    };
    use crate::discovery::scanner::DiscoveryProcessInfo;
    use crate::models::ProxyConfig;
    use crate::telegram::tdata_bridge::tests::SyntheticTdataBuilder;

    #[derive(Default)]
    struct MockInspector {
        processes: Mutex<Vec<DiscoveryProcessInfo>>,
    }

    impl ProcessInspector for MockInspector {
        fn list_running(&self) -> AppResult<Vec<DiscoveryProcessInfo>> {
            Ok(self.processes.lock().unwrap().clone())
        }
    }

    #[derive(Default)]
    struct MockWindowCloser {
        wm_close_calls: AtomicUsize,
        alive_pids: Mutex<Vec<u32>>,
        on_drained: Option<Arc<tokio::sync::Notify>>,
    }

    impl WindowCloser for MockWindowCloser {
        fn send_wm_close(&self, pids: &[u32]) -> AppResult<usize> {
            self.wm_close_calls.fetch_add(1, Ordering::SeqCst);
            self.alive_pids.lock().unwrap().retain(|p| !pids.contains(p));
            Ok(pids.len())
        }

        fn send_end_session(&self, pids: &[u32]) -> AppResult<usize> {
            self.alive_pids.lock().unwrap().retain(|p| !pids.contains(p));
            Ok(pids.len())
        }

        fn is_pid_alive(&self, pid: u32) -> bool {
            let alive = self.alive_pids.lock().unwrap().contains(&pid);
            if !alive
                && self.wm_close_calls.load(Ordering::SeqCst) > 0
                && let Some(notify) = &self.on_drained
            {
                notify.notify_one();
            }
            alive
        }
    }

    #[derive(Default)]
    struct MockLauncher {
        launched: Mutex<Vec<RelaunchSpec>>,
    }

    impl ProcessLauncher for MockLauncher {
        fn launch(&self, spec: &RelaunchSpec) -> AppResult<()> {
            self.launched.lock().unwrap().push(spec.clone());
            Ok(())
        }
    }

    fn seed_store_client(store: &Store, client_id: &str, tdata_path: &Path, user_ids: &[i64]) {
        let accounts: Vec<AccountSlot> = user_ids
            .iter()
            .enumerate()
            .map(|(idx, &uid)| AccountSlot {
                id: format!("{client_id}:{uid}"),
                client_id: client_id.to_string(),
                slot_index: idx as i32,
                user_id: uid,
                dc_id: 2,
                display_name: Some(format!("Account {uid}")),
                username: Some(format!("user_{uid}")),
                phone_masked: None,
                last_synced_at: None,
            })
            .collect();

        let client = ClientWithAccounts {
            id: client_id.to_string(),
            display_name: format!("Client {client_id}"),
            tdata_path: tdata_path.to_string_lossy().into_owned(),
            exe_path: Some(r"C:\Sample\Telegram.exe".to_string()),
            launch_args: Vec::new(),
            proxy: ProxyConfig::default(),
            auto_restart_client: true,
            running_pid: None,
            passcode_locked: false,
            passcode_unlocked: true,
            accounts: accounts.clone(),
        };
        store.upsert_clients(&[client]).expect("upsert client");
        store.upsert_accounts(client_id, &accounts).expect("upsert accounts");
    }

    #[tokio::test]
    async fn validates_inputs_deduplicates_targets_and_groups_by_client() {
        let store = Store::open_in_memory().expect("open store");
        let tdata_dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x11u8; 256])
            .add_account(1, 2, 100_002, [0x22u8; 256])
            .build();
        seed_store_client(&store, "c1", tdata_dir.path(), &[100_001, 100_002]);

        let out_dir = TempDir::new().expect("out dir");
        let base_req = ExportTaskRequest {
            targets: Vec::new(),
            start_ts: None,
            end_ts: None,
            incremental: false,
            media_policy: MediaPolicy::DocumentsAndImages,
            max_file_size_mb: 10,
            export_markdown: true,
            export_jsonl: true,
            output_dir: out_dir.path().to_string_lossy().into_owned(),
            timezone_offset_minutes: 480,
            force_close_running: false,
        };

        let vault = PasscodeVault::new();
        let guard = ProcessGuard::new();
        let sink = VecExportProgressSink::new();

        // Empty targets
        let err = export_batch(&store, &vault, &guard, &base_req, &sink, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::InvalidInput(_)));

        // Empty output_dir
        let empty_out = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: "c1:100001".to_string(),
                peer_id: -1001234567890,
            }],
            output_dir: "   ".to_string(),
            ..base_req.clone()
        };
        assert!(matches!(
            export_batch(&store, &vault, &guard, &empty_out, &sink, CancellationToken::new()).await,
            Err(AppError::InvalidInput(_))
        ));

        // start_ts > end_ts
        let bad_dates = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: "c1:100001".to_string(),
                peer_id: -1001234567890,
            }],
            start_ts: Some(200),
            end_ts: Some(100),
            ..base_req.clone()
        };
        assert!(matches!(
            export_batch(&store, &vault, &guard, &bad_dates, &sink, CancellationToken::new()).await,
            Err(AppError::InvalidInput(_))
        ));

        // Unknown account
        let unknown_acc = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: "missing:999".to_string(),
                peer_id: -1001234567890,
            }],
            ..base_req.clone()
        };
        assert!(matches!(
            export_batch(&store, &vault, &guard, &unknown_acc, &sink, CancellationToken::new()).await,
            Err(AppError::NotFound(_))
        ));

        // Deduplication + client grouping
        let grouped_req = ExportTaskRequest {
            targets: vec![
                ExportTarget {
                    account_id: "c1:100001".to_string(),
                    peer_id: -1001234567890,
                },
                ExportTarget {
                    account_id: "c1:100001".to_string(),
                    peer_id: -1001234567890,
                },
                ExportTarget {
                    account_id: "c1:100002".to_string(),
                    peer_id: 555_001,
                },
            ],
            ..base_req
        };
        let planned = plan_export_batches(&store, &grouped_req).expect("plan batches");
        assert_eq!(planned.total_dialogs, 2);
        assert_eq!(planned.batches.len(), 1);
        assert_eq!(planned.batches[0].accounts.len(), 2);
        assert_eq!(planned.batches[0].accounts[0].peer_ids, vec![-1001234567890]);
        assert_eq!(planned.batches[0].accounts[1].peer_ids, vec![555_001]);
    }

    #[tokio::test]
    async fn fails_fast_on_passcode_before_closing_running_client() {
        let store = Store::open_in_memory().expect("open store");
        let temp = TempDir::new().expect("temp");
        let client_root = temp.path().join("RunningClient");
        let tdata_dir = SyntheticTdataBuilder::new()
            .passcode("secret-pass")
            .add_account(0, 2, 100_001, [0x33u8; 256])
            .build();
        let real_tdata = client_root.join("tdata");
        fs::create_dir_all(&real_tdata).unwrap();
        for entry in fs::read_dir(tdata_dir.path()).unwrap() {
            let entry = entry.unwrap();
            let dst = real_tdata.join(entry.file_name());
            if entry.path().is_dir() {
                fs::create_dir_all(&dst).unwrap();
                for sub in fs::read_dir(entry.path()).unwrap() {
                    let sub = sub.unwrap();
                    fs::copy(sub.path(), dst.join(sub.file_name())).unwrap();
                }
            } else {
                fs::copy(entry.path(), dst).unwrap();
            }
        }
        seed_store_client(&store, "c_locked", &real_tdata, &[100_001]);

        let proc_info = DiscoveryProcessInfo {
            pid: 9991,
            name: "Telegram.exe".into(),
            exe_path: Some(client_root.join("Telegram.exe")),
            cmd: vec![
                "Telegram.exe".into(),
                "-workdir".into(),
                client_root.to_string_lossy().into_owned(),
            ],
            cwd: Some(client_root.clone()),
        };
        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![proc_info]),
        });
        let closer = Arc::new(MockWindowCloser {
            wm_close_calls: AtomicUsize::new(0),
            alive_pids: Mutex::new(vec![9991]),
            ..Default::default()
        });
        let launcher = Arc::new(MockLauncher::default());
        let guard = ProcessGuard::with_deps(
            inspector,
            closer.clone(),
            launcher.clone(),
            ProcessGuardConfig {
                wm_close_timeout: Duration::from_millis(20),
                end_session_timeout: Duration::from_millis(20),
                poll_interval: Duration::from_millis(5),
                tcp_drain_delay: Duration::from_millis(10),
            },
        );

        let out_dir = TempDir::new().expect("out dir");
        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: "c_locked:100001".to_string(),
                peer_id: 555_001,
            }],
            start_ts: None,
            end_ts: None,
            incremental: false,
            media_policy: MediaPolicy::MetadataOnly,
            max_file_size_mb: 0,
            export_markdown: true,
            export_jsonl: true,
            output_dir: out_dir.path().to_string_lossy().into_owned(),
            timezone_offset_minutes: 0,
            force_close_running: true,
        };

        let vault = PasscodeVault::new();
        let sink = VecExportProgressSink::new();

        // Missing passcode -> PasscodeRequired, 0 WM_CLOSE, 0 launches
        let err1 = export_batch(&store, &vault, &guard, &req, &sink, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err1, AppError::PasscodeRequired { .. }));
        assert_eq!(closer.wm_close_calls.load(Ordering::SeqCst), 0);
        assert!(launcher.launched.lock().unwrap().is_empty());

        // Wrong passcode -> InvalidPasscode, 0 WM_CLOSE, 0 launches
        vault.set_passcode("c_locked", "wrong-pass");
        let err2 = export_batch(&store, &vault, &guard, &req, &sink, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err2, AppError::InvalidPasscode { .. }));
        assert_eq!(closer.wm_close_calls.load(Ordering::SeqCst), 0);
        assert!(launcher.launched.lock().unwrap().is_empty());
    }

    struct MockDriver {
        init_result: Result<i64, String>,
        history_pages: Mutex<Vec<(Option<i64>, i32, i32)>>,
        pages_by_offset: HashMap<i32, Result<tl::enums::messages::Messages, TakeoutReject>>,
        reject_takeout_on_offset: Option<i32>,
        replies_map: HashMap<i32, tl::enums::Message>,
        finish_called: AtomicBool,
        delay_per_page: Duration,
    }

    impl HistoryRpcDriver for MockDriver {
        async fn init_takeout(
            &self,
            _cancel: &CancellationToken,
        ) -> AppResult<Result<i64, String>> {
            Ok(self.init_result.clone())
        }

        async fn finish_takeout(&self, _success: bool) {
            self.finish_called.store(true, Ordering::SeqCst);
        }

        async fn get_history(
            &self,
            takeout_id: Option<i64>,
            params: HistoryPageParams,
            cancel: &CancellationToken,
        ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>> {
            if !self.delay_per_page.is_zero() {
                cancellable_sleep(self.delay_per_page, cancel).await?;
            }
            self.history_pages
                .lock()
                .unwrap()
                .push((takeout_id, params.offset_id, params.offset_date));
            if takeout_id.is_some() && self.reject_takeout_on_offset == Some(params.offset_id) {
                return Ok(Err(TakeoutReject::TakeoutError(
                    "TAKEOUT_INVALID".to_string(),
                )));
            }
            if let Some(res) = self.pages_by_offset.get(&params.offset_id) {
                return Ok(res.clone());
            }
            Ok(Ok(tl::enums::messages::Messages::Messages(
                tl::types::messages::Messages {
                    messages: Vec::new(),
                    topics: Vec::new(),
                    chats: Vec::new(),
                    users: Vec::new(),
                },
            )))
        }

        async fn get_messages_by_ids(
            &self,
            _takeout_id: Option<i64>,
            _peer_ref: PeerRef,
            ids: &[i32],
            _cancel: &CancellationToken,
        ) -> AppResult<Result<tl::enums::messages::Messages, TakeoutReject>> {
            let messages = ids
                .iter()
                .filter_map(|id| self.replies_map.get(id).cloned())
                .collect();
            Ok(Ok(tl::enums::messages::Messages::Messages(
                tl::types::messages::Messages {
                    messages,
                    topics: Vec::new(),
                    chats: Vec::new(),
                    users: Vec::new(),
                },
            )))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_raw_msg(
        id: i32,
        date: i32,
        from_user: Option<i64>,
        out: bool,
        post: bool,
        post_author: Option<&str>,
        text: &str,
        reply_to_msg_id: Option<i32>,
        topic_id: Option<i32>,
        fwd_from_name: Option<&str>,
    ) -> tl::enums::Message {
        tl::enums::Message::Message(tl::types::Message {
            out,
            mentioned: false,
            media_unread: false,
            silent: false,
            post,
            from_scheduled: false,
            legacy: false,
            edit_hide: false,
            pinned: false,
            noforwards: false,
            video_processing_pending: false,
            paid_suggested_post_stars: false,
            invert_media: false,
            id,
            from_id: from_user.map(|u| tl::enums::Peer::User(tl::types::PeerUser { user_id: u })),
            from_boosts_applied: None,
            from_rank: None,
            peer_id: tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: 9001 }),
            saved_peer_id: None,
            fwd_from: fwd_from_name.map(|name| {
                tl::enums::MessageFwdHeader::Header(tl::types::MessageFwdHeader {
                    imported: false,
                    saved_out: false,
                    from_id: None,
                    from_name: Some(name.to_string()),
                    date,
                    channel_post: None,
                    post_author: None,
                    saved_from_peer: None,
                    saved_from_msg_id: None,
                    saved_from_id: None,
                    saved_from_name: None,
                    saved_date: None,
                    psa_type: None,
                })
            }),
            via_bot_id: None,
            reply_to: reply_to_msg_id.map(|rid| {
                tl::enums::MessageReplyHeader::Header(tl::types::MessageReplyHeader {
                    reply_to_scheduled: false,
                    forum_topic: topic_id.is_some(),
                    quote: false,
                    reply_to_ephemeral: false,
                    reply_to_msg_id: Some(rid),
                    reply_to_peer_id: None,
                    reply_from: None,
                    reply_media: None,
                    reply_to_top_id: topic_id,
                    quote_text: None,
                    quote_entities: None,
                    quote_offset: None,
                    todo_item_id: None,
                    poll_option: None,
                    quote_rich: None,
                })
            }),
            date,
            message: text.to_string(),
            media: None,
            reply_markup: None,
            entities: None,
            views: None,
            forwards: None,
            replies: None,
            edit_date: None,
            post_author: post_author.map(str::to_string),
            grouped_id: None,
            restriction_reason: None,
            ttl_period: None,
            reactions: None,
            quick_reply_shortcut_id: None,
            via_business_bot_id: None,
            guestchat_via_from: None,
            offline: false,
            effect: None,
            factcheck: None,
            report_delivery_until_date: None,
            paid_message_stars: None,
            paid_suggested_post_ton: false,
            suggested_post: None,
            schedule_repeat_period: None,
            summary_from_language: None,
            rich_message: None,
        })
    }

    fn make_tl_user(id: i64, first: &str, username: Option<&str>) -> tl::enums::User {
        tl::enums::User::User(tl::types::User {
            is_self: false,
            contact: true,
            mutual_contact: false,
            deleted: false,
            bot: false,
            bot_chat_history: false,
            bot_nochats: false,
            verified: false,
            restricted: false,
            min: false,
            bot_inline_geo: false,
            support: false,
            scam: false,
            apply_min_photo: false,
            fake: false,
            bot_attach_menu: false,
            premium: false,
            attach_menu_enabled: false,
            bot_can_edit: false,
            close_friend: false,
            stories_hidden: false,
            stories_unavailable: false,
            contact_require_premium: false,
            bot_business: false,
            bot_has_main_app: false,
            bot_forum_view: false,
            bot_forum_can_manage_topics: false,
            bot_can_manage_bots: false,
            bot_guestchat: false,
            bot_guard: false,
            bot_forum_sidebar: false,
            id,
            access_hash: Some(123),
            first_name: Some(first.to_string()),
            last_name: None,
            username: username.map(str::to_string),
            phone: None,
            photo: None,
            status: None,
            bot_info_version: None,
            restriction_reason: None,
            bot_inline_placeholder: None,
            lang_code: None,
            emoji_status: None,
            usernames: None,
            stories_max_id: None,
            color: None,
            profile_color: None,
            bot_active_users: None,
            bot_verification_icon: None,
            send_paid_messages_stars: None,
            linked_community_id: None,
        })
    }

    #[tokio::test]
    async fn takeout_fallback_pagination_watermark_speakers_and_reply_snippets() {
        let slot = AccountSlot {
            id: "c1:100001".to_string(),
            client_id: "c1".to_string(),
            slot_index: 0,
            user_id: 100_001,
            dc_id: 2,
            display_name: Some("Alice".to_string()),
            username: Some("alice".to_string()),
            phone_masked: None,
            last_synced_at: None,
        };
        let dialog = DialogItem {
            account_id: slot.id.clone(),
            peer_id: -1_000_000_009_001,
            title: "项目讨论群".to_string(),
            username: Some("project_chat".to_string()),
            chat_type: ChatType::Supergroup,
            folders: Vec::new(),
            last_message_at: 2_000,
            last_message_preview: String::new(),
            unread_count: 0,
            synced_at: 2_000,
        };
        let peer_ref = PeerId::channel_unchecked(9001).to_ambient_ref();

        // Case A: InitTakeoutSession returns TAKEOUT_INIT_DELAY_3600 -> falls back cleanly to direct GetHistory
        let mut pages_a = HashMap::new();
        pages_a.insert(
            0,
            Ok(tl::enums::messages::Messages::Slice(
                tl::types::messages::MessagesSlice {
                    inexact: false,
                    count: 2,
                    next_rate: None,
                    offset_id_offset: None,
                    search_flood: None,
                    messages: vec![
                        make_raw_msg(
                            30,
                            1_800,
                            Some(100_002),
                            false,
                            false,
                            None,
                            "新消息",
                            Some(5),
                            Some(7),
                            Some("研发同步群"),
                        ),
                        make_raw_msg(
                            25,
                            1_600,
                            None,
                            false,
                            true,
                            Some("编辑组"),
                            "公告内容",
                            None,
                            None,
                            None,
                        ),
                    ],
                    topics: vec![tl::enums::ForumTopic::Topic(tl::types::ForumTopic {
                        my: false,
                        closed: false,
                        pinned: false,
                        short: false,
                        hidden: false,
                        title_missing: false,
                        id: 7,
                        date: 1_500,
                        peer: tl::enums::Peer::Channel(tl::types::PeerChannel { channel_id: 9001 }),
                        title: "架构设计".to_string(),
                        icon_color: 0,
                        icon_emoji_id: None,
                        top_message: 30,
                        read_inbox_max_id: 0,
                        read_outbox_max_id: 0,
                        unread_count: 0,
                        unread_mentions_count: 0,
                        unread_reactions_count: 0,
                        unread_poll_votes_count: 0,
                        from_id: tl::enums::Peer::User(tl::types::PeerUser { user_id: 100_002 }),
                        notify_settings: tl::enums::PeerNotifySettings::Settings(
                            tl::types::PeerNotifySettings {
                                show_previews: None,
                                silent: None,
                                mute_until: None,
                                ios_sound: None,
                                android_sound: None,
                                other_sound: None,
                                stories_muted: None,
                                stories_hide_sender: None,
                                stories_ios_sound: None,
                                stories_android_sound: None,
                                stories_other_sound: None,
                            },
                        ),
                        draft: None,
                    })],
                    chats: Vec::new(),
                    users: vec![make_tl_user(100_002, "Bob", Some("bob_dev"))],
                },
            )),
        );
        pages_a.insert(
            25,
            Ok(tl::enums::messages::Messages::Messages(
                tl::types::messages::Messages {
                    messages: vec![make_raw_msg(
                        20,
                        900, // Below start_ts = 1000 -> triggers stop
                        Some(100_002),
                        false,
                        false,
                        None,
                        "过早消息",
                        None,
                        None,
                        None,
                    )],
                    topics: Vec::new(),
                    chats: Vec::new(),
                    users: Vec::new(),
                },
            )),
        );
        let long_reply = "很长的历史回复文本_".repeat(12);
        let mut replies_a = HashMap::new();
        replies_a.insert(
            5,
            make_raw_msg(5, 800, Some(100_002), false, false, None, &long_reply, None, None, None),
        );

        let driver_a = MockDriver {
            init_result: Err("TAKEOUT_INIT_DELAY_3600".to_string()),
            history_pages: Mutex::new(Vec::new()),
            pages_by_offset: pages_a,
            reject_takeout_on_offset: None,
            replies_map: replies_a,
            finish_called: AtomicBool::new(false),
            delay_per_page: Duration::ZERO,
        };
        let cancel = CancellationToken::new();
        let mut takeout_a = TakeoutSession::init(&driver_a, &cancel).await.unwrap();
        let res_a = collect_dialog_history(
            &driver_a,
            &mut takeout_a,
            &slot,
            &dialog,
            peer_ref,
            Some(1_000),
            Some(2_000),
            None,
            None,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(res_a.messages.len(), 2);
        assert_eq!(res_a.messages[0].bundle.msg_id, 25);
        assert_eq!(res_a.messages[1].bundle.msg_id, 30);
        assert_eq!(res_a.messages[0].bundle.sender_name.as_deref(), Some("项目讨论群 (编辑组)"));
        assert_eq!(res_a.messages[1].bundle.sender_name.as_deref(), Some("Bob"));
        assert_eq!(res_a.messages[1].bundle.topic_title.as_deref(), Some("架构设计"));
        assert_eq!(res_a.messages[1].bundle.fwd_from.as_deref(), Some("研发同步群"));
        let snippet = res_a.messages[1].bundle.reply_snippet.as_deref().unwrap();
        assert!(snippet.ends_with('…'));
        assert_eq!(snippet.chars().count(), 81);
        assert_eq!(res_a.max_exported_msg_id, Some(30));

        // Verify offset_date is non-zero on page 1 and 0 on page 2
        let recorded_calls = driver_a.history_pages.lock().unwrap().clone();
        assert_eq!(recorded_calls[0], (None, 0, 2_001));
        assert_eq!(recorded_calls[1], (None, 25, 0));

        // Case B: Mid-stream TAKEOUT_INVALID switches transparently + retries page cleanly
        let mut pages_b = HashMap::new();
        pages_b.insert(
            0,
            Ok(tl::enums::messages::Messages::Messages(
                tl::types::messages::Messages {
                    messages: vec![make_raw_msg(
                        50,
                        1_900,
                        Some(100_002),
                        false,
                        false,
                        None,
                        "直连重试成功",
                        Some(999), // missing/deleted reply -> degrades gracefully to None
                        None,
                        None,
                    )],
                    topics: Vec::new(),
                    chats: Vec::new(),
                    users: vec![make_tl_user(100_002, "Bob", Some("bob_dev"))],
                },
            )),
        );
        let driver_b = MockDriver {
            init_result: Ok(777),
            history_pages: Mutex::new(Vec::new()),
            pages_by_offset: pages_b,
            reject_takeout_on_offset: Some(0),
            replies_map: HashMap::new(),
            finish_called: AtomicBool::new(false),
            delay_per_page: Duration::ZERO,
        };
        let mut takeout_b = TakeoutSession::init(&driver_b, &cancel).await.unwrap();
        assert_eq!(takeout_b.current_takeout_id(), Some(777));
        let res_b = collect_dialog_history(
            &driver_b,
            &mut takeout_b,
            &slot,
            &dialog,
            peer_ref,
            None,
            None,
            None,
            None,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(res_b.messages.len(), 1);
        assert_eq!(res_b.messages[0].bundle.text, "直连重试成功");
        assert_eq!(res_b.messages[0].bundle.reply_to_msg_id, Some(999));
        assert_eq!(res_b.messages[0].bundle.reply_snippet, None);
        assert_eq!(takeout_b.current_takeout_id(), None);
        let calls_b = driver_b.history_pages.lock().unwrap().clone();
        assert_eq!(calls_b, vec![(Some(777), 0, 0), (None, 0, 0)]);

        // Case C: Watermark stopping, DM incoming/outgoing speakers, negative end_ts short-circuit, and FinishTakeoutSession
        let dm_dialog = DialogItem {
            account_id: slot.id.clone(),
            peer_id: 200_001,
            title: "Bob DM".to_string(),
            username: Some("bob_dm".to_string()),
            chat_type: ChatType::DirectMessage,
            folders: Vec::new(),
            last_message_at: 2_000,
            last_message_preview: String::new(),
            unread_count: 0,
            synced_at: 2_000,
        };
        let mut pages_c = HashMap::new();
        pages_c.insert(
            0,
            Ok(tl::enums::messages::Messages::Messages(
                tl::types::messages::Messages {
                    messages: vec![
                        make_raw_msg(42, 1_900, None, true, false, None, "我发的消息", None, None, None),
                        make_raw_msg(41, 1_850, None, false, false, None, "对方消息", None, None, None),
                        make_raw_msg(40, 1_800, None, false, false, None, "旧水位线消息", None, None, None),
                    ],
                    topics: Vec::new(),
                    chats: Vec::new(),
                    users: Vec::new(),
                },
            )),
        );
        let driver_c = MockDriver {
            init_result: Ok(888),
            history_pages: Mutex::new(Vec::new()),
            pages_by_offset: pages_c,
            reject_takeout_on_offset: None,
            replies_map: HashMap::new(),
            finish_called: AtomicBool::new(false),
            delay_per_page: Duration::ZERO,
        };
        let mut takeout_c = TakeoutSession::init(&driver_c, &cancel).await.unwrap();
        let res_c = collect_dialog_history(
            &driver_c,
            &mut takeout_c,
            &slot,
            &dm_dialog,
            PeerId::user_unchecked(200_001).to_ambient_ref(),
            None,
            None,
            Some(40),
            None,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(res_c.messages.len(), 2);
        assert_eq!(res_c.messages[0].bundle.msg_id, 41);
        assert_eq!(res_c.messages[0].bundle.sender_id, Some(200_001));
        assert_eq!(res_c.messages[0].bundle.sender_name.as_deref(), Some("Bob DM"));
        assert_eq!(res_c.messages[1].bundle.msg_id, 42);
        assert_eq!(res_c.messages[1].bundle.sender_id, Some(100_001));
        assert_eq!(res_c.messages[1].bundle.sender_name.as_deref(), Some("Alice"));
        assert_eq!(res_c.max_exported_msg_id, Some(42));

        // Negative end_ts short-circuits without any RPC call
        let neg_res = collect_dialog_history(
            &driver_c,
            &mut takeout_c,
            &slot,
            &dm_dialog,
            PeerId::user_unchecked(200_001).to_ambient_ref(),
            None,
            Some(-10),
            None,
            None,
            &cancel,
        )
        .await
        .unwrap();
        assert!(neg_res.messages.is_empty());
        assert_eq!(driver_c.history_pages.lock().unwrap().len(), 1);

        takeout_c.finish(&driver_c, true).await;
        assert!(driver_c.finish_called.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn media_policy_size_limits_and_skip_existing_work_as_specified() {
        let mb = 1024 * 1024;
        assert_eq!(
            should_download_media(MediaPolicy::MetadataOnly, MediaClass::Photo, Some(100), 0),
            Err("metadata_only")
        );
        assert_eq!(
            should_download_media(MediaPolicy::All, MediaClass::Video, Some(5 * mb), 0),
            Ok(())
        );
        assert_eq!(
            should_download_media(
                MediaPolicy::DocumentsAndImages,
                MediaClass::Video,
                Some(1000),
                0
            ),
            Err("policy_excluded")
        );
        assert_eq!(
            should_download_media(
                MediaPolicy::DocumentsAndImages,
                MediaClass::DocumentFile,
                Some(2 * mb),
                5
            ),
            Ok(())
        );
        assert_eq!(
            should_download_media(
                MediaPolicy::ImagesOnly,
                MediaClass::DocumentFile,
                Some(100),
                0
            ),
            Err("policy_excluded")
        );
        assert_eq!(
            should_download_media(MediaPolicy::ImagesOnly, MediaClass::Photo, Some(100), 0),
            Ok(())
        );
        assert_eq!(
            should_download_media(MediaPolicy::DocumentsOnly, MediaClass::Photo, Some(100), 0),
            Err("policy_excluded")
        );
        assert_eq!(
            should_download_media(
                MediaPolicy::DocumentsOnly,
                MediaClass::ImageDocument,
                Some(100),
                0
            ),
            Ok(())
        );
        assert_eq!(
            should_download_media(
                MediaPolicy::All,
                MediaClass::DocumentFile,
                Some(11 * mb),
                10
            ),
            Err("exceeds_max_file_size")
        );
        assert_eq!(
            should_download_media(MediaPolicy::All, MediaClass::NonDownloadable, None, 0),
            Err("non_downloadable")
        );

        assert_eq!(
            should_download_media(MediaPolicy::All, MediaClass::DocumentFile, Some(0), 10),
            Ok(())
        );
        assert_eq!(
            should_download_media(MediaPolicy::MetadataOnly, MediaClass::DocumentFile, Some(0), 10),
            Err("metadata_only")
        );

        let temp = TempDir::new().expect("temp");
        let existing_file = temp.path().join("10_notes.pdf");
        fs::write(&existing_file, b"123456").unwrap();
        assert!(is_complete_file_on_disk(&existing_file, Some(6)));
        assert!(!is_complete_file_on_disk(&existing_file, Some(0)));
        assert!(!is_complete_file_on_disk(&existing_file, Some(999)));
        let empty_file = temp.path().join("empty.pdf");
        fs::write(&empty_file, b"").unwrap();
        assert!(is_complete_file_on_disk(&empty_file, Some(0)));
        assert!(!is_complete_file_on_disk(&empty_file, Some(6)));
        assert!(!is_complete_file_on_disk(&empty_file, None));
    }

    #[tokio::test]
    async fn cancellation_aborts_under_3s_relaunches_client_and_preserves_watermarks() {
        let store = Store::open_in_memory().expect("open store");
        let temp = TempDir::new().expect("temp");
        let client_root = temp.path().join("CancelClient");
        let tdata_dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x44u8; 256])
            .build();
        let real_tdata = client_root.join("tdata");
        fs::create_dir_all(&real_tdata).unwrap();
        for entry in fs::read_dir(tdata_dir.path()).unwrap() {
            let entry = entry.unwrap();
            let dst = real_tdata.join(entry.file_name());
            if entry.path().is_dir() {
                fs::create_dir_all(&dst).unwrap();
                for sub in fs::read_dir(entry.path()).unwrap() {
                    let sub = sub.unwrap();
                    fs::copy(sub.path(), dst.join(sub.file_name())).unwrap();
                }
            } else {
                fs::copy(entry.path(), dst).unwrap();
            }
        }
        seed_store_client(&store, "c_cancel", &real_tdata, &[100_001]);

        let proc_info = DiscoveryProcessInfo {
            pid: 8881,
            name: "Telegram.exe".into(),
            exe_path: Some(client_root.join("Telegram.exe")),
            cmd: vec![
                "Telegram.exe".into(),
                "-workdir".into(),
                client_root.to_string_lossy().into_owned(),
            ],
            cwd: Some(client_root.clone()),
        };
        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![proc_info]),
        });
        let drained_notify = Arc::new(tokio::sync::Notify::new());
        let closer = Arc::new(MockWindowCloser {
            wm_close_calls: AtomicUsize::new(0),
            alive_pids: Mutex::new(vec![8881]),
            on_drained: Some(Arc::clone(&drained_notify)),
        });
        let launcher = Arc::new(MockLauncher::default());
        let guard = ProcessGuard::with_deps(
            inspector,
            closer,
            launcher.clone(),
            ProcessGuardConfig {
                wm_close_timeout: Duration::from_millis(20),
                end_session_timeout: Duration::from_millis(20),
                poll_interval: Duration::from_millis(5),
                tcp_drain_delay: Duration::from_millis(500),
            },
        );

        let out_dir = TempDir::new().expect("out dir");
        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: "c_cancel:100001".to_string(),
                peer_id: -1001234567890,
            }],
            start_ts: None,
            end_ts: None,
            incremental: true,
            media_policy: MediaPolicy::MetadataOnly,
            max_file_size_mb: 0,
            export_markdown: true,
            export_jsonl: true,
            output_dir: out_dir.path().to_string_lossy().into_owned(),
            timezone_offset_minutes: 480,
            force_close_running: true,
        };

        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let notify_waiter = Arc::clone(&drained_notify);
        tokio::spawn(async move {
            notify_waiter.notified().await;
            cancel_clone.cancel();
        });

        let sink = VecExportProgressSink::new();
        let started = Instant::now();
        let res = export_batch(&store, &PasscodeVault::new(), &guard, &req, &sink, cancel).await;
        let elapsed = started.elapsed();

        assert!(matches!(res, Err(AppError::Cancelled)));
        assert!(
            elapsed < Duration::from_secs(3),
            "cancellation took {elapsed:?}, exceeding 3s SLA"
        );
        assert_eq!(launcher.launched.lock().unwrap().len(), 1);

        let events = sink.take_events();
        assert!(events
            .iter()
            .any(|e| matches!(e, ExportProgressEvent::Cancelling { .. })));
        assert!(events.iter().any(|e| matches!(
            e,
            ExportProgressEvent::RunFinished { summary } if summary.status == "cancelled"
        )));

        let runs = store.list_export_runs(10).expect("list export runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "cancelled");
        assert!(Path::new(&runs[0].output_dir).join("summary.json").is_file());
        assert!(
            store
                .get_watermark("c_cancel:100001", -1001234567890)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn first_rpc_failure_marks_all_account_dialogs_failed_not_completed() {
        use crate::models::ProxyMode;

        // Bind and drop an ephemeral TCP listener so connections fail immediately on first RPC.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let closed_port = listener.local_addr().expect("local addr").port();
        drop(listener);

        let store = Store::open_in_memory().expect("open store");
        let tdata_dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x66u8; 256])
            .build();
        seed_store_client(&store, "c_rpc_fail", tdata_dir.path(), &[100_001]);
        store
            .update_client_settings(
                "c_rpc_fail",
                "Client c_rpc_fail",
                &ProxyConfig {
                    mode: ProxyMode::Custom,
                    custom_url: Some(format!("socks5://127.0.0.1:{closed_port}")),
                },
                true,
            )
            .expect("set closed proxy");

        let out_dir = TempDir::new().expect("out dir");
        // Subcase A: channel peer (-1001234567890) fails in resolve_account_peers
        // Subcase B: self peer (100_001) skips iter_dialogs and fails in TakeoutSession::init
        for (label, targets) in [
            (
                "resolve_peers",
                vec![ExportTarget {
                    account_id: "c_rpc_fail:100001".to_string(),
                    peer_id: -1_001_234_567_890,
                }],
            ),
            (
                "init_takeout",
                vec![ExportTarget {
                    account_id: "c_rpc_fail:100001".to_string(),
                    peer_id: 100_001,
                }],
            ),
        ] {
            let sub_out = out_dir.path().join(label);
            fs::create_dir_all(&sub_out).unwrap();
            let req = ExportTaskRequest {
                targets: targets.clone(),
                start_ts: None,
                end_ts: None,
                incremental: false,
                media_policy: MediaPolicy::MetadataOnly,
                max_file_size_mb: 0,
                export_markdown: true,
                export_jsonl: true,
                output_dir: sub_out.to_string_lossy().into_owned(),
                timezone_offset_minutes: 0,
                force_close_running: false,
            };

            let vault = PasscodeVault::new();
            let guard = ProcessGuard::new();
            let sink = VecExportProgressSink::new();
            let summary = export_batch(
                &store,
                &vault,
                &guard,
                &req,
                &sink,
                CancellationToken::new(),
            )
            .await
            .expect("export_batch should return failed summary instead of Err");

            assert_eq!(summary.status, "failed", "subcase={label}");
            assert_eq!(summary.total_dialogs, targets.len(), "subcase={label}");
            assert_eq!(summary.exported_dialogs, 0, "subcase={label}");
            assert_eq!(summary.failed_dialogs, targets.len(), "subcase={label}");
            assert!(!summary.errors.is_empty(), "subcase={label}");

            let events = sink.take_events();
            let failed_events = events
                .iter()
                .filter(|e| matches!(e, ExportProgressEvent::DialogFailed { .. }))
                .count();
            assert_eq!(failed_events, targets.len(), "subcase={label}");
            assert!(events.iter().any(|e| matches!(
                e,
                ExportProgressEvent::RunFinished { summary: s } if s.status == "failed"
            )));

            let summary_json: serde_json::Value = serde_json::from_str(
                &fs::read_to_string(Path::new(&summary.output_dir).join("summary.json"))
                    .expect("read summary.json"),
            )
            .expect("parse summary.json");
            assert_eq!(summary_json["status"], "failed");
            assert_eq!(summary_json["totals"]["failed_dialogs"], targets.len());
        }

        let persisted = store.list_export_runs(10).expect("list runs");
        assert_eq!(persisted.len(), 2);
        assert!(persisted.iter().all(|r| r.status == "failed"));
    }

    #[tokio::test]
    async fn passcode_locked_tdata_cancel_aborts_under_3s_sla() {
        let store = Store::open_in_memory().expect("open store");
        let temp = TempDir::new().expect("temp");
        let client_root = temp.path().join("LockedCancelClient");
        let tdata_dir = SyntheticTdataBuilder::new()
            .passcode("secret-pass")
            .add_account(0, 2, 100_001, [0x77u8; 256])
            .build();
        let real_tdata = client_root.join("tdata");
        fs::create_dir_all(&real_tdata).unwrap();
        for entry in fs::read_dir(tdata_dir.path()).unwrap() {
            let entry = entry.unwrap();
            let dst = real_tdata.join(entry.file_name());
            if entry.path().is_dir() {
                fs::create_dir_all(&dst).unwrap();
                for sub in fs::read_dir(entry.path()).unwrap() {
                    let sub = sub.unwrap();
                    fs::copy(sub.path(), dst.join(sub.file_name())).unwrap();
                }
            } else {
                fs::copy(entry.path(), dst).unwrap();
            }
        }
        seed_store_client(&store, "c_locked_cancel", &real_tdata, &[100_001]);

        let proc_info = DiscoveryProcessInfo {
            pid: 7771,
            name: "Telegram.exe".into(),
            exe_path: Some(client_root.join("Telegram.exe")),
            cmd: vec![
                "Telegram.exe".into(),
                "-workdir".into(),
                client_root.to_string_lossy().into_owned(),
            ],
            cwd: Some(client_root.clone()),
        };
        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![proc_info]),
        });
        let closer = Arc::new(MockWindowCloser {
            wm_close_calls: AtomicUsize::new(0),
            alive_pids: Mutex::new(vec![7771]),
            ..Default::default()
        });
        let launcher = Arc::new(MockLauncher::default());
        let guard = ProcessGuard::with_deps(
            inspector,
            closer.clone(),
            launcher.clone(),
            ProcessGuardConfig::default(),
        );

        let vault = PasscodeVault::new();
        vault.set_passcode("c_locked_cancel", "secret-pass");

        let out_dir = TempDir::new().expect("out dir");
        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: "c_locked_cancel:100001".to_string(),
                peer_id: -1_001_234_567_890,
            }],
            start_ts: None,
            end_ts: None,
            incremental: false,
            media_policy: MediaPolicy::MetadataOnly,
            max_file_size_mb: 0,
            export_markdown: true,
            export_jsonl: true,
            output_dir: out_dir.path().to_string_lossy().into_owned(),
            timezone_offset_minutes: 0,
            force_close_running: true,
        };

        let unlock_notify = Arc::new(tokio::sync::Notify::new());
        let unlock_waiter = Arc::clone(&unlock_notify);
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        tokio::spawn(async move {
            unlock_waiter.notified().await;
            cancel_clone.cancel();
        });

        let sink = VecExportProgressSink::new();
        let started = Instant::now();
        let res = export_batch_with_unlock_hook(
            &store,
            &vault,
            &guard,
            &req,
            &sink,
            cancel,
            Some(unlock_notify),
        )
        .await;
        let elapsed = started.elapsed();

        assert!(matches!(res, Err(AppError::Cancelled)), "res={res:?}");
        assert!(
            elapsed < Duration::from_secs(3),
            "passcode-locked cancellation took {elapsed:?}, exceeding 3s SLA"
        );
        assert_eq!(closer.wm_close_calls.load(Ordering::SeqCst), 0);
        assert!(launcher.launched.lock().unwrap().is_empty());
    }

    struct MockMediaDownloader {
        active: AtomicUsize,
        max_observed: AtomicUsize,
        invoked_doc_ids: Mutex<Vec<i64>>,
        fail_doc_id: Option<i64>,
        delay: Duration,
        payload_size: usize,
        on_part_written: Option<Arc<tokio::sync::Notify>>,
    }

    struct ActiveGuard<'a>(&'a AtomicUsize);
    impl Drop for ActiveGuard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl MediaDownloadDriver for MockMediaDownloader {
        async fn download_media_to_path(&self, media: &Media, part_path: &Path) -> Result<(), String> {
            let doc_id = match media {
                Media::Document(doc) => match doc.raw.document.as_ref() {
                    Some(tl::enums::Document::Document(d)) => d.id,
                    _ => 0,
                },
                _ => 0,
            };
            self.invoked_doc_ids.lock().unwrap().push(doc_id);

            let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            let _guard = ActiveGuard(&self.active);
            self.max_observed.fetch_max(cur, Ordering::SeqCst);

            // Create the .part file before sleeping so cancel cleanup can also be exercised.
            tokio::fs::write(part_path, vec![b'P'; self.payload_size])
                .await
                .map_err(|e| e.to_string())?;
            if let Some(notify) = &self.on_part_written {
                notify.notify_one();
            }

            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }

            if self.fail_doc_id == Some(doc_id) {
                return Err("simulated_media_error".to_string());
            }

            Ok(())
        }
    }

    fn make_raw_doc_media(doc_id: i64, filename: &str, size: i64) -> tl::enums::MessageMedia {
        tl::enums::MessageMedia::Document(tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: false,
            round: false,
            voice: false,
            document: Some(tl::enums::Document::Document(tl::types::Document {
                id: doc_id,
                access_hash: 1,
                file_reference: Vec::new(),
                date: 1_733_000_000,
                mime_type: "application/pdf".to_string(),
                size,
                thumbs: None,
                video_thumbs: None,
                dc_id: 2,
                attributes: vec![tl::enums::DocumentAttribute::Filename(
                    tl::types::DocumentAttributeFilename {
                        file_name: filename.to_string(),
                    },
                )],
            })),
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        })
    }

    fn make_raw_msg_with_media(
        id: i32,
        date: i32,
        text: &str,
        media: tl::enums::MessageMedia,
    ) -> tl::enums::Message {
        let mut msg = make_raw_msg(id, date, Some(100_002), false, false, None, text, None, None, None);
        if let tl::enums::Message::Message(ref mut inner) = msg {
            inner.media = Some(media);
        }
        msg
    }

    #[tokio::test]
    async fn download_media_concurrency_skip_existing_error_isolation_and_cancel_cleanup() {
        let store = Store::open_in_memory().expect("open store");
        let temp = TempDir::new().expect("temp");
        seed_store_client(&store, "c_media", temp.path(), &[100_001]);
        let slot = AccountSlot {
            id: "c_media:100001".to_string(),
            client_id: "c_media".to_string(),
            slot_index: 0,
            user_id: 100_001,
            dc_id: 2,
            display_name: Some("Alice".to_string()),
            username: Some("alice".to_string()),
            phone_masked: None,
            last_synced_at: None,
        };
        let dialog = DialogItem {
            account_id: slot.id.clone(),
            peer_id: -1_000_000_009_001,
            title: "项目讨论群".to_string(),
            username: Some("project_chat".to_string()),
            chat_type: ChatType::Supergroup,
            folders: Vec::new(),
            last_message_at: 2_000,
            last_message_preview: String::new(),
            unread_count: 0,
            synced_at: 2_000,
        };

        let mut pages = HashMap::new();
        pages.insert(
            0,
            Ok(tl::enums::messages::Messages::Messages(
                tl::types::messages::Messages {
                    messages: vec![
                        make_raw_msg_with_media(15, 1_905, "m15", make_raw_doc_media(6, "ok_6.pdf", 24)),
                        make_raw_msg_with_media(14, 1_904, "m14", make_raw_doc_media(5, "ok_5.pdf", 24)),
                        make_raw_msg_with_media(13, 1_903, "m13", make_raw_doc_media(4, "ok_4.pdf", 24)),
                        make_raw_msg_with_media(12, 1_902, "m12", make_raw_doc_media(3, "ok_3.pdf", 24)),
                        make_raw_msg_with_media(11, 1_901, "m11", make_raw_doc_media(2, "broken.pdf", 24)),
                        make_raw_msg_with_media(10, 1_900, "m10", make_raw_doc_media(1, "existing.pdf", 16)),
                    ],
                    topics: Vec::new(),
                    chats: Vec::new(),
                    users: vec![make_tl_user(100_002, "Bob", Some("bob_dev"))],
                },
            )),
        );
        let driver = MockDriver {
            init_result: Ok(99),
            history_pages: Mutex::new(Vec::new()),
            pages_by_offset: pages,
            reject_takeout_on_offset: None,
            replies_map: HashMap::new(),
            finish_called: AtomicBool::new(false),
            delay_per_page: Duration::ZERO,
        };
        let cancel = CancellationToken::new();
        let mut takeout = TakeoutSession::init(&driver, &cancel).await.unwrap();

        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: slot.id.clone(),
                peer_id: dialog.peer_id,
            }],
            start_ts: None,
            end_ts: None,
            incremental: true,
            media_policy: MediaPolicy::DocumentsAndImages,
            max_file_size_mb: 10,
            export_markdown: true,
            export_jsonl: true,
            output_dir: temp.path().to_string_lossy().into_owned(),
            timezone_offset_minutes: 480,
            force_close_running: false,
        };
        let bundle_config = BundleConfig {
            run_id: "run_media_test".to_string(),
            started_at: 1_733_050_000,
            start_ts: None,
            end_ts: None,
            incremental: true,
            media_policy: MediaPolicy::DocumentsAndImages,
            max_file_size_mb: 10,
            export_markdown: true,
            export_jsonl: true,
            output_dir: temp.path().to_path_buf(),
            timezone_offset_minutes: 480,
        };
        let mut writer = ExportBundleWriter::new(bundle_config).expect("writer");
        let layout = writer.allocate_dialog_layout(&slot, &dialog).expect("layout");
        fs::create_dir_all(&layout.media_dir).expect("create media dir");

        // Pre-create 10_existing.pdf with matching 16-byte size to trigger skip-existing.
        let existing_path = layout.media_dir.join("10_existing.pdf");
        fs::write(&existing_path, vec![b'E'; 16]).expect("write existing file");

        let downloader = Arc::new(MockMediaDownloader {
            active: AtomicUsize::new(0),
            max_observed: AtomicUsize::new(0),
            invoked_doc_ids: Mutex::new(Vec::new()),
            fail_doc_id: Some(2),
            delay: Duration::from_millis(45),
            payload_size: 24,
            on_part_written: None,
        });
        let sem = Arc::new(Semaphore::new(DEFAULT_MEDIA_CONCURRENCY));
        let state = RunAccumulator {
            run_id: "run_media_test".to_string(),
            started_at: 1_733_050_000,
            bundle_root_str: writer.bundle_root().to_string_lossy().into_owned(),
            total_dialogs: 1,
            exported_dialogs: 0,
            failed_dialogs: 0,
            total_messages: 0,
            total_media: 0,
            dialog_index: 1,
            errors: Vec::new(),
            cancelled: false,
        };
        let sink = VecExportProgressSink::new();
        let peer_info = ResolvedTargetPeer {
            peer_ref: PeerId::channel_unchecked(9001).to_ambient_ref(),
            dialog: dialog.clone(),
        };

        let (exported_msgs, downloaded_media) = export_single_dialog(
            &store,
            &driver,
            &downloader,
            &mut takeout,
            &slot,
            &peer_info,
            &req,
            &layout,
            &sem,
            &mut writer,
            &state,
            &sink,
            &cancel,
        )
        .await
        .expect("dialog export should isolate per-file error");

        assert_eq!(exported_msgs, 6);
        assert_eq!(downloaded_media, 5); // 1 skipped_existing (Downloaded) + 4 newly downloaded

        let invoked = downloader.invoked_doc_ids.lock().unwrap().clone();
        assert!(!invoked.contains(&1), "existing file should not invoke downloader");
        for id in 2..=6 {
            assert!(invoked.contains(&id), "missing invoked doc_id={id}");
        }
        let max_conc = downloader.max_observed.load(Ordering::SeqCst);
        assert!(
            (2..=DEFAULT_MEDIA_CONCURRENCY).contains(&max_conc),
            "expected concurrent permits in 2..=3, observed {max_conc}"
        );

        assert!(existing_path.is_file());
        assert!(!layout.media_dir.join("11_broken.pdf").exists());
        for (msg_id, fname) in [(12, "12_ok_3.pdf"), (13, "13_ok_4.pdf"), (14, "14_ok_5.pdf"), (15, "15_ok_6.pdf")] {
            assert!(layout.media_dir.join(fname).is_file(), "missing {fname} for msg {msg_id}");
        }
        let leftover_parts: Vec<_> = fs::read_dir(&layout.media_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftover_parts.is_empty(), "leftover .part files: {leftover_parts:?}");

        let events = sink.take_events();
        assert!(events.iter().any(|e| matches!(
            e,
            ExportProgressEvent::DialogProgress { exported_media: 4, .. }
        )));
        let wm = store
            .get_watermark(&slot.id, dialog.peer_id)
            .expect("get watermark")
            .expect("watermark must advance");
        assert_eq!(wm.last_exported_msg_id, 15);

        // Part B: mid-flight cancellation removes all .part files cleanly
        let cancel_dir = temp.path().join("cancel_media_dir");
        fs::create_dir_all(&cancel_dir).unwrap();
        let part_written_notify = Arc::new(tokio::sync::Notify::new());
        let slow_downloader = Arc::new(MockMediaDownloader {
            active: AtomicUsize::new(0),
            max_observed: AtomicUsize::new(0),
            invoked_doc_ids: Mutex::new(Vec::new()),
            fail_doc_id: None,
            delay: Duration::from_millis(400),
            payload_size: 16,
            on_part_written: Some(Arc::clone(&part_written_notify)),
        });
        let jobs: Vec<PendingMediaDownload> = (0..4)
            .map(|idx| {
                let raw = make_raw_doc_media(100 + idx as i64, &format!("slow_{idx}.pdf"), 16);
                let media = Media::from_raw(raw).expect("valid media");
                PendingMediaDownload {
                    msg_idx: idx,
                    att_idx: 0,
                    global_att_idx: idx,
                    downloadable: media,
                    final_path: cancel_dir.join(format!("slow_{idx}.pdf")),
                    rel_path: format!("media/slow_{idx}.pdf"),
                }
            })
            .collect();

        let cancel_media = CancellationToken::new();
        let cancel_media_clone = cancel_media.clone();
        let part_waiter = Arc::clone(&part_written_notify);
        tokio::spawn(async move {
            part_waiter.notified().await;
            cancel_media_clone.cancel();
        });
        let cancel_sem = Arc::new(Semaphore::new(DEFAULT_MEDIA_CONCURRENCY));
        let started = Instant::now();
        let cancel_res = download_media_jobs_concurrent(
            &slow_downloader,
            &cancel_sem,
            &cancel_dir,
            jobs,
            &cancel_media,
            |_| {},
        )
        .await;
        assert!(matches!(cancel_res, Err(AppError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(fs::read_dir(&cancel_dir).unwrap().count(), 0);
    }

    #[test]
    fn tauri_channel_progress_sink_serializes_export_events() {
        let received = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let received_clone = Arc::clone(&received);
        let channel = tauri::ipc::Channel::new(move |body: tauri::ipc::InvokeResponseBody| {
            if let tauri::ipc::InvokeResponseBody::Json(json) = body {
                let val: serde_json::Value = serde_json::from_str(&json).expect("valid json");
                received_clone.lock().unwrap().push(val);
            }
            Ok(())
        });

        let sink = TauriChannelExportProgressSink(channel);
        sink.emit(ExportProgressEvent::RunStarted {
            run_id: "run_ch".to_string(),
            total_dialogs: 2,
        });
        sink.emit(ExportProgressEvent::DialogFailed {
            run_id: "run_ch".to_string(),
            account_id: "c1:1".to_string(),
            peer_id: -1001234567890,
            error: "network timeout".to_string(),
        });

        let guard = received.lock().unwrap();
        assert_eq!(guard.len(), 2);
        assert_eq!(guard[0]["event"], "run_started");
        assert_eq!(guard[0]["run_id"], "run_ch");
        assert_eq!(guard[0]["total_dialogs"], 2);
        assert_eq!(guard[1]["event"], "dialog_failed");
        assert_eq!(guard[1]["peer_id"], -1_001_234_567_890i64);
    }

    #[tokio::test]
    async fn client_running_confirmation_leaves_no_empty_bundle_dir() {
        let store = Store::open_in_memory().expect("open store");
        let temp = TempDir::new().expect("temp");
        let client_root = temp.path().join("ConfirmClient");
        let tdata_dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x88u8; 256])
            .build();
        let real_tdata = client_root.join("tdata");
        fs::create_dir_all(&real_tdata).unwrap();
        for entry in fs::read_dir(tdata_dir.path()).unwrap() {
            let entry = entry.unwrap();
            let dst = real_tdata.join(entry.file_name());
            if entry.path().is_dir() {
                fs::create_dir_all(&dst).unwrap();
                for sub in fs::read_dir(entry.path()).unwrap() {
                    let sub = sub.unwrap();
                    fs::copy(sub.path(), dst.join(sub.file_name())).unwrap();
                }
            } else {
                fs::copy(entry.path(), dst).unwrap();
            }
        }
        seed_store_client(&store, "c_confirm", &real_tdata, &[100_001]);
        store
            .update_client_settings("c_confirm", "Client c_confirm", &ProxyConfig::default(), false)
            .expect("disable auto_restart");

        let proc_info = DiscoveryProcessInfo {
            pid: 6661,
            name: "Telegram.exe".into(),
            exe_path: Some(client_root.join("Telegram.exe")),
            cmd: vec![
                "Telegram.exe".into(),
                "-workdir".into(),
                client_root.to_string_lossy().into_owned(),
            ],
            cwd: Some(client_root.clone()),
        };
        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![proc_info]),
        });
        let closer = Arc::new(MockWindowCloser {
            wm_close_calls: AtomicUsize::new(0),
            alive_pids: Mutex::new(vec![6661]),
            ..Default::default()
        });
        let launcher = Arc::new(MockLauncher::default());
        let guard = ProcessGuard::with_deps(
            inspector,
            closer,
            launcher,
            ProcessGuardConfig::default(),
        );

        let out_dir = TempDir::new().expect("out dir");
        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: "c_confirm:100001".to_string(),
                peer_id: -1_001_234_567_890,
            }],
            start_ts: None,
            end_ts: None,
            incremental: false,
            media_policy: MediaPolicy::MetadataOnly,
            max_file_size_mb: 0,
            export_markdown: true,
            export_jsonl: true,
            output_dir: out_dir.path().to_string_lossy().into_owned(),
            timezone_offset_minutes: 0,
            force_close_running: false,
        };

        let res = export_batch(
            &store,
            &PasscodeVault::new(),
            &guard,
            &req,
            &VecExportProgressSink::new(),
            CancellationToken::new(),
        )
        .await;
        assert!(matches!(
            res,
            Err(AppError::ClientRunningConfirmationRequired { .. })
        ));
        assert_eq!(
            fs::read_dir(out_dir.path()).unwrap().count(),
            0,
            "must not leave empty bundle dir behind"
        );
    }

    #[test]
    fn build_export_acquire_options_populates_roaming_appdata_dir() {
        let client = ClientWithAccounts {
            id: "c_default".to_string(),
            display_name: "Desktop".to_string(),
            tdata_path: r"D:\synthetic\Roaming\Telegram Desktop\tdata".to_string(),
            exe_path: Some(r"D:\synthetic\ProgramFiles\Telegram Desktop\Telegram.exe".to_string()),
            launch_args: Vec::new(),
            proxy: ProxyConfig::default(),
            auto_restart_client: false,
            running_pid: None,
            passcode_locked: false,
            passcode_unlocked: false,
            accounts: Vec::new(),
        };
        let opts = build_export_acquire_options(&client, true);
        assert_eq!(opts.appdata_dir, resolve_roaming_appdata_dir());
        assert!(opts.force_close);
        if cfg!(windows) {
            assert!(opts.appdata_dir.is_some());
        }
    }

    #[tokio::test]
    async fn zero_message_date_range_does_not_advance_watermark() {
        let store = Store::open_in_memory().expect("open store");
        let tdata_dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x21u8; 256])
            .build();
        seed_store_client(&store, "c_empty", tdata_dir.path(), &[100_001]);

        let slot = store.list_clients().unwrap()[0].accounts[0].clone();
        let dialog = DialogItem {
            account_id: slot.id.clone(),
            peer_id: -1_000_555_001,
            title: "零消息区间群".to_string(),
            username: Some("empty_range_group".to_string()),
            chat_type: ChatType::Supergroup,
            folders: Vec::new(),
            last_message_at: 2_000,
            last_message_preview: String::new(),
            unread_count: 0,
            synced_at: 2_000,
        };
        store
            .upsert_watermark(&ExportWatermark {
                account_id: slot.id.clone(),
                peer_id: dialog.peer_id,
                last_exported_msg_id: 120,
                last_exported_ts: 1_500,
                updated_at: 1_501,
            })
            .expect("seed existing watermark");

        let mut pages = HashMap::new();
        pages.insert(
            0,
            Ok(tl::enums::messages::Messages::Messages(
                tl::types::messages::Messages {
                    messages: vec![make_raw_msg(
                        150,
                        1_700, // Below start_ts = 1800 -> zero messages in [1800, 1900]
                        Some(100_002),
                        false,
                        false,
                        None,
                        "早于区间",
                        None,
                        None,
                        None,
                    )],
                    topics: Vec::new(),
                    chats: Vec::new(),
                    users: Vec::new(),
                },
            )),
        );
        let driver = MockDriver {
            init_result: Ok(9001),
            history_pages: Mutex::new(Vec::new()),
            pages_by_offset: pages,
            reject_takeout_on_offset: None,
            replies_map: HashMap::new(),
            finish_called: AtomicBool::new(false),
            delay_per_page: Duration::ZERO,
        };
        let downloader = Arc::new(MockMediaDownloader {
            active: AtomicUsize::new(0),
            max_observed: AtomicUsize::new(0),
            invoked_doc_ids: Mutex::new(Vec::new()),
            fail_doc_id: None,
            delay: Duration::ZERO,
            payload_size: 0,
            on_part_written: None,
        });
        let out_dir = TempDir::new().expect("out dir");
        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: slot.id.clone(),
                peer_id: dialog.peer_id,
            }],
            start_ts: Some(1_800),
            end_ts: Some(1_900),
            incremental: true,
            media_policy: MediaPolicy::MetadataOnly,
            max_file_size_mb: 0,
            export_markdown: true,
            export_jsonl: true,
            output_dir: out_dir.path().to_string_lossy().into_owned(),
            timezone_offset_minutes: 0,
            force_close_running: false,
        };
        let mut writer = ExportBundleWriter::new(BundleConfig {
            run_id: "run_zero_range".to_string(),
            started_at: 2_000,
            start_ts: req.start_ts,
            end_ts: req.end_ts,
            incremental: true,
            media_policy: MediaPolicy::MetadataOnly,
            max_file_size_mb: 0,
            export_markdown: true,
            export_jsonl: true,
            output_dir: out_dir.path().to_path_buf(),
            timezone_offset_minutes: 0,
        })
        .expect("writer");
        writer.ensure_bundle_root_dir().unwrap();
        let layout = writer.allocate_dialog_layout(&slot, &dialog).unwrap();
        let cancel = CancellationToken::new();
        let mut takeout = TakeoutSession::init(&driver, &cancel).await.unwrap();
        let peer_info = ResolvedTargetPeer {
            peer_ref: PeerId::channel_unchecked(555_001).to_ambient_ref(),
            dialog: dialog.clone(),
        };
        let state = RunAccumulator {
            run_id: "run_zero_range".to_string(),
            started_at: 2_000,
            bundle_root_str: out_dir.path().to_string_lossy().into_owned(),
            total_dialogs: 1,
            exported_dialogs: 0,
            failed_dialogs: 0,
            total_messages: 0,
            total_media: 0,
            dialog_index: 0,
            errors: Vec::new(),
            cancelled: false,
        };

        let (msgs, media) = export_single_dialog(
            &store,
            &driver,
            &downloader,
            &mut takeout,
            &slot,
            &peer_info,
            &req,
            &layout,
            &Arc::new(Semaphore::new(2)),
            &mut writer,
            &state,
            &VecExportProgressSink::new(),
            &cancel,
        )
        .await
        .expect("0-message range completes cleanly");
        assert_eq!(msgs, 0);
        assert_eq!(media, 0);

        let wm = store
            .get_watermark(&slot.id, dialog.peer_id)
            .unwrap()
            .expect("existing watermark remains");
        assert_eq!(wm.last_exported_msg_id, 120);
        assert_eq!(wm.last_exported_ts, 1_500);
    }

    #[tokio::test]
    async fn missing_reply_and_deleted_sender_degrade_without_panic() {
        let slot = AccountSlot {
            id: "c_edge:100001".to_string(),
            client_id: "c_edge".to_string(),
            slot_index: 0,
            user_id: 100_001,
            dc_id: 2,
            display_name: Some("Alice".to_string()),
            username: Some("alice_dev".to_string()),
            phone_masked: None,
            last_synced_at: None,
        };
        let dialog = DialogItem {
            account_id: slot.id.clone(),
            peer_id: -1_000_777_001,
            title: "边界讨论群".to_string(),
            username: None,
            chat_type: ChatType::PrivateGroup,
            folders: Vec::new(),
            last_message_at: 2_000,
            last_message_preview: String::new(),
            unread_count: 0,
            synced_at: 2_000,
        };

        let mut pages = HashMap::new();
        pages.insert(
            0,
            Ok(tl::enums::messages::Messages::Messages(
                tl::types::messages::Messages {
                    messages: vec![
                        make_raw_msg(
                            12,
                            1_975,
                            Some(999_999), // user absent from users vec
                            false,
                            false,
                            None,
                            "未在用户列表中的发送者",
                            Some(11),
                            None,
                            None,
                        ),
                        make_raw_msg(
                            11,
                            1_950,
                            Some(888_888), // User::Empty (deleted account)
                            false,
                            false,
                            None,
                            "已注销账号消息",
                            Some(10),
                            None,
                            None,
                        ),
                        make_raw_msg(
                            10,
                            1_900,
                            None, // missing / anonymous sender in group
                            false,
                            false,
                            None,
                            "匿名或已注销发送者消息",
                            Some(9_999), // reply target missing
                            None,
                            None,
                        ),
                    ],
                    topics: Vec::new(),
                    chats: Vec::new(),
                    users: vec![tl::enums::User::Empty(tl::types::UserEmpty { id: 888_888 })],
                },
            )),
        );
        let driver = MockDriver {
            init_result: Ok(7001),
            history_pages: Mutex::new(Vec::new()),
            pages_by_offset: pages,
            reject_takeout_on_offset: None,
            replies_map: HashMap::new(),
            finish_called: AtomicBool::new(false),
            delay_per_page: Duration::ZERO,
        };
        let cancel = CancellationToken::new();
        let mut takeout = TakeoutSession::init(&driver, &cancel).await.unwrap();
        let history = collect_dialog_history(
            &driver,
            &mut takeout,
            &slot,
            &dialog,
            PeerId::channel_unchecked(777_001).to_ambient_ref(),
            None,
            None,
            None,
            None,
            &cancel,
        )
        .await
        .expect("collect history gracefully");

        assert_eq!(history.messages.len(), 3);
        assert_eq!(history.messages[0].bundle.msg_id, 10);
        assert_eq!(history.messages[0].bundle.sender_id, Some(-1_000_777_001));
        assert_eq!(
            history.messages[0].bundle.sender_name.as_deref(),
            Some("边界讨论群")
        );
        assert_eq!(history.messages[0].bundle.reply_to_msg_id, Some(9_999));
        assert_eq!(history.messages[0].bundle.reply_snippet, None);

        assert_eq!(history.messages[1].bundle.msg_id, 11);
        assert_eq!(history.messages[1].bundle.sender_id, Some(888_888));
        assert_eq!(
            history.messages[1].bundle.sender_name.as_deref(),
            Some("User 888888")
        );
        assert_eq!(
            history.messages[1].bundle.reply_snippet.as_deref(),
            Some("匿名或已注销发送者消息")
        );

        assert_eq!(history.messages[2].bundle.msg_id, 12);
        assert_eq!(history.messages[2].bundle.sender_id, Some(999_999));
        assert_eq!(
            history.messages[2].bundle.sender_name.as_deref(),
            Some("Peer 999999")
        );
        assert_eq!(
            history.messages[2].bundle.reply_snippet.as_deref(),
            Some("已注销账号消息")
        );
    }

    #[test]
    fn media_u64_byte_limit_bva_avoids_u32_overflow() {
        let four_gib: u64 = 4_096_u64 * 1024 * 1024;
        assert_eq!(
            should_download_media(MediaPolicy::All, MediaClass::DocumentFile, Some(four_gib), 4096),
            Ok(())
        );
        assert_eq!(
            should_download_media(
                MediaPolicy::All,
                MediaClass::DocumentFile,
                Some(four_gib + 1),
                4096
            ),
            Err("exceeds_max_file_size")
        );
        let ten_mb: u64 = 10_u64 * 1024 * 1024;
        assert_eq!(
            should_download_media(
                MediaPolicy::DocumentsAndImages,
                MediaClass::Photo,
                Some(ten_mb),
                10
            ),
            Ok(())
        );
        assert_eq!(
            should_download_media(
                MediaPolicy::DocumentsAndImages,
                MediaClass::Photo,
                Some(ten_mb + 1),
                10
            ),
            Err("exceeds_max_file_size")
        );
    }

    #[tokio::test]
    async fn notify_one_barrier_preserves_wakeup_when_signaled_before_waiter_is_polled() {
        let notify = Arc::new(tokio::sync::Notify::new());
        let waiter_notify = Arc::clone(&notify);
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();

        // Spawn the waiter on the current_thread runtime without yielding first.
        let waiter_handle = tokio::spawn(async move {
            waiter_notify.notified().await;
            cancel_clone.cancel();
        });

        // Signal from a blocking OS thread and wait for the blocking thread to finish
        // BEFORE the current_thread runtime ever polls `waiter_handle`.
        let signal_notify = Arc::clone(&notify);
        tokio::task::spawn_blocking(move || {
            signal_notify.notify_one();
        })
        .await
        .expect("blocking signal task");

        tokio::time::timeout(Duration::from_secs(1), waiter_handle)
            .await
            .expect("notify_one stored permit must prevent lost wakeup")
            .expect("waiter task join");
        assert!(cancel.is_cancelled());
    }

    #[tokio::test]
    async fn duplicate_media_filenames_deduplicated_inside_media_dir() {
        let store = Store::open_in_memory().expect("open store");
        let temp = TempDir::new().expect("temp");
        seed_store_client(&store, "c_dup", temp.path(), &[100_001]);
        let slot = AccountSlot {
            id: "c_dup:100001".to_string(),
            client_id: "c_dup".to_string(),
            slot_index: 0,
            user_id: 100_001,
            dc_id: 2,
            display_name: Some("Alice".to_string()),
            username: Some("alice".to_string()),
            phone_masked: None,
            last_synced_at: None,
        };
        let dialog = DialogItem {
            account_id: slot.id.clone(),
            peer_id: -1_000_000_009_002,
            title: "项目讨论群".to_string(),
            username: Some("project_chat".to_string()),
            chat_type: ChatType::Supergroup,
            folders: Vec::new(),
            last_message_at: 2_000,
            last_message_preview: String::new(),
            unread_count: 0,
            synced_at: 2_000,
        };

        let mut pages = HashMap::new();
        pages.insert(
            0,
            Ok(tl::enums::messages::Messages::Messages(
                tl::types::messages::Messages {
                    messages: vec![
                        make_raw_msg_with_media(12, 1_902, "dup2", make_raw_doc_media(2, "REPORT.pdf", 12)),
                        make_raw_msg_with_media(11, 1_901, "dup1", make_raw_doc_media(1, "report.pdf", 12)),
                    ],
                    topics: Vec::new(),
                    chats: Vec::new(),
                    users: vec![make_tl_user(100_002, "Bob", Some("bob_dev"))],
                },
            )),
        );
        let driver = MockDriver {
            init_result: Ok(77),
            history_pages: Mutex::new(Vec::new()),
            pages_by_offset: pages,
            reject_takeout_on_offset: None,
            replies_map: HashMap::new(),
            finish_called: AtomicBool::new(false),
            delay_per_page: Duration::ZERO,
        };
        let cancel = CancellationToken::new();
        let mut takeout = TakeoutSession::init(&driver, &cancel).await.unwrap();
        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: slot.id.clone(),
                peer_id: dialog.peer_id,
            }],
            start_ts: None,
            end_ts: None,
            incremental: false,
            media_policy: MediaPolicy::DocumentsAndImages,
            max_file_size_mb: 10,
            export_markdown: true,
            export_jsonl: true,
            output_dir: temp.path().to_string_lossy().into_owned(),
            timezone_offset_minutes: 480,
            force_close_running: false,
        };
        let bundle_config = BundleConfig {
            run_id: "run_dup_media".to_string(),
            started_at: 1_733_050_000,
            start_ts: None,
            end_ts: None,
            incremental: false,
            media_policy: MediaPolicy::DocumentsAndImages,
            max_file_size_mb: 10,
            export_markdown: true,
            export_jsonl: true,
            output_dir: temp.path().to_path_buf(),
            timezone_offset_minutes: 480,
        };
        let mut writer = ExportBundleWriter::new(bundle_config).expect("writer");
        let layout = writer.allocate_dialog_layout(&slot, &dialog).expect("layout");
        let downloader = Arc::new(MockMediaDownloader {
            active: AtomicUsize::new(0),
            max_observed: AtomicUsize::new(0),
            invoked_doc_ids: Mutex::new(Vec::new()),
            fail_doc_id: None,
            delay: Duration::ZERO,
            payload_size: 12,
            on_part_written: None,
        });
        let sem = Arc::new(Semaphore::new(DEFAULT_MEDIA_CONCURRENCY));
        let state = RunAccumulator {
            run_id: "run_dup_media".to_string(),
            started_at: 1_733_050_000,
            bundle_root_str: writer.bundle_root().to_string_lossy().into_owned(),
            total_dialogs: 1,
            exported_dialogs: 0,
            failed_dialogs: 0,
            total_messages: 0,
            total_media: 0,
            dialog_index: 1,
            errors: Vec::new(),
            cancelled: false,
        };
        let sink = VecExportProgressSink::new();
        let peer_info = ResolvedTargetPeer {
            peer_ref: PeerId::channel_unchecked(9002).to_ambient_ref(),
            dialog: dialog.clone(),
        };

        let (exported_msgs, downloaded_media) = export_single_dialog(
            &store,
            &driver,
            &downloader,
            &mut takeout,
            &slot,
            &peer_info,
            &req,
            &layout,
            &sem,
            &mut writer,
            &state,
            &sink,
            &cancel,
        )
        .await
        .expect("export duplicate filenames");

        assert_eq!(exported_msgs, 2);
        assert_eq!(downloaded_media, 2);
        let files: Vec<String> = fs::read_dir(&layout.media_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files.len(), 2);
        assert!(files.contains(&"11_report.pdf".to_string()));
        assert!(files.contains(&"12_REPORT.pdf".to_string()));
    }
}
