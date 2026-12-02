pub mod active_filter;
pub mod client_factory;
pub mod exporter;
pub mod proxy;
pub mod tdata_bridge;

pub use active_filter::{
    DialogMetadataForFolder, DialogProbeDriver, FolderSpec, NoopProgressSink, PruningDecision,
    SyncProgressSink, TauriChannelProgressSink, VecProgressSink, build_sync_acquire_options,
    classify_dialog_stage, classify_dialog_stage_opt, classify_peer_chat_type,
    compute_boundary_probe_offset_date, deduplicate_cached_dialogs_by_peer,
    deduplicate_dialogs_by_peer, evaluate_boundary_probe, evaluate_boundary_probe_opt,
    evaluate_dialog_record_with_probe, find_boundary_probe_match_ts, format_last_message_preview,
    format_raw_message_preview, input_peer_to_bot_api_id, mask_phone_number, match_dialog_folders,
    persist_synced_account_dialogs, sync_candidates_with_probe_driver, sync_client_active_dialogs,
};
pub use client_factory::{
    DEFAULT_SHUTDOWN_TIMEOUT, SessionConnectOptions, TelegramSessionHandle, connect_account_session,
    connect_account_session_with_vault, connect_from_session, run_cancellable,
};
pub use exporter::{
    ExportProgressSink, MediaClass, NoopExportProgressSink, TauriChannelExportProgressSink,
    VecExportProgressSink, build_export_acquire_options, deduplicate_export_targets, export_batch,
    is_complete_file_on_disk, should_download_media,
};
pub use proxy::{
    LoopbackTunnelGuard, ProxyEndpoint, RawSystemProxySettings, ResolvedProxy, SystemProxyReader,
    WindowsSystemProxyReader, extract_simple_pac_directives, parse_pac_directive, parse_proxy_url,
    parse_windows_proxy_server, resolve_proxy, resolve_proxy_with_reader, should_bypass_proxy,
    validate_http_connect_response,
};
pub use tdata_bridge::{
    PasscodeVault, TELEGRAM_DESKTOP_API_ID, TdataAccountSession, TdataInspection,
    bridge_account_to_session, inspect_tdata, load_account_session, load_tdata_sessions,
};
