use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tg_archive_lib::db::Store;
use tg_archive_lib::discovery::{
    ProcessInspector, ProcessLauncher, RelaunchSpec, StdProcessLauncher, SysinfoProcessInspector,
    Win32WindowCloser, WindowCloser, canonical_tdata_key, resolve_process_candidate,
    scan_with_store,
};
use tg_archive_lib::error::AppError;
use tg_archive_lib::models::{
    ChatType, ClientWithAccounts, DialogItem, DialogQueryFilter, ExportProgressEvent,
    ExportTarget, ExportTaskRequest, MediaPolicy, SyncDialogsRequest,
};
use tg_archive_lib::state::{ActiveTaskKind, AppState};
use tg_archive_lib::telegram::active_filter::{VecProgressSink, sync_client_active_dialogs};
use tg_archive_lib::telegram::exporter::{ExportProgressSink, export_batch};
use tg_archive_lib::telegram::tdata_bridge::{TdataInspection, inspect_tdata};

struct CliArgs {
    work_dir: Option<PathBuf>,
    report_file: Option<PathBuf>,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut work_dir: Option<PathBuf> = None;
    let mut report_file: Option<PathBuf> = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--work-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --work-dir".to_string())?;
                work_dir = Some(PathBuf::from(val));
            }
            "--report-file" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --report-file".to_string())?;
                report_file = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }
    Ok(CliArgs {
        work_dir,
        report_file,
    })
}

struct LiveWorkspaceGuard {
    dir: PathBuf,
    artifacts_root: PathBuf,
    cleanup_on_drop: bool,
    keep_bundle_on_success: bool,
    succeeded: bool,
    local_app_data_dir: Option<PathBuf>,
    local_app_data_existed_before: bool,
}

impl LiveWorkspaceGuard {
    fn new(provided_work_dir: Option<PathBuf>) -> Result<Self, String> {
        let artifacts_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(".artifacts");
        let keep_bundle_on_success = provided_work_dir.is_some();
        let dir = match provided_work_dir {
            Some(p) => {
                fs::create_dir_all(&p)
                    .map_err(|e| format!("failed to create provided work-dir: {e}"))?;
                p
            }
            None => {
                fs::create_dir_all(&artifacts_root)
                    .map_err(|e| format!("failed to create tests/.artifacts: {e}"))?;
                let pid = process::id();
                let d = artifacts_root.join(format!("tmp-live-{pid}"));
                fs::create_dir_all(&d)
                    .map_err(|e| format!("failed to create tmp-live dir: {e}"))?;
                d
            }
        };

        let local_app_data_dir = env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("tg-archive"));
        let local_app_data_existed_before = local_app_data_dir
            .as_ref()
            .is_some_and(|p| p.exists());

        Ok(Self {
            dir,
            artifacts_root,
            cleanup_on_drop: true,
            keep_bundle_on_success,
            succeeded: false,
            local_app_data_dir,
            local_app_data_existed_before,
        })
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    fn mark_success(&mut self) {
        self.succeeded = true;
    }
}

