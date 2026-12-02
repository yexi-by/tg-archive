use std::path::{Path, PathBuf};
use std::sync::Arc;

use tauri::State;
use tauri::ipc::Channel;
use tauri_plugin_opener::OpenerExt;
use zeroize::Zeroizing;

use crate::discovery;
use crate::error::{AppError, AppResult, UiError};
use crate::models::{
    ClientWithAccounts, DialogItem, DialogQueryFilter, ExportProgressEvent, ExportRunSummary,
    ExportTaskRequest, ProxyConfig, ProxyMode, SyncDialogsRequest, SyncProgressEvent,
};
use crate::security::{is_redacted_proxy_placeholder, redact_proxy_url_for_ui};
use crate::state::{ActiveTaskKind, AppState};
use crate::telegram::active_filter::{TauriChannelProgressSink, sync_client_active_dialogs};
use crate::telegram::exporter::{TauriChannelExportProgressSink, export_batch};
use crate::telegram::proxy::parse_proxy_url;
use crate::telegram::tdata_bridge::{TdataInspection, inspect_tdata};

#[tauri::command]
pub async fn scan_local_clients(
    state: State<'_, AppState>,
) -> Result<Vec<ClientWithAccounts>, UiError> {
    scan_local_clients_impl(&state).await.map_err(UiError::from)
}

pub(crate) async fn scan_local_clients_impl(
    state: &AppState,
) -> AppResult<Vec<ClientWithAccounts>> {
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.passcode_vault);
    tokio::task::spawn_blocking(move || {
        let mut clients = discovery::scan_with_store(&store, &vault)?;
        redact_clients_for_ipc(&mut clients);
        Ok(clients)
    })
    .await
    .map_err(|e| AppError::Internal(format!("client scan task panicked: {e}")))?
}

#[tauri::command]
pub async fn add_scan_root(
    path: String,
    state: State<'_, AppState>,
) -> Result<Vec<ClientWithAccounts>, UiError> {
    add_scan_root_impl(&state, &path)
        .await
        .map_err(UiError::from)
}

pub(crate) async fn add_scan_root_impl(
    state: &AppState,
    path: &str,
) -> AppResult<Vec<ClientWithAccounts>> {
    let normalized = validate_scan_root_dir(path)?;
    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.passcode_vault);
    tokio::task::spawn_blocking(move || {
        store.add_scan_root(&normalized)?;
        let mut clients = discovery::scan_with_store(&store, &vault)?;
        redact_clients_for_ipc(&mut clients);
        Ok(clients)
    })
    .await
    .map_err(|e| AppError::Internal(format!("add_scan_root task panicked: {e}")))?
}

pub(crate) fn validate_scan_root_dir(raw_path: &str) -> AppResult<String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(AppError::InvalidInput(
            "扫描目录路径不能为空或包含非法空字符".to_string(),
        ));
    }

    let path = Path::new(trimmed);
    if !path.exists() {
        return Err(AppError::NotFound(format!(
            "扫描目录不存在: {}",
            path.display()
        )));
    }
    if !path.is_dir() {
        return Err(AppError::InvalidInput(format!(
            "扫描路径必须是文件夹: {}",
            path.display()
        )));
    }

    Ok(discovery::normalize_display_path(path)
        .to_string_lossy()
        .into_owned())
}

#[tauri::command]
pub async fn update_client_settings(
    client_id: String,
    display_name: String,
    proxy: ProxyConfig,
    auto_restart_client: bool,
    state: State<'_, AppState>,
) -> Result<ClientWithAccounts, UiError> {
    update_client_settings_impl(
        &state,
        &client_id,
        &display_name,
        proxy,
        auto_restart_client,
        true,
    )
    .await
    .map_err(UiError::from)
}

pub(crate) async fn update_client_settings_impl(
    state: &AppState,
    client_id: &str,
    display_name: &str,
    proxy: ProxyConfig,
    auto_restart_client: bool,
    probe_running_pid: bool,
) -> AppResult<ClientWithAccounts> {
    let trimmed_id = client_id.trim();
    if trimmed_id.is_empty() {
        return Err(AppError::InvalidInput("client_id 不能为空".to_string()));
    }

    let trimmed_name = display_name.trim();
    if trimmed_name.is_empty() {
        return Err(AppError::InvalidInput("客户端显示名称不能为空".to_string()));
    }

    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.passcode_vault);
    let cid = trimmed_id.to_string();
    let cname = trimmed_name.to_string();

    tokio::task::spawn_blocking(move || {
        let existing = find_client_in_store(&store, &cid)?;
        let normalized_proxy =
            validate_and_normalize_proxy(proxy, existing.proxy.custom_url.as_deref())?;
        store.update_client_settings(&cid, &cname, &normalized_proxy, auto_restart_client)?;
        let mut client = find_client_in_store(&store, &cid)?;
        hydrate_client_runtime(&mut client, &vault, probe_running_pid);
        redact_client_for_ipc(&mut client);
        Ok(client)
    })
    .await
    .map_err(|e| AppError::Internal(format!("update_client_settings task panicked: {e}")))?
}

