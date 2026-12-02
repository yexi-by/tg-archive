use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use rusqlite::{Connection, OpenFlags};
use tg_archive_lib::db::Store;
use tg_archive_lib::error::{AppError, UiError};
use tg_archive_lib::models::{
    AccountSlot, ChatType, ClientWithAccounts, DialogItem, DialogQueryFilter, ProxyConfig,
    ProxyMode,
};

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(1);

struct TempArtifactsDir {
    path: PathBuf,
    artifacts_root: PathBuf,
}

impl TempArtifactsDir {
    fn new(prefix: &str) -> Self {
        let artifacts_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(".artifacts");
        fs::create_dir_all(&artifacts_root).expect("create tests/.artifacts root");
        let seq = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let dir = artifacts_root.join(format!("rust-{prefix}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp probe dir");
        Self {
            path: dir,
            artifacts_root,
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempArtifactsDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
        if let Ok(mut entries) = fs::read_dir(&self.artifacts_root)
            && entries.next().is_none()
        {
            let _ = fs::remove_dir(&self.artifacts_root);
        }
    }
}

fn seed_client_and_accounts(store: &Store) -> Vec<String> {
    let acc1 = AccountSlot {
        id: "acc_1001".to_string(),
        client_id: "client_alpha".to_string(),
        slot_index: 0,
        user_id: 100_001_001,
        dc_id: 5,
        display_name: Some("Alice".to_string()),
        username: Some("alice_dev".to_string()),
        phone_masked: Some("+1000***0001".to_string()),
        last_synced_at: Some(1_764_547_200),
    };
    let acc2 = AccountSlot {
        id: "acc_1002".to_string(),
        client_id: "client_alpha".to_string(),
        slot_index: 1,
        user_id: 100_001_002,
        dc_id: 2,
        display_name: Some("Bob".to_string()),
        username: Some("bob_eng".to_string()),
        phone_masked: Some("+1000***0002".to_string()),
        last_synced_at: Some(1_764_547_200),
    };
    let acc3 = AccountSlot {
        id: "acc_2001".to_string(),
        client_id: "client_beta".to_string(),
        slot_index: 0,
        user_id: 200_002_001,
        dc_id: 1,
        display_name: Some("Carol".to_string()),
        username: Some("carol_qa".to_string()),
        phone_masked: Some("+1000***0003".to_string()),
        last_synced_at: Some(1_764_547_200),
    };

    let c1 = ClientWithAccounts {
        id: "client_alpha".to_string(),
        display_name: "桌面客户端 Alpha".to_string(),
        tdata_path: "D:\\synthetic\\portable_alpha\\tdata".to_string(),
        exe_path: Some("D:\\synthetic\\portable_alpha\\Telegram.exe".to_string()),
        launch_args: vec![
            "-workdir".to_string(),
            "D:\\synthetic\\portable_alpha".to_string(),
        ],
        proxy: ProxyConfig {
            mode: ProxyMode::System,
            custom_url: None,
        },
        auto_restart_client: true,
        running_pid: None,
        passcode_locked: false,
        passcode_unlocked: false,
        accounts: vec![acc1.clone(), acc2.clone()],
    };
    let c2 = ClientWithAccounts {
        id: "client_beta".to_string(),
        display_name: "桌面客户端 Beta".to_string(),
        tdata_path: "D:\\synthetic\\portable_beta\\tdata".to_string(),
        exe_path: Some("D:\\synthetic\\portable_beta\\custom_client.exe".to_string()),
        launch_args: vec![
            "-workdir".to_string(),
            "D:\\synthetic\\portable_beta\\profile".to_string(),
        ],
        proxy: ProxyConfig {
            mode: ProxyMode::Direct,
            custom_url: None,
        },
        auto_restart_client: true,
        running_pid: None,
        passcode_locked: false,
        passcode_unlocked: false,
        accounts: vec![acc3.clone()],
    };

    store.upsert_clients(&[c1, c2]).expect("upsert clients");
    store
        .upsert_accounts("client_alpha", &[acc1, acc2])
        .expect("upsert client_alpha accounts");
    store
        .upsert_accounts("client_beta", &[acc3])
        .expect("upsert client_beta accounts");

    vec![
        "acc_1001".to_string(),
        "acc_1002".to_string(),
        "acc_2001".to_string(),
    ]
}

fn seed_5k_dialogs(store: &Store, base_ts: i64) {
    let acc_ids = seed_client_and_accounts(store);
    let chat_types = [
        ChatType::PrivateGroup,
        ChatType::Supergroup,
        ChatType::BasicGroup,
        ChatType::Channel,
        ChatType::DirectMessage,
    ];
    let titles = [
        "项目讨论群",
        "研发同步群",
        "技术交流频道",
        "日常备忘",
        "开源社区群",
        "Project Discussion",
        "Engineering Sync",
    ];
    let folder_pool = ["常用群组", "技术频道", "项目归档", "General", "Updates"];
    let span_seconds = 180 * 86_400_i64;

    let mut per_acc: [Vec<DialogItem>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for i in 0..5000_usize {
        let acc_idx = i % acc_ids.len();
        let ct = chat_types[i % chat_types.len()];
        let prefix = titles[i % titles.len()];
        let title = if i == 0 {
            "项目讨论群 Alpha-Sentinel".to_string()
        } else if i == 1 {
            "研发同步群 Beta-Sentinel".to_string()
        } else {
            format!("{prefix} #{:04}", i + 1)
        };
        let folders = if i == 0 {
            vec!["常用群组".to_string(), "项目归档".to_string()]
        } else if i % 7 != 0 {
            let f1 = folder_pool[i % folder_pool.len()].to_string();
            let f2 = folder_pool[(i + 2) % folder_pool.len()].to_string();
            if f1 == f2 { vec![f1] } else { vec![f1, f2] }
        } else {
            Vec::new()
        };
        let offset = ((i as i64 * 7_919) % span_seconds).abs();
        let last_message_at = if i == 0 {
            base_ts - 3600
        } else {
            base_ts - offset
        };

        per_acc[acc_idx].push(DialogItem {
            account_id: acc_ids[acc_idx].clone(),
            peer_id: 1_000_000 + i as i64,
            title,
            username: Some(format!("user{:04}", i + 1)),
            chat_type: ct,
            folders,
            last_message_at,
            last_message_preview: format!("测试消息摘要 #{:04}: notes.pdf", i + 1),
            unread_count: (i % 9) as i32,
            synced_at: base_ts,
        });
    }

    for (idx, acc_id) in acc_ids.iter().enumerate() {
        store
            .replace_account_dialogs(acc_id, &per_acc[idx])
            .expect("seed account dialogs");
    }
}

#[test]
fn e2e_f8_folder_and_chat_types_5k_under_100ms() {
    let dir = TempArtifactsDir::new("f8-folder");
    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    let base_ts = 1_764_547_200_i64;
    seed_5k_dialogs(&store, base_ts);

    let filter = DialogQueryFilter {
        folder: Some("常用群组".to_string()),
        chat_types: vec![ChatType::PrivateGroup, ChatType::Supergroup],
        ..Default::default()
    };

    let t0 = Instant::now();
    let hits = store.query_dialogs(&filter).expect("query folder+types");
    let elapsed = t0.elapsed();

    assert!(!hits.is_empty(), "expected folder + chat_type matches");
    assert!(
        hits.iter().all(|d| {
            d.folders.iter().any(|f| f == "常用群组")
                && matches!(d.chat_type, ChatType::PrivateGroup | ChatType::Supergroup)
        }),
        "all returned rows must satisfy folder and chat_type constraints"
    );
    assert!(
        elapsed.as_millis() < 100,
        "folder+chat_type 5k query took {} ms (>= 100 ms)",
        elapsed.as_millis()
    );
}

#[test]
fn e2e_f8_date_range_5k_under_100ms() {
    let dir = TempArtifactsDir::new("f8-date");
    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    let base_ts = 1_764_547_200_i64;
    seed_5k_dialogs(&store, base_ts);

    let start_ts = base_ts - 7 * 86_400;
    let end_ts = base_ts;
    let filter = DialogQueryFilter {
        start_ts: Some(start_ts),
        end_ts: Some(end_ts),
        ..Default::default()
    };

    let t0 = Instant::now();
    let hits = store.query_dialogs(&filter).expect("query date range");
    let elapsed = t0.elapsed();

    assert!(!hits.is_empty(), "expected date range matches");
    assert!(
        hits.iter()
            .all(|d| d.last_message_at >= start_ts && d.last_message_at <= end_ts),
        "all returned rows must stay inside [start_ts, end_ts]"
    );
    assert!(
        elapsed.as_millis() < 100,
        "date-range 5k query took {} ms (>= 100 ms)",
        elapsed.as_millis()
    );
}

#[test]
fn e2e_f8_empty_db_returns_empty() {
    let dir = TempArtifactsDir::new("f8-empty");
    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open empty store");

    let dialogs = store
        .query_dialogs(&DialogQueryFilter::default())
        .expect("query empty dialogs");
    assert!(dialogs.is_empty(), "empty db dialogs must be []");
    assert!(
        store.list_clients().expect("list clients").is_empty(),
        "empty db clients must be []"
    );
    assert!(
        store.list_export_runs(10).expect("list runs").is_empty(),
        "empty db export_runs must be []"
    );
}

#[test]
fn e2e_f8_keyword_special_chars_and_sqli_safe() {
    let dir = TempArtifactsDir::new("f8-sqli");
    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    let acc_ids = seed_client_and_accounts(&store);
    let base_ts = 1_764_547_200_i64;

    let mut dialogs = Vec::with_capacity(50);
    for i in 0..50_usize {
        let (title, username) = if i == 0 {
            ("100%_safe\\quote'test".to_string(), None)
        } else {
            (
                format!("项目讨论群 {:04}", i + 1),
                Some(format!("user{i:04}")),
            )
        };
        dialogs.push(DialogItem {
            account_id: acc_ids[0].clone(),
            peer_id: 2_000_000 + i as i64,
            title,
            username,
            chat_type: ChatType::PrivateGroup,
            folders: vec!["常用群组".to_string()],
            last_message_at: base_ts - i as i64 * 60,
            last_message_preview: "notes.pdf".to_string(),
            unread_count: 0,
            synced_at: base_ts,
        });
    }
    store
        .replace_account_dialogs(&acc_ids[0], &dialogs)
        .expect("insert 50 dialogs");

    for special in ["%", "_", "\\"] {
        let hits = store
            .query_dialogs(&DialogQueryFilter {
                keyword: Some(special.to_string()),
                ..Default::default()
            })
            .expect("query special keyword");
        assert_eq!(
            hits.len(),
            1,
            "special char {special:?} must match only dialog 0"
        );
        assert_eq!(hits[0].peer_id, 2_000_000);
    }

    let sqli_hits = store
        .query_dialogs(&DialogQueryFilter {
            keyword: Some("' OR 1=1 --".to_string()),
            ..Default::default()
        })
        .expect("query sqli payload");
    assert!(sqli_hits.is_empty(), "SQLi payload must return []");
}

#[test]
fn e2e_f8_cjk_keyword_5k_under_100ms() {
    let dir = TempArtifactsDir::new("f8-cjk");
    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    seed_5k_dialogs(&store, 1_764_547_200);

    let filter = DialogQueryFilter {
        keyword: Some("研发同步群".to_string()),
        ..Default::default()
    };

    let t0 = Instant::now();
    let hits = store.query_dialogs(&filter).expect("query CJK keyword");
    let elapsed = t0.elapsed();

    assert!(!hits.is_empty(), "expected CJK keyword matches");
    assert!(
        hits.iter().all(|d| d.title.contains("研发同步群")),
        "every hit must contain CJK keyword"
    );
    assert!(
        elapsed.as_millis() < 100,
        "CJK 5k query took {} ms (>= 100 ms)",
        elapsed.as_millis()
    );
}

#[test]
fn e2e_f8_disjoint_multi_filter_5k_under_100ms() {
    let dir = TempArtifactsDir::new("f8-disjoint");
    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    seed_5k_dialogs(&store, 1_764_547_200);

    let filter1 = DialogQueryFilter {
        account_ids: vec!["acc_nonexistent".to_string()],
        chat_types: vec![ChatType::PrivateGroup, ChatType::Channel],
        ..Default::default()
    };
    let t0 = Instant::now();
    let hits1 = store.query_dialogs(&filter1).expect("query nonexistent account");
    let elapsed1 = t0.elapsed();
    assert!(hits1.is_empty());
    assert!(elapsed1.as_millis() < 100);

    // Replace acc_2001 with strictly DirectMessage dialogs and query for Channel.
    let dm_only = vec![DialogItem {
        account_id: "acc_2001".to_string(),
        peer_id: 9_000_001,
        title: "Alice".to_string(),
        username: Some("alice_dev".to_string()),
        chat_type: ChatType::DirectMessage,
        folders: Vec::new(),
        last_message_at: 1_764_547_100,
        last_message_preview: "notes.pdf".to_string(),
        unread_count: 0,
        synced_at: 1_764_547_200,
    }];
    store
        .replace_account_dialogs("acc_2001", &dm_only)
        .expect("replace acc_2001 dialogs");

    let filter2 = DialogQueryFilter {
        account_ids: vec!["acc_2001".to_string()],
        chat_types: vec![ChatType::Channel],
        ..Default::default()
    };
    let t1 = Instant::now();
    let hits2 = store.query_dialogs(&filter2).expect("query disjoint chat type");
    let elapsed2 = t1.elapsed();
    assert!(hits2.is_empty());
    assert!(elapsed2.as_millis() < 100);
}

#[test]
fn e2e_f8_corrupt_db_returns_database_ui_error() {
    let dir = TempArtifactsDir::new("f8-corrupt");
    let corrupt_path = dir.path().join("corrupt.db");
    fs::write(&corrupt_path, b"NOT_A_VALID_SQLITE_HEADER_0000").expect("write corrupt header");

    let err = match Store::open(&corrupt_path) {
        Ok(_) => panic!("corrupt sqlite file must fail Store::open"),
        Err(e) => e,
    };
    let ui_err = UiError::from(err);
    assert_eq!(ui_err.code, "database_error");
    assert!(ui_err.retryable);

    // Read-only SQLite file must surface SQLITE_READONLY as database_error on writes.
    let ro_path = dir.path().join("readonly.db");
    {
        let store = Store::open(&ro_path).expect("init readonly.db");
        drop(store);
    }
    let mut perms = fs::metadata(&ro_path).expect("metadata").permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro_path, perms).expect("set readonly");

    let ro_err = match Store::open(&ro_path) {
        Err(e) => e,
        Ok(store) => {
            let client = ClientWithAccounts {
                id: "client_ro".to_string(),
                display_name: "RO Client".to_string(),
                tdata_path: "D:\\synthetic\\ro\\tdata".to_string(),
                exe_path: None,
                launch_args: Vec::new(),
                proxy: ProxyConfig {
                    mode: ProxyMode::Direct,
                    custom_url: None,
                },
                auto_restart_client: false,
                running_pid: None,
                passcode_locked: false,
                passcode_unlocked: false,
                accounts: Vec::new(),
            };
            store
                .upsert_clients(&[client])
                .expect_err("write to readonly SQLite db must fail")
        }
    };
    let ro_ui = UiError::from(ro_err);
    assert_eq!(ro_ui.code, "database_error");
    assert!(ro_ui.retryable);

    let mut restore = fs::metadata(&ro_path).expect("metadata").permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    restore.set_readonly(false);
    let _ = fs::set_permissions(&ro_path, restore);
}

#[test]
fn e2e_f7_exact_ts_and_zero_ts_store_boundaries() {
    let dir = TempArtifactsDir::new("f7-bounds");
    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    let acc_ids = seed_client_and_accounts(&store);

    let exact_ts = 1_764_500_000_i64;
    let items = vec![
        DialogItem {
            account_id: acc_ids[0].clone(),
            peer_id: 3_000_001,
            title: "项目讨论群 Before".to_string(),
            username: None,
            chat_type: ChatType::PrivateGroup,
            folders: Vec::new(),
            last_message_at: exact_ts - 1,
            last_message_preview: "before".to_string(),
            unread_count: 0,
            synced_at: exact_ts,
        },
        DialogItem {
            account_id: acc_ids[0].clone(),
            peer_id: 3_000_002,
            title: "项目讨论群 Exact".to_string(),
            username: None,
            chat_type: ChatType::PrivateGroup,
            folders: Vec::new(),
            last_message_at: exact_ts,
            last_message_preview: "exact".to_string(),
            unread_count: 0,
            synced_at: exact_ts,
        },
        DialogItem {
            account_id: acc_ids[0].clone(),
            peer_id: 3_000_003,
            title: "项目讨论群 After".to_string(),
            username: None,
            chat_type: ChatType::PrivateGroup,
            folders: Vec::new(),
            last_message_at: exact_ts + 1,
            last_message_preview: "after".to_string(),
            unread_count: 0,
            synced_at: exact_ts,
        },
        DialogItem {
            account_id: acc_ids[0].clone(),
            peer_id: 3_000_004,
            title: "日常备忘 Zero".to_string(),
            username: None,
            chat_type: ChatType::DirectMessage,
            folders: Vec::new(),
            last_message_at: 0,
            last_message_preview: "zero".to_string(),
            unread_count: 0,
            synced_at: exact_ts,
        },
    ];
    store
        .replace_account_dialogs(&acc_ids[0], &items)
        .expect("insert boundary dialogs");

    let exact_hits = store
        .query_dialogs(&DialogQueryFilter {
            start_ts: Some(exact_ts),
            end_ts: Some(exact_ts),
            ..Default::default()
        })
        .expect("query exact_ts");
    assert_eq!(exact_hits.len(), 1);
    assert_eq!(exact_hits[0].peer_id, 3_000_002);

    let zero_inclusive = store
        .query_dialogs(&DialogQueryFilter {
            start_ts: Some(0),
            end_ts: Some(10),
            ..Default::default()
        })
        .expect("query [0, 10]");
    assert_eq!(zero_inclusive.len(), 1);
    assert_eq!(zero_inclusive[0].peer_id, 3_000_004);
    assert_eq!(zero_inclusive[0].last_message_at, 0);

    let zero_excluded = store
        .query_dialogs(&DialogQueryFilter {
            start_ts: Some(1),
            end_ts: Some(10),
            ..Default::default()
        })
        .expect("query [1, 10]");
    assert!(zero_excluded.is_empty());
}

#[test]
fn e2e_f3_schema_has_zero_secret_columns_on_disk() {
    let dir = TempArtifactsDir::new("f3-schema");
    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    drop(store);

    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open on-disk app.db readonly");
    let mut table_stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .expect("query sqlite_master tables");
    let tables = table_stmt
        .query_map([], |row| row.get::<_, String>(0))
        .expect("map tables")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect table names");

    assert!(!tables.is_empty(), "on-disk app.db must contain tables");
    let forbidden = ["auth_key", "passcode", "password", "secret_key", "private_key"];
    for table in &tables {
        let escaped = table.replace('"', "\"\"");
        let pragma = format!("PRAGMA table_info(\"{escaped}\");");
        let mut col_stmt = conn.prepare(&pragma).expect("prepare PRAGMA table_info");
        let cols = col_stmt
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query table_info")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect column names");
        assert!(!cols.is_empty(), "table {table} must have columns");
        for col in cols {
            let lower = col.to_lowercase();
            for pat in forbidden {
                assert!(
                    !lower.contains(pat),
                    "forbidden column {col} found in table {table}"
                );
            }
        }
    }
}

#[test]
fn e2e_f3_invalid_passcode_ui_error() {
    let ui_err = UiError::from(AppError::InvalidPasscode {
        client_id: "c1".to_string(),
    });
    assert_eq!(ui_err.code, "invalid_passcode");
    assert!(ui_err.retryable);
    assert_eq!(ui_err.detail.as_deref(), Some("client_id=c1"));
}

#[test]
fn e2e_f2_models_ipc_serialization_contract() {
    let acc = AccountSlot {
        id: "acc_1001".to_string(),
        client_id: "client_alpha".to_string(),
        slot_index: 0,
        user_id: 100_001_001,
        dc_id: 5,
        display_name: Some("Alice".to_string()),
        username: Some("alice_dev".to_string()),
        phone_masked: Some("+1000***0001".to_string()),
        last_synced_at: Some(1_764_547_200),
    };
    let client = ClientWithAccounts {
        id: "client_alpha".to_string(),
        display_name: "桌面客户端 Alpha".to_string(),
        tdata_path: "D:\\synthetic\\portable_alpha\\tdata".to_string(),
        exe_path: Some("D:\\synthetic\\portable_alpha\\Telegram.exe".to_string()),
        launch_args: vec!["-workdir".to_string(), "D:\\synthetic\\portable_alpha".to_string()],
        proxy: ProxyConfig {
            mode: ProxyMode::System,
            custom_url: None,
        },
        auto_restart_client: true,
        running_pid: None,
        passcode_locked: false,
        passcode_unlocked: false,
        accounts: vec![acc],
    };

    let json = serde_json::to_string(&client).expect("serialize ClientWithAccounts");
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse serialized json");

    assert!(parsed.get("proxy").is_some());
    assert_eq!(parsed["proxy"]["mode"], "system");
    assert_eq!(parsed["accounts"][0]["slot_index"], 0);
    assert_eq!(parsed["accounts"][0]["dc_id"], 5);
    assert!(!json.contains("auth_key"));
    assert!(!json.contains("\"passcode\""));
}

struct ChildKillGuard(Option<std::process::Child>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct TargetedKillWindowCloser {
    target_pid: u32,
    child: std::sync::Mutex<Option<ChildKillGuard>>,
    inner: tg_archive_lib::discovery::Win32WindowCloser,
}

impl tg_archive_lib::discovery::WindowCloser for TargetedKillWindowCloser {
    fn send_wm_close(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
        let mut count = 0usize;
        if pids.contains(&self.target_pid)
            && let Some(guard) = self
                .child
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
        {
            drop(guard);
            count += 1;
        }
        Ok(count)
    }

    fn send_end_session(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
        self.send_wm_close(pids)
    }

    fn is_pid_alive(&self, pid: u32) -> bool {
        self.inner.is_pid_alive(pid)
    }
}

#[tokio::test]
async fn e2e_f5_process_guard_pid_isolation_and_raii_relaunch() {
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::Duration;
    use tg_archive_lib::discovery::{
        AcquireOptions, ProcessGuard, ProcessGuardConfig, ProcessInspector, StdProcessLauncher,
        SysinfoProcessInspector, Win32WindowCloser, WindowCloser, canonical_tdata_key,
        resolve_process_candidate,
    };
    use tokio_util::sync::CancellationToken;

    let dir = TempArtifactsDir::new("f5-guard");
    let dir_a = dir.path().join("client_a");
    let tdata_a = dir_a.join("tdata");
    let dir_b = dir.path().join("client_b");
    let tdata_b = dir_b.join("tdata");
    fs::create_dir_all(&tdata_a).expect("create tdata_a");
    fs::create_dir_all(&tdata_b).expect("create tdata_b");
    fs::write(tdata_a.join("key_datas"), b"synth-a").expect("write key_datas a");
    fs::write(tdata_b.join("key_datas"), b"synth-b").expect("write key_datas b");

    let marker_a = dir.path().join("child_a_ready.txt");
    let marker_b = dir.path().join("child_b_ready.txt");
    let relaunch_out = dir.path().join("child_a_relaunched.txt");
    let dir_a_str = dir_a.to_string_lossy().into_owned();
    let dir_b_str = dir_b.to_string_lossy().into_owned();

    let script_a = format!(
        "& {{ param([Parameter(ValueFromRemainingArguments=$true)]$r); if (Test-Path '{}') {{ ($r -join '|') | Set-Content -Path '{}' }} else {{ 'ready' | Set-Content -Path '{}'; Start-Sleep -Seconds 45 }} }}",
        marker_a.display(),
        relaunch_out.display(),
        marker_a.display()
    );
    let script_b = format!(
        "& {{ param([Parameter(ValueFromRemainingArguments=$true)]$r); 'ready' | Set-Content -Path '{}'; Start-Sleep -Seconds 45 }}",
        marker_b.display()
    );

    let child_a = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script_a,
            "-workdir",
            &dir_a_str,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dummy client A");
    let pid_a = child_a.id();
    let guard_a = ChildKillGuard(Some(child_a));

    let child_b = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script_b,
            "-workdir",
            &dir_b_str,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dummy client B");
    let pid_b = child_b.id();
    let guard_b = ChildKillGuard(Some(child_b));

    let inspector = SysinfoProcessInspector;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen_a = false;
    let mut seen_b = false;
    while Instant::now() < deadline {
        if marker_a.is_file() && marker_b.is_file() {
            let procs = inspector.list_running().expect("list running");
            for p in procs {
                if p.pid == pid_a
                    && let Some(res) = resolve_process_candidate(&p, None)
                    && canonical_tdata_key(&res.tdata_path) == canonical_tdata_key(&tdata_a)
                {
                    seen_a = true;
                }
                if p.pid == pid_b
                    && let Some(res) = resolve_process_candidate(&p, None)
                    && canonical_tdata_key(&res.tdata_path) == canonical_tdata_key(&tdata_b)
                {
                    seen_b = true;
                }
            }
            if seen_a && seen_b {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        seen_a && seen_b,
        "SysinfoProcessInspector must detect both client A ({seen_a}) and client B ({seen_b})"
    );

    let confirm_guard = ProcessGuard::with_deps(
        Arc::new(SysinfoProcessInspector),
        Arc::new(Win32WindowCloser),
        Arc::new(StdProcessLauncher),
        ProcessGuardConfig::default(),
    );
    let confirm_err = confirm_guard
        .acquire(
            AcquireOptions {
                client_id: "client_a".to_string(),
                tdata_path: tdata_a.clone(),
                auto_restart: false,
                force_close: false,
                fallback_exe_path: None,
                fallback_launch_args: Vec::new(),
                appdata_dir: None,
            },
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("running client A without auto_restart/force_close must ask confirmation");
    match confirm_err {
        AppError::ClientRunningConfirmationRequired { client_id, pids } => {
            assert_eq!(client_id, "client_a");
            assert_eq!(pids, vec![pid_a], "must isolate only client A PID");
            assert!(!pids.contains(&pid_b), "must never include client B PID");
        }
        other => panic!("unexpected error variant: {other:?}"),
    }

    let closer = Win32WindowCloser;
    assert!(closer.is_pid_alive(pid_a));
    assert!(closer.is_pid_alive(pid_b));

    let targeted_closer = Arc::new(TargetedKillWindowCloser {
        target_pid: pid_a,
        child: std::sync::Mutex::new(Some(guard_a)),
        inner: Win32WindowCloser,
    });
    let relaunch_guard = ProcessGuard::with_deps(
        Arc::new(SysinfoProcessInspector),
        targeted_closer,
        Arc::new(StdProcessLauncher),
        ProcessGuardConfig {
            wm_close_timeout: Duration::from_millis(1_500),
            end_session_timeout: Duration::from_millis(500),
            poll_interval: Duration::from_millis(25),
            tcp_drain_delay: Duration::from_millis(30),
        },
    );

    {
        let lease = relaunch_guard
            .acquire(
                AcquireOptions {
                    client_id: "client_a".to_string(),
                    tdata_path: tdata_a,
                    auto_restart: true,
                    force_close: false,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                CancellationToken::new(),
            )
            .await
            .expect("acquire with auto_restart=true");
        assert!(lease.was_client_closed());
        assert!(!closer.is_pid_alive(pid_a), "client A must have exited");
        assert!(closer.is_pid_alive(pid_b), "client B must remain untouched");
        assert!(
            !relaunch_out.exists(),
            "relaunch must happen only when lease drops"
        );
    }

    let relaunch_deadline = Instant::now() + Duration::from_secs(20);
    let mut relaunched_text = String::new();
    while Instant::now() < relaunch_deadline {
        if relaunch_out.is_file()
            && let Ok(text) = fs::read_to_string(&relaunch_out)
            && !text.trim().is_empty()
        {
            relaunched_text = text;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        relaunched_text.contains("-workdir"),
        "relaunch must preserve -workdir flag, got {relaunched_text:?}"
    );
    assert!(
        relaunched_text.contains(&dir_a_str),
        "relaunch must preserve launch_args containing {dir_a_str}, got {relaunched_text:?}"
    );
    assert!(
        closer.is_pid_alive(pid_b),
        "client B must still be running after client A relaunch"
    );
    drop(guard_b);
}

struct MockSystemProxyReader {
    wininet: Option<tg_archive_lib::telegram::proxy::RawSystemProxySettings>,
}

impl tg_archive_lib::telegram::proxy::SystemProxyReader for MockSystemProxyReader {
    fn read_wininet_registry(
        &self,
    ) -> tg_archive_lib::error::AppResult<Option<tg_archive_lib::telegram::proxy::RawSystemProxySettings>>
    {
        Ok(self.wininet.clone())
    }

    fn read_winhttp_ie_config(
        &self,
    ) -> tg_archive_lib::error::AppResult<Option<tg_archive_lib::telegram::proxy::RawSystemProxySettings>>
    {
        Ok(None)
    }

    fn read_env_proxy(&self) -> Option<String> {
        None
    }

    fn resolve_pac_directive(
        &self,
        _auto_config_url: Option<&str>,
        _auto_detect: bool,
        _target_url: &str,
    ) -> tg_archive_lib::error::AppResult<Option<String>> {
        Ok(None)
    }
}

#[tokio::test]
async fn e2e_f6_proxy_direct_and_socks5_resolution() {
    use std::sync::Arc;
    use tg_archive_lib::telegram::proxy::{RawSystemProxySettings, resolve_proxy_with_reader};
    use tokio_util::sync::CancellationToken;

    let cancel = CancellationToken::new();
    let empty_reader = Arc::new(MockSystemProxyReader { wininet: None });

    let direct = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::Direct,
            custom_url: None,
        },
        empty_reader.clone(),
        &cancel,
    )
    .await
    .expect("resolve direct proxy");
    assert!(direct.proxy_url.is_none());
    assert!(direct.relay_guard.is_none());
    assert_eq!(direct.effective_label, "direct");

    let custom_socks = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::Custom,
            custom_url: Some("socks5://alice:secret_pw@127.0.0.1:1080".to_string()),
        },
        empty_reader.clone(),
        &cancel,
    )
    .await
    .expect("resolve custom socks5");
    assert_eq!(
        custom_socks.proxy_url.as_deref(),
        Some("socks5://alice:secret_pw@127.0.0.1:1080")
    );
    assert!(custom_socks.relay_guard.is_none());
    assert_eq!(custom_socks.effective_label, "socks5://127.0.0.1:1080");
    assert!(!custom_socks.effective_label.contains("secret_pw"));
    assert!(!custom_socks.effective_label.contains("alice"));

    let sys_reader = Arc::new(MockSystemProxyReader {
        wininet: Some(RawSystemProxySettings {
            proxy_enable: true,
            proxy_server: Some("http=127.0.0.1:7890;socks=127.0.0.1:7891".to_string()),
            proxy_override: None,
            auto_config_url: None,
            auto_detect: false,
        }),
    });
    let sys_socks = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::System,
            custom_url: None,
        },
        sys_reader,
        &cancel,
    )
    .await
    .expect("resolve system socks5");
    assert_eq!(
        sys_socks.proxy_url.as_deref(),
        Some("socks5://127.0.0.1:7891")
    );
    assert!(sys_socks.relay_guard.is_none());
    assert_eq!(sys_socks.effective_label, "socks5://127.0.0.1:7891");

    let disabled_reader = Arc::new(MockSystemProxyReader {
        wininet: Some(RawSystemProxySettings {
            proxy_enable: false,
            proxy_server: Some("127.0.0.1:7890".to_string()),
            proxy_override: None,
            auto_config_url: None,
            auto_detect: false,
        }),
    });
    let disabled_sys = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::System,
            custom_url: None,
        },
        disabled_reader,
        &cancel,
    )
    .await
    .expect("resolve disabled system proxy");
    assert!(disabled_sys.proxy_url.is_none());
    assert!(disabled_sys.relay_guard.is_none());
    assert_eq!(disabled_sys.effective_label, "direct");
}

