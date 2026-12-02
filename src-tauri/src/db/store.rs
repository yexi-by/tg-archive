use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use crate::error::{AppError, AppResult};
use crate::models::{
    AccountSlot, ChatType, ClientWithAccounts, DialogItem, DialogQueryFilter, ExportRunSummary,
    ExportWatermark, ProxyConfig, ProxyMode, ScanRoot,
};
use crate::security::{protect_proxy_url_for_storage, unprotect_proxy_url_from_storage};

const CURRENT_SCHEMA_VERSION: i32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedDialogRecord {
    pub item: DialogItem,
    pub probed_message_at: Option<i64>,
}

pub fn default_db_path() -> AppResult<PathBuf> {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA")
        && !local_app_data.is_empty()
    {
        return Ok(PathBuf::from(local_app_data)
            .join("tg-archive")
            .join("app.db"));
    }

    if let Some(user_profile) = std::env::var_os("USERPROFILE")
        && !user_profile.is_empty()
    {
        return Ok(PathBuf::from(user_profile)
            .join("AppData")
            .join("Local")
            .join("tg-archive")
            .join("app.db"));
    }

    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return Ok(PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("tg-archive")
            .join("app.db"));
    }

    Err(AppError::Internal(
        "unable to resolve local application data directory".to_string(),
    ))
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(db_path: &Path) -> AppResult<Self> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;

        let store = Self {
            conn: Mutex::new(conn),
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn open_in_memory() -> AppResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;

        let store = Self {
            conn: Mutex::new(conn),
        };
        store.migrate()?;
        Ok(store)
    }

    fn lock_conn(&self) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| AppError::Internal("database mutex poisoned".to_string()))
    }

    fn ensure_dialogs_probed_column_and_index(tx: &rusqlite::Transaction<'_>) -> AppResult<()> {
        let has_probed_col: bool = {
            let mut stmt = tx.prepare("PRAGMA table_info(dialogs_cache);")?;
            let cols = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            cols.iter().any(|c| c == "probed_message_at")
        };
        if !has_probed_col {
            tx.execute_batch("ALTER TABLE dialogs_cache ADD COLUMN probed_message_at INTEGER;")?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_dialogs_probed_msg
                ON dialogs_cache(probed_message_at DESC)
                WHERE probed_message_at IS NOT NULL;",
        )?;
        Ok(())
    }

    fn migrate(&self) -> AppResult<()> {
        let mut conn = self.lock_conn()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );",
        )?;

        let current_version: i32 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
        if current_version < 1 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS clients (
                    id TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    tdata_path TEXT NOT NULL UNIQUE,
                    exe_path TEXT,
                    launch_args_json TEXT NOT NULL,
                    proxy_mode TEXT NOT NULL,
                    proxy_custom_url TEXT,
                    auto_restart_client INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS accounts (
                    id TEXT PRIMARY KEY,
                    client_id TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
                    slot_index INTEGER NOT NULL,
                    user_id INTEGER NOT NULL,
                    dc_id INTEGER NOT NULL,
                    display_name TEXT,
                    username TEXT,
                    phone_masked TEXT,
                    last_synced_at INTEGER,
                    UNIQUE(client_id, slot_index)
                );

                CREATE TABLE IF NOT EXISTS dialogs_cache (
                    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                    peer_id INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    title_lower TEXT NOT NULL,
                    username TEXT,
                    username_lower TEXT,
                    chat_type TEXT NOT NULL,
                    folders_json TEXT NOT NULL,
                    last_message_at INTEGER NOT NULL,
                    probed_message_at INTEGER,
                    last_message_preview TEXT NOT NULL,
                    unread_count INTEGER NOT NULL,
                    synced_at INTEGER NOT NULL,
                    PRIMARY KEY (account_id, peer_id)
                );

                CREATE TABLE IF NOT EXISTS dialog_folders (
                    account_id TEXT NOT NULL,
                    peer_id INTEGER NOT NULL,
                    folder_name TEXT NOT NULL,
                    PRIMARY KEY (account_id, peer_id, folder_name),
                    FOREIGN KEY (account_id, peer_id)
                        REFERENCES dialogs_cache(account_id, peer_id)
                        ON DELETE CASCADE
                );

                CREATE TABLE IF NOT EXISTS export_watermarks (
                    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                    peer_id INTEGER NOT NULL,
                    last_exported_msg_id INTEGER NOT NULL,
                    last_exported_ts INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (account_id, peer_id)
                );

                CREATE TABLE IF NOT EXISTS export_runs (
                    run_id TEXT PRIMARY KEY,
                    started_at INTEGER NOT NULL,
                    finished_at INTEGER NOT NULL,
                    output_dir TEXT NOT NULL,
                    total_dialogs INTEGER NOT NULL,
                    exported_dialogs INTEGER NOT NULL,
                    failed_dialogs INTEGER NOT NULL,
                    total_messages INTEGER NOT NULL,
                    total_media INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    errors_json TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS scan_roots (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    created_at INTEGER NOT NULL
                );",
            )?;
            Self::ensure_dialogs_probed_column_and_index(&tx)?;
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_dialogs_account_last_msg
                    ON dialogs_cache(account_id, last_message_at DESC);
                CREATE INDEX IF NOT EXISTS idx_dialogs_last_msg
                    ON dialogs_cache(last_message_at DESC);
                CREATE INDEX IF NOT EXISTS idx_dialogs_chat_type_last_msg
                    ON dialogs_cache(chat_type, last_message_at DESC);
                CREATE INDEX IF NOT EXISTS idx_dialogs_peer_id
                    ON dialogs_cache(peer_id);
                CREATE INDEX IF NOT EXISTS idx_dialogs_title
                    ON dialogs_cache(title);
                CREATE INDEX IF NOT EXISTS idx_dialog_folders_lookup
                    ON dialog_folders(folder_name, account_id, peer_id);
                CREATE INDEX IF NOT EXISTS idx_export_runs_started_at
                    ON export_runs(started_at DESC);

                INSERT OR IGNORE INTO schema_migrations (version, applied_at)
                    VALUES (1, unixepoch()), (2, unixepoch());
                PRAGMA user_version = 2;",
            )?;
            tx.commit()?;
        } else if current_version < 2 {
            let tx = conn.transaction()?;
            Self::ensure_dialogs_probed_column_and_index(&tx)?;
            tx.execute_batch(
                "INSERT OR IGNORE INTO schema_migrations (version, applied_at)
                    VALUES (2, unixepoch());
                 PRAGMA user_version = 2;",
            )?;
            tx.commit()?;
        } else if current_version != CURRENT_SCHEMA_VERSION {
            return Err(AppError::Internal(format!(
                "unsupported database schema version: {current_version}"
            )));
        }

        Ok(())
    }

    pub fn upsert_clients(&self, clients: &[ClientWithAccounts]) -> AppResult<()> {
        let now = now_unix_ts();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        {
            let mut stmt = tx.prepare(
                "INSERT INTO clients (
                    id, display_name, tdata_path, exe_path, launch_args_json,
                    proxy_mode, proxy_custom_url, auto_restart_client, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(id) DO UPDATE SET
                    display_name = excluded.display_name,
                    tdata_path = excluded.tdata_path,
                    exe_path = excluded.exe_path,
                    launch_args_json = excluded.launch_args_json,
                    proxy_mode = excluded.proxy_mode,
                    proxy_custom_url = excluded.proxy_custom_url,
                    auto_restart_client = excluded.auto_restart_client,
                    updated_at = excluded.updated_at",
            )?;

            for client in clients {
                let launch_args_json = serde_json::to_string(&client.launch_args)?;
                let protected_proxy_url =
                    protect_proxy_url_for_storage(client.proxy.custom_url.as_deref())?;
                stmt.execute(params![
                    client.id,
                    client.display_name,
                    client.tdata_path,
                    client.exe_path,
                    launch_args_json,
                    client.proxy.mode.as_str(),
                    protected_proxy_url,
                    i32::from(client.auto_restart_client),
                    now,
                ])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    pub fn list_clients(&self) -> AppResult<Vec<ClientWithAccounts>> {
        let conn = self.lock_conn()?;

        let mut client_stmt = conn.prepare(
            "SELECT id, display_name, tdata_path, exe_path, launch_args_json,
                    proxy_mode, proxy_custom_url, auto_restart_client
             FROM clients
             ORDER BY display_name ASC, id ASC",
        )?;

        let mut clients = client_stmt
            .query_map([], |row| {
                let launch_args_json: String = row.get(4)?;
                let proxy_mode_str: String = row.get(5)?;
                let auto_restart_int: i32 = row.get(7)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    launch_args_json,
                    proxy_mode_str,
                    row.get::<_, Option<String>>(6)?,
                    auto_restart_int != 0,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(
                |(
                    id,
                    display_name,
                    tdata_path,
                    exe_path,
                    launch_args_json,
                    proxy_mode_str,
                    proxy_custom_url,
                    auto_restart_client,
                )| {
                    let launch_args: Vec<String> = serde_json::from_str(&launch_args_json)?;
                    let mode: ProxyMode = proxy_mode_str
                        .parse()
                        .map_err(AppError::Internal)?;
                    let custom_url = match unprotect_proxy_url_from_storage(
                        proxy_custom_url.as_deref(),
                    ) {
                        Ok(url) => url,
                        Err(err) => {
                            tracing::warn!(
                                client_id = %id,
                                error = %err,
                                "unable to decrypt stored proxy credentials; clearing custom proxy URL"
                            );
                            None
                        }
                    };
                    Ok(ClientWithAccounts {
                        id,
                        display_name,
                        tdata_path,
                        exe_path,
                        launch_args,
                        proxy: ProxyConfig { mode, custom_url },
                        auto_restart_client,
                        running_pid: None,
                        passcode_locked: false,
                        passcode_unlocked: false,
                        accounts: Vec::new(),
                    })
                },
            )
            .collect::<AppResult<Vec<_>>>()?;

        let mut account_stmt = conn.prepare(
            "SELECT id, client_id, slot_index, user_id, dc_id,
                    display_name, username, phone_masked, last_synced_at
             FROM accounts
             ORDER BY client_id ASC, slot_index ASC",
        )?;

        let accounts = account_stmt
            .query_map([], |row| {
                Ok(AccountSlot {
                    id: row.get(0)?,
                    client_id: row.get(1)?,
                    slot_index: row.get(2)?,
                    user_id: row.get(3)?,
                    dc_id: row.get(4)?,
                    display_name: row.get(5)?,
                    username: row.get(6)?,
                    phone_masked: row.get(7)?,
                    last_synced_at: row.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for account in accounts {
            if let Some(client) = clients.iter_mut().find(|c| c.id == account.client_id) {
                client.accounts.push(account);
            }
        }

        Ok(clients)
    }

    pub fn update_client_settings(
        &self,
        client_id: &str,
        display_name: &str,
        proxy: &ProxyConfig,
        auto_restart_client: bool,
    ) -> AppResult<()> {
        let protected_proxy_url = protect_proxy_url_for_storage(proxy.custom_url.as_deref())?;
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE clients
             SET display_name = ?2,
                 proxy_mode = ?3,
                 proxy_custom_url = ?4,
                 auto_restart_client = ?5,
                 updated_at = ?6
             WHERE id = ?1",
            params![
                client_id,
                display_name,
                proxy.mode.as_str(),
                protected_proxy_url,
                i32::from(auto_restart_client),
                now_unix_ts(),
            ],
        )?;

        if affected == 0 {
            return Err(AppError::NotFound(format!("client {client_id}")));
        }

        Ok(())
    }

    pub fn upsert_accounts(&self, client_id: &str, accounts: &[AccountSlot]) -> AppResult<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        if accounts.is_empty() {
            tx.execute(
                "DELETE FROM accounts WHERE client_id = ?1",
                params![client_id],
            )?;
        } else {
            let placeholders = (0..accounts.len())
                .map(|i| format!("?{}", i + 2))
                .collect::<Vec<_>>()
                .join(", ");
            let delete_sql = format!(
                "DELETE FROM accounts WHERE client_id = ?1 AND id NOT IN ({placeholders})"
            );
            let mut delete_params: Vec<Value> = Vec::with_capacity(accounts.len() + 1);
            delete_params.push(Value::Text(client_id.to_string()));
            for acc in accounts {
                delete_params.push(Value::Text(acc.id.clone()));
            }
            tx.execute(&delete_sql, params_from_iter(delete_params))?;

            // Temporarily shift surviving slot_index values out of positive range so
            // reordering two slots within a client never violates UNIQUE(client_id, slot_index).
            tx.execute(
                "UPDATE accounts
                 SET slot_index = -(slot_index + 1000000)
                 WHERE client_id = ?1 AND slot_index >= 0",
                params![client_id],
            )?;

            let mut stmt = tx.prepare(
                "INSERT INTO accounts (
                    id, client_id, slot_index, user_id, dc_id,
                    display_name, username, phone_masked, last_synced_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(id) DO UPDATE SET
                    client_id = excluded.client_id,
                    slot_index = excluded.slot_index,
                    user_id = excluded.user_id,
                    dc_id = excluded.dc_id,
                    display_name = COALESCE(excluded.display_name, accounts.display_name),
                    username = COALESCE(excluded.username, accounts.username),
                    phone_masked = COALESCE(excluded.phone_masked, accounts.phone_masked),
                    last_synced_at = COALESCE(excluded.last_synced_at, accounts.last_synced_at)",
            )?;

            for acc in accounts {
                stmt.execute(params![
                    acc.id,
                    client_id,
                    acc.slot_index,
                    acc.user_id,
                    acc.dc_id,
                    acc.display_name,
                    acc.username,
                    acc.phone_masked,
                    acc.last_synced_at,
                ])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    pub fn update_account_profile(&self, slot: &AccountSlot) -> AppResult<()> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE accounts
             SET display_name = ?2,
                 username = ?3,
                 phone_masked = ?4,
                 last_synced_at = COALESCE(?5, last_synced_at)
             WHERE id = ?1",
            params![
                slot.id,
                slot.display_name,
                slot.username,
                slot.phone_masked,
                slot.last_synced_at,
            ],
        )?;

        if affected == 0 {
            return Err(AppError::NotFound(format!("account {}", slot.id)));
        }

        Ok(())
    }

    pub fn replace_account_dialogs(&self, account_id: &str, dialogs: &[DialogItem]) -> AppResult<()> {
        self.replace_account_dialogs_inner(
            account_id,
            dialogs.iter().map(|item| (item, None)),
        )
    }

    pub fn replace_account_dialogs_with_probes(
        &self,
        account_id: &str,
        dialogs: &[CachedDialogRecord],
    ) -> AppResult<()> {
        self.replace_account_dialogs_inner(
            account_id,
            dialogs.iter().map(|rec| (&rec.item, rec.probed_message_at)),
        )
    }

    fn replace_account_dialogs_inner<'a, I>(
        &self,
        account_id: &str,
        dialogs: I,
    ) -> AppResult<()>
    where
        I: IntoIterator<Item = (&'a DialogItem, Option<i64>)>,
    {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        tx.execute(
            "DELETE FROM dialogs_cache WHERE account_id = ?1",
            params![account_id],
        )?;

        let mut max_synced_at: Option<i64> = None;

        {
            let mut dialog_stmt = tx.prepare(
                "INSERT INTO dialogs_cache (
                    account_id, peer_id, title, title_lower, username, username_lower,
                    chat_type, folders_json, last_message_at, probed_message_at,
                    last_message_preview, unread_count, synced_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?;

            let mut folder_stmt = tx.prepare(
                "INSERT OR IGNORE INTO dialog_folders (account_id, peer_id, folder_name)
                 VALUES (?1, ?2, ?3)",
            )?;

            for (dialog, probed_message_at) in dialogs {
                let title_lower = dialog.title.to_lowercase();
                let username_lower = dialog.username.as_deref().map(str::to_lowercase);
                let folders_json = serde_json::to_string(&dialog.folders)?;

                dialog_stmt.execute(params![
                    account_id,
                    dialog.peer_id,
                    dialog.title,
                    title_lower,
                    dialog.username,
                    username_lower,
                    dialog.chat_type.as_str(),
                    folders_json,
                    dialog.last_message_at,
                    probed_message_at,
                    dialog.last_message_preview,
                    dialog.unread_count,
                    dialog.synced_at,
                ])?;

                let mut seen_folders = HashSet::with_capacity(dialog.folders.len());
                for folder in &dialog.folders {
                    let trimmed = folder.trim();
                    if !trimmed.is_empty() && seen_folders.insert(trimmed) {
                        folder_stmt.execute(params![account_id, dialog.peer_id, trimmed])?;
                    }
                }

                max_synced_at = Some(match max_synced_at {
                    Some(prev) => prev.max(dialog.synced_at),
                    None => dialog.synced_at,
                });
            }
        }

        if let Some(synced_at) = max_synced_at {
            tx.execute(
                "UPDATE accounts SET last_synced_at = ?2 WHERE id = ?1",
                params![account_id, synced_at],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn query_dialogs(&self, filter: &DialogQueryFilter) -> AppResult<Vec<DialogItem>> {
        let conn = self.lock_conn()?;

        let mut sql = String::from(
            "SELECT d.account_id, d.peer_id, d.title, d.username, d.chat_type,
                    d.folders_json, d.last_message_at, d.last_message_preview,
                    d.unread_count, d.synced_at
             FROM dialogs_cache d
             WHERE 1 = 1",
        );
        let mut params: Vec<Value> = Vec::new();

        if !filter.account_ids.is_empty() {
            let placeholders = (0..filter.account_ids.len())
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!(" AND d.account_id IN ({placeholders})"));
            for account_id in &filter.account_ids {
                params.push(Value::Text(account_id.clone()));
            }
        }

        if filter.start_ts.is_some() || filter.end_ts.is_some() {
            let mut last_clauses = Vec::with_capacity(2);
            let mut probed_clauses = Vec::with_capacity(2);
            let mut last_params: Vec<Value> = Vec::with_capacity(2);
            let mut probed_params: Vec<Value> = Vec::with_capacity(2);

            if let Some(start_ts) = filter.start_ts {
                last_clauses.push("d.last_message_at >= ?");
                last_params.push(Value::Integer(start_ts));
                probed_clauses.push("d.probed_message_at >= ?");
                probed_params.push(Value::Integer(start_ts));
            }

            if let Some(end_ts) = filter.end_ts {
                last_clauses.push("d.last_message_at <= ?");
                last_params.push(Value::Integer(end_ts));
                probed_clauses.push("d.probed_message_at <= ?");
                probed_params.push(Value::Integer(end_ts));
            }

            sql.push_str(&format!(
                " AND (({}) OR (d.probed_message_at IS NOT NULL AND {}))",
                last_clauses.join(" AND "),
                probed_clauses.join(" AND "),
            ));
            params.extend(last_params);
            params.extend(probed_params);
        }

        if !filter.chat_types.is_empty() {
            let placeholders = (0..filter.chat_types.len())
                .map(|_| "?")
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!(" AND d.chat_type IN ({placeholders})"));
            for chat_type in &filter.chat_types {
                params.push(Value::Text(chat_type.as_str().to_string()));
            }
        }

        if let Some(folder) = filter.folder.as_deref().map(str::trim)
            && !folder.is_empty()
        {
            sql.push_str(
                " AND EXISTS (
                    SELECT 1 FROM dialog_folders df
                    WHERE df.account_id = d.account_id
                      AND df.peer_id = d.peer_id
                      AND df.folder_name = ?
                )",
            );
            params.push(Value::Text(folder.to_string()));
        }

        if let Some(keyword) = filter.keyword.as_deref().map(str::trim)
            && !keyword.is_empty()
        {
            let lower_kw = keyword.to_lowercase();
            sql.push_str(
                " AND (
                    instr(d.title_lower, ?) > 0
                    OR instr(COALESCE(d.username_lower, ''), ?) > 0
                    OR CAST(d.peer_id AS TEXT) = ?
                )",
            );
            params.push(Value::Text(lower_kw.clone()));
            params.push(Value::Text(lower_kw));
            params.push(Value::Text(keyword.to_string()));
        }

        sql.push_str(" ORDER BY d.last_message_at DESC, d.peer_id ASC");

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(params), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i32>(8)?,
                    row.get::<_, i64>(9)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        rows.into_iter()
            .map(
                |(
                    account_id,
                    peer_id,
                    title,
                    username,
                    chat_type_str,
                    folders_json,
                    last_message_at,
                    last_message_preview,
                    unread_count,
                    synced_at,
                )| {
                    let chat_type: ChatType =
                        chat_type_str.parse().map_err(AppError::Internal)?;
                    let folders: Vec<String> = serde_json::from_str(&folders_json)?;
                    Ok(DialogItem {
                        account_id,
                        peer_id,
                        title,
                        username,
                        chat_type,
                        folders,
                        last_message_at,
                        last_message_preview,
                        unread_count,
                        synced_at,
                    })
                },
            )
            .collect()
    }

    pub fn get_watermark(
        &self,
        account_id: &str,
        peer_id: i64,
    ) -> AppResult<Option<ExportWatermark>> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT account_id, peer_id, last_exported_msg_id, last_exported_ts, updated_at
                 FROM export_watermarks
                 WHERE account_id = ?1 AND peer_id = ?2",
                params![account_id, peer_id],
                |row| {
                    Ok(ExportWatermark {
                        account_id: row.get(0)?,
                        peer_id: row.get(1)?,
                        last_exported_msg_id: row.get(2)?,
                        last_exported_ts: row.get(3)?,
                        updated_at: row.get(4)?,
                    })
                },
            )
            .optional()?;

        Ok(row)
    }

    pub fn upsert_watermark(&self, wm: &ExportWatermark) -> AppResult<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO export_watermarks (
                account_id, peer_id, last_exported_msg_id, last_exported_ts, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(account_id, peer_id) DO UPDATE SET
                last_exported_msg_id = MAX(
                    export_watermarks.last_exported_msg_id,
                    excluded.last_exported_msg_id
                ),
                last_exported_ts = MAX(
                    export_watermarks.last_exported_ts,
                    excluded.last_exported_ts
                ),
                updated_at = excluded.updated_at",
            params![
                wm.account_id,
                wm.peer_id,
                wm.last_exported_msg_id,
                wm.last_exported_ts,
                wm.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn insert_export_run(&self, run: &ExportRunSummary) -> AppResult<()> {
        let conn = self.lock_conn()?;
        let errors_json = serde_json::to_string(&run.errors)?;
        conn.execute(
            "INSERT INTO export_runs (
                run_id, started_at, finished_at, output_dir,
                total_dialogs, exported_dialogs, failed_dialogs,
                total_messages, total_media, status, errors_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(run_id) DO UPDATE SET
                started_at = excluded.started_at,
                finished_at = excluded.finished_at,
                output_dir = excluded.output_dir,
                total_dialogs = excluded.total_dialogs,
                exported_dialogs = excluded.exported_dialogs,
                failed_dialogs = excluded.failed_dialogs,
                total_messages = excluded.total_messages,
                total_media = excluded.total_media,
                status = excluded.status,
                errors_json = excluded.errors_json",
            params![
                run.run_id,
                run.started_at,
                run.finished_at,
                run.output_dir,
                i64::try_from(run.total_dialogs).unwrap_or(i64::MAX),
                i64::try_from(run.exported_dialogs).unwrap_or(i64::MAX),
                i64::try_from(run.failed_dialogs).unwrap_or(i64::MAX),
                i64::try_from(run.total_messages).unwrap_or(i64::MAX),
                i64::try_from(run.total_media).unwrap_or(i64::MAX),
                run.status,
                errors_json,
            ],
        )?;
        Ok(())
    }

    pub fn list_export_runs(&self, limit: usize) -> AppResult<Vec<ExportRunSummary>> {
        let conn = self.lock_conn()?;
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = conn.prepare(
            "SELECT run_id, started_at, finished_at, output_dir,
                    total_dialogs, exported_dialogs, failed_dialogs,
                    total_messages, total_media, status, errors_json
             FROM export_runs
             ORDER BY started_at DESC, run_id DESC
             LIMIT ?1",
        )?;

        let rows = stmt
            .query_map(params![limit_i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        rows.into_iter()
            .map(
                |(
                    run_id,
                    started_at,
                    finished_at,
                    output_dir,
                    total_dialogs,
                    exported_dialogs,
                    failed_dialogs,
                    total_messages,
                    total_media,
                    status,
                    errors_json,
                )| {
                    let errors: Vec<String> = serde_json::from_str(&errors_json)?;
                    Ok(ExportRunSummary {
                        run_id,
                        started_at,
                        finished_at,
                        output_dir,
                        total_dialogs: usize::try_from(total_dialogs.max(0)).unwrap_or(0),
                        exported_dialogs: usize::try_from(exported_dialogs.max(0)).unwrap_or(0),
                        failed_dialogs: usize::try_from(failed_dialogs.max(0)).unwrap_or(0),
                        total_messages: u64::try_from(total_messages.max(0)).unwrap_or(0),
                        total_media: u64::try_from(total_media.max(0)).unwrap_or(0),
                        status,
                        errors,
                    })
                },
            )
            .collect()
    }

    pub fn add_scan_root(&self, path: &str) -> AppResult<ScanRoot> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput(
                "scan root path cannot be empty".to_string(),
            ));
        }

        let now = now_unix_ts();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO scan_roots (path, created_at)
             VALUES (?1, ?2)
             ON CONFLICT(path) DO NOTHING",
            params![trimmed, now],
        )?;

        let root = conn.query_row(
            "SELECT id, path, created_at FROM scan_roots WHERE path = ?1",
            params![trimmed],
            |row| {
                Ok(ScanRoot {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    created_at: row.get(2)?,
                })
            },
        )?;

        Ok(root)
    }

    pub fn list_scan_roots(&self) -> AppResult<Vec<ScanRoot>> {
        let conn = self.lock_conn()?;
        let mut stmt =
            conn.prepare("SELECT id, path, created_at FROM scan_roots ORDER BY created_at ASC, id ASC")?;
        let roots = stmt
            .query_map([], |row| {
                Ok(ScanRoot {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    created_at: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(roots)
    }
}

fn now_unix_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn sample_client(id: &str, tdata_path: &str) -> ClientWithAccounts {
        ClientWithAccounts {
            id: id.to_string(),
            display_name: "Desktop Default".to_string(),
            tdata_path: tdata_path.to_string(),
            exe_path: Some("Telegram.exe".to_string()),
            launch_args: vec!["-workdir".to_string(), "portable".to_string()],
            proxy: ProxyConfig::default(),
            auto_restart_client: true,
            running_pid: Some(4242),
            passcode_locked: false,
            passcode_unlocked: false,
            accounts: Vec::new(),
        }
    }

    fn sample_account(id: &str, client_id: &str, slot_index: i32, user_id: i64) -> AccountSlot {
        AccountSlot {
            id: id.to_string(),
            client_id: client_id.to_string(),
            slot_index,
            user_id,
            dc_id: 5,
            display_name: Some("Alice".to_string()),
            username: Some("alice_dev".to_string()),
            phone_masked: Some("+1000***0001".to_string()),
            last_synced_at: None,
        }
    }

    fn sample_dialog(
        account_id: &str,
        peer_id: i64,
        title: &str,
        chat_type: ChatType,
        folders: Vec<&str>,
        last_message_at: i64,
    ) -> DialogItem {
        DialogItem {
            account_id: account_id.to_string(),
            peer_id,
            title: title.to_string(),
            username: Some(format!("chat_{peer_id}")),
            chat_type,
            folders: folders.into_iter().map(str::to_string).collect(),
            last_message_at,
            last_message_preview: "Latest status update".to_string(),
            unread_count: 0,
            synced_at: 1_700_000_000,
        }
    }

    #[test]
    fn schema_migration_sets_version_and_contains_zero_secret_columns() {
        let store = Store::open_in_memory().expect("open in-memory store");
        store.migrate().expect("idempotent re-migrate");

        let conn = store.lock_conn().expect("lock connection");
        let version: i32 = conn
            .query_row("PRAGMA user_version;", [], |row| row.get(0))
            .expect("query user_version");
        assert_eq!(version, CURRENT_SCHEMA_VERSION);

        let tables = [
            "clients",
            "accounts",
            "dialogs_cache",
            "dialog_folders",
            "export_watermarks",
            "export_runs",
            "scan_roots",
        ];

        for table in tables {
            let pragma = format!("PRAGMA table_info({table});");
            let mut stmt = conn.prepare(&pragma).expect("prepare pragma table_info");
            let cols = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .expect("query pragma table_info")
                .collect::<Result<Vec<_>, _>>()
                .expect("collect column names");

            assert!(!cols.is_empty(), "table {table} must exist");
            for col in cols {
                let lower = col.to_lowercase();
                assert!(
                    !lower.contains("auth_key") && !lower.contains("passcode"),
                    "forbidden secret column found in {table}: {col}"
                );
            }
        }
    }

    #[test]
    fn default_db_path_ends_with_expected_suffix() {
        let path = default_db_path().expect("resolve default db path");
        assert!(path.ends_with(Path::new("tg-archive").join("app.db")));
    }

    #[test]
    fn client_and_account_upserts_preserve_cached_dialogs_and_watermarks() {
        let store = Store::open_in_memory().expect("open store");
        let client = sample_client("client_1", "portable/tdata");
        store
            .upsert_clients(std::slice::from_ref(&client))
            .expect("upsert client");

        let acc0 = sample_account("acc_1", "client_1", 0, 10001);
        let acc1 = sample_account("acc_2", "client_1", 1, 10002);
        store
            .upsert_accounts("client_1", &[acc0.clone(), acc1.clone()])
            .expect("upsert accounts");

        let dialog = sample_dialog(
            "acc_1",
            -100123456,
            "项目讨论群",
            ChatType::Supergroup,
            vec!["项目协作"],
            1_700_000_500,
        );
        store
            .replace_account_dialogs("acc_1", &[dialog])
            .expect("seed dialogs");

        let wm = ExportWatermark {
            account_id: "acc_1".to_string(),
            peer_id: -100123456,
            last_exported_msg_id: 250,
            last_exported_ts: 1_700_000_500,
            updated_at: 1_700_000_600,
        };
        store.upsert_watermark(&wm).expect("seed watermark");

        // Re-upserting the client and swapping account slots must not cascade-delete dialogs or watermarks.
        let mut updated_client = client;
        updated_client.display_name = "Desktop Updated".to_string();
        store
            .upsert_clients(&[updated_client])
            .expect("re-upsert client");

        let mut swapped_acc0 = acc0;
        swapped_acc0.slot_index = 1;
        let mut swapped_acc1 = acc1;
        swapped_acc1.slot_index = 0;
        store
            .upsert_accounts("client_1", &[swapped_acc1, swapped_acc0])
            .expect("swap account slots");

        store
            .update_client_settings(
                "client_1",
                "Desktop Custom",
                &ProxyConfig {
                    mode: ProxyMode::Direct,
                    custom_url: None,
                },
                false,
            )
            .expect("update client settings");

        let clients = store.list_clients().expect("list clients");
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].display_name, "Desktop Custom");
        assert_eq!(clients[0].proxy.mode, ProxyMode::Direct);
        assert!(!clients[0].auto_restart_client);
        assert_eq!(clients[0].running_pid, None);
        assert_eq!(clients[0].accounts.len(), 2);

        let cached = store
            .query_dialogs(&DialogQueryFilter::default())
            .expect("query dialogs after upserts");
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].title, "项目讨论群");

        let stored_wm = store
            .get_watermark("acc_1", -100123456)
            .expect("get watermark")
            .expect("watermark preserved");
        assert_eq!(stored_wm.last_exported_msg_id, 250);
    }

    #[test]
    fn upsert_accounts_preserves_cached_profile_fields_when_new_values_are_none() {
        let store = Store::open_in_memory().expect("open store");
        store
            .upsert_clients(&[sample_client("client_1", "portable/tdata")])
            .expect("upsert client");

        let mut initial = sample_account("acc_1", "client_1", 0, 10001);
        initial.last_synced_at = Some(1_700_000_100);
        store
            .upsert_accounts("client_1", &[initial])
            .expect("seed account profile");

        // Re-scan produces None for profile metadata fields.
        let rescan_none = AccountSlot {
            id: "acc_1".to_string(),
            client_id: "client_1".to_string(),
            slot_index: 0,
            user_id: 10001,
            dc_id: 5,
            display_name: None,
            username: None,
            phone_masked: None,
            last_synced_at: None,
        };
        store
            .upsert_accounts("client_1", &[rescan_none])
            .expect("upsert rescan accounts");

        let listed = store.list_clients().expect("list clients");
        assert_eq!(listed[0].accounts.len(), 1);
        let acc = &listed[0].accounts[0];
        assert_eq!(acc.display_name.as_deref(), Some("Alice"));
        assert_eq!(acc.username.as_deref(), Some("alice_dev"));
        assert_eq!(acc.phone_masked.as_deref(), Some("+1000***0001"));
        assert_eq!(acc.last_synced_at, Some(1_700_000_100));

        // Explicit new profile values (e.g. from get_me) still update cached fields.
        let updated = AccountSlot {
            id: "acc_1".to_string(),
            client_id: "client_1".to_string(),
            slot_index: 0,
            user_id: 10001,
            dc_id: 5,
            display_name: Some("Bob".to_string()),
            username: Some("bob_dev".to_string()),
            phone_masked: Some("+1000***0002".to_string()),
            last_synced_at: Some(1_700_000_200),
        };
        store
            .upsert_accounts("client_1", &[updated])
            .expect("update account profile");
        let listed2 = store.list_clients().expect("list clients after update");
        let acc2 = &listed2[0].accounts[0];
        assert_eq!(acc2.display_name.as_deref(), Some("Bob"));
        assert_eq!(acc2.username.as_deref(), Some("bob_dev"));
        assert_eq!(acc2.phone_masked.as_deref(), Some("+1000***0002"));
        assert_eq!(acc2.last_synced_at, Some(1_700_000_200));
    }

    #[test]
    fn watermark_export_runs_and_scan_roots_crud_work() {
        let store = Store::open_in_memory().expect("open store");
        store
            .upsert_clients(&[sample_client("client_1", "tdata_a")])
            .expect("upsert client");
        store
            .upsert_accounts("client_1", &[sample_account("acc_1", "client_1", 0, 10001)])
            .expect("upsert account");

        assert!(
            store
                .get_watermark("acc_1", 99)
                .expect("get missing watermark")
                .is_none()
        );

        store
            .upsert_watermark(&ExportWatermark {
                account_id: "acc_1".to_string(),
                peer_id: 99,
                last_exported_msg_id: 100,
                last_exported_ts: 1_700_000_100,
                updated_at: 1_700_000_110,
            })
            .expect("insert watermark");

        // Monotonic upsert preserves higher message ID even if an older ID arrives.
        store
            .upsert_watermark(&ExportWatermark {
                account_id: "acc_1".to_string(),
                peer_id: 99,
                last_exported_msg_id: 80,
                last_exported_ts: 1_700_000_050,
                updated_at: 1_700_000_120,
            })
            .expect("monotonic watermark check");

        let wm = store
            .get_watermark("acc_1", 99)
            .expect("get watermark")
            .expect("watermark exists");
        assert_eq!(wm.last_exported_msg_id, 100);
        assert_eq!(wm.last_exported_ts, 1_700_000_100);

        let run = ExportRunSummary {
            run_id: "run_001".to_string(),
            started_at: 1_700_001_000,
            finished_at: 1_700_001_045,
            output_dir: "exports/run_001".to_string(),
            total_dialogs: 3,
            exported_dialogs: 3,
            failed_dialogs: 0,
            total_messages: 420,
            total_media: 18,
            status: "completed".to_string(),
            errors: Vec::new(),
        };
        store.insert_export_run(&run).expect("insert export run");
        let runs = store.list_export_runs(10).expect("list export runs");
        assert_eq!(runs, vec![run]);

        let r1 = store.add_scan_root("portable/client_a").expect("add scan root");
        let r1_dup = store
            .add_scan_root("portable/client_a")
            .expect("dedup scan root");
        assert_eq!(r1.id, r1_dup.id);
        let r2 = store.add_scan_root("portable/client_b").expect("add second root");
        assert_ne!(r1.id, r2.id);
        let roots = store.list_scan_roots().expect("list scan roots");
        assert_eq!(roots.len(), 2);
    }

    #[test]
    fn query_dialogs_supports_multi_criteria_filtering() {
        let store = Store::open_in_memory().expect("open store");
        store
            .upsert_clients(&[sample_client("client_1", "tdata_a")])
            .expect("upsert client");
        store
            .upsert_accounts(
                "client_1",
                &[
                    sample_account("acc_1", "client_1", 0, 10001),
                    sample_account("acc_2", "client_1", 1, 10002),
                ],
            )
            .expect("upsert accounts");

        store
            .replace_account_dialogs(
                "acc_1",
                &[
                    sample_dialog(
                        "acc_1",
                        101,
                        "项目讨论群 Alpha",
                        ChatType::Supergroup,
                        vec!["项目协作", "常用分组"],
                        1_700_000_500,
                    ),
                    sample_dialog(
                        "acc_1",
                        102,
                        "研发同步频道",
                        ChatType::Channel,
                        vec!["通知公告"],
                        1_700_000_800,
                    ),
                ],
            )
            .expect("replace acc_1 dialogs");

        store
            .replace_account_dialogs(
                "acc_2",
                &[sample_dialog(
                    "acc_2",
                    201,
                    "Bob",
                    ChatType::DirectMessage,
                    vec!["项目协作"],
                    1_700_000_600,
                )],
            )
            .expect("replace acc_2 dialogs");

        let filtered = store
            .query_dialogs(&DialogQueryFilter {
                account_ids: vec!["acc_1".to_string()],
                start_ts: Some(1_700_000_400),
                end_ts: Some(1_700_000_700),
                chat_types: vec![ChatType::Supergroup],
                folder: Some("项目协作".to_string()),
                keyword: Some("alpha".to_string()),
            })
            .expect("query multi-criteria dialogs");

        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].peer_id, 101);

        let by_peer_id = store
            .query_dialogs(&DialogQueryFilter {
                keyword: Some("201".to_string()),
                ..DialogQueryFilter::default()
            })
            .expect("query by peer_id");
        assert_eq!(by_peer_id.len(), 1);
        assert_eq!(by_peer_id[0].title, "Bob");
    }

    #[test]
    fn query_5000_dialogs_completes_under_100ms() {
        let store = Store::open_in_memory().expect("open store");
        store
            .upsert_clients(&[sample_client("client_bench", "tdata_bench")])
            .expect("upsert bench client");

        let account_ids = ["acc_b0", "acc_b1", "acc_b2", "acc_b3"];
        let accounts: Vec<AccountSlot> = account_ids
            .iter()
            .enumerate()
            .map(|(idx, id)| {
                sample_account(
                    id,
                    "client_bench",
                    i32::try_from(idx).unwrap_or(0),
                    20_000 + i64::try_from(idx).unwrap_or(0),
                )
            })
            .collect();
        store
            .upsert_accounts("client_bench", &accounts)
            .expect("upsert bench accounts");

        let chat_types = [
            ChatType::PrivateGroup,
            ChatType::Supergroup,
            ChatType::BasicGroup,
            ChatType::Channel,
            ChatType::DirectMessage,
        ];
        let folder_pool = ["全部归档", "项目协作", "技术讨论", "通知公告"];

        let mut per_account: [Vec<DialogItem>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for i in 0..5000_usize {
            let acc_idx = i % 4;
            let ct = chat_types[i % chat_types.len()];
            let folder_primary = folder_pool[i % folder_pool.len()];
            let folder_secondary = folder_pool[(i + 1) % folder_pool.len()];
            let title = match i % 4 {
                0 => format!("项目讨论群 {i:04}"),
                1 => format!("研发同步频道 {i:04}"),
                2 => format!("Alice {i:04}"),
                _ => format!("Bob {i:04}"),
            };
            per_account[acc_idx].push(DialogItem {
                account_id: account_ids[acc_idx].to_string(),
                peer_id: 1_000_000 + i64::try_from(i).unwrap_or(0),
                title,
                username: Some(format!("group_{i:04}")),
                chat_type: ct,
                folders: vec![folder_primary.to_string(), folder_secondary.to_string()],
                last_message_at: 1_700_000_000 + i64::try_from(i * 60).unwrap_or(0),
                last_message_preview: format!("Message preview #{i}"),
                unread_count: i32::try_from(i % 7).unwrap_or(0),
                synced_at: 1_700_400_000,
            });
        }

        for (idx, account_id) in account_ids.iter().enumerate() {
            store
                .replace_account_dialogs(account_id, &per_account[idx])
                .expect("seed 1250 dialogs per account");
        }

        let filter = DialogQueryFilter {
            account_ids: vec!["acc_b0".to_string(), "acc_b2".to_string()],
            start_ts: Some(1_700_060_000),
            end_ts: Some(1_700_240_000),
            chat_types: vec![ChatType::PrivateGroup, ChatType::BasicGroup],
            folder: Some("项目协作".to_string()),
            keyword: Some("项目讨论群".to_string()),
        };

        let started = Instant::now();
        let results = store
            .query_dialogs(&filter)
            .expect("query 5000-dialog benchmark");
        let elapsed = started.elapsed();

        assert!(!results.is_empty(), "benchmark filter should match subset");
        assert!(
            results
                .iter()
                .all(|d| d.title.contains("项目讨论群") && d.folders.iter().any(|f| f == "项目协作")),
            "every returned row must satisfy filter predicates"
        );
        assert!(
            elapsed.as_millis() < 100,
            "5,000-dialog filter query took {:?}, exceeding 100 ms budget",
            elapsed
        );
        eprintln!(
            "5,000-dialog multi-criteria filter matched {} rows in {:?}",
            results.len(),
            elapsed
        );
    }

    #[test]
    fn update_account_profile_clears_removed_username_and_updates_synced_at_with_zero_dialogs() {
        let store = Store::open_in_memory().expect("open store");
        store
            .upsert_clients(&[sample_client("client_1", "portable/tdata")])
            .expect("upsert client");

        let mut acc = sample_account("acc_1", "client_1", 0, 10001);
        acc.last_synced_at = Some(1_700_000_100);
        store
            .upsert_accounts("client_1", std::slice::from_ref(&acc))
            .expect("seed account");

        // Live sync returns 0 dialogs, clears username, and updates last_synced_at.
        store
            .replace_account_dialogs("acc_1", &[])
            .expect("replace with 0 dialogs");

        let refreshed = AccountSlot {
            display_name: Some("Alice Updated".to_string()),
            username: None,
            phone_masked: Some("+1000***9999".to_string()),
            last_synced_at: Some(1_700_000_999),
            ..acc
        };
        store
            .update_account_profile(&refreshed)
            .expect("update account profile");

        let listed = store.list_clients().expect("list clients");
        let saved = &listed[0].accounts[0];
        assert_eq!(saved.display_name.as_deref(), Some("Alice Updated"));
        assert_eq!(saved.username, None);
        assert_eq!(saved.phone_masked.as_deref(), Some("+1000***9999"));
        assert_eq!(saved.last_synced_at, Some(1_700_000_999));

        let missing = AccountSlot {
            id: "acc_missing".to_string(),
            ..refreshed
        };
        let err = store.update_account_profile(&missing).unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[test]
    fn v1_database_migrates_cleanly_to_v2_and_preserves_dialogs() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let db_path = temp.path().join("legacy_v1.db");

        {
            let conn = Connection::open(&db_path).expect("open raw v1 db");
            conn.execute_batch(
                "CREATE TABLE clients (
                    id TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    tdata_path TEXT NOT NULL UNIQUE,
                    exe_path TEXT,
                    launch_args_json TEXT NOT NULL,
                    proxy_mode TEXT NOT NULL,
                    proxy_custom_url TEXT,
                    auto_restart_client INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE accounts (
                    id TEXT PRIMARY KEY,
                    client_id TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
                    slot_index INTEGER NOT NULL,
                    user_id INTEGER NOT NULL,
                    dc_id INTEGER NOT NULL,
                    display_name TEXT,
                    username TEXT,
                    phone_masked TEXT,
                    last_synced_at INTEGER,
                    UNIQUE(client_id, slot_index)
                );
                CREATE TABLE dialogs_cache (
                    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                    peer_id INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    title_lower TEXT NOT NULL,
                    username TEXT,
                    username_lower TEXT,
                    chat_type TEXT NOT NULL,
                    folders_json TEXT NOT NULL,
                    last_message_at INTEGER NOT NULL,
                    last_message_preview TEXT NOT NULL,
                    unread_count INTEGER NOT NULL,
                    synced_at INTEGER NOT NULL,
                    PRIMARY KEY (account_id, peer_id)
                );
                CREATE TABLE dialog_folders (
                    account_id TEXT NOT NULL,
                    peer_id INTEGER NOT NULL,
                    folder_name TEXT NOT NULL,
                    PRIMARY KEY (account_id, peer_id, folder_name)
                );
                CREATE TABLE export_watermarks (
                    account_id TEXT NOT NULL,
                    peer_id INTEGER NOT NULL,
                    last_exported_msg_id INTEGER NOT NULL,
                    last_exported_ts INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (account_id, peer_id)
                );
                CREATE TABLE export_runs (
                    run_id TEXT PRIMARY KEY,
                    started_at INTEGER NOT NULL,
                    finished_at INTEGER NOT NULL,
                    output_dir TEXT NOT NULL,
                    total_dialogs INTEGER NOT NULL,
                    exported_dialogs INTEGER NOT NULL,
                    failed_dialogs INTEGER NOT NULL,
                    total_messages INTEGER NOT NULL,
                    total_media INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    errors_json TEXT NOT NULL
                );
                CREATE TABLE scan_roots (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    created_at INTEGER NOT NULL
                );
                INSERT INTO clients VALUES ('c1', 'Legacy', 'portable/tdata', NULL, '[]', 'system', NULL, 1, 1700000000);
                INSERT INTO accounts VALUES ('acc_1', 'c1', 0, 10001, 2, 'Alice', 'alice', NULL, 1700000000);
                INSERT INTO dialogs_cache VALUES ('acc_1', 7001, '项目讨论群', '项目讨论群', 'proj', 'proj', 'supergroup', '[]', 1700000500, 'hi', 0, 1700000600);
                PRAGMA user_version = 1;",
            )
            .expect("seed v1 db");
        }

        let store = Store::open(&db_path).expect("migrate v1 to v2");
        let version: i32 = store
            .lock_conn()
            .unwrap()
            .query_row("PRAGMA user_version;", [], |row| row.get(0))
            .expect("query user_version");
        assert_eq!(version, CURRENT_SCHEMA_VERSION);

        let dialogs = store
            .query_dialogs(&DialogQueryFilter {
                start_ts: Some(1_700_000_000),
                end_ts: Some(1_700_001_000),
                ..DialogQueryFilter::default()
            })
            .expect("query migrated dialogs");
        assert_eq!(dialogs.len(), 1);
        assert_eq!(dialogs[0].peer_id, 7001);
        assert_eq!(dialogs[0].title, "项目讨论群");
    }

    #[test]
    fn probed_message_at_keeps_boundary_probed_dialogs_visible_while_preserving_bva() {
        let store = Store::open_in_memory().expect("open store");
        store
            .upsert_clients(&[sample_client("c1", "portable/tdata")])
            .expect("upsert client");
        store
            .upsert_accounts("c1", &[sample_account("acc_1", "c1", 0, 10001)])
            .expect("upsert account");

        let start_ts = 1_764_500_000_i64;
        let end_ts = 1_764_547_200_i64;
        let probed_ts = 1_764_520_000_i64;

        let records = vec![
            CachedDialogRecord {
                item: sample_dialog(
                    "acc_1",
                    101,
                    "区间内普通会话",
                    ChatType::PrivateGroup,
                    vec!["项目协作"],
                    1_764_510_000,
                ),
                probed_message_at: None,
            },
            CachedDialogRecord {
                item: sample_dialog(
                    "acc_1",
                    102,
                    "边界后活跃会话",
                    ChatType::Channel,
                    vec!["项目协作"],
                    end_ts + 7200,
                ),
                probed_message_at: Some(probed_ts),
            },
            CachedDialogRecord {
                item: sample_dialog(
                    "acc_1",
                    103,
                    "边界后未探针会话",
                    ChatType::Channel,
                    vec!["项目协作"],
                    end_ts + 7200,
                ),
                probed_message_at: None,
            },
        ];

        store
            .replace_account_dialogs_with_probes("acc_1", &records)
            .expect("insert probed records");

        let in_window = store
            .query_dialogs(&DialogQueryFilter {
                account_ids: vec!["acc_1".to_string()],
                start_ts: Some(start_ts),
                end_ts: Some(end_ts),
                ..DialogQueryFilter::default()
            })
            .expect("query [start_ts, end_ts]");
        assert_eq!(in_window.len(), 2);
        let probed_row = in_window.iter().find(|d| d.peer_id == 102).expect("102 visible");
        assert_eq!(probed_row.last_message_at, end_ts + 7200);
        assert!(in_window.iter().any(|d| d.peer_id == 101));
        assert!(!in_window.iter().any(|d| d.peer_id == 103));

        // Narrower sub-window after probed_ts must exclude peer 102 (newest <= end_ts was probed_ts).
        let narrower = store
            .query_dialogs(&DialogQueryFilter {
                account_ids: vec!["acc_1".to_string()],
                start_ts: Some(probed_ts + 1),
                end_ts: Some(end_ts),
                ..DialogQueryFilter::default()
            })
            .expect("query narrower range");
        assert!(narrower.is_empty());

        // Single-second match on probed_ts includes peer 102 without mutating last_message_at.
        let exact_probed = store
            .query_dialogs(&DialogQueryFilter {
                account_ids: vec!["acc_1".to_string()],
                start_ts: Some(probed_ts),
                end_ts: Some(probed_ts),
                ..DialogQueryFilter::default()
            })
            .expect("query exact probed_ts");
        assert_eq!(exact_probed.len(), 1);
        assert_eq!(exact_probed[0].peer_id, 102);
    }

    #[test]
    fn user_version_zero_legacy_dialogs_cache_without_probed_column_migrates_cleanly_to_v2() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let db_path = temp.path().join("legacy_v0_synthetic.db");

        {
            let conn = Connection::open(&db_path).expect("open raw user_version=0 db");
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS clients (
                    id TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    tdata_path TEXT NOT NULL UNIQUE,
                    exe_path TEXT,
                    launch_args_json TEXT NOT NULL,
                    proxy_mode TEXT NOT NULL,
                    proxy_custom_url TEXT,
                    auto_restart_client INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS accounts (
                    id TEXT PRIMARY KEY,
                    client_id TEXT NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
                    slot_index INTEGER NOT NULL,
                    user_id INTEGER NOT NULL,
                    dc_id INTEGER NOT NULL,
                    display_name TEXT,
                    username TEXT,
                    phone_masked TEXT,
                    last_synced_at INTEGER,
                    UNIQUE(client_id, slot_index)
                );
                CREATE TABLE IF NOT EXISTS dialogs_cache (
                    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                    peer_id INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    title_lower TEXT NOT NULL,
                    username TEXT,
                    username_lower TEXT,
                    chat_type TEXT NOT NULL,
                    folders_json TEXT NOT NULL,
                    last_message_at INTEGER NOT NULL,
                    last_message_preview TEXT NOT NULL,
                    unread_count INTEGER NOT NULL,
                    synced_at INTEGER NOT NULL,
                    PRIMARY KEY (account_id, peer_id)
                );
                CREATE TABLE IF NOT EXISTS dialog_folders (
                    account_id TEXT NOT NULL,
                    peer_id INTEGER NOT NULL,
                    folder_name TEXT NOT NULL,
                    PRIMARY KEY (account_id, peer_id, folder_name)
                );
                CREATE TABLE IF NOT EXISTS export_watermarks (
                    account_id TEXT NOT NULL,
                    peer_id INTEGER NOT NULL,
                    last_exported_msg_id INTEGER NOT NULL,
                    last_exported_ts INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (account_id, peer_id)
                );
                CREATE TABLE IF NOT EXISTS export_runs (
                    run_id TEXT PRIMARY KEY,
                    started_at INTEGER NOT NULL,
                    finished_at INTEGER NOT NULL,
                    output_dir TEXT NOT NULL,
                    total_dialogs INTEGER NOT NULL,
                    exported_dialogs INTEGER NOT NULL,
                    failed_dialogs INTEGER NOT NULL,
                    total_messages INTEGER NOT NULL,
                    total_media INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    errors_json TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS scan_roots (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    created_at INTEGER NOT NULL
                );
                INSERT INTO clients VALUES ('c0', 'LegacyV0', 'portable/v0/tdata', NULL, '[]', 'system', NULL, 1, 1700000000);
                INSERT INTO accounts VALUES ('acc_0', 'c0', 0, 10002, 2, 'Bob', 'bob_dev', NULL, 1700000000);
                INSERT INTO dialogs_cache VALUES ('acc_0', 8001, '研发同步群', '研发同步群', 'dev_sync', 'dev_sync', 'supergroup', '[]', 1700000500, 'hello', 0, 1700000600);",
            )
            .expect("seed user_version=0 pre-v2 db");
            let uv: i32 = conn
                .query_row("PRAGMA user_version;", [], |row| row.get(0))
                .expect("read user_version");
            assert_eq!(uv, 0);
        }

        let store = Store::open(&db_path).expect("open and migrate user_version=0 db to v2");
        let version: i32 = store
            .lock_conn()
            .unwrap()
            .query_row("PRAGMA user_version;", [], |row| row.get(0))
            .expect("query migrated user_version");
        assert_eq!(version, CURRENT_SCHEMA_VERSION);

        let dialogs = store
            .query_dialogs(&DialogQueryFilter {
                account_ids: vec!["acc_0".to_string()],
                start_ts: Some(1_700_000_000),
                end_ts: Some(1_700_001_000),
                ..DialogQueryFilter::default()
            })
            .expect("query pre-existing dialog after v0->v2 migration");
        assert_eq!(dialogs.len(), 1);
        assert_eq!(dialogs[0].peer_id, 8001);

        store
            .replace_account_dialogs_with_probes(
                "acc_0",
                &[CachedDialogRecord {
                    item: sample_dialog(
                        "acc_0",
                        8002,
                        "探针迁移会话",
                        ChatType::Channel,
                        vec!["项目协作"],
                        1_700_005_000,
                    ),
                    probed_message_at: Some(1_700_000_800),
                }],
            )
            .expect("upsert probed_message_at after v0->v2 migration");

        let probed_visible = store
            .query_dialogs(&DialogQueryFilter {
                account_ids: vec!["acc_0".to_string()],
                start_ts: Some(1_700_000_000),
                end_ts: Some(1_700_001_000),
                ..DialogQueryFilter::default()
            })
            .expect("query probed dialog after v0->v2 migration");
        assert_eq!(probed_visible.len(), 1);
        assert_eq!(probed_visible[0].peer_id, 8002);
    }

    #[test]
    fn custom_proxy_credentials_are_encrypted_at_rest_in_sqlite_and_decrypted_on_read() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let db_path = dir.path().join("secure_proxy.db");
        let store = Store::open(&db_path).expect("open store");

        let mut client = sample_client("c_sec", "portable/sec/tdata");
        client.proxy = ProxyConfig {
            mode: ProxyMode::Custom,
            custom_url: Some("socks5://proxyuser:UltraSecretPass99@127.0.0.1:1080".to_string()),
        };
        store.upsert_clients(&[client]).expect("upsert client");

        // Verify raw SQLite column & raw file bytes contain no plaintext credentials
        let raw_stored: Option<String> = store
            .lock_conn()
            .unwrap()
            .query_row(
                "SELECT proxy_custom_url FROM clients WHERE id = 'c_sec'",
                [],
                |row| row.get(0),
            )
            .expect("query raw proxy_custom_url");
        let raw_stored = raw_stored.expect("stored proxy url");
        assert!(raw_stored.starts_with(crate::security::DPAPI_PROXY_PREFIX));
        #[cfg(windows)]
        {
            assert!(!raw_stored.contains("proxyuser"));
            assert!(!raw_stored.contains("UltraSecretPass99"));
            let db_bytes = fs::read(&db_path).expect("read db bytes");
            assert!(
                !db_bytes
                    .windows(b"UltraSecretPass99".len())
                    .any(|w| w == b"UltraSecretPass99")
            );
        }

        // Verify list_clients transparently decrypts for backend usage
        let loaded = store.list_clients().expect("list clients");
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].proxy.custom_url.as_deref(),
            Some("socks5://proxyuser:UltraSecretPass99@127.0.0.1:1080")
        );
    }
}