impl Drop for LiveWorkspaceGuard {
    fn drop(&mut self) {
        if !self.cleanup_on_drop {
            return;
        }
        if !self.keep_bundle_on_success || !self.succeeded {
            let _ = fs::remove_dir_all(&self.dir);
            if let Ok(mut entries) = fs::read_dir(&self.artifacts_root)
                && entries.next().is_none()
            {
                let _ = fs::remove_dir(&self.artifacts_root);
            }
        }
        if !self.local_app_data_existed_before
            && let Some(dir) = &self.local_app_data_dir
            && dir.exists()
        {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

struct CancelOnDialogStartedSink {
    app_state: Arc<AppState>,
    triggered: AtomicBool,
    cancel_started: Mutex<Option<Instant>>,
    events: Mutex<Vec<ExportProgressEvent>>,
}

impl CancelOnDialogStartedSink {
    fn new(app_state: Arc<AppState>) -> Self {
        Self {
            app_state,
            triggered: AtomicBool::new(false),
            cancel_started: Mutex::new(None),
            events: Mutex::new(Vec::new()),
        }
    }

    fn cancel_started_at(&self) -> Option<Instant> {
        *self
            .cancel_started
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn take_events(&self) -> Vec<ExportProgressEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *guard)
    }
}

impl ExportProgressSink for CancelOnDialogStartedSink {
    fn emit(&self, event: ExportProgressEvent) {
        let should_cancel = matches!(event, ExportProgressEvent::DialogStarted { .. })
            && !self.triggered.swap(true, Ordering::SeqCst);

        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }

        if should_cancel {
            let mut slot = self
                .cancel_started
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *slot = Some(Instant::now());
            let _ = self.app_state.cancel_active_task();
        }
    }
}

fn redact_env_paths_with(raw: &str, replacements: &[(&str, &str)]) -> String {
    let mut out = raw.to_string();
    for (val, placeholder) in replacements {
        if val.is_empty() {
            continue;
        }
        let lower_val = val.to_ascii_lowercase();
        let mut search_from = 0usize;
        while search_from <= out.len() {
            let lower_tail = out[search_from..].to_ascii_lowercase();
            let Some(rel_pos) = lower_tail.find(&lower_val) else {
                break;
            };
            let pos = search_from + rel_pos;
            let end = pos + lower_val.len();
            out.replace_range(pos..end, placeholder);
            search_from = pos + placeholder.len();
        }
    }
    out
}

fn redact_env_paths(raw: &str) -> String {
    let mut pairs: Vec<(String, &'static str)> = Vec::new();
    for (var, placeholder) in [
        ("APPDATA", "<APPDATA>"),
        ("LOCALAPPDATA", "<LOCALAPPDATA>"),
        ("USERPROFILE", "<USERPROFILE>"),
    ] {
        if let Ok(val) = env::var(var)
            && !val.is_empty()
        {
            pairs.push((val, placeholder));
        }
    }
    let refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(v, p)| (v.as_str(), *p))
        .collect();
    redact_env_paths_with(raw, &refs)
}

fn format_err_safe(context: &str, err: &dyn std::fmt::Display) -> String {
    let msg = redact_env_paths(&err.to_string());
    format!("{context}: {msg}")
}

fn resolve_default_tdata_path() -> Result<PathBuf, String> {
    let appdata = env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "APPDATA environment variable is missing".to_string())?;
    Ok(PathBuf::from(appdata).join("Telegram Desktop").join("tdata"))
}

fn find_matching_telegram_pids(target_tdata_key: &str, appdata_dir: Option<&Path>) -> Result<Vec<u32>, String> {
    let procs = SysinfoProcessInspector
        .list_running()
        .map_err(|e| format!("failed to collect running processes: {e}"))?;
    let mut pids = Vec::new();
    for proc in procs {
        if let Some(resolved) = resolve_process_candidate(&proc, appdata_dir)
            && canonical_tdata_key(&resolved.tdata_path) == target_tdata_key
        {
            pids.push(proc.pid);
        }
    }
    Ok(pids)
}

