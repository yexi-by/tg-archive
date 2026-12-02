use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use rusqlite::{Connection, OpenFlags};
use tg_archive_lib::db::Store;
use tg_archive_lib::error::AppError;
use tg_archive_lib::models::{
    AccountSlot, ChatType, ClientWithAccounts, DialogItem, DialogQueryFilter, ExportRunSummary,
    ExportWatermark, ProxyConfig, ProxyMode,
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
        let dir = artifacts_root.join(format!("rust-scen-{prefix}-{}-{seq}", std::process::id()));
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

fn seed_clients(store: &Store) -> Vec<String> {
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
        .expect("upsert alpha accounts");
    store
        .upsert_accounts("client_beta", &[acc3])
        .expect("upsert beta accounts");

    vec![
        "acc_1001".to_string(),
        "acc_1002".to_string(),
        "acc_2001".to_string(),
    ]
}

fn seed_5k_dialogs(store: &Store, account_ids: &[String]) -> i64 {
    let base_ts: i64 = 1_764_547_200;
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
        "架构评审组",
    ];
    let folders = ["常用群组", "技术频道", "项目归档", "General", "Updates"];

    let mut per_acc: [Vec<DialogItem>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for i in 0..5000_usize {
        let acc_idx = i % account_ids.len();
        let chat_type = chat_types[i % chat_types.len()];
        let title = if i == 0 {
            "项目讨论群 Alpha-Sentinel".to_string()
        } else if i == 1 {
            "研发同步群 Beta-Sentinel".to_string()
        } else {
            format!("{} #{:04}", titles[i % titles.len()], i + 1)
        };
        let row_folders = if i == 0 {
            vec!["常用群组".to_string(), "项目归档".to_string()]
        } else {
            vec![
                folders[i % folders.len()].to_string(),
                folders[(i + 1) % folders.len()].to_string(),
            ]
        };
        let ts = base_ts - ((i as i64 % 180) * 86_400) - (i as i64 % 3600);
        per_acc[acc_idx].push(DialogItem {
            account_id: account_ids[acc_idx].clone(),
            peer_id: 1_000_000 + i as i64,
            title,
            username: Some(format!("chat_{:04}", i + 1)),
            chat_type,
            folders: row_folders,
            last_message_at: ts,
            last_message_preview: format!("测试消息摘要 #{:04}: notes.pdf", i + 1),
            unread_count: (i % 7) as i32,
            synced_at: base_ts,
        });
    }

    for (idx, acc_id) in account_ids.iter().enumerate() {
        store
            .replace_account_dialogs(acc_id, &per_acc[idx])
            .expect("replace account dialogs");
    }

    base_ts
}

#[test]
fn scenario_s2_5k_multi_criteria_under_100ms() {
    let tmp = TempArtifactsDir::new("s2");
    let db_path = tmp.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    let acc_ids = seed_clients(&store);
    let base_ts = seed_5k_dialogs(&store, &acc_ids);

    // Combined multi-criteria filter: account + date range + multi-chat-type + folder + CJK/ASCII keyword
    let filter = DialogQueryFilter {
        account_ids: vec!["acc_1001".to_string(), "acc_1002".to_string()],
        start_ts: Some(base_ts - 30 * 86_400),
        end_ts: Some(base_ts),
        chat_types: vec![ChatType::PrivateGroup, ChatType::Supergroup],
        folder: Some("项目归档".to_string()),
        keyword: Some("Alpha-Sentinel".to_string()),
    };

    let started = Instant::now();
    let matched = store
        .query_dialogs(&filter)
        .expect("multi-criteria 5k query");
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].peer_id, 1_000_000);
    assert!(
        elapsed_ms < 100.0,
        "5k multi-criteria query took {elapsed_ms:.2} ms (must be < 100 ms)"
    );

    // Broad multi-folder + CJK keyword query over 5k rows must also stay < 100 ms
    let cjk_filter = DialogQueryFilter {
        account_ids: vec![],
        start_ts: Some(base_ts - 90 * 86_400),
        end_ts: Some(base_ts),
        chat_types: vec![ChatType::PrivateGroup, ChatType::Channel],
        folder: Some("常用群组".to_string()),
        keyword: Some("项目".to_string()),
    };
    let cjk_started = Instant::now();
    let cjk_matched = store.query_dialogs(&cjk_filter).expect("cjk 5k query");
    let cjk_ms = cjk_started.elapsed().as_secs_f64() * 1000.0;

    assert!(!cjk_matched.is_empty());
    assert!(
        cjk_ms < 100.0,
        "5k CJK multi-criteria query took {cjk_ms:.2} ms (must be < 100 ms)"
    );
}

#[tokio::test]
async fn t3_05_date_range_bounds_and_cache_persistence() {
    use std::collections::HashMap;
    use tg_archive_lib::models::SyncDialogsRequest;
    use tg_archive_lib::telegram::active_filter::{
        DialogProbeDriver, PruningDecision, VecProgressSink, classify_dialog_stage_opt,
        compute_boundary_probe_offset_date, evaluate_boundary_probe_opt,
        sync_candidates_with_probe_driver,
    };
    use tokio_util::sync::CancellationToken;

    struct StaticProbeDriver(HashMap<i64, Vec<i64>>);

    impl DialogProbeDriver for StaticProbeDriver {
        async fn probe_history_dates(
            &self,
            peer: grammers_tl_types::enums::InputPeer,
            _offset_date: i32,
            _cancel: &CancellationToken,
        ) -> tg_archive_lib::error::AppResult<Vec<i64>> {
            let key = match peer {
                grammers_tl_types::enums::InputPeer::Channel(c) => c.channel_id,
                _ => 0,
            };
            Ok(self.0.get(&key).cloned().unwrap_or_default())
        }
    }

    let tmp = TempArtifactsDir::new("t305");
    let db_path = tmp.path().join("app.db");
    let start_ts = 1_764_500_000_i64;
    let exact_ts = 1_764_547_200_i64;
    let end_ts = 1_764_550_000_i64;

    assert_eq!(
        compute_boundary_probe_offset_date(end_ts),
        Some((end_ts + 1) as i32)
    );
    assert!(classify_dialog_stage_opt(start_ts, Some(end_ts + 1), Some(end_ts)).is_err());
    assert_eq!(
        classify_dialog_stage_opt(end_ts + 3600, Some(start_ts), Some(end_ts)).unwrap(),
        PruningDecision::ProbeBoundary
    );
    assert!(evaluate_boundary_probe_opt(
        &[exact_ts - 100],
        Some(start_ts),
        Some(end_ts)
    ));
    assert!(!evaluate_boundary_probe_opt(
        &[start_ts - 500],
        Some(start_ts),
        Some(end_ts)
    ));

    let candidates = vec![
        (
            DialogItem {
                account_id: "acc_1001".to_string(),
                peer_id: 101,
                title: "边界早于起点".to_string(),
                username: None,
                chat_type: ChatType::PrivateGroup,
                folders: vec!["常用群组".to_string()],
                last_message_at: start_ts - 1,
                last_message_preview: "before".to_string(),
                unread_count: 0,
                synced_at: exact_ts,
            },
            grammers_tl_types::enums::InputPeer::Channel(
                grammers_tl_types::types::InputPeerChannel {
                    channel_id: 101,
                    access_hash: 0,
                },
            ),
        ),
        (
            DialogItem {
                account_id: "acc_1001".to_string(),
                peer_id: 102,
                title: "边界单秒命中".to_string(),
                username: None,
                chat_type: ChatType::Supergroup,
                folders: vec!["常用群组".to_string()],
                last_message_at: exact_ts,
                last_message_preview: "exact".to_string(),
                unread_count: 1,
                synced_at: exact_ts,
            },
            grammers_tl_types::enums::InputPeer::Channel(
                grammers_tl_types::types::InputPeerChannel {
                    channel_id: 102,
                    access_hash: 0,
                },
            ),
        ),
        (
            DialogItem {
                account_id: "acc_1001".to_string(),
                peer_id: 103,
                title: "边界后活跃命中".to_string(),
                username: Some("probe_hit".to_string()),
                chat_type: ChatType::Channel,
                folders: vec!["技术频道".to_string()],
                last_message_at: end_ts + 3600,
                last_message_preview: "post-end".to_string(),
                unread_count: 0,
                synced_at: exact_ts,
            },
            grammers_tl_types::enums::InputPeer::Channel(
                grammers_tl_types::types::InputPeerChannel {
                    channel_id: 103,
                    access_hash: 0,
                },
            ),
        ),
        (
            DialogItem {
                account_id: "acc_1001".to_string(),
                peer_id: 104,
                title: "边界后无历史".to_string(),
                username: Some("probe_miss".to_string()),
                chat_type: ChatType::Channel,
                folders: vec!["技术频道".to_string()],
                last_message_at: end_ts + 7200,
                last_message_preview: "too-new".to_string(),
                unread_count: 0,
                synced_at: exact_ts,
            },
            grammers_tl_types::enums::InputPeer::Channel(
                grammers_tl_types::types::InputPeerChannel {
                    channel_id: 104,
                    access_hash: 0,
                },
            ),
        ),
    ];

    let mut probe_map = HashMap::new();
    probe_map.insert(103_i64, vec![exact_ts - 100]);
    probe_map.insert(104_i64, vec![start_ts - 500]);
    let probe_driver = StaticProbeDriver(probe_map);

    {
        let store = Store::open(&db_path).expect("open store");
        let _acc_ids = seed_clients(&store);
        let slot = store.list_clients().expect("list clients")[0].accounts[0].clone();
        let req = SyncDialogsRequest {
            client_id: slot.client_id.clone(),
            account_ids: vec![slot.id.clone()],
            start_ts: Some(start_ts),
            end_ts: Some(end_ts),
            chat_types: Vec::new(),
            force_close_running: false,
        };
        let pruned = sync_candidates_with_probe_driver(
            &store,
            &slot,
            &probe_driver,
            candidates,
            &req,
            &VecProgressSink::new(),
            &CancellationToken::new(),
        )
        .await
        .expect("sync candidates with probe driver");
        assert_eq!(pruned.len(), 2);
        let probe_hit = pruned
            .iter()
            .find(|d| d.peer_id == 103)
            .expect("peer 103 synced");
        assert_eq!(probe_hit.last_message_at, end_ts + 3600);
    }

    // Reopen from disk and verify [start_ts, end_ts] window keeps ProbeBoundary dialog visible
    // WITHOUT manually mutating last_message_at, while single-second [exact_ts, exact_ts] keeps only 102.
    let reopened = Store::open(&db_path).expect("reopen store");
    let window_hits = reopened
        .query_dialogs(&DialogQueryFilter {
            account_ids: vec!["acc_1001".to_string()],
            start_ts: Some(start_ts),
            end_ts: Some(end_ts),
            chat_types: vec![],
            folder: None,
            keyword: None,
        })
        .expect("query pruned window");
    assert_eq!(window_hits.len(), 2);
    assert!(window_hits.iter().any(|d| d.peer_id == 102));
    let visible_probe = window_hits
        .iter()
        .find(|d| d.peer_id == 103)
        .expect("ProbeBoundary peer 103 must stay visible after sync");
    assert_eq!(visible_probe.last_message_at, end_ts + 3600);

    let res = reopened
        .query_dialogs(&DialogQueryFilter {
            account_ids: vec!["acc_1001".to_string()],
            start_ts: Some(exact_ts),
            end_ts: Some(exact_ts),
            chat_types: vec![],
            folder: None,
            keyword: None,
        })
        .expect("query single-second range");
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].peer_id, 102);
    assert_eq!(res[0].title, "边界单秒命中");
}