fn validate_and_normalize_proxy(
    proxy: ProxyConfig,
    existing_plain_url: Option<&str>,
) -> AppResult<ProxyConfig> {
    match proxy.mode {
        ProxyMode::Custom => {
            let raw = proxy
                .custom_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::ProxyConfig("自定义代理模式必须填写代理 URL".to_string())
                })?;
            if is_redacted_proxy_placeholder(raw, existing_plain_url)
                && let Some(preserved) = existing_plain_url
            {
                return Ok(ProxyConfig {
                    mode: ProxyMode::Custom,
                    custom_url: Some(preserved.to_string()),
                });
            }
            parse_proxy_url(raw)?;
            Ok(ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some(raw.to_string()),
            })
        }
        mode => {
            let cleaned_url = proxy
                .custom_url
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty());
            Ok(ProxyConfig {
                mode,
                custom_url: cleaned_url,
            })
        }
    }
}

fn redact_client_for_ipc(client: &mut ClientWithAccounts) {
    client.proxy.custom_url = redact_proxy_url_for_ui(client.proxy.custom_url.as_deref());
}

fn redact_clients_for_ipc(clients: &mut [ClientWithAccounts]) {
    for client in clients {
        redact_client_for_ipc(client);
    }
}

#[tauri::command]
pub async fn unlock_client_passcode(
    client_id: String,
    passcode: String,
    state: State<'_, AppState>,
) -> Result<ClientWithAccounts, UiError> {
    unlock_client_passcode_impl(&state, &client_id, passcode, true)
        .await
        .map_err(UiError::from)
}

pub(crate) async fn unlock_client_passcode_impl(
    state: &AppState,
    client_id: &str,
    passcode: String,
    probe_running_pid: bool,
) -> AppResult<ClientWithAccounts> {
    let passcode = Zeroizing::new(passcode);
    let trimmed_id = client_id.trim();
    if trimmed_id.is_empty() {
        return Err(AppError::InvalidInput("client_id 不能为空".to_string()));
    }

    let store = Arc::clone(&state.store);
    let vault = Arc::clone(&state.passcode_vault);
    let cid = trimmed_id.to_string();

    tokio::task::spawn_blocking(move || {
        let initial_client = find_client_in_store(&store, &cid)?;
        let tdata_path = PathBuf::from(&initial_client.tdata_path);

        match inspect_tdata(&cid, &tdata_path, None)? {
            TdataInspection::Unlocked {
                uses_passcode: _,
                accounts,
            } => {
                vault.remove_passcode(&cid);
                if !accounts.is_empty() {
                    store.upsert_accounts(&cid, &accounts)?;
                }
                let mut client = find_client_in_store(&store, &cid)?;
                client.passcode_locked = false;
                client.passcode_unlocked = true;
                if probe_running_pid {
                    client.running_pid = find_running_pid_for_tdata(&client.tdata_path);
                }
                redact_client_for_ipc(&mut client);
                Ok(client)
            }
            TdataInspection::PasscodeRequired => {
                if passcode.is_empty() {
                    return Err(AppError::InvalidPasscode { client_id: cid });
                }
                match inspect_tdata(&cid, &tdata_path, Some(passcode.as_str()))? {
                    TdataInspection::Unlocked {
                        uses_passcode: _,
                        accounts,
                    } => {
                        vault.set_passcode(&cid, passcode.as_str());
                        if !accounts.is_empty() {
                            store.upsert_accounts(&cid, &accounts)?;
                        }
                        let mut client = find_client_in_store(&store, &cid)?;
                        client.passcode_locked = true;
                        client.passcode_unlocked = true;
                        if probe_running_pid {
                            client.running_pid = find_running_pid_for_tdata(&client.tdata_path);
                        }
                        redact_client_for_ipc(&mut client);
                        Ok(client)
                    }
                    TdataInspection::PasscodeRequired => {
                        Err(AppError::InvalidPasscode { client_id: cid })
                    }
                }
            }
        }
    })
    .await
    .map_err(|e| AppError::Internal(format!("unlock_client_passcode task panicked: {e}")))?
}