fn encode_base64_basic(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[tokio::test]
async fn e2e_f6_loopback_socks5_to_http_connect_relay_roundtrip() {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use tg_archive_lib::telegram::proxy::resolve_proxy_with_reader;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_util::sync::CancellationToken;

    let echo_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind echo listener");
    let echo_addr = echo_listener.local_addr().expect("echo addr");
    let echo_task = tokio::spawn(async move {
        while let Ok((mut sock, _)) = echo_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 || sock.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let expected_auth = format!(
        "Basic {}",
        encode_base64_basic(b"proxy_u:proxy_p")
    );
    let http_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind http connect proxy");
    let http_addr = http_listener.local_addr().expect("http proxy addr");
    let http_task = tokio::spawn(async move {
        while let Ok((mut client, _)) = http_listener.accept().await {
            let auth = expected_auth.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                let header_end = loop {
                    let n = match client.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };
                let headers = String::from_utf8_lossy(&buf[..header_end]);
                let mut lines = headers.lines();
                let request_line = lines.next().unwrap_or("");
                let target = request_line.split_whitespace().nth(1).unwrap_or("");
                let has_auth = lines.any(|l| {
                    let lower = l.to_ascii_lowercase();
                    lower.starts_with("proxy-authorization:")
                        && l.split_once(':').is_some_and(|(_, v)| v.trim() == auth)
                });
                if !has_auth {
                    let _ = client
                        .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let Ok(mut upstream) = TcpStream::connect(target).await else {
                    let _ = client
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                let leftover = &buf[header_end + 4..];
                if !leftover.is_empty() && upstream.write_all(leftover).await.is_err() {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });

    let cancel = CancellationToken::new();
    let reader = Arc::new(MockSystemProxyReader { wininet: None });
    let resolved = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::Custom,
            custom_url: Some(format!("http://proxy_u:proxy_p@{http_addr}")),
        },
        reader,
        &cancel,
    )
    .await
    .expect("resolve http connect via loopback relay");

    assert_eq!(resolved.effective_label, format!("http://{http_addr}"));
    let guard = resolved
        .relay_guard
        .as_ref()
        .expect("http connect must spawn loopback relay_guard");
    let relay_addr = guard.local_addr();
    let proxy_url = resolved.proxy_url.as_deref().expect("relay proxy_url");
    let rest = proxy_url
        .strip_prefix("socks5://")
        .expect("relay URL must use socks5://");
    let (userinfo, hostport) = rest.split_once('@').expect("relay URL must carry auth");
    let (relay_user, relay_pass) = userinfo.split_once(':').expect("user:pass");
    let parsed_addr: SocketAddr = hostport.parse().expect("valid loopback SocketAddr");
    assert_eq!(parsed_addr, relay_addr);

    // (a) Wrong SOCKS5 credentials must be rejected
    {
        let mut bad_sock = TcpStream::connect(relay_addr)
            .await
            .expect("connect to relay for bad auth");
        bad_sock
            .write_all(&[0x05, 0x01, 0x02])
            .await
            .expect("send greeting");
        let mut greet_resp = [0u8; 2];
        bad_sock
            .read_exact(&mut greet_resp)
            .await
            .expect("read greeting resp");
        assert_eq!(greet_resp, [0x05, 0x02]);

        let mut auth_req = vec![0x01, 5];
        auth_req.extend_from_slice(b"wrong");
        auth_req.push(5);
        auth_req.extend_from_slice(b"creds");
        bad_sock.write_all(&auth_req).await.expect("send bad auth");
        let mut auth_resp = [0u8; 2];
        bad_sock
            .read_exact(&mut auth_resp)
            .await
            .expect("read auth fail resp");
        assert_eq!(auth_resp[0], 0x01);
        assert_ne!(auth_resp[1], 0x00, "wrong credentials must be rejected");
    }

    // (b) Valid SOCKS5 credentials tunnel payload through HTTP CONNECT -> echo server
    {
        let mut ok_sock = TcpStream::connect(relay_addr)
            .await
            .expect("connect to relay for valid auth");
        ok_sock
            .write_all(&[0x05, 0x01, 0x02])
            .await
            .expect("send greeting");
        let mut greet_resp = [0u8; 2];
        ok_sock
            .read_exact(&mut greet_resp)
            .await
            .expect("read greeting resp");
        assert_eq!(greet_resp, [0x05, 0x02]);

        let u_bytes = relay_user.as_bytes();
        let p_bytes = relay_pass.as_bytes();
        let mut auth_req = Vec::with_capacity(3 + u_bytes.len() + p_bytes.len());
        auth_req.push(0x01);
        auth_req.push(u_bytes.len() as u8);
        auth_req.extend_from_slice(u_bytes);
        auth_req.push(p_bytes.len() as u8);
        auth_req.extend_from_slice(p_bytes);
        ok_sock.write_all(&auth_req).await.expect("send valid auth");
        let mut auth_resp = [0u8; 2];
        ok_sock
            .read_exact(&mut auth_resp)
            .await
            .expect("read auth ok resp");
        assert_eq!(auth_resp, [0x01, 0x00]);

        let std::net::IpAddr::V4(v4) = echo_addr.ip() else {
            panic!("expected IPv4 echo addr");
        };
        let port_be = echo_addr.port().to_be_bytes();
        let mut conn_req = vec![0x05, 0x01, 0x00, 0x01];
        conn_req.extend_from_slice(&v4.octets());
        conn_req.extend_from_slice(&port_be);
        ok_sock.write_all(&conn_req).await.expect("send CONNECT");

        let mut conn_resp = [0u8; 10];
        ok_sock
            .read_exact(&mut conn_resp)
            .await
            .expect("read CONNECT resp");
        assert_eq!(conn_resp[0], 0x05);
        assert_eq!(conn_resp[1], 0x00);

        let payload = b"hello-socks5-http-connect-relay";
        ok_sock.write_all(payload).await.expect("write echo payload");
        let mut echoed = vec![0u8; payload.len()];
        ok_sock.read_exact(&mut echoed).await.expect("read echo");
        assert_eq!(&echoed, payload);
    }

    drop(resolved);
    http_task.abort();
    echo_task.abort();
}

#[test]
fn e2e_f7_active_filter_pruning_and_folder_rules() {
    use grammers_tl_types as tl;
    use tg_archive_lib::telegram::active_filter::{
        DialogMetadataForFolder, FolderSpec, PruningDecision, classify_dialog_stage,
        classify_dialog_stage_opt, compute_boundary_probe_offset_date, deduplicate_dialogs_by_peer,
        evaluate_boundary_probe, evaluate_boundary_probe_opt, mask_phone_number,
        match_dialog_folders,
    };

    let start = 1_764_500_000_i64;
    let end = 1_764_600_000_i64;

    assert_eq!(classify_dialog_stage(0, start, end), PruningDecision::Exclude);
    assert_eq!(
        classify_dialog_stage(start - 1, start, end),
        PruningDecision::Exclude
    );
    assert_eq!(
        classify_dialog_stage(start, start, end),
        PruningDecision::Include
    );
    assert_eq!(
        classify_dialog_stage(end, start, end),
        PruningDecision::Include
    );
    assert_eq!(
        classify_dialog_stage(end + 1, start, end),
        PruningDecision::ProbeBoundary
    );

    assert!(classify_dialog_stage_opt(start, Some(end + 1), Some(end)).is_err());
    assert_eq!(
        classify_dialog_stage_opt(end + 1, None, Some(end)).expect("unbounded start"),
        PruningDecision::ProbeBoundary
    );

    assert_eq!(compute_boundary_probe_offset_date(-5), None);
    assert_eq!(compute_boundary_probe_offset_date(end), Some((end + 1) as i32));
    assert!(!evaluate_boundary_probe(&[end + 10], start, end));
    assert!(evaluate_boundary_probe(&[start, end + 10], start, end));
    assert!(evaluate_boundary_probe_opt(&[start], Some(start), None));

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
        title: tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
            text: "常用群组".to_string(),
            entities: Vec::new(),
        }),
        emoticon: None,
        color: None,
        pinned_peers: vec![tl::enums::InputPeer::User(tl::types::InputPeerUser {
            user_id: 100_003,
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
    let spec = FolderSpec::from_tl(&filter, 999_001).expect("FolderSpec::from_tl");
    assert_eq!(spec.title, "常用群组");

    let cases = [
        (
            DialogMetadataForFolder {
                peer_id: 100_001,
                chat_type: ChatType::DirectMessage,
                is_contact: true,
                is_bot: false,
                is_muted: false,
                is_read: false,
                is_archived: false,
            },
            vec!["常用群组"],
        ),
        (
            DialogMetadataForFolder {
                peer_id: 100_002,
                chat_type: ChatType::DirectMessage,
                is_contact: false,
                is_bot: false,
                is_muted: false,
                is_read: false,
                is_archived: false,
            },
            vec![],
        ),
        (
            DialogMetadataForFolder {
                peer_id: 100_003,
                chat_type: ChatType::DirectMessage,
                is_contact: false,
                is_bot: true,
                is_muted: true,
                is_read: true,
                is_archived: true,
            },
            vec!["常用群组"],
        ),
        (
            DialogMetadataForFolder {
                peer_id: -555_001,
                chat_type: ChatType::BasicGroup,
                is_contact: false,
                is_bot: false,
                is_muted: false,
                is_read: false,
                is_archived: false,
            },
            vec!["常用群组"],
        ),
        (
            DialogMetadataForFolder {
                peer_id: -1_000_000_777_001,
                chat_type: ChatType::PrivateGroup,
                is_contact: false,
                is_bot: false,
                is_muted: false,
                is_read: false,
                is_archived: false,
            },
            vec!["常用群组"],
        ),
        (
            DialogMetadataForFolder {
                peer_id: -1_000_000_777_002,
                chat_type: ChatType::Supergroup,
                is_contact: false,
                is_bot: false,
                is_muted: false,
                is_read: false,
                is_archived: false,
            },
            vec![],
        ),
        (
            DialogMetadataForFolder {
                peer_id: -1_000_000_777_003,
                chat_type: ChatType::Channel,
                is_contact: false,
                is_bot: false,
                is_muted: true,
                is_read: true,
                is_archived: true,
            },
            vec!["常用群组"],
        ),
    ];
    for (meta, expected) in cases {
        let expected_strings: Vec<String> = expected.into_iter().map(str::to_string).collect();
        assert_eq!(match_dialog_folders(std::slice::from_ref(&spec), &meta), expected_strings);
    }

    let d1 = DialogItem {
        account_id: "acc_1001".to_string(),
        peer_id: -1001,
        title: "项目讨论群".to_string(),
        username: None,
        chat_type: ChatType::PrivateGroup,
        folders: vec!["常用群组".to_string()],
        last_message_at: start + 100,
        last_message_preview: "old".to_string(),
        unread_count: 1,
        synced_at: start + 100,
    };
    let d2 = DialogItem {
        account_id: "acc_1001".to_string(),
        peer_id: -1001,
        title: "项目讨论群 (新)".to_string(),
        username: None,
        chat_type: ChatType::PrivateGroup,
        folders: vec!["项目归档".to_string(), "常用群组".to_string()],
        last_message_at: start + 200,
        last_message_preview: "new".to_string(),
        unread_count: 4,
        synced_at: start + 200,
    };
    let deduped = deduplicate_dialogs_by_peer(vec![d1, d2]);
    assert_eq!(deduped.len(), 1);
    assert_eq!(deduped[0].title, "项目讨论群 (新)");
    assert_eq!(deduped[0].unread_count, 4);
    assert_eq!(
        deduped[0].folders,
        vec!["常用群组".to_string(), "项目归档".to_string()]
    );

    assert_eq!(
        mask_phone_number("+14155550199").as_deref(),
        Some("+1415***0199")
    );
    assert_eq!(mask_phone_number("   "), None);
}

// ---------------- Tier 2 BVA Probes (F2 - F7) ----------------

const TDATA_MAGIC: [u8; 4] = *b"TDF$";

fn tdata_write_qbytearray(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn tdata_wrap_tdf(version: u32, payload: &[u8]) -> Vec<u8> {
    use md5::{Digest as _, Md5};
    let data_size = payload.len() as u32;
    let mut hasher = Md5::new();
    hasher.update(payload);
    hasher.update(data_size.to_le_bytes());
    hasher.update(version.to_le_bytes());
    hasher.update(TDATA_MAGIC);
    let digest: [u8; 16] = hasher.finalize().into();

    let mut out = Vec::with_capacity(8 + payload.len() + 16);
    out.extend_from_slice(&TDATA_MAGIC);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&digest);
    out
}

fn tdata_sha1_slices(parts: &[&[u8]]) -> [u8; 20] {
    use sha1::{Digest as _, Sha1};
    let mut hasher = Sha1::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

fn tdata_prepare_aes_oldmtp(auth_key: &[u8; 256], msg_key: &[u8; 16]) -> ([u8; 32], [u8; 32]) {
    let sha1_a = tdata_sha1_slices(&[msg_key, &auth_key[8..40]]);
    let sha1_b = tdata_sha1_slices(&[&auth_key[40..56], msg_key, &auth_key[56..72]]);
    let sha1_c = tdata_sha1_slices(&[&auth_key[72..104], msg_key]);
    let sha1_d = tdata_sha1_slices(&[msg_key, &auth_key[104..136]]);

    let mut aes_key = [0u8; 32];
    aes_key[0..8].copy_from_slice(&sha1_a[0..8]);
    aes_key[8..20].copy_from_slice(&sha1_b[8..20]);
    aes_key[20..32].copy_from_slice(&sha1_c[4..16]);

    let mut aes_iv = [0u8; 32];
    aes_iv[0..12].copy_from_slice(&sha1_a[8..20]);
    aes_iv[12..20].copy_from_slice(&sha1_b[0..8]);
    aes_iv[20..24].copy_from_slice(&sha1_c[16..20]);
    aes_iv[24..32].copy_from_slice(&sha1_d[0..8]);

    (aes_key, aes_iv)
}

fn tdata_encrypt_local(plaintext: &[u8], key: &[u8; 256]) -> Vec<u8> {
    use grammers_crypto::aes::ige_encrypt;
    use sha1::{Digest as _, Sha1};
    let original_len = (4 + plaintext.len()) as u32;
    let mut buf = Vec::with_capacity(4 + plaintext.len() + 16);
    buf.extend_from_slice(&original_len.to_le_bytes());
    buf.extend_from_slice(plaintext);
    while !buf.len().is_multiple_of(16) {
        buf.push(0xAA);
    }

    let mut sha1 = Sha1::new();
    sha1.update(&buf);
    let digest: [u8; 20] = sha1.finalize().into();
    let mut msg_key = [0u8; 16];
    msg_key.copy_from_slice(&digest[..16]);

    let (aes_key, aes_iv) = tdata_prepare_aes_oldmtp(key, &msg_key);
    ige_encrypt(&mut buf, &aes_key, &aes_iv);

    let mut out = Vec::with_capacity(16 + buf.len());
    out.extend_from_slice(&msg_key);
    out.extend_from_slice(&buf);
    out
}

fn tdata_derive_local_key(salt: &[u8], passcode: &[u8]) -> [u8; 256] {
    use pbkdf2::pbkdf2_hmac;
    use sha2::{Digest as _, Sha512};
    let mut hasher = Sha512::new();
    hasher.update(salt);
    hasher.update(passcode);
    hasher.update(salt);
    let hash_key = hasher.finalize();

    let iterations = if passcode.is_empty() { 1 } else { 100_000 };
    let mut out = [0u8; 256];
    pbkdf2_hmac::<Sha512>(&hash_key, salt, iterations, &mut out);
    out
}

fn tdata_mtp_file_part(data_name: &str) -> String {
    use md5::{Digest as _, Md5};
    let mut hasher = Md5::new();
    hasher.update(data_name.as_bytes());
    let digest: [u8; 16] = hasher.finalize().into();
    let mut val = u64::from_le_bytes(digest[..8].try_into().expect("8 bytes"));
    let mut out = String::with_capacity(16);
    for _ in 0..16 {
        let nibble = (val & 0x0F) as u32;
        out.push(
            char::from_digit(nibble, 16)
                .unwrap_or('0')
                .to_ascii_uppercase(),
        );
        val >>= 4;
    }
    out
}

fn write_synthetic_tdata(dir: &Path, passcode: &str, accounts: &[(i32, i32, i64, [u8; 256])]) {
    fs::create_dir_all(dir).expect("create tdata dir");
    let salt: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3));
    let local_key: [u8; 256] =
        std::array::from_fn(|i| (i as u8).wrapping_mul(13).wrapping_add(5));

    let passcode_key = tdata_derive_local_key(&salt, passcode.as_bytes());
    let key_encrypted = tdata_encrypt_local(&local_key, &passcode_key);

    let mut info_plain = Vec::new();
    info_plain.extend_from_slice(&(accounts.len() as i32).to_be_bytes());
    for &(slot_index, _, _, _) in accounts {
        info_plain.extend_from_slice(&slot_index.to_be_bytes());
    }
    let info_encrypted = tdata_encrypt_local(&info_plain, &local_key);

    let mut key_payload = Vec::new();
    tdata_write_qbytearray(&mut key_payload, &salt);
    tdata_write_qbytearray(&mut key_payload, &key_encrypted);
    tdata_write_qbytearray(&mut key_payload, &info_encrypted);

    let key_tdf = tdata_wrap_tdf(6_004_001, &key_payload);
    fs::write(dir.join("key_datas"), key_tdf).expect("write key_datas");

    for &(slot_index, dc_id, user_id, auth_key) in accounts {
        let mut auth_serialized = Vec::new();
        auth_serialized.extend_from_slice(&(-1i32).to_be_bytes());
        auth_serialized.extend_from_slice(&(-1i32).to_be_bytes());
        auth_serialized.extend_from_slice(&user_id.to_be_bytes());
        auth_serialized.extend_from_slice(&dc_id.to_be_bytes());
        auth_serialized.extend_from_slice(&1i32.to_be_bytes());
        auth_serialized.extend_from_slice(&dc_id.to_be_bytes());
        auth_serialized.extend_from_slice(&auth_key);

        let mut mtp_plain = Vec::new();
        mtp_plain.extend_from_slice(&0x4Bi32.to_be_bytes());
        tdata_write_qbytearray(&mut mtp_plain, &auth_serialized);

        let encrypted_mtp = tdata_encrypt_local(&mtp_plain, &local_key);
        let mut mtp_payload = Vec::new();
        tdata_write_qbytearray(&mut mtp_payload, &encrypted_mtp);
        let mtp_tdf = tdata_wrap_tdf(6_004_001, &mtp_payload);

        let data_name = if slot_index > 0 {
            format!("data#{}", slot_index + 1)
        } else {
            "data".to_string()
        };
        let file_part = tdata_mtp_file_part(&data_name);
        fs::write(dir.join(format!("{file_part}s")), mtp_tdf).expect("write mtp slot file");
    }
}

#[test]
fn e2e_f2_zero_account_tdata_returns_no_accounts() {
    use tg_archive_lib::telegram::tdata_bridge::{inspect_tdata, load_tdata_sessions};

    let dir = TempArtifactsDir::new("f2-zero-acc");
    let zero_dir = dir.path().join("zero_tdata");
    write_synthetic_tdata(&zero_dir, "", &[]);

    let err = inspect_tdata("c_zero", &zero_dir, None).unwrap_err();
    assert!(
        matches!(err, AppError::NoAccounts(ref cid) if cid == "c_zero"),
        "expected AppError::NoAccounts, got {err:?}"
    );
    let ui_err = UiError::from(err);
    assert_eq!(ui_err.code, "no_accounts");
    assert!(!ui_err.retryable);

    let load_err = load_tdata_sessions("c_zero", &zero_dir, None).unwrap_err();
    assert!(matches!(load_err, AppError::NoAccounts(ref cid) if cid == "c_zero"));

    // 1-account key_datas with missing slot file must also map to NoAccounts.
    let missing_slot_dir = dir.path().join("missing_slot_tdata");
    write_synthetic_tdata(&missing_slot_dir, "", &[(0, 2, 100_001, [0x42u8; 256])]);
    let slot_path = missing_slot_dir.join(format!("{}s", tdata_mtp_file_part("data")));
    fs::remove_file(&slot_path).expect("remove mtp slot file");
    let missing_err = inspect_tdata("c_missing_slot", &missing_slot_dir, None).unwrap_err();
    assert!(matches!(
        missing_err,
        AppError::NoAccounts(ref cid) if cid == "c_missing_slot"
    ));
}

#[test]
fn e2e_f2_truncated_key_datas_and_empty_passcode() {
    use tg_archive_lib::telegram::tdata_bridge::{TdataInspection, inspect_tdata};

    let dir = TempArtifactsDir::new("f2-trunc");

    // 1. < 24 bytes partial TDF$ header
    let short_dir = dir.path().join("short_tdata");
    fs::create_dir_all(&short_dir).expect("create short_tdata");
    fs::write(short_dir.join("key_datas"), b"TDF$").expect("write truncated TDF$");
    let short_err = inspect_tdata("c_short", &short_dir, None).unwrap_err();
    assert!(matches!(short_err, AppError::Telegram(_)));
    assert_eq!(UiError::from(short_err).code, "telegram_error");

    // 2. 24-byte TDF$ with empty payload and valid MD5
    let eof_dir = dir.path().join("eof_tdata");
    fs::create_dir_all(&eof_dir).expect("create eof_tdata");
    fs::write(eof_dir.join("key_datas"), tdata_wrap_tdf(6_004_001, &[]))
        .expect("write empty-payload TDF$");
    let eof_err = inspect_tdata("c_eof", &eof_dir, None).unwrap_err();
    assert!(matches!(eof_err, AppError::Telegram(_)));

    // 3. Locked tdata with empty passcode Some("") -> InvalidPasscode
    let locked_dir = dir.path().join("locked_tdata");
    write_synthetic_tdata(
        &locked_dir,
        "sample-pass-99",
        &[(0, 2, 100_001, [0x55u8; 256])],
    );
    assert_eq!(
        inspect_tdata("c_locked", &locked_dir, None).expect("inspect locked"),
        TdataInspection::PasscodeRequired
    );
    let empty_pass_err = inspect_tdata("c_locked", &locked_dir, Some("")).unwrap_err();
    assert!(matches!(
        empty_pass_err,
        AppError::InvalidPasscode { ref client_id } if client_id == "c_locked"
    ));
    let ui_err = UiError::from(empty_pass_err);
    assert_eq!(ui_err.code, "invalid_passcode");
    assert!(ui_err.retryable);
}

#[test]
fn e2e_f2_cjk_space_and_non_utf8_tdata_path() {
    use tg_archive_lib::telegram::tdata_bridge::{TdataInspection, inspect_tdata};

    let dir = TempArtifactsDir::new("f2-cjk-path");
    let cjk_dir = dir.path().join("桌面 测试 dir").join("tdata");
    write_synthetic_tdata(&cjk_dir, "", &[(0, 2, 100_001, [0x42u8; 256])]);

    let res = inspect_tdata("c_cjk", &cjk_dir, None).expect("inspect CJK+space tdata path");
    match res {
        TdataInspection::Unlocked {
            uses_passcode,
            accounts,
        } => {
            assert!(!uses_passcode);
            assert_eq!(accounts.len(), 1);
            assert_eq!(accounts[0].user_id, 100_001);
        }
        TdataInspection::PasscodeRequired => panic!("expected unlocked"),
    }

    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt as _;

        let raw_wide = [b't' as u16, 0xD800, b'a' as u16];
        let non_utf8 = PathBuf::from(OsString::from_wide(&raw_wide));
        assert!(non_utf8.to_str().is_none());
        let non_utf8_err = inspect_tdata("c_non_utf8", &non_utf8, None).unwrap_err();
        assert!(matches!(non_utf8_err, AppError::NotFound(_)));
    }
}

#[test]
fn e2e_f3_repeated_wrong_passcode_in_memory_only() {
    use tg_archive_lib::telegram::tdata_bridge::{PasscodeVault, TdataInspection, inspect_tdata};

    let dir = TempArtifactsDir::new("f3-mem");
    let tdata_dir = dir.path().join("locked").join("tdata");
    write_synthetic_tdata(
        &tdata_dir,
        "correct-pass-42",
        &[(0, 4, 300_003, [0xA5u8; 256])],
    );

    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    let _acc_ids = seed_client_and_accounts(&store);
    drop(store);

    let vault = PasscodeVault::new();
    for bad in ["bad-attempt-1", "bad-attempt-2", ""] {
        let err = inspect_tdata("c_vault", &tdata_dir, Some(bad)).unwrap_err();
        assert!(matches!(err, AppError::InvalidPasscode { .. }));
        assert!(!vault.contains("c_vault"));
        assert!(vault.get_passcode("c_vault").is_none());
    }

    let ok = inspect_tdata("c_vault", &tdata_dir, Some("correct-pass-42"))
        .expect("unlock with valid passcode");
    assert!(matches!(ok, TdataInspection::Unlocked { uses_passcode: true, .. }));
    vault.set_passcode("c_vault", "correct-pass-42");
    assert!(vault.contains("c_vault"));
    assert!(!format!("{vault:?}").contains("correct-pass-42"));

    let db_bytes = fs::read(&db_path).expect("read app.db bytes");
    let db_lossy = String::from_utf8_lossy(&db_bytes);
    assert!(!db_lossy.contains("correct-pass-42"));
    assert!(!db_lossy.contains("bad-attempt-1"));
}

#[test]
fn e2e_f4_broken_lnk_skipped_in_scan() {
    use tg_archive_lib::discovery::{DiscoveryConfig, scan_clients};
    use tg_archive_lib::telegram::tdata_bridge::PasscodeVault;

    let dir = TempArtifactsDir::new("f4-broken-lnk");
    let shortcut_dir = dir.path().join("shortcuts");
    fs::create_dir_all(&shortcut_dir).expect("create shortcuts dir");
    fs::write(shortcut_dir.join("broken.lnk"), b"MALFORMED_LNK_DATA_00").expect("write broken.lnk");
    fs::write(shortcut_dir.join("empty.lnk"), b"").expect("write empty.lnk");

    let valid_tdata = dir.path().join("PortableClient").join("tdata");
    write_synthetic_tdata(&valid_tdata, "", &[(0, 2, 100_001, [0x42u8; 256])]);

    let cfg = DiscoveryConfig {
        include_running_processes: false,
        override_processes: None,
        appdata_dir: None,
        shortcut_dirs: vec![shortcut_dir],
        scan_roots: vec![dir.path().to_path_buf()],
    };
    let clients =
        scan_clients(&cfg, &PasscodeVault::new(), &[]).expect("scan with broken .lnk");
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].accounts.len(), 1);
    assert_eq!(clients[0].accounts[0].user_id, 100_001);
}

#[tokio::test]
async fn e2e_f5_missing_exe_path_handling() {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tg_archive_lib::discovery::{
        AcquireOptions, DiscoveryProcessInfo, ProcessGuard, ProcessGuardConfig, ProcessInspector,
        ProcessLauncher, RelaunchSpec, WindowCloser,
    };
    use tokio_util::sync::CancellationToken;

    struct VecInspector(Vec<DiscoveryProcessInfo>);
    impl ProcessInspector for VecInspector {
        fn list_running(&self) -> tg_archive_lib::error::AppResult<Vec<DiscoveryProcessInfo>> {
            Ok(self.0.clone())
        }
    }

    #[derive(Default)]
    struct SpyCloser {
        wm_calls: Mutex<Vec<u32>>,
    }
    impl WindowCloser for SpyCloser {
        fn send_wm_close(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
            self.wm_calls.lock().unwrap().extend_from_slice(pids);
            Ok(pids.len())
        }
        fn send_end_session(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
            self.send_wm_close(pids)
        }
        fn is_pid_alive(&self, _pid: u32) -> bool {
            false
        }
    }

    #[derive(Default)]
    struct SpyLauncher {
        launched: Mutex<Vec<RelaunchSpec>>,
    }
    impl ProcessLauncher for SpyLauncher {
        fn launch(&self, spec: &RelaunchSpec) -> tg_archive_lib::error::AppResult<()> {
            self.launched.lock().unwrap().push(spec.clone());
            Ok(())
        }
    }

    let dir = TempArtifactsDir::new("f5-no-exe");
    let client_dir = dir.path().join("NoExeClient");
    let tdata = client_dir.join("tdata");
    fs::create_dir_all(&tdata).expect("create tdata");
    fs::write(tdata.join("key_datas"), b"no-exe").expect("write key_datas");

    let cfg = ProcessGuardConfig {
        wm_close_timeout: Duration::from_millis(50),
        end_session_timeout: Duration::from_millis(50),
        poll_interval: Duration::from_millis(10),
        tcp_drain_delay: Duration::from_millis(10),
    };

    // 1. Idle client with fallback_exe_path: None skips relaunch cleanly without panic.
    let idle_closer = Arc::new(SpyCloser::default());
    let idle_launcher = Arc::new(SpyLauncher::default());
    let idle_guard = ProcessGuard::with_deps(
        Arc::new(VecInspector(Vec::new())),
        idle_closer.clone(),
        idle_launcher.clone(),
        cfg.clone(),
    );
    let lease = idle_guard
        .acquire(
            AcquireOptions {
                client_id: "c_idle_no_exe".to_string(),
                tdata_path: tdata.clone(),
                auto_restart: true,
                force_close: false,
                fallback_exe_path: None,
                fallback_launch_args: Vec::new(),
                appdata_dir: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("idle acquire with exe_path=None");
    assert!(!lease.was_client_closed());
    assert!(!lease.release().await.expect("release idle lease"));
    assert!(idle_closer.wm_calls.lock().unwrap().is_empty());
    assert!(idle_launcher.launched.lock().unwrap().is_empty());

    // 2. Running client without exe_path or fallback_exe_path fails safely before WM_CLOSE.
    let running_proc = DiscoveryProcessInfo {
        pid: 7777,
        name: "Telegram.exe".to_string(),
        exe_path: None,
        cmd: vec![
            "Telegram.exe".to_string(),
            "-workdir".to_string(),
            client_dir.to_string_lossy().into_owned(),
        ],
        cwd: Some(client_dir),
    };
    for (auto_restart, force_close) in [(true, false), (false, true)] {
        let closer = Arc::new(SpyCloser::default());
        let launcher = Arc::new(SpyLauncher::default());
        let guard = ProcessGuard::with_deps(
            Arc::new(VecInspector(vec![running_proc.clone()])),
            closer.clone(),
            launcher.clone(),
            cfg.clone(),
        );
        let err = guard
            .acquire(
                AcquireOptions {
                    client_id: "c_run_no_exe".to_string(),
                    tdata_path: tdata.clone(),
                    auto_restart,
                    force_close,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                CancellationToken::new(),
            )
            .await
            .err()
            .expect("running client without exe_path must fail");
        assert!(matches!(err, AppError::ProcessGuard(_)));
        assert!(closer.wm_calls.lock().unwrap().is_empty());
        assert!(launcher.launched.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn e2e_f5_concurrent_acquire_serializes() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    use tg_archive_lib::discovery::{
        AcquireOptions, DiscoveryProcessInfo, ProcessGuard, ProcessGuardConfig, ProcessInspector,
        ProcessLauncher, RelaunchSpec, WindowCloser,
    };
    use tokio_util::sync::CancellationToken;

    struct EmptyInspector;
    impl ProcessInspector for EmptyInspector {
        fn list_running(&self) -> tg_archive_lib::error::AppResult<Vec<DiscoveryProcessInfo>> {
            Ok(Vec::new())
        }
    }
    struct NoopCloser;
    impl WindowCloser for NoopCloser {
        fn send_wm_close(&self, _pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
            Ok(0)
        }
        fn send_end_session(&self, _pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
            Ok(0)
        }
        fn is_pid_alive(&self, _pid: u32) -> bool {
            false
        }
    }
    struct NoopLauncher;
    impl ProcessLauncher for NoopLauncher {
        fn launch(&self, _spec: &RelaunchSpec) -> tg_archive_lib::error::AppResult<()> {
            Ok(())
        }
    }

    let dir = TempArtifactsDir::new("f5-mutex");
    let tdata = dir.path().join("ClientMutex").join("tdata");
    fs::create_dir_all(&tdata).expect("create tdata");
    fs::write(tdata.join("key_datas"), b"mutex").expect("write key_datas");

    let guard = Arc::new(ProcessGuard::with_deps(
        Arc::new(EmptyInspector),
        Arc::new(NoopCloser),
        Arc::new(NoopLauncher),
        ProcessGuardConfig::default(),
    ));

    let lease1 = guard
        .acquire(
            AcquireOptions {
                client_id: "c_mutex".to_string(),
                tdata_path: tdata.clone(),
                auto_restart: false,
                force_close: false,
                fallback_exe_path: None,
                fallback_launch_args: Vec::new(),
                appdata_dir: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("acquire lease 1");

    let alt_path = PathBuf::from(tdata.to_string_lossy().replace('\\', "/"));
    let second_done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&second_done);
    let guard_ref = Arc::clone(&guard);
    let task2 = tokio::spawn(async move {
        let lease2 = guard_ref
            .acquire(
                AcquireOptions {
                    client_id: "c_mutex".to_string(),
                    tdata_path: alt_path,
                    auto_restart: false,
                    force_close: false,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                CancellationToken::new(),
            )
            .await
            .expect("acquire lease 2");
        flag.store(true, Ordering::SeqCst);
        drop(lease2);
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!second_done.load(Ordering::SeqCst), "second acquire must block while lease 1 held");

    drop(lease1);
    task2.await.expect("join task 2");
    assert!(second_done.load(Ordering::SeqCst), "second acquire must proceed after lease 1 drop");
}

#[tokio::test]
async fn e2e_f5_external_exit_and_lease_drop_cleanup() {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tg_archive_lib::discovery::{
        AcquireOptions, DiscoveryProcessInfo, ProcessGuard, ProcessGuardConfig, ProcessInspector,
        ProcessLauncher, RelaunchSpec, Win32WindowCloser, WindowCloser as _,
    };
    use tokio::sync::oneshot;
    use tokio_util::sync::CancellationToken;

    struct SingleProcInspector {
        proc: DiscoveryProcessInfo,
        on_list: Mutex<Option<oneshot::Sender<()>>>,
    }
    impl ProcessInspector for SingleProcInspector {
        fn list_running(&self) -> tg_archive_lib::error::AppResult<Vec<DiscoveryProcessInfo>> {
            if let Some(tx) = self
                .on_list
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                let _ = tx.send(());
            }
            Ok(vec![self.proc.clone()])
        }
    }

    struct FailingLauncher {
        attempts: AtomicUsize,
    }
    impl ProcessLauncher for FailingLauncher {
        fn launch(&self, _spec: &RelaunchSpec) -> tg_archive_lib::error::AppResult<()> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            Err(AppError::ProcessGuard("simulated launch error".to_string()))
        }
    }

    let dir = TempArtifactsDir::new("f5-ext-exit");
    let client_dir = dir.path().join("ExtExitClient");
    let tdata = client_dir.join("tdata");
    fs::create_dir_all(&tdata).expect("create tdata");
    fs::write(tdata.join("key_datas"), b"ext").expect("write key_datas");

    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/D", "/Q"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().expect("spawn short-lived native child");
    let child_pid = child.id();
    let mut child_stdin = child.stdin.take().expect("piped stdin");
    // Hold Child handle in ChildKillGuard until after acquire() so Windows cannot recycle child_pid.
    let mut kill_guard = ChildKillGuard(Some(child));

    let closer = Win32WindowCloser;
    assert!(
        closer.is_pid_alive(child_pid),
        "native child must be alive before acquire"
    );

    let proc_info = DiscoveryProcessInfo {
        pid: child_pid,
        name: "cmd.exe".to_string(),
        exe_path: Some(PathBuf::from("cmd.exe")),
        cmd: vec![
            "cmd.exe".to_string(),
            "-workdir".to_string(),
            client_dir.to_string_lossy().into_owned(),
        ],
        cwd: Some(client_dir),
    };

    let (listed_tx, listed_rx) = oneshot::channel();
    let launcher = Arc::new(FailingLauncher {
        attempts: AtomicUsize::new(0),
    });
    let guard = Arc::new(ProcessGuard::with_deps(
        Arc::new(SingleProcInspector {
            proc: proc_info,
            on_list: Mutex::new(Some(listed_tx)),
        }),
        Arc::new(Win32WindowCloser),
        launcher.clone(),
        ProcessGuardConfig {
            wm_close_timeout: Duration::from_millis(2_000),
            end_session_timeout: Duration::from_millis(500),
            poll_interval: Duration::from_millis(25),
            tcp_drain_delay: Duration::from_millis(10),
        },
    ));

    // Trigger external exit after list_running() so wait_until_exited observes alive -> exited.
    let exit_task = tokio::spawn(async move {
        let _ = listed_rx.await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let _ = child_stdin.write_all(b"exit\r\n");
        let _ = child_stdin.flush();
        drop(child_stdin);
    });

    let lease = guard
        .acquire(
            AcquireOptions {
                client_id: "c_ext".to_string(),
                tdata_path: tdata.clone(),
                auto_restart: true,
                force_close: false,
                fallback_exe_path: None,
                fallback_launch_args: Vec::new(),
                appdata_dir: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("acquire completes when process exits externally");
    assert!(lease.was_client_closed());
    assert!(
        !closer.is_pid_alive(child_pid),
        "native child must have exited externally before lease returned"
    );

    // Synchronous Drop with FailingLauncher must attempt relaunch, not panic, and release the mutex.
    drop(lease);
    assert_eq!(launcher.attempts.load(Ordering::SeqCst), 1);

    let _ = exit_task.await;
    if let Some(mut c) = kill_guard.0.take() {
        let _ = c.wait();
    }

    // Verify per-client mutex is unlocked after Drop.
    let lock = guard.lock_for(&tdata);
    let _g = tokio::time::timeout(Duration::from_millis(200), lock.lock_owned())
        .await
        .expect("mutex must be unlocked after lease Drop");
}

#[tokio::test]
async fn e2e_f6_bare_host_port_http_connect_relay() {
    use std::sync::Arc;
    use tg_archive_lib::telegram::proxy::{RawSystemProxySettings, resolve_proxy_with_reader};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_util::sync::CancellationToken;

    let echo_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind echo listener");
    let echo_addr = echo_listener.local_addr().expect("echo addr");
    let echo_task = tokio::spawn(async move {
        while let Ok((mut sock, _)) = echo_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 512];
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 || sock.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let http_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind http connect proxy");
    let http_addr = http_listener.local_addr().expect("http proxy addr");
    let http_task = tokio::spawn(async move {
        while let Ok((mut client, _)) = http_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                let header_end = loop {
                    let n = match client.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos;
                    }
                };
                let headers = String::from_utf8_lossy(&buf[..header_end]);
                let target = headers
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("");
                let Ok(mut upstream) = TcpStream::connect(target).await else {
                    let _ = client
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                let leftover = &buf[header_end + 4..];
                if !leftover.is_empty() && upstream.write_all(leftover).await.is_err() {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });

    let cancel = CancellationToken::new();
    let reader = Arc::new(MockSystemProxyReader {
        wininet: Some(RawSystemProxySettings {
            proxy_enable: true,
            proxy_server: Some(http_addr.to_string()),
            proxy_override: Some("<local>;127.0.0.1".to_string()),
            auto_config_url: None,
            auto_detect: false,
        }),
    });

    let resolved = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::System,
            custom_url: None,
        },
        reader,
        &cancel,
    )
    .await
    .expect("resolve bare host:port system proxy");
    assert_eq!(resolved.effective_label, format!("http://{http_addr}"));
    let relay_addr = resolved
        .relay_guard
        .as_ref()
        .expect("bare host:port must spawn loopback relay")
        .local_addr();
    let proxy_url = resolved.proxy_url.as_deref().expect("relay proxy_url");
    let rest = proxy_url.strip_prefix("socks5://").expect("socks5://");
    let (userinfo, _) = rest.split_once('@').expect("userinfo");
    let (relay_user, relay_pass) = userinfo.split_once(':').expect("user:pass");

    let mut sock = TcpStream::connect(relay_addr).await.expect("connect relay");
    sock.write_all(&[0x05, 0x01, 0x02]).await.expect("greet");
    let mut greet_resp = [0u8; 2];
    sock.read_exact(&mut greet_resp).await.expect("read greet");
    assert_eq!(greet_resp, [0x05, 0x02]);

    let mut auth_req = vec![0x01, relay_user.len() as u8];
    auth_req.extend_from_slice(relay_user.as_bytes());
    auth_req.push(relay_pass.len() as u8);
    auth_req.extend_from_slice(relay_pass.as_bytes());
    sock.write_all(&auth_req).await.expect("auth");
    let mut auth_resp = [0u8; 2];
    sock.read_exact(&mut auth_resp).await.expect("read auth");
    assert_eq!(auth_resp, [0x01, 0x00]);

    let std::net::IpAddr::V4(v4) = echo_addr.ip() else {
        panic!("expected IPv4 echo addr");
    };
    let mut conn_req = vec![0x05, 0x01, 0x00, 0x01];
    conn_req.extend_from_slice(&v4.octets());
    conn_req.extend_from_slice(&echo_addr.port().to_be_bytes());
    sock.write_all(&conn_req).await.expect("CONNECT");
    let mut conn_resp = [0u8; 10];
    sock.read_exact(&mut conn_resp).await.expect("CONNECT resp");
    assert_eq!(conn_resp[..2], [0x05, 0x00]);

    let payload = b"BARE_HOST_PORT_OK";
    sock.write_all(payload).await.expect("write payload");
    let mut echoed = vec![0u8; payload.len()];
    sock.read_exact(&mut echoed).await.expect("read echoed");
    assert_eq!(&echoed, payload);

    // Override matching Telegram DC bypasses proxy to Direct.
    let bypass_reader = Arc::new(MockSystemProxyReader {
        wininet: Some(RawSystemProxySettings {
            proxy_enable: true,
            proxy_server: Some(http_addr.to_string()),
            proxy_override: Some("149.154.*".to_string()),
            auto_config_url: None,
            auto_detect: false,
        }),
    });
    let bypassed = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::System,
            custom_url: None,
        },
        bypass_reader,
        &cancel,
    )
    .await
    .expect("resolve bypassed proxy");
    assert!(bypassed.proxy_url.is_none());
    assert_eq!(bypassed.effective_label, "direct");

    drop(resolved);
    http_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn e2e_f6_invalid_proxy_url_ui_error() {
    use std::sync::Arc;
    use tg_archive_lib::telegram::proxy::resolve_proxy_with_reader;
    use tokio_util::sync::CancellationToken;

    let cancel = CancellationToken::new();
    let reader = Arc::new(MockSystemProxyReader { wininet: None });

    let err = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::Custom,
            custom_url: Some("ftp://alice:secret_pw@127.0.0.1:21".to_string()),
        },
        reader.clone(),
        &cancel,
    )
    .await
    .expect_err("ftp scheme must fail");
    let ui = UiError::from(err);
    assert_eq!(ui.code, "proxy_config_error");
    assert!(ui.retryable);
    assert!(
        !ui.detail.as_deref().unwrap_or("").contains("secret_pw"),
        "UiError detail must redact proxy secret"
    );

    for bad in ["http://127.0.0.1:0", "   "] {
        let bad_err = resolve_proxy_with_reader(
            &ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some(bad.to_string()),
            },
            reader.clone(),
            &cancel,
        )
        .await
        .expect_err("invalid custom url must fail");
        assert_eq!(UiError::from(bad_err).code, "proxy_config_error");
    }
}

#[test]
fn e2e_f7_empty_and_unicode_emoji_folder_titles() {
    use grammers_tl_types as tl;
    use tg_archive_lib::telegram::active_filter::{
        DialogMetadataForFolder, FolderSpec, match_dialog_folders,
    };

    assert!(FolderSpec::from_tl(&tl::enums::DialogFilter::Default, 1).is_none());

    let whitespace_filter = tl::enums::DialogFilter::Filter(tl::types::DialogFilter {
        contacts: true,
        non_contacts: false,
        groups: true,
        broadcasts: false,
        bots: false,
        exclude_muted: false,
        exclude_read: false,
        exclude_archived: false,
        title_noanimate: false,
        id: 10,
        title: tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
            text: "   \t\n".to_string(),
            entities: Vec::new(),
        }),
        emoticon: None,
        color: None,
        pinned_peers: Vec::new(),
        include_peers: Vec::new(),
        exclude_peers: Vec::new(),
    });
    assert!(FolderSpec::from_tl(&whitespace_filter, 1).is_none());

    let emoji_filter = tl::enums::DialogFilter::Filter(tl::types::DialogFilter {
        contacts: false,
        non_contacts: false,
        groups: true,
        broadcasts: false,
        bots: false,
        exclude_muted: false,
        exclude_read: false,
        exclude_archived: false,
        title_noanimate: false,
        id: 11,
        title: tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
            text: "🚀 研发协作 🔥".to_string(),
            entities: Vec::new(),
        }),
        emoticon: None,
        color: None,
        pinned_peers: Vec::new(),
        include_peers: Vec::new(),
        exclude_peers: Vec::new(),
    });
    let spec = FolderSpec::from_tl(&emoji_filter, 1).expect("emoji folder parsed");
    assert_eq!(spec.title, "🚀 研发协作 🔥");

    let meta = DialogMetadataForFolder {
        peer_id: -1_000_000_555_001,
        chat_type: ChatType::Supergroup,
        is_contact: false,
        is_bot: false,
        is_muted: false,
        is_read: false,
        is_archived: false,
    };
    assert!(match_dialog_folders(&[], &meta).is_empty());
    assert_eq!(
        match_dialog_folders(&[spec], &meta),
        vec!["🚀 研发协作 🔥".to_string()]
    );
}