#[test]
fn t3_09_watermark_monotonicity_and_run_history() {
    let tmp = TempArtifactsDir::new("t309");
    let db_path = tmp.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    let _acc_ids = seed_clients(&store);

    store
        .upsert_watermark(&ExportWatermark {
            account_id: "acc_1001".to_string(),
            peer_id: 1_000_000,
            last_exported_msg_id: 250,
            last_exported_ts: 1_764_547_100,
            updated_at: 1_764_547_200,
        })
        .expect("upsert initial watermark");

    // Attempt regression must keep MAX(250)
    store
        .upsert_watermark(&ExportWatermark {
            account_id: "acc_1001".to_string(),
            peer_id: 1_000_000,
            last_exported_msg_id: 180,
            last_exported_ts: 1_764_546_900,
            updated_at: 1_764_547_210,
        })
        .expect("upsert regressed watermark");

    let wm = store
        .get_watermark("acc_1001", 1_000_000)
        .expect("get watermark")
        .expect("watermark exists");
    assert_eq!(wm.last_exported_msg_id, 250);
    assert_eq!(wm.last_exported_ts, 1_764_547_100);

    // Advance watermark
    store
        .upsert_watermark(&ExportWatermark {
            account_id: "acc_1001".to_string(),
            peer_id: 1_000_000,
            last_exported_msg_id: 400,
            last_exported_ts: 1_764_547_250,
            updated_at: 1_764_547_260,
        })
        .expect("advance watermark");

    let wm_next = store
        .get_watermark("acc_1001", 1_000_000)
        .expect("get advanced watermark")
        .expect("watermark exists");
    assert_eq!(wm_next.last_exported_msg_id, 400);

    // Insert export runs across completed / cancelled / failed
    let runs = [
        ExportRunSummary {
            run_id: "run_001".to_string(),
            started_at: 1_764_547_000,
            finished_at: 1_764_547_050,
            output_dir: "D:\\exports\\run_001".to_string(),
            total_dialogs: 5,
            exported_dialogs: 5,
            failed_dialogs: 0,
            total_messages: 120,
            total_media: 12,
            status: "completed".to_string(),
            errors: vec![],
        },
        ExportRunSummary {
            run_id: "run_002".to_string(),
            started_at: 1_764_547_100,
            finished_at: 1_764_547_115,
            output_dir: "D:\\exports\\run_002".to_string(),
            total_dialogs: 10,
            exported_dialogs: 3,
            failed_dialogs: 0,
            total_messages: 40,
            total_media: 2,
            status: "cancelled".to_string(),
            errors: vec![],
        },
        ExportRunSummary {
            run_id: "run_003".to_string(),
            started_at: 1_764_547_200,
            finished_at: 1_764_547_210,
            output_dir: "D:\\exports\\run_003".to_string(),
            total_dialogs: 2,
            exported_dialogs: 1,
            failed_dialogs: 1,
            total_messages: 8,
            total_media: 0,
            status: "failed".to_string(),
            errors: vec!["peer 1000001 timeout".to_string()],
        },
    ];

    for r in &runs {
        store.insert_export_run(r).expect("insert export run");
    }
    let history = store.list_export_runs(10).expect("list export runs");
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].run_id, "run_003");
    assert_eq!(history[0].status, "failed");
    assert_eq!(history[1].run_id, "run_002");
    assert_eq!(history[1].status, "cancelled");
    assert_eq!(history[2].run_id, "run_001");
    assert_eq!(history[2].status, "completed");
}

#[test]
fn t3_13_client_settings_persistence_roundtrip() {
    use tg_archive_lib::discovery::{DiscoveryConfig, scan_clients};
    use tg_archive_lib::telegram::tdata_bridge::PasscodeVault;

    let tmp = TempArtifactsDir::new("t313");
    let db_path = tmp.path().join("app.db");
    let alpha_tdata = tmp.path().join("portable_alpha").join("tdata");
    write_synthetic_tdata(
        &alpha_tdata,
        "",
        &[(0, 5, 100_001_001, [0x11u8; 256])],
    );

    let alpha_tdata_str = alpha_tdata.to_string_lossy().into_owned();
    let initial_client = ClientWithAccounts {
        id: "client_alpha".to_string(),
        display_name: "桌面客户端 Alpha".to_string(),
        tdata_path: alpha_tdata_str.clone(),
        exe_path: Some("D:\\synthetic\\portable_alpha\\Telegram.exe".to_string()),
        launch_args: vec![
            "-workdir".to_string(),
            tmp.path().join("portable_alpha").to_string_lossy().into_owned(),
        ],
        proxy: ProxyConfig::default(),
        auto_restart_client: true,
        running_pid: None,
        passcode_locked: false,
        passcode_unlocked: false,
        accounts: vec![AccountSlot {
            id: "acc_1001".to_string(),
            client_id: "client_alpha".to_string(),
            slot_index: 0,
            user_id: 100_001_001,
            dc_id: 5,
            display_name: Some("Alice".to_string()),
            username: Some("alice_dev".to_string()),
            phone_masked: Some("+1000***0001".to_string()),
            last_synced_at: Some(1_764_547_200),
        }],
    };

    {
        let store = Store::open(&db_path).expect("open store");
        store
            .upsert_clients(std::slice::from_ref(&initial_client))
            .expect("upsert alpha");
        store
            .upsert_accounts("client_alpha", &initial_client.accounts)
            .expect("upsert accounts");
        store
            .update_client_settings(
                "client_alpha",
                "工作站客户端 Alpha",
                &ProxyConfig {
                    mode: ProxyMode::Custom,
                    custom_url: Some("socks5://127.0.0.1:1080".to_string()),
                },
                false,
            )
            .expect("update client settings");
    }

    let reopened = Store::open(&db_path).expect("reopen store");
    let stored_clients = reopened.list_clients().expect("list clients");
    let cfg = DiscoveryConfig {
        include_running_processes: false,
        override_processes: None,
        appdata_dir: None,
        shortcut_dirs: Vec::new(),
        scan_roots: vec![tmp.path().to_path_buf()],
    };
    let rescanned = scan_clients(&cfg, &PasscodeVault::new(), &stored_clients)
        .expect("rescan must preserve updated settings");
    let alpha = rescanned
        .iter()
        .find(|c| c.id == "client_alpha")
        .expect("client_alpha present after rescan");
    assert_eq!(alpha.display_name, "工作站客户端 Alpha");
    assert_eq!(alpha.proxy.mode, ProxyMode::Custom);
    assert_eq!(
        alpha.proxy.custom_url.as_deref(),
        Some("socks5://127.0.0.1:1080")
    );
    assert!(!alpha.auto_restart_client);
}