#[tauri::command]
pub async fn lock_client_passcode(
    client_id: String,
    state: State<'_, AppState>,
) -> Result<(), UiError> {
    lock_client_passcode_impl(&state, &client_id).map_err(UiError::from)
}

pub(crate) fn lock_client_passcode_impl(state: &AppState, client_id: &str) -> AppResult<()> {
    let trimmed_id = client_id.trim();
    if trimmed_id.is_empty() {
        return Err(AppError::InvalidInput("client_id 不能为空".to_string()));
    }
    state.passcode_vault.remove_passcode(trimmed_id);
    Ok(())
}

#[tauri::command]
pub async fn sync_active_dialogs(
    req: SyncDialogsRequest,
    on_progress: Channel<SyncProgressEvent>,
    state: State<'_, AppState>,
) -> Result<Vec<DialogItem>, UiError> {
    let sink = TauriChannelProgressSink(on_progress);
    sync_active_dialogs_impl(&state, req, &sink)
        .await
        .map_err(UiError::from)
}

pub(crate) async fn sync_active_dialogs_impl(
    state: &AppState,
    req: SyncDialogsRequest,
    sink: &dyn crate::telegram::active_filter::SyncProgressSink,
) -> AppResult<Vec<DialogItem>> {
    validate_ts_range(req.start_ts, req.end_ts)?;

    let (_task_guard, cancel) = state.try_begin_task(ActiveTaskKind::Sync)?;

    let store = Arc::clone(&state.store);
    let client_id = req.client_id.clone();
    let client = tokio::task::spawn_blocking(move || find_client_in_store(&store, &client_id))
        .await
        .map_err(|e| AppError::Internal(format!("lookup client task panicked: {e}")))??;

    sync_client_active_dialogs(
        &state.store,
        &client,
        &state.passcode_vault,
        &state.process_guard,
        &req,
        sink,
        cancel,
    )
    .await
}

#[tauri::command]
pub async fn query_cached_dialogs(
    filter: DialogQueryFilter,
    state: State<'_, AppState>,
) -> Result<Vec<DialogItem>, UiError> {
    query_cached_dialogs_impl(&state, filter)
        .await
        .map_err(UiError::from)
}

pub(crate) async fn query_cached_dialogs_impl(
    state: &AppState,
    filter: DialogQueryFilter,
) -> AppResult<Vec<DialogItem>> {
    validate_ts_range(filter.start_ts, filter.end_ts)?;
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.query_dialogs(&filter))
        .await
        .map_err(|e| AppError::Internal(format!("query_cached_dialogs task panicked: {e}")))?
}

#[tauri::command]
pub async fn start_export_task(
    req: ExportTaskRequest,
    on_progress: Channel<ExportProgressEvent>,
    state: State<'_, AppState>,
) -> Result<ExportRunSummary, UiError> {
    let sink = Arc::new(TauriChannelExportProgressSink(on_progress));
    start_export_task_impl(&state, req, sink)
        .await
        .map_err(UiError::from)
}

pub(crate) async fn start_export_task_impl(
    state: &AppState,
    req: ExportTaskRequest,
    sink: Arc<dyn crate::telegram::exporter::ExportProgressSink + Send + Sync>,
) -> AppResult<ExportRunSummary> {
    validate_ts_range(req.start_ts, req.end_ts)?;
    let (_task_guard, cancel) = state.try_begin_task(ActiveTaskKind::Export)?;

    export_batch(
        &state.store,
        &state.passcode_vault,
        &state.process_guard,
        &req,
        sink.as_ref(),
        cancel,
    )
    .await
}

#[tauri::command]
pub async fn cancel_active_task(state: State<'_, AppState>) -> Result<(), UiError> {
    cancel_active_task_impl(&state).map_err(UiError::from)
}

pub(crate) fn cancel_active_task_impl(state: &AppState) -> AppResult<()> {
    let _ = state.cancel_active_task();
    Ok(())
}

#[tauri::command]
pub async fn get_export_history(
    state: State<'_, AppState>,
) -> Result<Vec<ExportRunSummary>, UiError> {
    get_export_history_impl(&state)
        .await
        .map_err(UiError::from)
}

pub(crate) async fn get_export_history_impl(state: &AppState) -> AppResult<Vec<ExportRunSummary>> {
    let store = Arc::clone(&state.store);
    tokio::task::spawn_blocking(move || store.list_export_runs(100))
        .await
        .map_err(|e| AppError::Internal(format!("get_export_history task panicked: {e}")))?
}