async fn wait_for_telegram_ready(
    target_tdata_key: &str,
    appdata_dir: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<u32>, String> {
    let closer = Win32WindowCloser;
    let deadline = Instant::now() + timeout;
    let mut active_pids = Vec::new();
    while Instant::now() < deadline {
        let pids = find_matching_telegram_pids(target_tdata_key, appdata_dir)?;
        let alive: Vec<u32> = pids
            .into_iter()
            .filter(|&pid| closer.is_pid_alive(pid))
            .collect();
        if !alive.is_empty() {
            active_pids = alive;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if active_pids.is_empty() {
        return Err("Telegram.exe did not become alive within timeout".to_string());
    }
    // Allow Qt window loop to create HWNDs cleanly before any subsequent ProcessGuard::acquire.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let still_alive: Vec<u32> = find_matching_telegram_pids(target_tdata_key, appdata_dir)?
        .into_iter()
        .filter(|&pid| closer.is_pid_alive(pid))
        .collect();
    if still_alive.is_empty() {
        return Err("Telegram.exe exited unexpectedly during startup settle".to_string());
    }
    Ok(still_alive)
}

fn now_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn select_small_active_dialog(dialogs: &[DialogItem]) -> Option<&DialogItem> {
    let active: Vec<&DialogItem> = dialogs
        .iter()
        .filter(|d| d.last_message_at > 0)
        .collect();
    if active.is_empty() {
        return dialogs.first();
    }

    let is_small_type = |ct: ChatType| {
        matches!(
            ct,
            ChatType::DirectMessage | ChatType::BasicGroup | ChatType::PrivateGroup
        )
    };

    let mut candidates: Vec<&DialogItem> = active
        .iter()
        .copied()
        .filter(|d| is_small_type(d.chat_type))
        .collect();
    if candidates.is_empty() {
        candidates = active
            .iter()
            .copied()
            .filter(|d| d.chat_type != ChatType::Channel)
            .collect();
    }
    if candidates.is_empty() {
        candidates = active;
    }

    // Prefer lowest unread count and most recent activity so the bounded export stays quick.
    candidates.sort_by(|a, b| {
        a.unread_count
            .cmp(&b.unread_count)
            .then_with(|| b.last_message_at.cmp(&a.last_message_at))
            .then_with(|| a.peer_id.cmp(&b.peer_id))
    });
    candidates.into_iter().next()
}

fn validate_live_bundle_anonymized(bundle_root: &Path) -> Result<(usize, usize, bool), String> {
    let summary_path = bundle_root.join("summary.json");
    if !summary_path.is_file() {
        return Err("live bundle missing summary.json".to_string());
    }
    let summary_raw =
        fs::read_to_string(&summary_path).map_err(|e| format!("failed to read summary.json: {e}"))?;
    let summary_val: serde_json::Value = serde_json::from_str(&summary_raw)
        .map_err(|e| format!("invalid summary.json JSON: {e}"))?;

    if summary_val.get("schema_version").and_then(|v| v.as_i64()) != Some(1) {
        return Err("summary.json schema_version != 1".to_string());
    }
    if summary_val.get("status").and_then(|v| v.as_str()) != Some("completed") {
        return Err("summary.json status != completed".to_string());
    }

    let dialogs = summary_val
        .get("dialogs")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "summary.json dialogs must be an array".to_string())?;
    if dialogs.len() != 1 {
        return Err(format!("expected 1 dialog in summary.json, got {}", dialogs.len()));
    }

    let rel_path = dialogs[0]
        .get("rel_path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "summary.json dialog rel_path missing".to_string())?;

    let dialog_dir = bundle_root.join(rel_path);
    let manifest_path = dialog_dir.join("manifest.json");
    let chat_md_path = dialog_dir.join("chat.md");
    let jsonl_path = dialog_dir.join("messages.jsonl");
    let media_dir = dialog_dir.join("media");

    if !manifest_path.is_file() {
        return Err("live bundle missing manifest.json".to_string());
    }
    if !chat_md_path.is_file() {
        return Err("live bundle missing chat.md".to_string());
    }
    if !jsonl_path.is_file() {
        return Err("live bundle missing messages.jsonl".to_string());
    }
    if !media_dir.is_dir() {
        return Err("live bundle missing media/ directory".to_string());
    }

    let manifest_raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read manifest.json: {e}"))?;
    let manifest_val: serde_json::Value = serde_json::from_str(&manifest_raw)
        .map_err(|e| format!("invalid manifest.json JSON: {e}"))?;
    if manifest_val.get("schema_version").and_then(|v| v.as_i64()) != Some(1) {
        return Err("manifest.json schema_version != 1".to_string());
    }

    let chat_md =
        fs::read_to_string(&chat_md_path).map_err(|e| format!("failed to read chat.md: {e}"))?;
    if !chat_md.lines().next().is_some_and(|l| l.starts_with("# ")) {
        return Err("chat.md missing level-1 heading".to_string());
    }

    let jsonl_raw = fs::read_to_string(&jsonl_path)
        .map_err(|e| format!("failed to read messages.jsonl: {e}"))?;
    let mut line_count = 0usize;
    for line in jsonl_raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let row: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid JSON line in messages.jsonl: {e}"))?;
        if row.get("msg_id").and_then(|v| v.as_i64()).is_none()
            || row.get("timestamp").and_then(|v| v.as_i64()).is_none()
        {
            return Err("messages.jsonl row missing msg_id or timestamp".to_string());
        }
        line_count += 1;
    }
    if line_count == 0 {
        return Err("messages.jsonl must contain >= 1 message".to_string());
    }

    let media_entries = fs::read_dir(&media_dir)
        .map_err(|e| format!("failed to read media/: {e}"))?
        .count();

    Ok((line_count, media_entries, true))
}

fn verify_tdata_intact(client_id: &str, tdata_path: &Path, passcode: Option<&str>) -> Result<usize, String> {
    match inspect_tdata(client_id, tdata_path, passcode)
        .map_err(|e| format!("inspect_tdata failed: {e}"))?
    {
        TdataInspection::Unlocked { accounts, .. } => {
            if accounts.is_empty() {
                return Err("tdata inspection returned 0 logged-in accounts".to_string());
            }
            Ok(accounts.len())
        }
        TdataInspection::PasscodeRequired => {
            Err("tdata unexpectedly requires passcode".to_string())
        }
    }
}

async fn run_live_probe(workspace: &mut LiveWorkspaceGuard) -> Result<serde_json::Value, String> {
    let appdata_dir = env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let expected_tdata = resolve_default_tdata_path()?;
    let key_datas_path = expected_tdata.join("key_datas");
    if !key_datas_path.is_file() {
        return Err("default Telegram Desktop tdata key_datas does not exist".to_string());
    }

    let pre_meta = fs::metadata(&key_datas_path)
        .map_err(|e| format!("failed to stat tdata key_datas: {e}"))?;
    let pre_modified = pre_meta.modified().ok();
    let pre_len = pre_meta.len();

    let target_tdata_key = canonical_tdata_key(&expected_tdata);
    let db_path = workspace.path().join("live_app.db");
    let store = Store::open(&db_path).map_err(|e| format!("Store::open failed: {e}"))?;
    let app_state = Arc::new(AppState::with_store(store));

    // AC 1: Discovery without phone/QR login
    let mut clients = scan_with_store(&app_state.store, &app_state.passcode_vault)
        .map_err(|e| format_err_safe("scan_with_store failed", &e))?;

    let mut target_client: ClientWithAccounts = clients
        .iter()
        .find(|c| canonical_tdata_key(Path::new(&c.tdata_path)) == target_tdata_key)
        .cloned()
        .ok_or_else(|| "default Telegram Desktop client was not discovered".to_string())?;

    if target_client.passcode_locked && !target_client.passcode_unlocked {
        let passcode = env::var("TG_ARCHIVE_LIVE_PASSCODE").map_err(|_| {
            "tdata is passcode-locked and TG_ARCHIVE_LIVE_PASSCODE is not set".to_string()
        })?;
        app_state
            .passcode_vault
            .set_passcode(&target_client.id, &passcode);
        clients = scan_with_store(&app_state.store, &app_state.passcode_vault)
            .map_err(|e| format_err_safe("re-scan after unlock failed", &e))?;
        target_client = clients
            .into_iter()
            .find(|c| canonical_tdata_key(Path::new(&c.tdata_path)) == target_tdata_key)
            .ok_or_else(|| "target client missing after passcode unlock".to_string())?;
    }

    if target_client.accounts.is_empty() {
        return Err("discovered Telegram Desktop client has 0 accounts".to_string());
    }
    let initial_account_count = target_client.accounts.len();

    // Ensure Telegram.exe is running before AC 2 close/relaunch test
    let mut pre_pids = find_matching_telegram_pids(&target_tdata_key, appdata_dir.as_deref())?;
    if pre_pids.is_empty() {
        let exe_path = target_client
            .exe_path
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| "Telegram.exe is not running and exe_path could not be resolved".to_string())?;
        StdProcessLauncher
            .launch(&RelaunchSpec {
                exe_path: exe_path.clone(),
                launch_args: target_client.launch_args.clone(),
                working_dir: exe_path.parent().map(Path::to_path_buf),
            })
            .map_err(|e| format!("failed to pre-launch Telegram.exe: {e}"))?;
        pre_pids = wait_for_telegram_ready(
            &target_tdata_key,
            appdata_dir.as_deref(),
            Duration::from_secs(12),
        )
        .await?;
    }

    // AC 2 & AC 3: ProcessGuard close/relaunch + read-only active chat filtering
    let now_ts = now_unix_ts();
    let sync_sink = VecProgressSink::new();
    let mut synced_dialogs = {
        let (_task_guard, cancel) = app_state
            .try_begin_task(ActiveTaskKind::Sync)
            .map_err(|e| format!("try_begin_task(Sync) failed: {e}"))?;
        let req = SyncDialogsRequest {
            client_id: target_client.id.clone(),
            account_ids: Vec::new(),
            start_ts: Some(now_ts - 7 * 86_400),
            end_ts: Some(now_ts),
            chat_types: Vec::new(),
            force_close_running: true,
        };
        sync_client_active_dialogs(
            &app_state.store,
            &target_client,
            &app_state.passcode_vault,
            &app_state.process_guard,
            &req,
            &sync_sink,
            cancel,
        )
        .await
        .map_err(|e| format_err_safe("sync_client_active_dialogs (7d) failed", &e))?
    };

    let mut post_sync_pids = wait_for_telegram_ready(
        &target_tdata_key,
        appdata_dir.as_deref(),
        Duration::from_secs(12),
    )
    .await?;

    if synced_dialogs.is_empty() {
        let (_task_guard, cancel) = app_state
            .try_begin_task(ActiveTaskKind::Sync)
            .map_err(|e| format_err_safe("try_begin_task(Sync fallback) failed", &e))?;
        let req = SyncDialogsRequest {
            client_id: target_client.id.clone(),
            account_ids: Vec::new(),
            start_ts: Some(now_ts - 30 * 86_400),
            end_ts: Some(now_ts),
            chat_types: Vec::new(),
            force_close_running: true,
        };
        synced_dialogs = sync_client_active_dialogs(
            &app_state.store,
            &target_client,
            &app_state.passcode_vault,
            &app_state.process_guard,
            &req,
            &sync_sink,
            cancel,
        )
        .await
        .map_err(|e| format_err_safe("sync_client_active_dialogs (30d) failed", &e))?;

        post_sync_pids = wait_for_telegram_ready(
            &target_tdata_key,
            appdata_dir.as_deref(),
            Duration::from_secs(12),
        )
        .await?;
    }

    if synced_dialogs.is_empty() {
        return Err("sync_client_active_dialogs returned 0 active dialogs in last 30 days".to_string());
    }

    let cached_dialogs = app_state
        .store
        .query_dialogs(&DialogQueryFilter::default())
        .map_err(|e| format!("query_dialogs failed: {e}"))?;
    if cached_dialogs.is_empty() {
        return Err("Store::query_dialogs returned 0 cached dialogs after sync".to_string());
    }

    let passcode_val = app_state.passcode_vault.get_passcode(&target_client.id);
    let post_sync_accounts = verify_tdata_intact(
        &target_client.id,
        &expected_tdata,
        passcode_val.as_deref().map(String::as_str),
    )?;
    if post_sync_accounts < initial_account_count {
        return Err("account count dropped after sync relaunch".to_string());
    }

    // AC 2 & AC 4: Bounded read-only export bundle for 1 small active dialog
    let chosen_dialog = select_small_active_dialog(&synced_dialogs)
        .ok_or_else(|| "no active dialog available for bounded export".to_string())?
        .clone();

    let export_out_dir = workspace.path().join("live_exports");
    fs::create_dir_all(&export_out_dir)
        .map_err(|e| format!("failed to create live_exports dir: {e}"))?;

    let export_sink = tg_archive_lib::telegram::exporter::VecExportProgressSink::new();
    let export_summary = {
        let (_task_guard, cancel) = app_state
            .try_begin_task(ActiveTaskKind::Export)
            .map_err(|e| format!("try_begin_task(Export) failed: {e}"))?;
        let end_ts = chosen_dialog.last_message_at.max(now_ts);
        let start_ts = chosen_dialog.last_message_at.saturating_sub(7 * 86_400);
        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: chosen_dialog.account_id.clone(),
                peer_id: chosen_dialog.peer_id,
            }],
            start_ts: Some(start_ts),
            end_ts: Some(end_ts),
            incremental: false,
            media_policy: MediaPolicy::DocumentsAndImages,
            max_file_size_mb: 2,
            export_markdown: true,
            export_jsonl: true,
            output_dir: export_out_dir.to_string_lossy().into_owned(),
            timezone_offset_minutes: 480,
            force_close_running: true,
        };
        export_batch(
            &app_state.store,
            &app_state.passcode_vault,
            &app_state.process_guard,
            &req,
            &export_sink,
            cancel,
        )
        .await
        .map_err(|e| format_err_safe("export_batch (AC 4) failed", &e))?
    };

    if export_summary.status != "completed" || export_summary.exported_dialogs != 1 {
        return Err(format!(
            "bounded live export did not complete cleanly: status={}, exported={}",
            export_summary.status, export_summary.exported_dialogs
        ));
    }

    let bundle_root = PathBuf::from(&export_summary.output_dir);
    let (exported_jsonl_lines, exported_media_files, bundle_valid) =
        validate_live_bundle_anonymized(&bundle_root)?;
    let bundle_dir_name = bundle_root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .ok_or_else(|| "missing bundle directory name".to_string())?;

    let post_export_pids = wait_for_telegram_ready(
        &target_tdata_key,
        appdata_dir.as_deref(),
        Duration::from_secs(12),
    )
    .await?;

    // AC 5: Mid-task cancellation (< 3s SLA) with graceful Telegram.exe relaunch
    let mut cancel_targets: Vec<ExportTarget> = Vec::new();
    let mut seen_targets: HashSet<(String, i64)> = HashSet::new();
    for d in synced_dialogs
        .iter()
        .filter(|d| d.last_message_at > 0)
        .take(3)
    {
        if seen_targets.insert((d.account_id.clone(), d.peer_id)) {
            cancel_targets.push(ExportTarget {
                account_id: d.account_id.clone(),
                peer_id: d.peer_id,
            });
        }
    }
    if cancel_targets.is_empty() {
        cancel_targets.push(ExportTarget {
            account_id: chosen_dialog.account_id.clone(),
            peer_id: chosen_dialog.peer_id,
        });
    }

    let cancel_out_dir = workspace.path().join("live_exports_cancel");
    fs::create_dir_all(&cancel_out_dir)
        .map_err(|e| format!("failed to create live_exports_cancel dir: {e}"))?;

    let cancel_sink = CancelOnDialogStartedSink::new(Arc::clone(&app_state));
    let cancel_res = {
        let (_task_guard, cancel) = app_state
            .try_begin_task(ActiveTaskKind::Export)
            .map_err(|e| format!("try_begin_task(Export cancel) failed: {e}"))?;
        let req = ExportTaskRequest {
            targets: cancel_targets,
            start_ts: None,
            end_ts: None,
            incremental: false,
            media_policy: MediaPolicy::All,
            max_file_size_mb: 50,
            export_markdown: true,
            export_jsonl: true,
            output_dir: cancel_out_dir.to_string_lossy().into_owned(),
            timezone_offset_minutes: 480,
            force_close_running: true,
        };
        export_batch(
            &app_state.store,
            &app_state.passcode_vault,
            &app_state.process_guard,
            &req,
            &cancel_sink,
            cancel,
        )
        .await
    };

    let cancel_started = cancel_sink
        .cancel_started_at()
        .ok_or_else(|| "DialogStarted event never fired before export completed".to_string())?;
    let cancel_elapsed_ms = cancel_started.elapsed().as_secs_f64() * 1000.0;

    if !matches!(cancel_res, Err(AppError::Cancelled)) {
        return Err(format!("expected AppError::Cancelled in AC 5, got: {cancel_res:?}"));
    }
    if cancel_elapsed_ms >= 3000.0 {
        return Err(format!(
            "mid-task cancellation + relaunch took {cancel_elapsed_ms:.1} ms (>= 3000 ms SLA)"
        ));
    }

    let cancel_events = cancel_sink.take_events();
    let relaunched_event = cancel_events.iter().any(|ev| {
        matches!(
            ev,
            ExportProgressEvent::ClientRestored {
                relaunched: true,
                ..
            }
        )
    });
    if !relaunched_event {
        return Err("AC 5 missing ClientRestored { relaunched: true } event".to_string());
    }

    let runs = app_state
        .store
        .list_export_runs(10)
        .map_err(|e| format!("list_export_runs failed: {e}"))?;
    let cancelled_run_recorded = runs.iter().any(|r| r.status == "cancelled");
    if !cancelled_run_recorded {
        return Err("AC 5 cancelled ExportRunSummary was not recorded in SQLite".to_string());
    }

    let post_cancel_pids = wait_for_telegram_ready(
        &target_tdata_key,
        appdata_dir.as_deref(),
        Duration::from_secs(12),
    )
    .await?;

    let post_cancel_accounts = verify_tdata_intact(
        &target_client.id,
        &expected_tdata,
        passcode_val.as_deref().map(String::as_str),
    )?;
    if post_cancel_accounts < initial_account_count {
        return Err("account count dropped after AC 5 cancellation relaunch".to_string());
    }

    // Post-check: verify key_datas was never modified
    let post_meta = fs::metadata(&key_datas_path)
        .map_err(|e| format!("failed to re-stat tdata key_datas: {e}"))?;
    if post_meta.len() != pre_len || post_meta.modified().ok() != pre_modified {
        return Err("tdata key_datas metadata changed during live verification".to_string());
    }

    // Clean up AC 5 temporary cancel bundle and temp DB before returning (keep AC 4 bundle only if caller validates it)
    let _ = fs::remove_dir_all(&cancel_out_dir);
    drop(cancel_sink);
    drop(app_state);
    for suffix in ["", "-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{}", db_path.to_string_lossy(), suffix));
        if p.exists() {
            let _ = fs::remove_file(p);
        }
    }

    workspace.mark_success();

    Ok(serde_json::json!({
        "ok": true,
        "ac1_accounts_discovered": initial_account_count,
        "ac2_pre_pids_count": pre_pids.len(),
        "ac2_post_sync_pids_count": post_sync_pids.len(),
        "ac2_post_export_pids_count": post_export_pids.len(),
        "ac2_post_cancel_pids_count": post_cancel_pids.len(),
        "ac2_post_accounts_intact": post_cancel_accounts,
        "ac3_synced_dialogs_count": synced_dialogs.len(),
        "ac3_cached_dialogs_count": cached_dialogs.len(),
        "ac4_exported_dialogs": export_summary.exported_dialogs,
        "ac4_total_messages": export_summary.total_messages,
        "ac4_total_media": export_summary.total_media,
        "ac4_jsonl_lines": exported_jsonl_lines,
        "ac4_media_files_count": exported_media_files,
        "ac4_bundle_valid": bundle_valid,
        "ac4_bundle_dir_name": bundle_dir_name,
        "ac5_cancel_elapsed_ms": (cancel_elapsed_ms * 10.0).round() / 10.0,
        "ac5_relaunched_event": relaunched_event,
        "ac5_cancelled_run_recorded": cancelled_run_recorded,
        "key_datas_unchanged": true,
    }))
}