#[test]
fn t4_s6_store_rejects_missing_client_and_keeps_zero_secrets() {
    let tmp = TempArtifactsDir::new("s6");
    let db_path = tmp.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    let _ = seed_clients(&store);

    let err = store
        .update_client_settings(
            "non_existent_client",
            "不存在",
            &ProxyConfig::default(),
            true,
        )
        .expect_err("unknown client must fail");
    assert!(matches!(err, AppError::NotFound(_)));

    let clients = store.list_clients().expect("list clients");
    let serialized = serde_json::to_string(&clients).expect("serialize clients");
    for forbidden in ["auth_key", "passcode_hash", "session_key", "private_key"] {
        assert!(
            !serialized.contains(forbidden),
            "serialized client JSON must not contain {forbidden}"
        );
    }

    drop(store);
    let conn =
        Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open ro");
    let mut stmt = conn
        .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table'")
        .expect("query sqlite_master");
    let tables = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .expect("map tables")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect tables");
    assert!(!tables.is_empty());
    for (name, ddl) in tables {
        let lower = ddl.to_lowercase();
        for forbidden_col in ["auth_key", "passcode", "password", "secret_key"] {
            assert!(
                !lower.contains(forbidden_col),
                "table {name} DDL unexpectedly contains {forbidden_col}"
            );
        }
    }
}


// ---------------- Integrated Tier 3 Pairwise Scenario Probes ----------------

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

struct ChildKillGuard(Option<std::process::Child>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct StopFileGuard(PathBuf);

impl Drop for StopFileGuard {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, b"stop");
    }
}

struct TargetedKillWindowCloser {
    target_pid: u32,
    stop_file: PathBuf,
    child: std::sync::Mutex<Option<ChildKillGuard>>,
    inner: tg_archive_lib::discovery::Win32WindowCloser,
}

impl tg_archive_lib::discovery::WindowCloser for TargetedKillWindowCloser {
    fn send_wm_close(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
        let mut count = 0usize;
        if pids.contains(&self.target_pid) {
            let _ = fs::write(&self.stop_file, b"stop");
            if let Some(guard) = self
                .child
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                drop(guard);
                count += 1;
            }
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

struct StaticInspector(Vec<tg_archive_lib::discovery::DiscoveryProcessInfo>);

impl tg_archive_lib::discovery::ProcessInspector for StaticInspector {
    fn list_running(
        &self,
    ) -> tg_archive_lib::error::AppResult<Vec<tg_archive_lib::discovery::DiscoveryProcessInfo>> {
        Ok(self.0.clone())
    }
}

struct ImmediateWindowCloser {
    wm_close_calls: std::sync::atomic::AtomicUsize,
    alive_pids: std::sync::Mutex<Vec<u32>>,
}

impl tg_archive_lib::discovery::WindowCloser for ImmediateWindowCloser {
    fn send_wm_close(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
        self.wm_close_calls.fetch_add(1, Ordering::SeqCst);
        self.alive_pids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|pid| !pids.contains(pid));
        Ok(pids.len())
    }

    fn send_end_session(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
        self.send_wm_close(pids)
    }

    fn is_pid_alive(&self, pid: u32) -> bool {
        self.alive_pids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&pid)
    }
}

#[derive(Default)]
struct RecordingLauncher(std::sync::Mutex<Vec<tg_archive_lib::discovery::RelaunchSpec>>);

impl tg_archive_lib::discovery::ProcessLauncher for RecordingLauncher {
    fn launch(
        &self,
        spec: &tg_archive_lib::discovery::RelaunchSpec,
    ) -> tg_archive_lib::error::AppResult<()> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(spec.clone());
        Ok(())
    }
}

#[tokio::test]
async fn t3_01_multi_client_discovery_dedup_store_and_mutex() {
    use std::sync::Arc;
    use tg_archive_lib::discovery::{
        DiscoveryConfig, DiscoveryProcessInfo, ProcessGuard, canonical_tdata_key, scan_clients,
    };
    use tg_archive_lib::telegram::tdata_bridge::PasscodeVault;

    let tmp = TempArtifactsDir::new("t301");
    let client_a_dir = tmp.path().join("PortableAlpha");
    let tdata_a = client_a_dir.join("tdata");
    let client_b_dir = tmp.path().join("PortableBeta");
    let tdata_b = client_b_dir.join("tdata");

    write_synthetic_tdata(
        &tdata_a,
        "",
        &[
            (0, 5, 100_001_001, [0x11u8; 256]),
            (1, 2, 100_001_002, [0x22u8; 256]),
        ],
    );
    write_synthetic_tdata(&tdata_b, "", &[(0, 1, 200_002_001, [0x33u8; 256])]);

    // Supply canonical variants (mixed-case + forward slash + trailing slash + duplicate scan roots)
    let workdir_variant = client_a_dir.to_string_lossy().replace('\\', "/");
    let tdata_a_trailing = PathBuf::from(format!("{}\\", tdata_a.to_string_lossy().to_uppercase()));
    let proc_a = DiscoveryProcessInfo {
        pid: 31_001,
        name: "renamed_tg.exe".to_string(),
        exe_path: Some(client_a_dir.join("renamed_tg.exe")),
        cmd: vec![
            "renamed_tg.exe".to_string(),
            "-workdir".to_string(),
            workdir_variant,
        ],
        cwd: None,
    };

    let cfg = DiscoveryConfig {
        include_running_processes: false,
        override_processes: Some(vec![proc_a]),
        appdata_dir: None,
        shortcut_dirs: Vec::new(),
        scan_roots: vec![
            tmp.path().to_path_buf(),
            tdata_a_trailing.clone(),
            tdata_b.clone(),
        ],
    };

    let vault = PasscodeVault::new();
    let discovered = scan_clients(&cfg, &vault, &[]).expect("scan multi-client synthetic tdata");
    assert_eq!(discovered.len(), 2, "canonical dedup must yield exactly 2 clients");

    let alpha = discovered
        .iter()
        .find(|c| canonical_tdata_key(Path::new(&c.tdata_path)) == canonical_tdata_key(&tdata_a))
        .expect("client alpha discovered");
    let beta = discovered
        .iter()
        .find(|c| canonical_tdata_key(Path::new(&c.tdata_path)) == canonical_tdata_key(&tdata_b))
        .expect("client beta discovered");

    assert_eq!(alpha.accounts.len(), 2);
    assert_eq!(alpha.running_pid, Some(31_001));
    assert_eq!(beta.accounts.len(), 1);
    assert_eq!(beta.running_pid, None);

    // Persist discovered clients & accounts in Store and verify roundtrip + zero secrets
    let db_path = tmp.path().join("app.db");
    {
        let store = Store::open(&db_path).expect("open store");
        store.upsert_clients(&discovered).expect("upsert discovered clients");
        for client in &discovered {
            store
                .upsert_accounts(&client.id, &client.accounts)
                .expect("upsert client accounts");
        }
    }
    let reopened = Store::open(&db_path).expect("reopen store");
    let stored = reopened.list_clients().expect("list persisted clients");
    assert_eq!(stored.len(), 2);
    let total_accounts: usize = stored.iter().map(|c| c.accounts.len()).sum();
    assert_eq!(total_accounts, 3);

    // Per-client mutex isolation + canonical path sharing in ProcessGuard::lock_for
    let guard = ProcessGuard::new();
    let slash_variant = PathBuf::from(format!("{}/", tdata_a.to_string_lossy().replace('\\', "/")));
    let dot_variant = client_a_dir.join(".").join("tdata");
    let lock_a1 = guard.lock_for(&tdata_a);
    let lock_a2 = guard.lock_for(&tdata_a_trailing);
    let lock_a3 = guard.lock_for(&slash_variant);
    let lock_a4 = guard.lock_for(&dot_variant);
    let lock_b = guard.lock_for(&tdata_b);

    assert!(Arc::ptr_eq(&lock_a1, &lock_a2), "case+trailing-slash variant must share mutex");
    assert!(Arc::ptr_eq(&lock_a1, &lock_a3), "forward-slash variant must share mutex");
    assert!(Arc::ptr_eq(&lock_a1, &lock_a4), "dot-segment variant must share mutex");
    assert!(!Arc::ptr_eq(&lock_a1, &lock_b), "distinct clients must have isolated mutexes");

    let held_a = lock_a1.lock().await;
    assert!(
        lock_a2.try_lock().is_err(),
        "canonical variant must be blocked while lock_a1 is held"
    );
    let held_b = lock_b
        .try_lock()
        .expect("client B mutex must remain unblocked while client A mutex is held");
    drop(held_b);
    drop(held_a);
}