#[tauri::command]
pub async fn open_path_in_explorer<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    path: String,
) -> Result<(), UiError> {
    let normalized = tokio::task::spawn_blocking(move || validate_explorer_path(&path))
        .await
        .map_err(|e| UiError::from(AppError::Internal(format!("path validation panicked: {e}"))))?
        .map_err(UiError::from)?;

    if normalized.is_dir() {
        app.opener()
            .open_path(normalized.to_string_lossy().into_owned(), None::<&str>)
            .map_err(|e| UiError::from(AppError::Io(std::io::Error::other(e.to_string()))))?;
    } else {
        tauri_plugin_opener::reveal_item_in_dir(&normalized)
            .map_err(|e| UiError::from(AppError::Io(std::io::Error::other(e.to_string()))))?;
    }

    Ok(())
}

pub(crate) fn validate_explorer_path(raw_path: &str) -> AppResult<PathBuf> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(AppError::InvalidInput(
            "目标路径不能为空或包含非法空字符".to_string(),
        ));
    }

    let path = Path::new(trimmed);
    if !path.exists() {
        return Err(AppError::NotFound(format!(
            "目标路径不存在: {}",
            path.display()
        )));
    }

    Ok(discovery::normalize_display_path(path))
}

fn validate_ts_range(start_ts: Option<i64>, end_ts: Option<i64>) -> AppResult<()> {
    if let (Some(start), Some(end)) = (start_ts, end_ts)
        && start > end
    {
        return Err(AppError::InvalidInput(format!(
            "起始时间戳 ({start}) 不能大于结束时间戳 ({end})"
        )));
    }
    Ok(())
}

fn find_client_in_store(
    store: &crate::db::Store,
    client_id: &str,
) -> AppResult<ClientWithAccounts> {
    store
        .list_clients()?
        .into_iter()
        .find(|c| c.id == client_id)
        .ok_or_else(|| AppError::NotFound(format!("未找到客户端: {client_id}")))
}

fn hydrate_client_runtime(
    client: &mut ClientWithAccounts,
    vault: &crate::telegram::tdata_bridge::PasscodeVault,
    probe_running_pid: bool,
) {
    let saved_pass = vault.get_passcode(&client.id);
    match inspect_tdata(
        &client.id,
        Path::new(&client.tdata_path),
        saved_pass.as_deref().map(String::as_str),
    ) {
        Ok(TdataInspection::Unlocked { uses_passcode, .. }) => {
            client.passcode_locked = uses_passcode;
            client.passcode_unlocked = true;
        }
        Ok(TdataInspection::PasscodeRequired) | Err(AppError::InvalidPasscode { .. }) => {
            client.passcode_locked = true;
            client.passcode_unlocked = false;
        }
        Err(_) => {
            client.passcode_locked = false;
            client.passcode_unlocked = false;
        }
    }

    if probe_running_pid {
        client.running_pid = find_running_pid_for_tdata(&client.tdata_path);
    }
}