fn main() {
    if env::var("TG_ARCHIVE_LIVE_TEST").as_deref() != Ok("1") {
        eprintln!("live_probe refused to run: TG_ARCHIVE_LIVE_TEST=1 is required");
        process::exit(2);
    }

    let args = match parse_args() {
        Ok(a) => a,
        Err(err) => {
            eprintln!("live_probe argument error: {err}");
            process::exit(2);
        }
    };

    let mut workspace = match LiveWorkspaceGuard::new(args.work_dir) {
        Ok(w) => w,
        Err(err) => {
            eprintln!("live_probe workspace setup error: {err}");
            process::exit(1);
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("live_probe runtime init error: {err}");
            process::exit(1);
        }
    };

    let result = rt.block_on(run_live_probe(&mut workspace));
    match result {
        Ok(json) => {
            let serialized = json.to_string();
            if let Some(report_path) = args.report_file
                && let Err(err) = fs::write(&report_path, &serialized)
            {
                eprintln!("live_probe failed to write report file: {err}");
                drop(workspace);
                process::exit(1);
            }
            println!("{serialized}");
        }
        Err(err) => {
            eprintln!("live_probe failed: {err}");
            drop(workspace);
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::redact_env_paths_with;

    #[test]
    fn redact_env_paths_redacts_multiple_occurrences_and_avoids_infinite_loop() {
        let sample = r"first X:\SampleHome\AppData\Roaming\a and second x:\samplehome\appdata\roaming\b plus X:\SampleHome\AppData\Local\c and X:\SampleHome\d";
        let redacted = redact_env_paths_with(
            sample,
            &[
                (r"X:\SampleHome\AppData\Roaming", "<APPDATA>"),
                (r"X:\SampleHome\AppData\Local", "<LOCALAPPDATA>"),
                (r"X:\SampleHome", "<USERPROFILE>"),
            ],
        );
        assert_eq!(
            redacted,
            r"first <APPDATA>\a and second <APPDATA>\b plus <LOCALAPPDATA>\c and <USERPROFILE>\d"
        );

        // Ensure overlapping placeholder/needle cannot cause infinite loop.
        let self_referential = redact_env_paths_with("abc and ABC", &[("abc", "prefix_abc_suffix")]);
        assert_eq!(self_referential, "prefix_abc_suffix and prefix_abc_suffix");
    }
}