#[tokio::test]
async fn t3_02_passcode_unlock_sync_guard_and_zeroization() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use tg_archive_lib::discovery::{DiscoveryConfig, ProcessGuard, ProcessGuardConfig, scan_clients};
    use tg_archive_lib::models::SyncDialogsRequest;
    use tg_archive_lib::telegram::active_filter::{NoopProgressSink, sync_client_active_dialogs};
    use tg_archive_lib::telegram::tdata_bridge::{
        PasscodeVault, TdataInspection, inspect_tdata, load_tdata_sessions,
    };
    use tokio_util::sync::CancellationToken;

    let tmp = TempArtifactsDir::new("t302");
    let client_dir = tmp.path().join("LockedClient");
    let tdata_dir = client_dir.join("tdata");
    let valid_pass = "secret-pass-t302";
    write_synthetic_tdata(
        &tdata_dir,
        valid_pass,
        &[
            (0, 2, 100_001_001, [0xA1u8; 256]),
            (1, 5, 100_001_002, [0xB2u8; 256]),
        ],
    );

    let vault = PasscodeVault::new();
    let cfg = DiscoveryConfig {
        include_running_processes: false,
        override_processes: None,
        appdata_dir: None,
        shortcut_dirs: Vec::new(),
        scan_roots: vec![tmp.path().to_path_buf()],
    };

    // 1. Scan detects passcode-locked tdata without exposing accounts
    let locked_clients = scan_clients(&cfg, &vault, &[]).expect("scan locked tdata");
    assert_eq!(locked_clients.len(), 1);
    let locked_client = &locked_clients[0];
    assert!(locked_client.passcode_locked);
    assert!(!locked_client.passcode_unlocked);
    assert!(locked_client.accounts.is_empty());

    let db_path = tmp.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    store
        .upsert_clients(&locked_clients)
        .expect("persist locked client");

    let closer = Arc::new(ImmediateWindowCloser {
        wm_close_calls: AtomicUsize::new(0),
        alive_pids: std::sync::Mutex::new(vec![4444]),
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let guard = ProcessGuard::with_deps(
        Arc::new(StaticInspector(Vec::new())),
        closer.clone(),
        launcher.clone(),
        ProcessGuardConfig::default(),
    );

    let sync_req = SyncDialogsRequest {
        client_id: locked_client.id.clone(),
        account_ids: Vec::new(),
        start_ts: None,
        end_ts: None,
        chat_types: Vec::new(),
        force_close_running: false,
    };

    // 2. sync_client_active_dialogs fails fast with PasscodeRequired before touching ProcessGuard
    let err_locked = sync_client_active_dialogs(
        &store,
        locked_client,
        &vault,
        &guard,
        &sync_req,
        &NoopProgressSink,
        CancellationToken::new(),
    )
    .await
    .expect_err("locked client must fail sync with PasscodeRequired");
    assert!(matches!(err_locked, AppError::PasscodeRequired { .. }));
    assert_eq!(closer.wm_close_calls.load(Ordering::SeqCst), 0);

    // 3. Wrong passcode returns InvalidPasscode without populating PasscodeVault
    let wrong_err = inspect_tdata(&locked_client.id, &tdata_dir, Some("wrong-pass-t302"))
        .expect_err("wrong passcode must return InvalidPasscode");
    assert!(matches!(wrong_err, AppError::InvalidPasscode { .. }));
    assert!(!vault.contains(&locked_client.id));

    // 4. Valid passcode unlocks in PasscodeVault -> load_tdata_sessions & scan_clients succeed
    let inspection = inspect_tdata(&locked_client.id, &tdata_dir, Some(valid_pass))
        .expect("valid passcode must inspect tdata");
    assert!(matches!(
        inspection,
        TdataInspection::Unlocked {
            uses_passcode: true,
            ref accounts
        } if accounts.len() == 2
    ));
    vault.set_passcode(&locked_client.id, valid_pass);
    assert!(vault.contains(&locked_client.id));
    assert!(
        !format!("{vault:?}").contains(valid_pass),
        "PasscodeVault Debug output must never leak passcode"
    );

    let passcode_val = vault.get_passcode(&locked_client.id);
    let sessions = load_tdata_sessions(
        &locked_client.id,
        &tdata_dir,
        passcode_val.as_deref().map(String::as_str),
    )
    .expect("load_tdata_sessions with unlocked vault");
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].slot.user_id, 100_001_001);
    assert_eq!(sessions[1].slot.user_id, 100_001_002);

    let unlocked_clients = scan_clients(&cfg, &vault, &locked_clients).expect("rescan unlocked");
    assert_eq!(unlocked_clients.len(), 1);
    assert!(unlocked_clients[0].passcode_locked);
    assert!(unlocked_clients[0].passcode_unlocked);
    assert_eq!(unlocked_clients[0].accounts.len(), 2);

    // 5. lock_client_passcode zeroizes vault entry -> sync immediately returns PasscodeRequired again
    vault.remove_passcode(&locked_client.id);
    assert!(!vault.contains(&locked_client.id));
    assert!(vault.get_passcode(&locked_client.id).is_none());

    let err_relocked = sync_client_active_dialogs(
        &store,
        &unlocked_clients[0],
        &vault,
        &guard,
        &sync_req,
        &NoopProgressSink,
        CancellationToken::new(),
    )
    .await
    .expect_err("relocked client must return PasscodeRequired");
    assert!(matches!(err_relocked, AppError::PasscodeRequired { .. }));
    assert_eq!(closer.wm_close_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn t3_03_workdir_process_guard_http_connect_and_raii_relaunch() {
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;
    use tg_archive_lib::discovery::{
        AcquireOptions, DiscoveryProcessInfo, ProcessGuard, ProcessGuardConfig, ProcessInspector,
        StdProcessLauncher, SysinfoProcessInspector, Win32WindowCloser, WindowCloser,
        canonical_tdata_key, resolve_process_candidate,
    };
    use tg_archive_lib::telegram::proxy::{RawSystemProxySettings, resolve_proxy_with_reader};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_util::sync::CancellationToken;

    let tmp = TempArtifactsDir::new("t303");
    let client_dir = tmp.path().join("portable_workdir");
    let tdata_dir = client_dir.join("tdata");
    write_synthetic_tdata(&tdata_dir, "", &[(0, 2, 100_001_001, [0x42u8; 256])]);

    // 1. Start echo server + HTTP CONNECT proxy for the loopback relay test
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

    let connect_count = Arc::new(AtomicUsize::new(0));
    let connect_count_srv = Arc::clone(&connect_count);
    let http_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind http connect proxy");
    let http_addr = http_listener.local_addr().expect("http addr");
    let http_task = tokio::spawn(async move {
        while let Ok((mut client, _)) = http_listener.accept().await {
            let counter = Arc::clone(&connect_count_srv);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp_buf = [0u8; 1024];
                let header_end = loop {
                    let n = match client.read(&mut tmp_buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp_buf[..n]);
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
                counter.fetch_add(1, Ordering::SeqCst);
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

    // 2. Spawn a deterministic cmd.exe /D /Q /C ... -workdir <client_dir> child process
    let marker_ready = tmp.path().join("child_ready.txt");
    let stop_file = tmp.path().join("child_stop.txt");
    let relaunch_out = tmp.path().join("child_relaunched.txt");
    let bat_path = tmp.path().join("mock_client.bat");
    let bat_content = format!(
        "@echo off\r\nif exist \"{}\" (\r\n  echo %*>\"{}\"\r\n  exit /b 0\r\n)\r\necho ready>\"{}\"\r\n:waitloop\r\nif exist \"{}\" exit /b 0\r\nping -n 2 127.0.0.1 >nul\r\ngoto waitloop\r\n",
        marker_ready.display(),
        relaunch_out.display(),
        marker_ready.display(),
        stop_file.display()
    );
    fs::write(&bat_path, bat_content).expect("write mock_client.bat");

    let client_dir_str = client_dir.to_string_lossy().into_owned();
    let bat_str = bat_path.to_string_lossy().into_owned();
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/D", "/Q", "/C", &bat_str, "-workdir", &client_dir_str])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let child = cmd.spawn().expect("spawn cmd.exe -workdir child");
    let pid = child.id();
    let kill_guard = ChildKillGuard(Some(child));
    let _stop_guard = StopFileGuard(stop_file.clone());

    let inspector = SysinfoProcessInspector;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut detected = false;
    while Instant::now() < deadline {
        if marker_ready.is_file() {
            let procs = inspector.list_running().expect("list running");
            for p in procs {
                if p.pid == pid
                    && let Some(resolved) = resolve_process_candidate(&p, None)
                    && canonical_tdata_key(&resolved.tdata_path) == canonical_tdata_key(&tdata_dir)
                {
                    detected = true;
                    break;
                }
            }
            if detected {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(detected, "SysinfoProcessInspector must resolve cmd.exe -workdir child");

    // Also verify renamed executable resolution via -workdir
    let renamed_proc = DiscoveryProcessInfo {
        pid: 99_991,
        name: "custom_tg_renamed.exe".to_string(),
        exe_path: Some(client_dir.join("custom_tg_renamed.exe")),
        cmd: vec![
            "custom_tg_renamed.exe".to_string(),
            "-workdir".to_string(),
            client_dir_str.clone(),
        ],
        cwd: None,
    };
    let renamed_resolved =
        resolve_process_candidate(&renamed_proc, None).expect("resolve renamed .exe -workdir");
    assert_eq!(
        canonical_tdata_key(&renamed_resolved.tdata_path),
        canonical_tdata_key(&tdata_dir)
    );

    // 3. Acquire ProcessGuard lease -> closes child, tunnels HTTP CONNECT via loopback relay, drops lease -> RAII relaunch
    let targeted_closer = Arc::new(TargetedKillWindowCloser {
        target_pid: pid,
        stop_file: stop_file.clone(),
        child: std::sync::Mutex::new(Some(kill_guard)),
        inner: Win32WindowCloser,
    });
    let guard = ProcessGuard::with_deps(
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

    let closer_check = Win32WindowCloser;
    {
        let lease = guard
            .acquire(
                AcquireOptions {
                    client_id: "t303_client".to_string(),
                    tdata_path: tdata_dir.clone(),
                    auto_restart: true,
                    force_close: false,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                CancellationToken::new(),
            )
            .await
            .expect("acquire ProcessGuard lease");
        assert!(lease.was_client_closed());
        assert!(!closer_check.is_pid_alive(pid));
        assert!(!relaunch_out.exists(), "must not relaunch before lease drops");

        // Resolve Windows system proxy (http=...;https=...) -> loopback SOCKS5-to-HTTP-CONNECT relay
        let reader = Arc::new(MockSystemProxyReader {
            wininet: Some(RawSystemProxySettings {
                proxy_enable: true,
                proxy_server: Some(format!("http={http_addr};https={http_addr}")),
                proxy_override: Some("<local>;127.0.0.1".to_string()),
                auto_config_url: None,
                auto_detect: false,
            }),
        });
        let cancel = CancellationToken::new();
        let resolved_proxy = resolve_proxy_with_reader(
            &ProxyConfig {
                mode: ProxyMode::System,
                custom_url: None,
            },
            reader,
            &cancel,
        )
        .await
        .expect("resolve HTTP CONNECT system proxy");
        let relay_addr = resolved_proxy
            .relay_guard
            .as_ref()
            .expect("HTTP CONNECT must spawn loopback relay")
            .local_addr();
        let proxy_url = resolved_proxy.proxy_url.as_deref().expect("relay proxy_url");
        let rest = proxy_url.strip_prefix("socks5://").expect("socks5://");
        let (userinfo, _) = rest.split_once('@').expect("relay auth userinfo");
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
        sock.write_all(&conn_req).await.expect("socks5 CONNECT");
        let mut conn_resp = [0u8; 10];
        sock.read_exact(&mut conn_resp).await.expect("CONNECT resp");
        assert_eq!(conn_resp[..2], [0x05, 0x00]);

        let payload = b"T3-03-HTTP-CONNECT-RELAY";
        sock.write_all(payload).await.expect("write payload");
        let mut echoed = vec![0u8; payload.len()];
        sock.read_exact(&mut echoed).await.expect("read echo");
        assert_eq!(&echoed, payload);
        assert!(connect_count.load(Ordering::SeqCst) >= 1);
    }

    // 4. Verify RAII relaunch preserved -workdir on Drop(lease)
    let relaunch_deadline = Instant::now() + Duration::from_secs(15);
    let mut relaunched_text = String::new();
    while Instant::now() < relaunch_deadline {
        if relaunch_out.is_file()
            && let Ok(text) = fs::read_to_string(&relaunch_out)
            && !text.trim().is_empty()
        {
            relaunched_text = text;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        relaunched_text.contains("-workdir") && relaunched_text.contains(&client_dir_str),
        "RAII relaunch must preserve -workdir {client_dir_str}, got {relaunched_text:?}"
    );

    http_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn t3_04_proxy_multiprotocol_relay_and_dialog_filters() {
    use std::sync::Arc;
    use grammers_tl_types as tl;
    use tg_archive_lib::telegram::active_filter::{
        DialogMetadataForFolder, FolderSpec, PruningDecision, classify_dialog_stage_opt,
        deduplicate_dialogs_by_peer, match_dialog_folders,
    };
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

    // 1. Multi-protocol ProxyServer (`http=...;socks=...`) selects native socks5://
    let multi_socks_reader = Arc::new(MockSystemProxyReader {
        wininet: Some(RawSystemProxySettings {
            proxy_enable: true,
            proxy_server: Some(format!("http={http_addr};socks=127.0.0.1:17891")),
            proxy_override: None,
            auto_config_url: None,
            auto_detect: false,
        }),
    });
    let resolved_socks = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::System,
            custom_url: None,
        },
        multi_socks_reader,
        &cancel,
    )
    .await
    .expect("resolve multi-protocol http+socks");
    assert_eq!(
        resolved_socks.proxy_url.as_deref(),
        Some("socks5://127.0.0.1:17891")
    );
    assert!(resolved_socks.relay_guard.is_none());

    // 2. Multi-protocol HTTP/HTTPS (`http=...;https=...`) spawns authenticated loopback SOCKS5 relay
    let multi_http_reader = Arc::new(MockSystemProxyReader {
        wininet: Some(RawSystemProxySettings {
            proxy_enable: true,
            proxy_server: Some(format!("http={http_addr};https={http_addr}")),
            proxy_override: Some("<local>;127.0.0.1".to_string()),
            auto_config_url: None,
            auto_detect: false,
        }),
    });
    let resolved_relay = resolve_proxy_with_reader(
        &ProxyConfig {
            mode: ProxyMode::System,
            custom_url: None,
        },
        multi_http_reader,
        &cancel,
    )
    .await
    .expect("resolve multi-protocol http+https via loopback relay");
    let relay_addr = resolved_relay
        .relay_guard
        .as_ref()
        .expect("loopback relay guard")
        .local_addr();
    let proxy_url = resolved_relay.proxy_url.as_deref().expect("relay URL");
    let rest = proxy_url.strip_prefix("socks5://").expect("socks5://");
    let (userinfo, _) = rest.split_once('@').expect("userinfo");
    let (relay_user, relay_pass) = userinfo.split_once(':').expect("user:pass");

    // Verify wrong credentials rejected and valid credentials tunnel end-to-end
    {
        let mut bad = TcpStream::connect(relay_addr).await.expect("connect relay");
        bad.write_all(&[0x05, 0x01, 0x02]).await.expect("greet");
        let mut g = [0u8; 2];
        bad.read_exact(&mut g).await.expect("greet resp");
        assert_eq!(g, [0x05, 0x02]);
        bad.write_all(&[0x01, 3, b'b', b'a', b'd', 3, b'p', b'w', b'd'])
            .await
            .expect("bad auth");
        let mut a = [0u8; 2];
        bad.read_exact(&mut a).await.expect("bad auth resp");
        assert_ne!(a[1], 0x00);
    }
    {
        let mut ok = TcpStream::connect(relay_addr).await.expect("connect relay");
        ok.write_all(&[0x05, 0x01, 0x02]).await.expect("greet");
        let mut g = [0u8; 2];
        ok.read_exact(&mut g).await.expect("greet resp");
        assert_eq!(g, [0x05, 0x02]);
        let mut auth = vec![0x01, relay_user.len() as u8];
        auth.extend_from_slice(relay_user.as_bytes());
        auth.push(relay_pass.len() as u8);
        auth.extend_from_slice(relay_pass.as_bytes());
        ok.write_all(&auth).await.expect("valid auth");
        let mut a = [0u8; 2];
        ok.read_exact(&mut a).await.expect("valid auth resp");
        assert_eq!(a, [0x01, 0x00]);

        let std::net::IpAddr::V4(v4) = echo_addr.ip() else {
            panic!("expected IPv4 echo addr");
        };
        let mut req = vec![0x05, 0x01, 0x00, 0x01];
        req.extend_from_slice(&v4.octets());
        req.extend_from_slice(&echo_addr.port().to_be_bytes());
        ok.write_all(&req).await.expect("CONNECT");
        let mut resp = [0u8; 10];
        ok.read_exact(&mut resp).await.expect("CONNECT resp");
        assert_eq!(resp[..2], [0x05, 0x00]);

        let msg = b"T3-04-RELAY-FILTERS";
        ok.write_all(msg).await.expect("write payload");
        let mut echoed = vec![0u8; msg.len()];
        ok.read_exact(&mut echoed).await.expect("read echo");
        assert_eq!(&echoed, msg);
    }

    // 3. Pair with GetDialogFilters FolderSpec + pruning + deduplication + Store folder query
    let archive_filter = tl::enums::DialogFilter::Filter(tl::types::DialogFilter {
        contacts: false,
        non_contacts: false,
        groups: true,
        broadcasts: false,
        bots: false,
        exclude_muted: true,
        exclude_read: false,
        exclude_archived: true,
        title_noanimate: false,
        id: 10,
        title: tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
            text: "项目归档".to_string(),
            entities: Vec::new(),
        }),
        emoticon: None,
        color: None,
        pinned_peers: vec![],
        include_peers: vec![tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
            channel_id: 900_001,
            access_hash: 0,
        })],
        exclude_peers: vec![tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
            channel_id: 900_002,
            access_hash: 0,
        })],
    });
    let chatlist_filter = tl::enums::DialogFilter::Chatlist(tl::types::DialogFilterChatlist {
        has_my_invites: false,
        title_noanimate: false,
        id: 11,
        title: tl::enums::TextWithEntities::Entities(tl::types::TextWithEntities {
            text: "技术频道".to_string(),
            entities: Vec::new(),
        }),
        emoticon: None,
        color: None,
        pinned_peers: vec![],
        include_peers: vec![tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
            channel_id: 900_001,
            access_hash: 0,
        })],
    });
    let specs = vec![
        FolderSpec::from_tl(&archive_filter, 100_001_001).expect("archive FolderSpec"),
        FolderSpec::from_tl(&chatlist_filter, 100_001_001).expect("chatlist FolderSpec"),
    ];

    let base_ts = 1_764_547_200_i64;
    let folder_hits = match_dialog_folders(
        &specs,
        &DialogMetadataForFolder {
            peer_id: -1_000_000_900_001,
            chat_type: ChatType::PrivateGroup,
            is_contact: false,
            is_bot: false,
            is_muted: true, // Still included via explicit include_peers
            is_read: false,
            is_archived: false,
        },
    );
    assert_eq!(folder_hits, vec!["项目归档".to_string(), "技术频道".to_string()]);
    assert!(
        match_dialog_folders(
            &specs,
            &DialogMetadataForFolder {
                peer_id: -1_000_000_900_002,
                chat_type: ChatType::PrivateGroup,
                is_contact: false,
                is_bot: false,
                is_muted: false,
                is_read: false,
                is_archived: false,
            },
        )
        .is_empty(),
        "excluded peer must not match folder"
    );

    assert_eq!(
        classify_dialog_stage_opt(base_ts - 60, Some(base_ts - 3600), Some(base_ts))
            .expect("stage"),
        PruningDecision::Include
    );
    let deduped = deduplicate_dialogs_by_peer(vec![
        DialogItem {
            account_id: "acc_1001".to_string(),
            peer_id: -1_000_000_900_001,
            title: "项目讨论群".to_string(),
            username: Some("project_chat".to_string()),
            chat_type: ChatType::PrivateGroup,
            folders: vec!["项目归档".to_string()],
            last_message_at: base_ts - 120,
            last_message_preview: "old".to_string(),
            unread_count: 1,
            synced_at: base_ts - 10,
        },
        DialogItem {
            account_id: "acc_1001".to_string(),
            peer_id: -1_000_000_900_001,
            title: "项目讨论群 Alpha-Sentinel".to_string(),
            username: Some("project_chat".to_string()),
            chat_type: ChatType::PrivateGroup,
            folders: folder_hits,
            last_message_at: base_ts - 60,
            last_message_preview: "new".to_string(),
            unread_count: 2,
            synced_at: base_ts,
        },
    ]);
    assert_eq!(deduped.len(), 1);

    let tmp = TempArtifactsDir::new("t304");
    let store = Store::open(&tmp.path().join("app.db")).expect("open store");
    let _ = seed_clients(&store);
    store
        .replace_account_dialogs("acc_1001", &deduped)
        .expect("persist folder-tagged dialog");
    let queried = store
        .query_dialogs(&DialogQueryFilter {
            folder: Some("项目归档".to_string()),
            ..Default::default()
        })
        .expect("query by folder");
    assert_eq!(queried.len(), 1);
    assert_eq!(queried[0].title, "项目讨论群 Alpha-Sentinel");

    drop(resolved_relay);
    http_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn t3_07_multi_account_takeout_documents_and_images_limit() {
    use std::collections::{BTreeMap, HashSet};
    use tg_archive_lib::formatter::agent_bundle::{
        AttachmentStatus, BundleAttachment, BundleConfig, BundleDialogData, BundleMessage,
        ExportBundleWriter, SpeakerInfo, sanitize_media_filename,
    };
    use tg_archive_lib::models::{ExportProgressEvent, ExportTarget, ExportTaskRequest, MediaPolicy};
    use tg_archive_lib::telegram::exporter::{
        MediaClass, VecExportProgressSink, deduplicate_export_targets, export_batch,
        should_download_media,
    };
    use tg_archive_lib::telegram::tdata_bridge::PasscodeVault;
    use tokio_util::sync::CancellationToken;

    // 1. Verify MediaPolicy::DocumentsAndImages + 25 MiB exact boundary
    let max_mb = 25_u32;
    let limit_bytes = u64::from(max_mb) * 1024 * 1024;
    assert_eq!(
        should_download_media(MediaPolicy::DocumentsAndImages, MediaClass::Photo, Some(1_048_576), max_mb),
        Ok(())
    );
    assert_eq!(
        should_download_media(MediaPolicy::DocumentsAndImages, MediaClass::DocumentFile, Some(limit_bytes), max_mb),
        Ok(())
    );
    assert_eq!(
        should_download_media(MediaPolicy::DocumentsAndImages, MediaClass::ImageDocument, Some(limit_bytes), max_mb),
        Ok(())
    );
    assert_eq!(
        should_download_media(MediaPolicy::DocumentsAndImages, MediaClass::DocumentFile, Some(limit_bytes + 1), max_mb),
        Err("exceeds_max_file_size")
    );
    assert_eq!(
        should_download_media(MediaPolicy::DocumentsAndImages, MediaClass::Video, Some(1024), max_mb),
        Err("policy_excluded")
    );

    // 2. Verify multi-account target deduplication across client_alpha + client_beta
    let deduped_targets = deduplicate_export_targets(&[
        ExportTarget {
            account_id: "acc_1001".to_string(),
            peer_id: 1_000_000,
        },
        ExportTarget {
            account_id: "acc_1001".to_string(),
            peer_id: 1_000_000,
        },
        ExportTarget {
            account_id: "acc_2001".to_string(),
            peer_id: 1_000_002,
        },
    ]);
    assert_eq!(deduped_targets.len(), 2);

    // 3. Emit multi-account bundle reflecting DocumentsAndImages + size limit skips
    let tmp = TempArtifactsDir::new("t307");
    let out_dir = tmp.path().join("bundle_t307");
    let config = BundleConfig {
        run_id: "run_t307".to_string(),
        started_at: 1_764_547_000,
        start_ts: Some(1_761_955_200),
        end_ts: Some(1_764_547_200),
        incremental: false,
        media_policy: MediaPolicy::DocumentsAndImages,
        max_file_size_mb: max_mb,
        export_markdown: true,
        export_jsonl: true,
        output_dir: out_dir.clone(),
        timezone_offset_minutes: 480,
    };
    let mut writer = ExportBundleWriter::new(config).expect("ExportBundleWriter");

    let acc1 = AccountSlot {
        id: "acc_1001".to_string(),
        client_id: "client_alpha".to_string(),
        slot_index: 0,
        user_id: 100_001_001,
        dc_id: 5,
        display_name: Some("Alice".to_string()),
        username: Some("alice_dev".to_string()),
        phone_masked: None,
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
        phone_masked: None,
        last_synced_at: Some(1_764_547_200),
    };

    let dialog1 = DialogItem {
        account_id: acc1.id.clone(),
        peer_id: 1_000_000,
        title: "项目讨论群 Alpha-Sentinel".to_string(),
        username: Some("alpha_group".to_string()),
        chat_type: ChatType::PrivateGroup,
        folders: vec!["项目归档".to_string()],
        last_message_at: 1_764_540_100,
        last_message_preview: "notes.pdf".to_string(),
        unread_count: 0,
        synced_at: 1_764_547_200,
    };
    let dialog2 = DialogItem {
        account_id: acc3.id.clone(),
        peer_id: 1_000_002,
        title: "研发同步群 Beta-Sentinel".to_string(),
        username: Some("beta_sync".to_string()),
        chat_type: ChatType::Supergroup,
        folders: vec!["技术频道".to_string()],
        last_message_at: 1_764_540_200,
        last_message_preview: "diagram.png".to_string(),
        unread_count: 0,
        synced_at: 1_764_547_200,
    };

    let layout1 = writer.allocate_dialog_layout(&acc1, &dialog1).expect("layout1");
    let mut used1 = HashSet::new();
    let pdf_name = sanitize_media_filename(Some("notes.pdf"), 1, "pdf", layout1.media_max_units, &mut used1);
    let att_ok = BundleAttachment {
        msg_id: 1,
        attachment_index: 0,
        kind: "document".to_string(),
        original_filename: Some("notes.pdf".to_string()),
        mime_type: Some("application/pdf".to_string()),
        size_bytes: Some(limit_bytes),
        status: AttachmentStatus::Downloaded,
        reason: None,
        rel_path: Some(format!("media/{pdf_name}")),
    };
    let att_over = BundleAttachment {
        msg_id: 2,
        attachment_index: 0,
        kind: "document".to_string(),
        original_filename: Some("oversized.zip".to_string()),
        mime_type: Some("application/zip".to_string()),
        size_bytes: Some(limit_bytes + 1),
        status: AttachmentStatus::Skipped,
        reason: Some("exceeds_max_file_size".to_string()),
        rel_path: None,
    };
    let mut speakers = BTreeMap::new();
    speakers.insert(
        100_001_001,
        SpeakerInfo {
            user_id: 100_001_001,
            name: "Alice".to_string(),
            username: Some("alice_dev".to_string()),
            is_bot: false,
            speaker_type: "user".to_string(),
            rank: None,
        },
    );
    writer
        .write_dialog_bundle(
            &layout1,
            &BundleDialogData {
                account: acc1.clone(),
                dialog: dialog1,
                messages: vec![
                    BundleMessage {
                        msg_id: 1,
                        timestamp: 1_764_540_000,
                        sender_id: Some(100_001_001),
                        sender_name: Some("Alice".to_string()),
                        sender_username: Some("alice_dev".to_string()),
                        sender_rank: None,
                        reply_to_msg_id: None,
                        reply_snippet: None,
                        fwd_from: None,
                        edited_at: None,
                        topic_id: None,
                        topic_title: None,
                        text: "边界体积文档".to_string(),
                        is_service: false,
                        service_action: None,
                        attachments: vec![att_ok.clone()],
                    },
                    BundleMessage {
                        msg_id: 2,
                        timestamp: 1_764_540_100,
                        sender_id: Some(100_001_001),
                        sender_name: Some("Alice".to_string()),
                        sender_username: Some("alice_dev".to_string()),
                        sender_rank: None,
                        reply_to_msg_id: None,
                        reply_snippet: None,
                        fwd_from: None,
                        edited_at: None,
                        topic_id: None,
                        topic_title: None,
                        text: "超限压缩包".to_string(),
                        is_service: false,
                        service_action: None,
                        attachments: vec![att_over.clone()],
                    },
                ],
                speakers: speakers.clone(),
                attachments: vec![att_ok, att_over],
                watermark_before_msg_id: None,
                watermark_after_msg_id: Some(2),
            },
        )
        .expect("write bundle 1");
    fs::write(layout1.media_dir.join(&pdf_name), b"synthetic-pdf").expect("write media 1");

    let layout2 = writer.allocate_dialog_layout(&acc3, &dialog2).expect("layout2");
    let mut used2 = HashSet::new();
    let img_name = sanitize_media_filename(Some("diagram.png"), 10, "png", layout2.media_max_units, &mut used2);
    let att_img = BundleAttachment {
        msg_id: 10,
        attachment_index: 0,
        kind: "photo".to_string(),
        original_filename: Some("diagram.png".to_string()),
        mime_type: Some("image/png".to_string()),
        size_bytes: Some(2048),
        status: AttachmentStatus::Downloaded,
        reason: None,
        rel_path: Some(format!("media/{img_name}")),
    };
    writer
        .write_dialog_bundle(
            &layout2,
            &BundleDialogData {
                account: acc3.clone(),
                dialog: dialog2,
                messages: vec![BundleMessage {
                    msg_id: 10,
                    timestamp: 1_764_540_200,
                    sender_id: Some(200_002_001),
                    sender_name: Some("Carol".to_string()),
                    sender_username: Some("carol_qa".to_string()),
                    sender_rank: None,
                    reply_to_msg_id: None,
                    reply_snippet: None,
                    fwd_from: None,
                    edited_at: None,
                    topic_id: None,
                    topic_title: None,
                    text: "多账号图片附件".to_string(),
                    is_service: false,
                    service_action: None,
                    attachments: vec![att_img.clone()],
                }],
                speakers,
                attachments: vec![att_img],
                watermark_before_msg_id: None,
                watermark_after_msg_id: Some(10),
            },
        )
        .expect("write bundle 2");
    fs::write(layout2.media_dir.join(&img_name), b"synthetic-png").expect("write media 2");

    let summary_path = writer
        .finalize_summary(&ExportRunSummary {
            run_id: "run_t307".to_string(),
            started_at: 1_764_547_000,
            finished_at: 1_764_547_100,
            output_dir: writer.bundle_root().to_string_lossy().into_owned(),
            total_dialogs: 2,
            exported_dialogs: 2,
            failed_dialogs: 0,
            total_messages: 3,
            total_media: 2,
            status: "completed".to_string(),
            errors: Vec::new(),
        })
        .expect("finalize summary");

    let summary: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&summary_path).expect("read summary"))
            .expect("parse summary");
    assert_eq!(summary["media_policy"], "documents_and_images");
    assert_eq!(summary["max_file_size_mb"], 25);
    assert_eq!(summary["dialogs"].as_array().map(Vec::len), Some(2));
    assert_eq!(summary["totals"]["total_media_downloaded"], 2);

    let manifest1: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&layout1.manifest_path).expect("read manifest1"),
    )
    .expect("parse manifest1");
    assert_eq!(manifest1["attachments"][0]["status"], "downloaded");
    assert_eq!(manifest1["attachments"][1]["status"], "skipped");
    assert_eq!(manifest1["attachments"][1]["reason"], "exceeds_max_file_size");

    // 4. Also exercise export_batch multi-client/multi-account grouping & Store persistence
    let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("ephemeral port");
    let closed_port = closed_listener.local_addr().expect("addr").port();
    drop(closed_listener);

    let tdata_alpha = tmp.path().join("alpha").join("tdata");
    let tdata_beta = tmp.path().join("beta").join("tdata");
    write_synthetic_tdata(&tdata_alpha, "", &[(0, 5, 100_001_001, [0x11u8; 256])]);
    write_synthetic_tdata(&tdata_beta, "", &[(0, 1, 200_002_001, [0x33u8; 256])]);

    let store = Store::open(&tmp.path().join("app.db")).expect("open store");
    let c_alpha = ClientWithAccounts {
        id: "client_alpha".to_string(),
        display_name: "桌面客户端 Alpha".to_string(),
        tdata_path: tdata_alpha.to_string_lossy().into_owned(),
        exe_path: None,
        launch_args: Vec::new(),
        proxy: ProxyConfig {
            mode: ProxyMode::Custom,
            custom_url: Some(format!("socks5://127.0.0.1:{closed_port}")),
        },
        auto_restart_client: false,
        running_pid: None,
        passcode_locked: false,
        passcode_unlocked: true,
        accounts: vec![acc1.clone()],
    };
    let c_beta = ClientWithAccounts {
        id: "client_beta".to_string(),
        display_name: "桌面客户端 Beta".to_string(),
        tdata_path: tdata_beta.to_string_lossy().into_owned(),
        exe_path: None,
        launch_args: Vec::new(),
        proxy: ProxyConfig {
            mode: ProxyMode::Custom,
            custom_url: Some(format!("socks5://127.0.0.1:{closed_port}")),
        },
        auto_restart_client: false,
        running_pid: None,
        passcode_locked: false,
        passcode_unlocked: true,
        accounts: vec![acc3.clone()],
    };
    store.upsert_clients(&[c_alpha, c_beta]).expect("upsert clients");
    store.upsert_accounts("client_alpha", &[acc1]).expect("upsert acc1");
    store.upsert_accounts("client_beta", &[acc3]).expect("upsert acc3");

    let batch_out = tmp.path().join("batch_out");
    fs::create_dir_all(&batch_out).expect("create batch_out");
    let req = ExportTaskRequest {
        targets: deduped_targets,
        start_ts: Some(1_761_955_200),
        end_ts: Some(1_764_547_200),
        incremental: false,
        media_policy: MediaPolicy::DocumentsAndImages,
        max_file_size_mb: max_mb,
        export_markdown: true,
        export_jsonl: true,
        output_dir: batch_out.to_string_lossy().into_owned(),
        timezone_offset_minutes: 480,
        force_close_running: false,
    };
    let sink = VecExportProgressSink::new();
    let batch_summary = export_batch(
        &store,
        &PasscodeVault::new(),
        &tg_archive_lib::discovery::ProcessGuard::new(),
        &req,
        &sink,
        CancellationToken::new(),
    )
    .await
    .expect("export_batch returns structured summary");
    assert_eq!(batch_summary.total_dialogs, 2);
    let events = sink.take_events();
    let preparing_clients: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ExportProgressEvent::ClientPreparing { client_id, .. } => Some(client_id.as_str()),
            _ => None,
        })
        .collect();
    assert!(preparing_clients.contains(&"client_alpha"));
    assert!(preparing_clients.contains(&"client_beta"));
}