fn find_running_pid_for_tdata(tdata_path: &str) -> Option<u32> {
    let target_key = discovery::canonical_tdata_key(Path::new(tdata_path));
    let appdata = discovery::resolve_roaming_appdata_dir();

    let processes = discovery::scanner::collect_running_processes().ok()?;
    for proc in processes {
        if let Some(resolved) = discovery::resolve_process_candidate(&proc, appdata.as_deref())
            && discovery::canonical_tdata_key(&resolved.tdata_path) == target_key
        {
            return Some(proc.pid);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Store;
    use crate::discovery::{DiscoveryConfig, scan_clients};
    use crate::models::{AccountSlot, ChatType, DialogItem};
    use crate::state::ActiveTaskKind;
    use crate::telegram::tdata_bridge::tests::SyntheticTdataBuilder;
    use tempfile::TempDir;

    fn sample_client(id: &str, name: &str, tdata_path: &Path) -> ClientWithAccounts {
        ClientWithAccounts {
            id: id.to_string(),
            display_name: name.to_string(),
            tdata_path: discovery::normalize_display_path(tdata_path)
                .to_string_lossy()
                .into_owned(),
            exe_path: None,
            launch_args: Vec::new(),
            proxy: ProxyConfig::default(),
            auto_restart_client: false,
            running_pid: None,
            passcode_locked: false,
            passcode_unlocked: false,
            accounts: Vec::new(),
        }
    }

    #[tokio::test]
    async fn cancel_active_task_when_idle_and_active_works() {
        let state = AppState::with_store(Store::open_in_memory().expect("in-memory store"));

        // Safe when idle
        cancel_active_task_impl(&state).expect("cancel while idle succeeds");

        let (guard, cancel) = state
            .try_begin_task(ActiveTaskKind::Export)
            .expect("register task");
        assert!(!cancel.is_cancelled());

        cancel_active_task_impl(&state).expect("cancel active task succeeds");
        assert!(cancel.is_cancelled());

        // Repeat call while unwinding remains idempotent
        cancel_active_task_impl(&state).expect("repeat cancel succeeds");
        drop(guard);
    }

    #[tokio::test]
    async fn unlock_and_lock_client_passcode_handles_locked_and_unlocked_tdata() {
        let locked_dir = SyntheticTdataBuilder::new()
            .passcode("unit-pass-123")
            .add_account(0, 2, 100_101, [0x42u8; 256])
            .build();
        let unlocked_dir = SyntheticTdataBuilder::new()
            .add_account(0, 4, 200_202, [0x77u8; 256])
            .build();

        let store = Store::open_in_memory().expect("in-memory store");
        store
            .upsert_clients(&[
                sample_client("client_locked", "测试客户端 A", locked_dir.path()),
                sample_client("client_open", "测试客户端 B", unlocked_dir.path()),
            ])
            .expect("seed clients");

        let state = AppState::with_store(store);

        let empty_err = unlock_client_passcode_impl(&state, "client_locked", String::new(), false)
            .await
            .unwrap_err();
        assert!(matches!(empty_err, AppError::InvalidPasscode { .. }));

        let wrong_err =
            unlock_client_passcode_impl(&state, "client_locked", "wrong-pass".to_string(), false)
                .await
                .unwrap_err();
        assert!(matches!(wrong_err, AppError::InvalidPasscode { .. }));
        assert!(!state.passcode_vault.contains("client_locked"));

        let unlocked = unlock_client_passcode_impl(
            &state,
            "client_locked",
            "unit-pass-123".to_string(),
            false,
        )
        .await
        .expect("unlock with valid passcode");
        assert!(unlocked.passcode_locked);
        assert!(unlocked.passcode_unlocked);
        assert_eq!(unlocked.accounts.len(), 1);
        assert_eq!(unlocked.accounts[0].user_id, 100_101);
        assert!(state.passcode_vault.contains("client_locked"));

        lock_client_passcode_impl(&state, "client_locked").expect("lock client");
        assert!(!state.passcode_vault.contains("client_locked"));

        let open_res =
            unlock_client_passcode_impl(&state, "client_open", "ignored".to_string(), false)
                .await
                .expect("unlocked tdata succeeds without storing passcode");
        assert!(!open_res.passcode_locked);
        assert!(open_res.passcode_unlocked);
        assert_eq!(open_res.accounts.len(), 1);
        assert_eq!(open_res.accounts[0].user_id, 200_202);
        assert!(!state.passcode_vault.contains("client_open"));
    }

    #[test]
    fn add_scan_root_validation_rejects_empty_missing_and_file_paths() {
        assert!(matches!(
            validate_scan_root_dir("   "),
            Err(AppError::InvalidInput(_))
        ));
        assert!(matches!(
            validate_scan_root_dir("bad\0path"),
            Err(AppError::InvalidInput(_))
        ));

        let temp = TempDir::new().expect("temp dir");
        let missing = temp.path().join("missing_subdir");
        assert!(matches!(
            validate_scan_root_dir(&missing.to_string_lossy()),
            Err(AppError::NotFound(_))
        ));

        let file_path = temp.path().join("not_a_dir.txt");
        std::fs::write(&file_path, b"hello").expect("write temp file");
        assert!(matches!(
            validate_scan_root_dir(&file_path.to_string_lossy()),
            Err(AppError::InvalidInput(_))
        ));

        let tdata_container = temp.path().join("portable");
        let tdata_dir = tdata_container.join("tdata");
        std::fs::create_dir_all(&tdata_dir).expect("create tdata dir");
        let synthetic = SyntheticTdataBuilder::new()
            .add_account(0, 2, 300_303, [0x55u8; 256])
            .build();
        std::fs::copy(
            synthetic.path().join("key_datas"),
            tdata_dir.join("key_datas"),
        )
        .expect("copy key_datas");
        for entry in std::fs::read_dir(synthetic.path()).expect("read synthetic dir") {
            let entry = entry.expect("dir entry");
            if entry.file_name() != "key_datas" {
                std::fs::copy(entry.path(), tdata_dir.join(entry.file_name())).expect("copy slot");
            }
        }

        let normalized =
            validate_scan_root_dir(&tdata_container.to_string_lossy()).expect("valid dir");
        let store = Store::open_in_memory().expect("in-memory store");
        store.add_scan_root(&normalized).expect("persist scan root");
        let roots = store.list_scan_roots().expect("list roots");
        let cfg = DiscoveryConfig {
            include_running_processes: false,
            override_processes: None,
            appdata_dir: None,
            shortcut_dirs: Vec::new(),
            scan_roots: roots.into_iter().map(|r| PathBuf::from(r.path)).collect(),
        };
        let vault = crate::telegram::tdata_bridge::PasscodeVault::new();
        let clients = scan_clients(&cfg, &vault, &[]).expect("offline scan_clients");
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].accounts.len(), 1);
        assert_eq!(clients[0].accounts[0].user_id, 300_303);
    }

    #[tokio::test]
    async fn update_client_settings_validates_name_and_proxy_without_credential_leaks() {
        let dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x33u8; 256])
            .build();
        let store = Store::open_in_memory().expect("in-memory store");
        store
            .upsert_clients(&[sample_client("client_alpha", "客户端 Alpha", dir.path())])
            .expect("seed client");
        let state = AppState::with_store(store);

        let empty_name = update_client_settings_impl(
            &state,
            "client_alpha",
            "   ",
            ProxyConfig::default(),
            false,
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(empty_name, AppError::InvalidInput(_)));

        let bad_proxy = update_client_settings_impl(
            &state,
            "client_alpha",
            "客户端 Alpha",
            ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some("ftp://user:supersecret@127.0.0.1:21".to_string()),
            },
            false,
            false,
        )
        .await
        .unwrap_err();
        let ui_err = UiError::from(bad_proxy);
        assert_eq!(ui_err.code, "proxy_config_error");
        let detail = ui_err.detail.unwrap_or_default();
        assert!(!detail.contains("supersecret"));

        let updated = update_client_settings_impl(
            &state,
            "client_alpha",
            "工作站客户端 Alpha",
            ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some("socks5://alice:topsecret@127.0.0.1:1080".to_string()),
            },
            true,
            false,
        )
        .await
        .expect("valid settings update");
        assert_eq!(updated.display_name, "工作站客户端 Alpha");
        assert_eq!(updated.proxy.mode, ProxyMode::Custom);
        // IPC response never exposes plaintext proxy credentials
        assert_eq!(
            updated.proxy.custom_url.as_deref(),
            Some("socks5://***@127.0.0.1:1080")
        );
        assert!(updated.auto_restart_client);
        assert!(updated.passcode_unlocked);
        assert!(!updated.passcode_locked);

        // Backend store still decrypts full credentials for MTProto connection
        let stored_after = state
            .store
            .list_clients()
            .expect("list clients")
            .into_iter()
            .find(|c| c.id == "client_alpha")
            .expect("client_alpha");
        assert_eq!(
            stored_after.proxy.custom_url.as_deref(),
            Some("socks5://alice:topsecret@127.0.0.1:1080")
        );

        // Re-submitting the UI-redacted placeholder preserves the DPAPI-protected credentials
        let renamed = update_client_settings_impl(
            &state,
            "client_alpha",
            "工作站客户端 Alpha 重命名",
            ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some("socks5://***@127.0.0.1:1080".to_string()),
            },
            false,
            false,
        )
        .await
        .expect("update preserving redacted proxy credentials");
        assert_eq!(renamed.display_name, "工作站客户端 Alpha 重命名");
        assert_eq!(
            renamed.proxy.custom_url.as_deref(),
            Some("socks5://***@127.0.0.1:1080")
        );
        let stored_preserved = state
            .store
            .list_clients()
            .expect("list clients")
            .into_iter()
            .find(|c| c.id == "client_alpha")
            .expect("client_alpha");
        assert_eq!(
            stored_preserved.proxy.custom_url.as_deref(),
            Some("socks5://alice:topsecret@127.0.0.1:1080")
        );
    }

    #[tokio::test]
    async fn query_cached_dialogs_and_export_history_work_and_validate_bounds() {
        let dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x11u8; 256])
            .build();
        let store = Store::open_in_memory().expect("in-memory store");
        store
            .upsert_clients(&[sample_client("client_a", "客户端 A", dir.path())])
            .expect("seed client");
        store
            .upsert_accounts(
                "client_a",
                &[AccountSlot {
                    id: "client_a:100001".to_string(),
                    client_id: "client_a".to_string(),
                    slot_index: 0,
                    user_id: 100_001,
                    dc_id: 2,
                    display_name: Some("Alice".to_string()),
                    username: Some("alice".to_string()),
                    phone_masked: None,
                    last_synced_at: Some(1_764_500_000),
                }],
            )
            .expect("seed account");
        store
            .replace_account_dialogs(
                "client_a:100001",
                &[DialogItem {
                    account_id: "client_a:100001".to_string(),
                    peer_id: 900_001,
                    title: "项目讨论群 Alpha".to_string(),
                    username: None,
                    chat_type: ChatType::PrivateGroup,
                    folders: vec!["项目归档".to_string()],
                    last_message_at: 1_764_500_100,
                    last_message_preview: "已同步".to_string(),
                    unread_count: 0,
                    synced_at: 1_764_500_200,
                }],
            )
            .expect("seed dialog");
        store
            .insert_export_run(&ExportRunSummary {
                run_id: "run_1".to_string(),
                started_at: 1_764_500_000,
                finished_at: 1_764_500_010,
                output_dir: "exports/run_1".to_string(),
                total_dialogs: 1,
                exported_dialogs: 1,
                failed_dialogs: 0,
                total_messages: 5,
                total_media: 1,
                status: "completed".to_string(),
                errors: Vec::new(),
            })
            .expect("insert run 1");
        store
            .insert_export_run(&ExportRunSummary {
                run_id: "run_2".to_string(),
                started_at: 1_764_500_100,
                finished_at: 1_764_500_105,
                output_dir: "exports/run_2".to_string(),
                total_dialogs: 3,
                exported_dialogs: 1,
                failed_dialogs: 0,
                total_messages: 2,
                total_media: 0,
                status: "cancelled".to_string(),
                errors: Vec::new(),
            })
            .expect("insert run 2");

        let state = AppState::with_store(store);

        let bad_bounds = query_cached_dialogs_impl(
            &state,
            DialogQueryFilter {
                start_ts: Some(200),
                end_ts: Some(100),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(bad_bounds, AppError::InvalidInput(_)));

        let dialogs = query_cached_dialogs_impl(
            &state,
            DialogQueryFilter {
                keyword: Some("Alpha".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("query dialogs");
        assert_eq!(dialogs.len(), 1);
        assert_eq!(dialogs[0].peer_id, 900_001);

        let history = get_export_history_impl(&state).await.expect("get history");
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].run_id, "run_2");
        assert_eq!(history[0].status, "cancelled");
        assert_eq!(history[1].run_id, "run_1");
        assert_eq!(history[1].status, "completed");
    }

    #[test]
    fn open_path_in_explorer_validation_rejects_empty_and_missing_paths() {
        assert!(matches!(
            validate_explorer_path("   "),
            Err(AppError::InvalidInput(_))
        ));
        assert!(matches!(
            validate_explorer_path("bad\0path"),
            Err(AppError::InvalidInput(_))
        ));

        let temp = TempDir::new().expect("temp dir");
        let missing = temp.path().join("does_not_exist");
        assert!(matches!(
            validate_explorer_path(&missing.to_string_lossy()),
            Err(AppError::NotFound(_))
        ));

        let normalized =
            validate_explorer_path(&temp.path().to_string_lossy()).expect("valid existing dir");
        assert!(normalized.exists());
    }

    #[tokio::test]
    async fn start_export_task_impl_future_is_send_on_tokio_spawn() {
        use crate::models::{ExportTarget, ExportTaskRequest, MediaPolicy};
        use crate::telegram::exporter::VecExportProgressSink;

        let state = Arc::new(AppState::with_store(
            Store::open_in_memory().expect("in-memory store"),
        ));
        let temp = TempDir::new().expect("temp dir");
        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: "missing_acc".to_string(),
                peer_id: 12345,
            }],
            start_ts: Some(200),
            end_ts: Some(100), // fails fast with InvalidInput after exercising Send future
            incremental: false,
            media_policy: MediaPolicy::MetadataOnly,
            max_file_size_mb: 0,
            export_markdown: true,
            export_jsonl: true,
            output_dir: temp.path().to_string_lossy().into_owned(),
            timezone_offset_minutes: 0,
            force_close_running: false,
        };
        let sink: Arc<dyn crate::telegram::exporter::ExportProgressSink + Send + Sync> =
            Arc::new(VecExportProgressSink::new());

        let state_clone = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            start_export_task_impl(&state_clone, req, sink).await
        });
        let res = handle.await.expect("tokio::spawn joined");
        assert!(matches!(res, Err(AppError::InvalidInput(_))));
    }

    #[test]
    fn tauri_ipc_router_enforces_camel_case_contracts_dpapi_redaction_and_ui_errors() {
        use tauri::test::{INVOKE_KEY, mock_builder, mock_context, noop_assets};
        use tauri::webview::InvokeRequest;

        let dir = SyntheticTdataBuilder::new()
            .passcode("ipc-pass-99")
            .add_account(0, 2, 700_001, [0x66u8; 256])
            .build();

        let store = Store::open_in_memory().expect("in-memory store");
        store
            .upsert_clients(&[sample_client("client_ipc", "IPC 客户端", dir.path())])
            .expect("seed client");
        store
            .insert_export_run(&ExportRunSummary {
                run_id: "run_ipc_1".to_string(),
                started_at: 1_764_500_000,
                finished_at: 1_764_500_010,
                output_dir: "exports/ipc_1".to_string(),
                total_dialogs: 1,
                exported_dialogs: 1,
                failed_dialogs: 0,
                total_messages: 10,
                total_media: 2,
                status: "completed".to_string(),
                errors: Vec::new(),
            })
            .expect("seed history");

        let app_state = AppState::with_store(store);
        let app = mock_builder()
            .manage(app_state)
            .invoke_handler(tauri::generate_handler![
                scan_local_clients,
                add_scan_root,
                update_client_settings,
                unlock_client_passcode,
                lock_client_passcode,
                sync_active_dialogs,
                query_cached_dialogs,
                start_export_task,
                cancel_active_task,
                get_export_history,
                open_path_in_explorer,
            ])
            .build(mock_context(noop_assets()))
            .expect("build mock tauri app");
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("build mock webview");

        let invoke_json = |cmd: &str, body: serde_json::Value| -> Result<serde_json::Value, serde_json::Value> {
            let req = InvokeRequest {
                cmd: cmd.to_string(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "http://tauri.localhost".parse().expect("url"),
                body: tauri::ipc::InvokeBody::Json(body),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.to_string(),
            };
            tauri::test::get_ipc_response(&webview, req)
                .map(|body| body.deserialize::<serde_json::Value>().expect("valid ok json"))
        };

        // 1. Snake_case arguments must be rejected by real Tauri v2 command router
        let bad_casing = invoke_json(
            "update_client_settings",
            serde_json::json!({
                "client_id": "client_ipc",
                "display_name": "Wrong Casing",
                "proxy": { "mode": "direct", "custom_url": null },
                "auto_restart_client": false
            }),
        );
        assert!(bad_casing.is_err(), "snake_case args must fail real Tauri IPC dispatch");

        // 2. Valid camelCase update_client_settings encrypts credentials & redacts IPC output
        let updated = invoke_json(
            "update_client_settings",
            serde_json::json!({
                "clientId": "client_ipc",
                "displayName": "IPC 代理客户端",
                "proxy": {
                    "mode": "custom",
                    "custom_url": "socks5://user1:SecretIpcPass@127.0.0.1:1080"
                },
                "autoRestartClient": true
            }),
        )
        .expect("camelCase update_client_settings should succeed");
        assert_eq!(updated["display_name"], "IPC 代理客户端");
        assert_eq!(updated["proxy"]["custom_url"], "socks5://***@127.0.0.1:1080");
        assert!(!updated.to_string().contains("SecretIpcPass"));

        // 3. Passcode unlock & lock round-trip through real Tauri IPC router
        let wrong_pass = invoke_json(
            "unlock_client_passcode",
            serde_json::json!({ "clientId": "client_ipc", "passcode": "wrong" }),
        )
        .expect_err("wrong passcode should return UiError");
        assert_eq!(wrong_pass["code"], "invalid_passcode");

        let unlocked = invoke_json(
            "unlock_client_passcode",
            serde_json::json!({ "clientId": "client_ipc", "passcode": "ipc-pass-99" }),
        )
        .expect("valid passcode unlock via IPC");
        assert_eq!(unlocked["passcode_locked"], true);
        assert_eq!(unlocked["passcode_unlocked"], true);
        assert_eq!(unlocked["accounts"][0]["user_id"], 700_001);
        assert_eq!(unlocked["proxy"]["custom_url"], "socks5://***@127.0.0.1:1080");

        let locked = invoke_json(
            "lock_client_passcode",
            serde_json::json!({ "clientId": "client_ipc" }),
        );
        assert!(locked.is_ok());

        // 4. Query dialogs, get_export_history, cancel_active_task, invalid open_path_in_explorer
        let history = invoke_json("get_export_history", serde_json::json!({}))
            .expect("get_export_history via IPC");
        assert_eq!(history.as_array().map(Vec::len), Some(1));
        assert_eq!(history[0]["run_id"], "run_ipc_1");

        let cancel = invoke_json("cancel_active_task", serde_json::json!({}));
        assert!(cancel.is_ok());

        let missing_path_err = invoke_json(
            "open_path_in_explorer",
            serde_json::json!({ "path": "Z:\\nonexistent_ipc_path_999999" }),
        )
        .expect_err("missing path must return structured UiError");
        assert_eq!(missing_path_err["code"], "not_found");
    }
}
