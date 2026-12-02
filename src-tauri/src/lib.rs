pub mod commands;
pub mod db;
pub mod discovery;
pub mod error;
pub mod formatter;
pub mod models;
pub mod security;
pub mod state;
pub mod telegram;

use tracing_subscriber::EnvFilter;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .try_init();

    let app_state = state::AppState::from_default_db().expect("failed to initialize tg-archive state");

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            commands::scan_local_clients,
            commands::add_scan_root,
            commands::update_client_settings,
            commands::unlock_client_passcode,
            commands::lock_client_passcode,
            commands::sync_active_dialogs,
            commands::query_cached_dialogs,
            commands::start_export_task,
            commands::cancel_active_task,
            commands::get_export_history,
            commands::open_path_in_explorer,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