#[tokio::test]
async fn t3_11_real_export_batch_cancel_raii_relaunch_under_3s_and_history() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;
    use tg_archive_lib::discovery::{
        DiscoveryProcessInfo, ProcessGuard, ProcessGuardConfig,
    };
    use tg_archive_lib::models::{ExportProgressEvent, ExportTarget, ExportTaskRequest, MediaPolicy};
    use tg_archive_lib::state::{ActiveTaskKind, AppState};
    use tg_archive_lib::telegram::exporter::{VecExportProgressSink, export_batch};
    use tokio::net::TcpListener;

    let tmp = TempArtifactsDir::new("t311");
    let client_root = tmp.path().join("CancelClient");
    let tdata_dir = client_root.join("tdata");
    write_synthetic_tdata(&tdata_dir, "", &[(0, 2, 100_001_001, [0x55u8; 256])]);

    let blackhole = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind blackhole proxy");
    let blackhole_addr = blackhole.local_addr().expect("blackhole addr");
    let connected_notify = Arc::new(tokio::sync::Notify::new());
    let connected_signal = Arc::clone(&connected_notify);
    let blackhole_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = blackhole.accept().await {
            held.push(sock);
            connected_signal.notify_one();
        }
    });

    let db_path = tmp.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");
    let acc = AccountSlot {
        id: "client_cancel:100001001".to_string(),
        client_id: "client_cancel".to_string(),
        slot_index: 0,
        user_id: 100_001_001,
        dc_id: 2,
        display_name: Some("Alice".to_string()),
        username: Some("alice_dev".to_string()),
        phone_masked: None,
        last_synced_at: None,
    };
    let exe_path = client_root.join("custom_client.exe");
    let launch_args = vec![
        "-workdir".to_string(),
        client_root.to_string_lossy().into_owned(),
    ];
    let client = ClientWithAccounts {
        id: "client_cancel".to_string(),
        display_name: "桌面客户端 Cancel".to_string(),
        tdata_path: tdata_dir.to_string_lossy().into_owned(),
        exe_path: Some(exe_path.to_string_lossy().into_owned()),
        launch_args: launch_args.clone(),
        proxy: ProxyConfig {
            mode: ProxyMode::Custom,
            custom_url: Some(format!("socks5://{blackhole_addr}")),
        },
        auto_restart_client: true,
        running_pid: Some(88_810),
        passcode_locked: false,
        passcode_unlocked: true,
        accounts: vec![acc.clone()],
    };
    store.upsert_clients(&[client]).expect("upsert client");
    store
        .upsert_accounts("client_cancel", &[acc])
        .expect("upsert account");

    let proc_info = DiscoveryProcessInfo {
        pid: 88_810,
        name: "custom_client.exe".to_string(),
        exe_path: Some(exe_path.clone()),
        cmd: vec![
            exe_path.to_string_lossy().into_owned(),
            launch_args[0].clone(),
            launch_args[1].clone(),
        ],
        cwd: Some(client_root.clone()),
    };
    let closer = Arc::new(ImmediateWindowCloser {
        wm_close_calls: AtomicUsize::new(0),
        alive_pids: std::sync::Mutex::new(vec![88_810]),
    });
    let launcher = Arc::new(RecordingLauncher::default());
    let guard = ProcessGuard::with_deps(
        Arc::new(StaticInspector(vec![proc_info])),
        closer.clone(),
        launcher.clone(),
        ProcessGuardConfig {
            wm_close_timeout: Duration::from_millis(50),
            end_session_timeout: Duration::from_millis(50),
            poll_interval: Duration::from_millis(10),
            tcp_drain_delay: Duration::from_millis(100),
        },
    );

    let app_state = Arc::new(AppState::with_store(store));
    let (task_guard, cancel) = app_state
        .try_begin_task(ActiveTaskKind::Export)
        .expect("begin export task");

    let out_dir = tmp.path().join("exports");
    fs::create_dir_all(&out_dir).expect("create exports dir");
    let req = ExportTaskRequest {
        targets: vec![ExportTarget {
            account_id: "client_cancel:100001001".to_string(),
            peer_id: -1_001_234_567_890,
        }],
        start_ts: None,
        end_ts: None,
        incremental: true,
        media_policy: MediaPolicy::MetadataOnly,
        max_file_size_mb: 0,
        export_markdown: true,
        export_jsonl: true,
        output_dir: out_dir.to_string_lossy().into_owned(),
        timezone_offset_minutes: 480,
        force_close_running: true,
    };

    let state_for_cancel = Arc::clone(&app_state);
    let wait_connected = Arc::clone(&connected_notify);
    tokio::spawn(async move {
        wait_connected.notified().await;
        assert!(state_for_cancel.cancel_active_task());
    });

    let sink = VecExportProgressSink::new();
    let started = Instant::now();
    let res = export_batch(
        &app_state.store,
        &app_state.passcode_vault,
        &guard,
        &req,
        &sink,
        cancel,
    )
    .await;
    let elapsed = started.elapsed();

    assert!(matches!(res, Err(AppError::Cancelled)), "got {res:?}");
    assert!(
        elapsed < Duration::from_secs(3),
        "real export_batch mid-task cancel + RAII relaunch took {elapsed:?} (>= 3s)"
    );
    assert_eq!(closer.wm_close_calls.load(Ordering::SeqCst), 1);

    let launched = launcher.0.lock().unwrap_or_else(|p| p.into_inner());
    assert_eq!(launched.len(), 1, "must relaunch client exactly once");
    assert_eq!(launched[0].exe_path, exe_path);
    assert_eq!(launched[0].launch_args, launch_args);

    let events = sink.take_events();
    assert!(events.iter().any(|e| matches!(
        e,
        ExportProgressEvent::ClientRestored {
            client_id,
            relaunched: true
        } if client_id == "client_cancel"
    )));
    assert!(events.iter().any(|e| matches!(e, ExportProgressEvent::Cancelling { .. })));
    assert!(events.iter().any(|e| matches!(
        e,
        ExportProgressEvent::RunFinished { summary } if summary.status == "cancelled"
    )));

    let history = app_state
        .store
        .list_export_runs(10)
        .expect("list export runs");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].status, "cancelled");
    assert!(Path::new(&history[0].output_dir).join("summary.json").is_file());

    drop(task_guard);
    assert_eq!(app_state.active_task_kind(), None);
    blackhole_task.abort();
}

#[tokio::test]
async fn t3_12_proxy_disabled_direct_metadata_only_and_negative_tz() {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tg_archive_lib::formatter::agent_bundle::{
        AttachmentStatus, BundleAttachment, BundleConfig, BundleDialogData, BundleMessage,
        ExportBundleWriter, SpeakerInfo,
    };
    use tg_archive_lib::models::MediaPolicy;
    use tg_archive_lib::telegram::exporter::{MediaClass, should_download_media};
    use tg_archive_lib::telegram::proxy::{RawSystemProxySettings, resolve_proxy_with_reader};
    use tokio_util::sync::CancellationToken;

    // 1. ProxyEnable=0 -> Direct/TUN mode (ignores ProxyServer)
    let reader = Arc::new(MockSystemProxyReader {
        wininet: Some(RawSystemProxySettings {
            proxy_enable: false,
            proxy_server: Some("127.0.0.1:7890".to_string()),
            proxy_override: None,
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
        &CancellationToken::new(),
    )
    .await
    .expect("resolve disabled proxy");
    assert!(resolved.proxy_url.is_none());
    assert!(resolved.relay_guard.is_none());
    assert_eq!(resolved.effective_label, "direct");

    // 2. MetadataOnly rejects all downloadable media classes
    for class in [
        MediaClass::Photo,
        MediaClass::ImageDocument,
        MediaClass::DocumentFile,
        MediaClass::Video,
        MediaClass::Audio,
        MediaClass::Sticker,
    ] {
        assert_eq!(
            should_download_media(MediaPolicy::MetadataOnly, class, Some(1024), 0),
            Err("metadata_only")
        );
    }

    // 3. ExportBundleWriter with MediaPolicy::MetadataOnly + timezone_offset_minutes = -300 (UTC-05:00)
    let tmp = TempArtifactsDir::new("t312");
    let config = BundleConfig {
        run_id: "run_t312".to_string(),
        started_at: 1_764_547_200,
        start_ts: None,
        end_ts: None,
        incremental: true,
        media_policy: MediaPolicy::MetadataOnly,
        max_file_size_mb: 0,
        export_markdown: true,
        export_jsonl: true,
        output_dir: tmp.path().to_path_buf(),
        timezone_offset_minutes: -300,
    };
    let mut writer = ExportBundleWriter::new(config).expect("ExportBundleWriter");
    let acc = AccountSlot {
        id: "acc_1001".to_string(),
        client_id: "client_alpha".to_string(),
        slot_index: 0,
        user_id: 100_001_001,
        dc_id: 5,
        display_name: Some("Alice".to_string()),
        username: Some("alice_dev".to_string()),
        phone_masked: None,
        last_synced_at: Some(1_764_547_200),
    };
    let dialog = DialogItem {
        account_id: acc.id.clone(),
        peer_id: 500_001,
        title: "项目讨论群".to_string(),
        username: Some("project_discussion".to_string()),
        chat_type: ChatType::PrivateGroup,
        folders: vec!["常用群组".to_string()],
        last_message_at: 1_764_547_200, // 2025-12-01T00:00:00Z -> 2025-11-30T19:00:00-05:00
        last_message_preview: "notes.pdf".to_string(),
        unread_count: 0,
        synced_at: 1_764_547_200,
    };
    let layout = writer.allocate_dialog_layout(&acc, &dialog).expect("layout");
    let att = BundleAttachment {
        msg_id: 1,
        attachment_index: 0,
        kind: "document".to_string(),
        original_filename: Some("notes.pdf".to_string()),
        mime_type: Some("application/pdf".to_string()),
        size_bytes: Some(2048),
        status: AttachmentStatus::MetadataOnly,
        reason: Some("metadata_only".to_string()),
        rel_path: None,
    };
    let mut speakers = BTreeMap::new();
    speakers.insert(
        100_001_001,
        SpeakerInfo {
            user_id: 100_001_001,
            name: "Alice".to_string(),
            username: Some("alice_dev".to_string()),
            is_bot: false,
            speaker_type: "user".to_string(),
            rank: None,
        },
    );
    writer
        .write_dialog_bundle(
            &layout,
            &BundleDialogData {
                account: acc,
                dialog,
                messages: vec![BundleMessage {
                    msg_id: 1,
                    timestamp: 1_764_547_200,
                    sender_id: Some(100_001_001),
                    sender_name: Some("Alice".to_string()),
                    sender_username: Some("alice_dev".to_string()),
                    sender_rank: None,
                    reply_to_msg_id: None,
                    reply_snippet: None,
                    fwd_from: None,
                    edited_at: None,
                    topic_id: None,
                    topic_title: None,
                    text: "负时区跨日消息".to_string(),
                    is_service: false,
                    service_action: None,
                    attachments: vec![att.clone()],
                }],
                speakers,
                attachments: vec![att],
                watermark_before_msg_id: None,
                watermark_after_msg_id: Some(1),
            },
        )
        .expect("write bundle");

    let summary_path = writer
        .finalize_summary(&ExportRunSummary {
            run_id: "run_t312".to_string(),
            started_at: 1_764_547_200,
            finished_at: 1_764_547_260,
            output_dir: writer.bundle_root().to_string_lossy().into_owned(),
            total_dialogs: 1,
            exported_dialogs: 1,
            failed_dialogs: 0,
            total_messages: 1,
            total_media: 0,
            status: "completed".to_string(),
            errors: Vec::new(),
        })
        .expect("finalize summary");

    let summary: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&summary_path).expect("read summary"))
            .expect("parse summary");
    assert_eq!(summary["timezone_label"], "UTC-05:00");
    assert_eq!(summary["media_policy"], "metadata_only");
    assert_eq!(summary["totals"]["total_media_downloaded"], 0);

    let chat_md = fs::read_to_string(&layout.markdown_path).expect("read chat.md");
    assert!(chat_md.contains("UTC-05:00"), "chat.md must display UTC-05:00");
    assert!(chat_md.contains("2025-11-30"), "negative offset must shift UTC midnight to 2025-11-30");

    let jsonl = fs::read_to_string(&layout.jsonl_path).expect("read messages.jsonl");
    assert!(jsonl.contains("-05:00"), "messages.jsonl must emit -05:00 timestamp");
    assert!(jsonl.contains("\"metadata_only\""));
    let media_file_count = if layout.media_dir.exists() {
        fs::read_dir(&layout.media_dir)
            .expect("read media dir")
            .count()
    } else {
        0
    };
    assert_eq!(
        media_file_count, 0,
        "metadata_only must not download any files into media/"
    );
}
