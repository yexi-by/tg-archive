use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OpenFlags};
use tg_archive_lib::db::Store;
use tg_archive_lib::error::{AppError, UiError, sanitize_error_message};
use tg_archive_lib::models::{
    AccountSlot, ClientWithAccounts, ExportProgressEvent, ExportRunSummary, ExportTarget,
    ExportTaskRequest, ExportWatermark, MediaPolicy, ProxyConfig, ProxyMode,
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
        let dir = artifacts_root.join(format!("rust-export-{prefix}-{}-{seq}", std::process::id()));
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

fn seed_export_account(store: &Store) -> String {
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
        accounts: vec![acc.clone()],
    };

    store.upsert_clients(&[client]).expect("upsert client");
    store
        .upsert_accounts("client_alpha", &[acc])
        .expect("upsert account");
    "acc_1001".to_string()
}

#[test]
fn e2e_f9_export_watermark_monotonic_and_persistence() {
    let dir = TempArtifactsDir::new("f9-watermark");
    let db_path = dir.path().join("app.db");

    {
        let store = Store::open(&db_path).expect("open store");
        let account_id = seed_export_account(&store);

        assert!(
            store
                .get_watermark(&account_id, 500_001)
                .expect("query initial watermark")
                .is_none(),
            "watermark must be None before initial export"
        );

        let initial = ExportWatermark {
            account_id: account_id.clone(),
            peer_id: 500_001,
            last_exported_msg_id: 100,
            last_exported_ts: 1_764_500_100,
            updated_at: 1_764_500_101,
        };
        store
            .upsert_watermark(&initial)
            .expect("insert initial watermark");

        let got = store
            .get_watermark(&account_id, 500_001)
            .expect("read initial watermark")
            .expect("watermark must exist");
        assert_eq!(got.last_exported_msg_id, 100);
        assert_eq!(got.last_exported_ts, 1_764_500_100);

        // Regressive watermark must not overwrite higher msg_id / ts
        let regressive = ExportWatermark {
            account_id: account_id.clone(),
            peer_id: 500_001,
            last_exported_msg_id: 80,
            last_exported_ts: 1_764_500_050,
            updated_at: 1_764_500_200,
        };
        store
            .upsert_watermark(&regressive)
            .expect("upsert regressive watermark");
        let after_reg = store
            .get_watermark(&account_id, 500_001)
            .expect("read after regressive")
            .expect("watermark exists");
        assert_eq!(after_reg.last_exported_msg_id, 100);
        assert_eq!(after_reg.last_exported_ts, 1_764_500_100);

        // Equal watermark must preserve existing value
        let equal = ExportWatermark {
            account_id: account_id.clone(),
            peer_id: 500_001,
            last_exported_msg_id: 100,
            last_exported_ts: 1_764_500_100,
            updated_at: 1_764_500_250,
        };
        store
            .upsert_watermark(&equal)
            .expect("upsert equal watermark");
        let after_eq = store
            .get_watermark(&account_id, 500_001)
            .expect("read after equal")
            .expect("watermark exists");
        assert_eq!(after_eq.last_exported_msg_id, 100);
        assert_eq!(after_eq.last_exported_ts, 1_764_500_100);
        assert_eq!(after_eq.updated_at, 1_764_500_250);

        // Forward watermark must advance
        let advanced = ExportWatermark {
            account_id: account_id.clone(),
            peer_id: 500_001,
            last_exported_msg_id: 250,
            last_exported_ts: 1_764_500_500,
            updated_at: 1_764_500_505,
        };
        store
            .upsert_watermark(&advanced)
            .expect("upsert advanced watermark");
    }

    // Reopen from disk to confirm durability
    let reopened = Store::open(&db_path).expect("reopen store from disk");
    let persisted = reopened
        .get_watermark("acc_1001", 500_001)
        .expect("read persisted watermark")
        .expect("persisted watermark must exist");
    assert_eq!(persisted.last_exported_msg_id, 250);
    assert_eq!(persisted.last_exported_ts, 1_764_500_500);
    assert_eq!(persisted.updated_at, 1_764_500_505);
}

#[test]
fn e2e_f9_export_task_request_and_progress_events_contract() {
    let req = ExportTaskRequest {
        targets: vec![
            ExportTarget {
                account_id: "acc_1001".to_string(),
                peer_id: 1_000_001,
            },
            ExportTarget {
                account_id: "acc_2001".to_string(),
                peer_id: -100_200_300_400,
            },
        ],
        start_ts: Some(1_764_000_000),
        end_ts: Some(1_764_547_200),
        incremental: true,
        media_policy: MediaPolicy::DocumentsAndImages,
        max_file_size_mb: 50,
        export_markdown: true,
        export_jsonl: true,
        output_dir: "D:\\synthetic\\exports\\run_01".to_string(),
        timezone_offset_minutes: 480,
        force_close_running: false,
    };

    let req_json = serde_json::to_string(&req).expect("serialize ExportTaskRequest");
    let req_val: serde_json::Value = serde_json::from_str(&req_json).expect("parse request json");
    assert_eq!(req_val["media_policy"], "documents_and_images");
    assert_eq!(req_val["timezone_offset_minutes"], 480);
    let roundtrip: ExportTaskRequest =
        serde_json::from_str(&req_json).expect("deserialize ExportTaskRequest");
    assert_eq!(roundtrip, req);

    let summary = ExportRunSummary {
        run_id: "run_001".to_string(),
        started_at: 1_764_547_000,
        finished_at: 1_764_547_120,
        output_dir: "D:\\synthetic\\exports\\run_01".to_string(),
        total_dialogs: 2,
        exported_dialogs: 1,
        failed_dialogs: 1,
        total_messages: 42,
        total_media: 7,
        status: "completed_with_errors".to_string(),
        errors: vec!["peer -100200300400 timed out".to_string()],
    };

    let events = vec![
        (
            "run_started",
            ExportProgressEvent::RunStarted {
                run_id: "run_001".to_string(),
                total_dialogs: 2,
            },
        ),
        (
            "client_preparing",
            ExportProgressEvent::ClientPreparing {
                client_id: "client_alpha".to_string(),
                display_name: "桌面客户端 Alpha".to_string(),
                closing_running: true,
            },
        ),
        (
            "dialog_started",
            ExportProgressEvent::DialogStarted {
                run_id: "run_001".to_string(),
                account_id: "acc_1001".to_string(),
                peer_id: 1_000_001,
                title: "项目讨论群".to_string(),
                index: 0,
                total_dialogs: 2,
            },
        ),
        (
            "dialog_progress",
            ExportProgressEvent::DialogProgress {
                run_id: "run_001".to_string(),
                account_id: "acc_1001".to_string(),
                peer_id: 1_000_001,
                exported_messages: 20,
                exported_media: 3,
            },
        ),
        (
            "dialog_completed",
            ExportProgressEvent::DialogCompleted {
                run_id: "run_001".to_string(),
                account_id: "acc_1001".to_string(),
                peer_id: 1_000_001,
                exported_messages: 42,
                exported_media: 7,
            },
        ),
        (
            "dialog_failed",
            ExportProgressEvent::DialogFailed {
                run_id: "run_001".to_string(),
                account_id: "acc_2001".to_string(),
                peer_id: -100_200_300_400,
                error: "timeout".to_string(),
            },
        ),
        (
            "client_restored",
            ExportProgressEvent::ClientRestored {
                client_id: "client_alpha".to_string(),
                relaunched: true,
            },
        ),
        (
            "cancelling",
            ExportProgressEvent::Cancelling {
                run_id: "run_001".to_string(),
            },
        ),
        (
            "run_finished",
            ExportProgressEvent::RunFinished {
                summary: summary.clone(),
            },
        ),
    ];

    for (expected_tag, evt) in events {
        let encoded = serde_json::to_string(&evt).expect("serialize ExportProgressEvent");
        let val: serde_json::Value = serde_json::from_str(&encoded).expect("parse event value");
        assert_eq!(val["event"], expected_tag);
        let decoded: ExportProgressEvent =
            serde_json::from_str(&encoded).expect("deserialize ExportProgressEvent");
        assert_eq!(decoded, evt);
    }
}

#[test]
fn e2e_f10_media_policy_and_run_summary_contract() {
    let policies = [
        (MediaPolicy::All, "\"all\""),
        (MediaPolicy::DocumentsAndImages, "\"documents_and_images\""),
        (MediaPolicy::ImagesOnly, "\"images_only\""),
        (MediaPolicy::DocumentsOnly, "\"documents_only\""),
        (MediaPolicy::MetadataOnly, "\"metadata_only\""),
    ];
    for (variant, expected_json) in policies {
        let serialized = serde_json::to_string(&variant).expect("serialize MediaPolicy");
        assert_eq!(serialized, expected_json);
        let parsed: MediaPolicy =
            serde_json::from_str(&serialized).expect("deserialize MediaPolicy");
        assert_eq!(parsed, variant);
    }

    let unlimited_req = ExportTaskRequest {
        targets: vec![ExportTarget {
            account_id: "acc_1001".to_string(),
            peer_id: 1_000_001,
        }],
        start_ts: None,
        end_ts: None,
        incremental: false,
        media_policy: MediaPolicy::All,
        max_file_size_mb: 0,
        export_markdown: true,
        export_jsonl: true,
        output_dir: "D:\\synthetic\\exports\\unlimited".to_string(),
        timezone_offset_minutes: 0,
        force_close_running: false,
    };
    let req_val = serde_json::to_value(&unlimited_req).expect("serialize unlimited req");
    assert_eq!(req_val["max_file_size_mb"], 0);
    assert_eq!(req_val["media_policy"], "all");

    let dir = TempArtifactsDir::new("f10-runs");
    let db_path = dir.path().join("app.db");
    let store = Store::open(&db_path).expect("open store");

    let meta_only_run = ExportRunSummary {
        run_id: "run_meta".to_string(),
        started_at: 1_764_547_000,
        finished_at: 1_764_547_010,
        output_dir: "D:\\synthetic\\exports\\run_meta".to_string(),
        total_dialogs: 1,
        exported_dialogs: 1,
        failed_dialogs: 0,
        total_messages: 35,
        total_media: 0,
        status: "completed".to_string(),
        errors: Vec::new(),
    };
    let media_run = ExportRunSummary {
        run_id: "run_media".to_string(),
        started_at: 1_764_547_100,
        finished_at: 1_764_547_150,
        output_dir: "D:\\synthetic\\exports\\run_media".to_string(),
        total_dialogs: 2,
        exported_dialogs: 2,
        failed_dialogs: 0,
        total_messages: 80,
        total_media: 14,
        status: "completed".to_string(),
        errors: Vec::new(),
    };

    store
        .insert_export_run(&meta_only_run)
        .expect("insert meta_only_run");
    store
        .insert_export_run(&media_run)
        .expect("insert media_run");

    let runs = store.list_export_runs(10).expect("list export runs");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0], media_run);
    assert_eq!(runs[1], meta_only_run);
}

#[test]
fn e2e_f11_cancelled_error_and_partial_run_persistence() {
    let ui_err = UiError::from(AppError::Cancelled);
    assert_eq!(ui_err.code, "cancelled");
    assert!(ui_err.retryable);
    assert_eq!(ui_err.detail, None);
    assert!(!ui_err.message.trim().is_empty());

    let dir = TempArtifactsDir::new("f11-partial");
    let db_path = dir.path().join("app.db");

    {
        let store = Store::open(&db_path).expect("open store");
        let account_id = seed_export_account(&store);

        for peer_id in [7001_i64, 7002_i64] {
            store
                .upsert_watermark(&ExportWatermark {
                    account_id: account_id.clone(),
                    peer_id,
                    last_exported_msg_id: 50,
                    last_exported_ts: 1_764_547_000,
                    updated_at: 1_764_547_050,
                })
                .expect("save completed dialog watermark");
        }

        let partial = ExportRunSummary {
            run_id: "run_cancelled_01".to_string(),
            started_at: 1_764_547_000,
            finished_at: 1_764_547_060,
            output_dir: "D:\\synthetic\\exports\\run_cancelled_01".to_string(),
            total_dialogs: 5,
            exported_dialogs: 2,
            failed_dialogs: 0,
            total_messages: 100,
            total_media: 4,
            status: "cancelled".to_string(),
            errors: Vec::new(),
        };
        store
            .insert_export_run(&partial)
            .expect("persist cancelled partial summary");
    }

    let reopened = Store::open(&db_path).expect("reopen store");
    let runs = reopened.list_export_runs(5).expect("list runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "cancelled");
    assert_eq!(runs[0].total_dialogs, 5);
    assert_eq!(runs[0].exported_dialogs, 2);

    assert!(
        reopened
            .get_watermark("acc_1001", 7001)
            .expect("query 7001")
            .is_some()
    );
    assert!(
        reopened
            .get_watermark("acc_1001", 7002)
            .expect("query 7002")
            .is_some()
    );
    for peer_id in 7003..=7005 {
        assert!(
            reopened
                .get_watermark("acc_1001", peer_id)
                .expect("query unfinished")
                .is_none(),
            "unfinished dialog {peer_id} must not have watermark"
        );
    }
}

#[test]
fn e2e_f12_export_run_summary_serialization_and_timezone_contract() {
    for offset in [-480_i32, 0_i32, 330_i32, 480_i32] {
        let req = ExportTaskRequest {
            targets: vec![ExportTarget {
                account_id: "acc_1001".to_string(),
                peer_id: 1_000_001,
            }],
            start_ts: Some(1_764_000_000),
            end_ts: Some(1_764_547_200),
            incremental: true,
            media_policy: MediaPolicy::DocumentsAndImages,
            max_file_size_mb: 25,
            export_markdown: true,
            export_jsonl: true,
            output_dir: "D:\\synthetic\\exports\\tz_test".to_string(),
            timezone_offset_minutes: offset,
            force_close_running: false,
        };
        let json = serde_json::to_string(&req).expect("serialize request with tz");
        let back: ExportTaskRequest =
            serde_json::from_str(&json).expect("deserialize request with tz");
        assert_eq!(back.timezone_offset_minutes, offset);
    }

    let summary = ExportRunSummary {
        run_id: "run_bundle_01".to_string(),
        started_at: 1_764_547_000,
        finished_at: 1_764_547_200,
        output_dir: "D:\\synthetic\\exports\\run_bundle_01".to_string(),
        total_dialogs: 3,
        exported_dialogs: 3,
        failed_dialogs: 0,
        total_messages: 150,
        total_media: 12,
        status: "completed".to_string(),
        errors: Vec::new(),
    };
    let summary_json = serde_json::to_string(&summary).expect("serialize ExportRunSummary");
    let lower = summary_json.to_lowercase();
    for forbidden in [
        "auth_key",
        "passcode",
        "password",
        "secret_key",
        "private_key",
        "api_hash",
    ] {
        assert!(
            !lower.contains(forbidden),
            "summary JSON must not contain forbidden key {forbidden}"
        );
    }
    let decoded: ExportRunSummary =
        serde_json::from_str(&summary_json).expect("deserialize ExportRunSummary");
    assert_eq!(decoded, summary);
}

#[test]
fn e2e_f14_error_sanitization_and_db_no_secret_leak() {
    let raw_socks = "dial failed via socks5://alice:supersecret99@127.0.0.1:1080";
    let sanitized_socks = sanitize_error_message(raw_socks);
    assert_eq!(sanitized_socks, "dial failed via socks5://***@127.0.0.1:1080");
    assert!(!sanitized_socks.contains("supersecret99"));
    assert!(!sanitized_socks.contains("alice"));

    let raw_https = "proxy error on https://bob:tok_abc@proxy.example.org:8443/connect";
    let ui_proxy = UiError::from(AppError::ProxyConfig(raw_https.to_string()));
    assert_eq!(ui_proxy.code, "proxy_config_error");
    assert_eq!(
        ui_proxy.detail.as_deref(),
        Some("proxy error on https://***@proxy.example.org:8443/connect")
    );

    let ui_tg = UiError::from(AppError::Telegram(
        "rpc timeout via http://carol:pw_999@127.0.0.1:7890".to_string(),
    ));
    assert_eq!(ui_tg.code, "telegram_error");
    assert_eq!(
        ui_tg.detail.as_deref(),
        Some("rpc timeout via http://***@127.0.0.1:7890")
    );

    let dir = TempArtifactsDir::new("f14-db-audit");
    let db_path = dir.path().join("app.db");
    {
        let store = Store::open(&db_path).expect("open store");
        let account_id = seed_export_account(&store);
        store
            .upsert_watermark(&ExportWatermark {
                account_id,
                peer_id: 900_001,
                last_exported_msg_id: 12,
                last_exported_ts: 1_764_547_100,
                updated_at: 1_764_547_105,
            })
            .expect("upsert watermark");
        store
            .insert_export_run(&ExportRunSummary {
                run_id: "run_audit_01".to_string(),
                started_at: 1_764_547_000,
                finished_at: 1_764_547_110,
                output_dir: "D:\\synthetic\\exports\\run_audit_01".to_string(),
                total_dialogs: 1,
                exported_dialogs: 1,
                failed_dialogs: 0,
                total_messages: 12,
                total_media: 1,
                status: "completed".to_string(),
                errors: Vec::new(),
            })
            .expect("insert run");
    }

    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open db readonly");
    let forbidden = [
        "auth_key",
        "passcode",
        "password",
        "secret_key",
        "private_key",
    ];
    for table in ["export_runs", "export_watermarks"] {
        let pragma = format!("PRAGMA table_info(\"{table}\");");
        let mut stmt = conn.prepare(&pragma).expect("prepare PRAGMA table_info");
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query cols")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect cols");
        assert!(!cols.is_empty(), "{table} must have columns");
        for col in cols {
            let lower = col.to_lowercase();
            for pat in forbidden {
                assert!(
                    !lower.contains(pat),
                    "forbidden column {col} found in {table}"
                );
            }
        }
    }
}

#[test]
fn e2e_f10_should_download_media_and_target_dedup() {
    use tg_archive_lib::telegram::exporter::{
        MediaClass, deduplicate_export_targets, should_download_media,
    };

    // 1. MetadataOnly rejects every downloadable class
    assert_eq!(
        should_download_media(MediaPolicy::MetadataOnly, MediaClass::Photo, Some(100), 0),
        Err("metadata_only")
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::MetadataOnly,
            MediaClass::DocumentFile,
            Some(100),
            50
        ),
        Err("metadata_only")
    );

    // 2. NonDownloadable always rejected even under MediaPolicy::All
    assert_eq!(
        should_download_media(MediaPolicy::All, MediaClass::NonDownloadable, None, 0),
        Err("non_downloadable")
    );

    // 3. Policy presets matrix
    assert_eq!(
        should_download_media(MediaPolicy::ImagesOnly, MediaClass::Photo, Some(1024), 10),
        Ok(())
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::ImagesOnly,
            MediaClass::DocumentFile,
            Some(1024),
            10
        ),
        Err("policy_excluded")
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::DocumentsOnly,
            MediaClass::DocumentFile,
            Some(1024),
            10
        ),
        Ok(())
    );
    assert_eq!(
        should_download_media(MediaPolicy::DocumentsOnly, MediaClass::Photo, Some(1024), 10),
        Err("policy_excluded")
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::DocumentsAndImages,
            MediaClass::ImageDocument,
            Some(1024),
            10
        ),
        Ok(())
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::DocumentsAndImages,
            MediaClass::Video,
            Some(1024),
            10
        ),
        Err("policy_excluded")
    );
    assert_eq!(
        should_download_media(MediaPolicy::All, MediaClass::Video, Some(1024), 10),
        Ok(())
    );
    assert_eq!(
        should_download_media(MediaPolicy::All, MediaClass::Audio, Some(1024), 10),
        Ok(())
    );
    assert_eq!(
        should_download_media(MediaPolicy::All, MediaClass::Sticker, Some(1024), 10),
        Ok(())
    );

    // 4. Exact size boundaries (limit * 1024 * 1024 accepted, +1 rejected, 0 = unlimited)
    let two_mb: u64 = 2 * 1024 * 1024;
    assert_eq!(
        should_download_media(
            MediaPolicy::DocumentsAndImages,
            MediaClass::DocumentFile,
            Some(two_mb),
            2
        ),
        Ok(())
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::DocumentsAndImages,
            MediaClass::DocumentFile,
            Some(two_mb + 1),
            2
        ),
        Err("exceeds_max_file_size")
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::All,
            MediaClass::Video,
            Some(500 * 1024 * 1024),
            0
        ),
        Ok(())
    );

    // 5. Target deduplication preserves first-seen order per (account_id, peer_id)
    let deduped = deduplicate_export_targets(&[
        ExportTarget {
            account_id: "acc_1001".to_string(),
            peer_id: 10,
        },
        ExportTarget {
            account_id: "acc_1002".to_string(),
            peer_id: 10,
        },
        ExportTarget {
            account_id: "acc_1001".to_string(),
            peer_id: 10,
        },
        ExportTarget {
            account_id: "acc_1001".to_string(),
            peer_id: 20,
        },
    ]);
    assert_eq!(
        deduped,
        vec![
            ExportTarget {
                account_id: "acc_1001".to_string(),
                peer_id: 10,
            },
            ExportTarget {
                account_id: "acc_1002".to_string(),
                peer_id: 10,
            },
            ExportTarget {
                account_id: "acc_1001".to_string(),
                peer_id: 20,
            },
        ]
    );
}

#[tokio::test]
async fn e2e_f11_stalled_session_shutdown_within_under_3s() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use grammers_session::SessionData;
    use grammers_session::storages::MemorySession;
    use tg_archive_lib::telegram::client_factory::{SessionConnectOptions, connect_from_session};
    use tg_archive_lib::telegram::tdata_bridge::TdataAccountSession;
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    let blackhole = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind blackhole listener");
    let blackhole_addr = blackhole.local_addr().expect("blackhole addr");
    let connected_notify = Arc::new(tokio::sync::Notify::new());
    let connected_signal = Arc::clone(&connected_notify);
    let blackhole_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = blackhole.accept().await {
            held.push(stream);
            connected_signal.notify_one();
        }
    });

    let mut session_data = SessionData {
        home_dc: 2,
        ..SessionData::default()
    };
    session_data
        .dc_options
        .get_mut(&2)
        .expect("dc 2 option")
        .auth_key = Some([0x42u8; 256]);
    let session = Arc::new(MemorySession::from(session_data));
    let account = TdataAccountSession {
        slot: AccountSlot {
            id: "acc_1001".to_string(),
            client_id: "client_stall".to_string(),
            slot_index: 0,
            user_id: 100_001_001,
            dc_id: 2,
            display_name: Some("Alice".to_string()),
            username: Some("alice_dev".to_string()),
            phone_masked: None,
            last_synced_at: None,
        },
        session,
    };

    let opts = SessionConnectOptions {
        proxy: ProxyConfig {
            mode: ProxyMode::Custom,
            custom_url: Some(format!("socks5://{blackhole_addr}")),
        },
        shutdown_timeout: Duration::from_millis(250),
        ..SessionConnectOptions::default()
    };
    let cancel = CancellationToken::new();
    let handle = connect_from_session(account, &opts, &cancel)
        .await
        .expect("connect_from_session");

    let client_clone = handle.client().clone();
    let stalled_rpc = tokio::spawn(async move { client_clone.get_me().await });
    tokio::time::timeout(Duration::from_secs(2), connected_notify.notified())
        .await
        .expect("SenderPool must connect to blackhole proxy before cancel");

    cancel.cancel();
    let started = Instant::now();
    handle.shutdown_within(Duration::from_millis(800)).await;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(3),
        "shutdown_within took {elapsed:?}, exceeding 3s SLA"
    );
    let rpc_res = tokio::time::timeout(Duration::from_secs(1), stalled_rpc)
        .await
        .expect("stalled rpc future must terminate promptly after runner abort")
        .expect("join stalled rpc task");
    assert!(rpc_res.is_err());

    blackhole_task.abort();
}

struct StaticInspector(Vec<tg_archive_lib::discovery::DiscoveryProcessInfo>);

impl tg_archive_lib::discovery::ProcessInspector for StaticInspector {
    fn list_running(
        &self,
    ) -> tg_archive_lib::error::AppResult<Vec<tg_archive_lib::discovery::DiscoveryProcessInfo>> {
        Ok(self.0.clone())
    }
}

struct ImmediateWindowCloser(std::sync::Mutex<Vec<u32>>);

impl tg_archive_lib::discovery::WindowCloser for ImmediateWindowCloser {
    fn send_wm_close(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|pid| !pids.contains(pid));
        Ok(pids.len())
    }

    fn send_end_session(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
        self.send_wm_close(pids)
    }

    fn is_pid_alive(&self, pid: u32) -> bool {
        self.0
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

struct NotifyingDrainCloser {
    alive_pids: std::sync::Mutex<Vec<u32>>,
    wm_close_calls: std::sync::atomic::AtomicUsize,
    on_drained: std::sync::Arc<tokio::sync::Notify>,
}

impl tg_archive_lib::discovery::WindowCloser for NotifyingDrainCloser {
    fn send_wm_close(&self, pids: &[u32]) -> tg_archive_lib::error::AppResult<usize> {
        self.wm_close_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
        let alive = self
            .alive_pids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&pid);
        if !alive
            && self
                .wm_close_calls
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0
        {
            self.on_drained.notify_one();
        }
        alive
    }
}

struct DelayedStaticInspector {
    processes: Vec<tg_archive_lib::discovery::DiscoveryProcessInfo>,
    delay: std::time::Duration,
}

impl tg_archive_lib::discovery::ProcessInspector for DelayedStaticInspector {
    fn list_running(
        &self,
    ) -> tg_archive_lib::error::AppResult<Vec<tg_archive_lib::discovery::DiscoveryProcessInfo>> {
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        Ok(self.processes.clone())
    }
}

#[tokio::test]
async fn e2e_f11_process_guard_cancel_during_drain_relaunches_under_3s() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};
    use tg_archive_lib::discovery::{
        AcquireOptions, DiscoveryProcessInfo, ProcessGuard, ProcessGuardConfig,
    };
    use tokio_util::sync::CancellationToken;

    let dir = TempArtifactsDir::new("f11-drain");
    let client_dir = dir.path().join("ClientDrain");
    let tdata = client_dir.join("tdata");
    fs::create_dir_all(&tdata).expect("create tdata");
    fs::write(tdata.join("key_datas"), b"drain-test").expect("write key_datas");

    let exe_path = client_dir.join("custom_tg.exe");
    let launch_args = vec![
        "-workdir".to_string(),
        client_dir.to_string_lossy().into_owned(),
    ];
    let proc_info = DiscoveryProcessInfo {
        pid: 4242,
        name: "custom_tg.exe".to_string(),
        exe_path: Some(exe_path.clone()),
        cmd: vec![
            exe_path.to_string_lossy().into_owned(),
            launch_args[0].clone(),
            launch_args[1].clone(),
        ],
        cwd: Some(client_dir.clone()),
    };

    // Exercise both immediate inspection and slow (75ms) OS process inspection in a loop
    // to prove the Notify barrier deterministically fires after RelaunchArm is armed.
    for inspector_delay in [Duration::ZERO, Duration::from_millis(75)] {
        let drained_notify = Arc::new(tokio::sync::Notify::new());
        let closer = Arc::new(NotifyingDrainCloser {
            alive_pids: std::sync::Mutex::new(vec![4242]),
            wm_close_calls: AtomicUsize::new(0),
            on_drained: Arc::clone(&drained_notify),
        });
        let launcher = Arc::new(RecordingLauncher::default());
        let guard = ProcessGuard::with_deps(
            Arc::new(DelayedStaticInspector {
                processes: vec![proc_info.clone()],
                delay: inspector_delay,
            }),
            closer,
            launcher.clone(),
            ProcessGuardConfig {
                wm_close_timeout: Duration::from_millis(100),
                end_session_timeout: Duration::from_millis(100),
                poll_interval: Duration::from_millis(10),
                tcp_drain_delay: Duration::from_millis(2_000),
            },
        );

        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let waiter = Arc::clone(&drained_notify);
        tokio::spawn(async move {
            waiter.notified().await;
            cancel_clone.cancel();
        });

        let started = Instant::now();
        let res = guard
            .acquire(
                AcquireOptions {
                    client_id: "client_drain".to_string(),
                    tdata_path: tdata.clone(),
                    auto_restart: true,
                    force_close: false,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                cancel,
            )
            .await;
        let elapsed = started.elapsed();

        assert!(matches!(res, Err(AppError::Cancelled)));
        assert!(
            elapsed < Duration::from_secs(3),
            "cancelled acquire during tcp drain took {elapsed:?}, exceeding 3s SLA"
        );

        let launched = launcher.0.lock().unwrap_or_else(|p| p.into_inner());
        assert_eq!(
            launched.len(),
            1,
            "RelaunchArm must relaunch on cancel (inspector_delay={inspector_delay:?})"
        );
        assert_eq!(launched[0].exe_path, exe_path);
        assert_eq!(launched[0].launch_args, launch_args);
    }
}

#[test]
fn e2e_f12_real_bundle_writer_and_windows_path_sanitization() {
    use std::collections::{BTreeMap, HashSet};
    use tg_archive_lib::formatter::agent_bundle::{
        AttachmentStatus, BundleAttachment, BundleConfig, BundleDialogData, BundleMessage,
        ExportBundleWriter, MAX_SAFE_EXPORT_PATH_UNITS, SpeakerInfo, is_windows_reserved_name,
        sanitize_media_filename,
    };
    use tg_archive_lib::models::{ChatType, DialogItem};

    let dir = TempArtifactsDir::new("f12-bundle");
    let config = BundleConfig {
        run_id: "run_f12_01".to_string(),
        started_at: 1_764_547_000,
        start_ts: Some(1_764_500_000),
        end_ts: Some(1_764_547_200),
        incremental: true,
        media_policy: MediaPolicy::DocumentsAndImages,
        max_file_size_mb: 25,
        export_markdown: true,
        export_jsonl: true,
        output_dir: dir.path().to_path_buf(),
        timezone_offset_minutes: 480,
    };

    let mut writer = ExportBundleWriter::new(config).expect("ExportBundleWriter::new");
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
        title: "CON".to_string(),
        username: Some("con_group".to_string()),
        chat_type: ChatType::PrivateGroup,
        folders: vec!["常用群组".to_string()],
        last_message_at: 1_764_540_200,
        last_message_preview: "notes.pdf".to_string(),
        unread_count: 0,
        synced_at: 1_764_547_200,
    };

    let layout = writer
        .allocate_dialog_layout(&acc, &dialog)
        .expect("allocate dialog layout");

    let mut used = HashSet::new();
    let long_raw = format!("{}_notes.pdf", "very_long_segment_".repeat(12));
    let safe_media =
        sanitize_media_filename(Some(&long_raw), 101, "pdf", layout.media_max_units, &mut used);
    let safe_reserved = sanitize_media_filename(
        Some("CON.pdf"),
        102,
        "pdf",
        layout.media_max_units,
        &mut used,
    );
    assert!(!is_windows_reserved_name(&safe_reserved));

    let att1 = BundleAttachment {
        msg_id: 101,
        attachment_index: 0,
        kind: "document".to_string(),
        original_filename: Some("notes.pdf".to_string()),
        mime_type: Some("application/pdf".to_string()),
        size_bytes: Some(24),
        status: AttachmentStatus::Downloaded,
        reason: None,
        rel_path: Some(format!("media/{safe_media}")),
    };
    let att2 = BundleAttachment {
        msg_id: 102,
        attachment_index: 0,
        kind: "document".to_string(),
        original_filename: Some("CON.pdf".to_string()),
        mime_type: Some("application/pdf".to_string()),
        size_bytes: Some(24),
        status: AttachmentStatus::Downloaded,
        reason: None,
        rel_path: Some(format!("media/{safe_reserved}")),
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

    let data = BundleDialogData {
        account: acc,
        dialog,
        messages: vec![
            BundleMessage {
                msg_id: 102,
                timestamp: 1_764_540_200,
                sender_id: Some(100_001_001),
                sender_name: Some("Alice".to_string()),
                sender_username: Some("alice_dev".to_string()),
                sender_rank: None,
                reply_to_msg_id: Some(101),
                reply_snippet: Some("请查看 notes.pdf".to_string()),
                fwd_from: None,
                edited_at: None,
                topic_id: None,
                topic_title: None,
                text: "已确认 diagram.png".to_string(),
                is_service: false,
                service_action: None,
                attachments: vec![att2.clone()],
            },
            BundleMessage {
                msg_id: 101,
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
                text: "请查看 notes.pdf".to_string(),
                is_service: false,
                service_action: None,
                attachments: vec![att1.clone()],
            },
        ],
        speakers,
        attachments: vec![att1, att2],
        watermark_before_msg_id: Some(50),
        watermark_after_msg_id: Some(102),
    };

    writer
        .write_dialog_bundle(&layout, &data)
        .expect("write_dialog_bundle");
    let media_path1 = layout.media_dir.join(&safe_media);
    let media_path2 = layout.media_dir.join(&safe_reserved);
    fs::write(&media_path1, b"synthetic-pdf-1").expect("write media 1");
    fs::write(&media_path2, b"synthetic-pdf-2").expect("write media 2");

    let summary_path = writer
        .finalize_summary(&ExportRunSummary {
            run_id: "run_f12_01".to_string(),
            started_at: 1_764_547_000,
            finished_at: 1_764_547_100,
            output_dir: writer.bundle_root().to_string_lossy().into_owned(),
            total_dialogs: 1,
            exported_dialogs: 1,
            failed_dialogs: 0,
            total_messages: 2,
            total_media: 2,
            status: "completed".to_string(),
            errors: Vec::new(),
        })
        .expect("finalize_summary");

    for p in [
        &summary_path,
        &layout.manifest_path,
        &layout.markdown_path,
        &layout.jsonl_path,
        &media_path1,
        &media_path2,
    ] {
        assert!(p.is_file(), "expected output file {}", p.display());
        let units: usize = p.to_string_lossy().encode_utf16().count();
        assert!(
            units <= MAX_SAFE_EXPORT_PATH_UNITS,
            "path {} exceeds safe UTF-16 limit ({units} > {MAX_SAFE_EXPORT_PATH_UNITS})",
            p.display()
        );
    }

    let jsonl = fs::read_to_string(&layout.jsonl_path).expect("read messages.jsonl");
    let lines: Vec<serde_json::Value> = jsonl
        .lines()
        .map(|l| serde_json::from_str(l).expect("parse jsonl line"))
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["msg_id"], 101);
    assert_eq!(lines[1]["msg_id"], 102);

    let summary: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&summary_path).expect("read summary.json"))
            .expect("parse summary.json");
    assert_eq!(summary["schema_version"], 1);
    assert_eq!(summary["totals"]["total_messages"], 2);
    assert_eq!(summary["totals"]["total_media_downloaded"], 2);
}

#[test]
fn e2e_f10_zero_byte_media_boundary() {
    use std::collections::{BTreeMap, HashSet};
    use tg_archive_lib::formatter::agent_bundle::{
        AttachmentStatus, BundleAttachment, BundleConfig, BundleDialogData, BundleMessage,
        ExportBundleWriter, sanitize_media_filename,
    };
    use tg_archive_lib::models::{ChatType, DialogItem};
    use tg_archive_lib::telegram::exporter::{
        MediaClass, is_complete_file_on_disk, should_download_media,
    };

    assert_eq!(
        should_download_media(MediaPolicy::All, MediaClass::DocumentFile, Some(0), 10),
        Ok(())
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::DocumentsAndImages,
            MediaClass::DocumentFile,
            Some(0),
            10
        ),
        Ok(())
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::DocumentsOnly,
            MediaClass::DocumentFile,
            Some(0),
            10
        ),
        Ok(())
    );
    assert_eq!(
        should_download_media(MediaPolicy::ImagesOnly, MediaClass::DocumentFile, Some(0), 10),
        Err("policy_excluded")
    );
    assert_eq!(
        should_download_media(
            MediaPolicy::MetadataOnly,
            MediaClass::DocumentFile,
            Some(0),
            10
        ),
        Err("metadata_only")
    );

    let dir = TempArtifactsDir::new("f10-zero-byte");
    let zero_path = dir.path().join("empty.bin");
    fs::write(&zero_path, b"").expect("write 0-byte file");
    assert!(is_complete_file_on_disk(&zero_path, Some(0)));
    assert!(!is_complete_file_on_disk(&zero_path, Some(1)));
    assert!(!is_complete_file_on_disk(&zero_path, None));

    let non_empty_path = dir.path().join("data.bin");
    fs::write(&non_empty_path, b"12345").expect("write 5-byte file");
    assert!(!is_complete_file_on_disk(&non_empty_path, Some(0)));
    assert!(is_complete_file_on_disk(&non_empty_path, Some(5)));

    let config = BundleConfig {
        run_id: "run_f10_zero".to_string(),
        started_at: 1_764_547_000,
        start_ts: None,
        end_ts: None,
        incremental: false,
        media_policy: MediaPolicy::All,
        max_file_size_mb: 10,
        export_markdown: true,
        export_jsonl: true,
        output_dir: dir.path().to_path_buf(),
        timezone_offset_minutes: 0,
    };
    let mut writer = ExportBundleWriter::new(config).expect("ExportBundleWriter::new");
    let acc = AccountSlot {
        id: "acc_1001".to_string(),
        client_id: "client_alpha".to_string(),
        slot_index: 0,
        user_id: 100_001_001,
        dc_id: 2,
        display_name: Some("Alice".to_string()),
        username: Some("alice_dev".to_string()),
        phone_masked: None,
        last_synced_at: Some(1_764_547_000),
    };
    let dialog = DialogItem {
        account_id: acc.id.clone(),
        peer_id: 800_001,
        title: "项目讨论群 Zero".to_string(),
        username: None,
        chat_type: ChatType::PrivateGroup,
        folders: Vec::new(),
        last_message_at: 1_764_547_000,
        last_message_preview: "empty.bin".to_string(),
        unread_count: 0,
        synced_at: 1_764_547_000,
    };
    let layout = writer
        .allocate_dialog_layout(&acc, &dialog)
        .expect("allocate dialog layout");
    let mut used = HashSet::new();
    let media_name = sanitize_media_filename(
        Some("empty.bin"),
        1,
        "bin",
        layout.media_max_units,
        &mut used,
    );
    let att = BundleAttachment {
        msg_id: 1,
        attachment_index: 0,
        kind: "document".to_string(),
        original_filename: Some("empty.bin".to_string()),
        mime_type: Some("application/octet-stream".to_string()),
        size_bytes: Some(0),
        status: AttachmentStatus::Downloaded,
        reason: None,
        rel_path: Some(format!("media/{media_name}")),
    };
    let data = BundleDialogData {
        account: acc,
        dialog,
        messages: vec![BundleMessage {
            msg_id: 1,
            timestamp: 1_764_547_000,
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
            text: "0字节附件测试".to_string(),
            is_service: false,
            service_action: None,
            attachments: vec![att.clone()],
        }],
        speakers: BTreeMap::new(),
        attachments: vec![att],
        watermark_before_msg_id: None,
        watermark_after_msg_id: Some(1),
    };
    writer
        .write_dialog_bundle(&layout, &data)
        .expect("write zero-byte dialog bundle");
    let md = fs::read_to_string(&layout.markdown_path).expect("read chat.md");
    assert!(md.contains("0 B"), "chat.md must render 0 B attachment size");
    let manifest: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&layout.manifest_path).expect("read manifest.json"),
    )
    .expect("parse manifest");
    assert_eq!(manifest["attachments"][0]["size_bytes"], 0);
}

#[test]
fn e2e_f12_sanitization_bva_matrix() {
    use std::collections::HashSet;
    use tg_archive_lib::formatter::agent_bundle::{
        is_windows_reserved_name, sanitize_media_filename, sanitize_windows_name,
    };

    // 1. All 22 Windows reserved device names (case-insensitive, with extensions & trailing spaces)
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    for name in reserved {
        assert!(is_windows_reserved_name(name), "{name} must be detected reserved");
        assert!(is_windows_reserved_name(&format!("{name} .txt")));
        let safe_dir = sanitize_windows_name(name, "chat", 64);
        assert!(!is_windows_reserved_name(&safe_dir), "sanitized dir {safe_dir} must not be reserved");

        let mut used = HashSet::new();
        let safe_file = sanitize_media_filename(Some(&format!("{name}.pdf")), 0, "pdf", 64, &mut used);
        assert!(!is_windows_reserved_name(&safe_file), "sanitized file {safe_file} must not be reserved");
    }

    // 2. Illegal & control chars (< > : " / \ | ? *, 0x00..0x1f, 0x7f)
    let illegal_input = "a<b>c:d\"e/f\\g|h?i*j\x01\x1f\x7fk.txt";
    let safe_illegal = sanitize_windows_name(illegal_input, "item", 64);
    for bad_ch in ['<', '>', ':', '"', '/', '\\', '|', '?', '*', '\x01', '\x1f', '\x7f'] {
        assert!(!safe_illegal.contains(bad_ch), "illegal char {bad_ch:?} survived in {safe_illegal:?}");
    }

    // 3. Trailing dots and spaces stripped
    let trailing = sanitize_windows_name("folder_name. . .   ", "item", 64);
    assert!(!trailing.ends_with('.'));
    assert!(!trailing.ends_with(' '));

    let mut used_trail = HashSet::new();
    let trailing_media = sanitize_media_filename(Some("report . .pdf"), 5, "pdf", 64, &mut used_trail);
    assert!(!trailing_media.ends_with('.'));
    assert!(!trailing_media.ends_with(' '));
    assert!(trailing_media.ends_with(".pdf"));

    // 4. UTF-16 code unit clamping for CJK Ext B surrogate pairs + hash suffix
    let ext_b = "𠀀".repeat(30);
    let clamped = sanitize_windows_name(&ext_b, "chat", 48);
    assert!(clamped.encode_utf16().count() <= 48);
    assert!(clamped.contains('_'));

    // 5. Empty, whitespace-only, and emoji-only fallbacks + collision dedup
    for empty_like in ["", "   \t  ", "🎉🚀🔥"] {
        let fb = sanitize_windows_name(empty_like, "chat", 48);
        assert!(fb.starts_with("chat_"), "expected deterministic fallback for {empty_like:?}, got {fb:?}");
        assert!(!is_windows_reserved_name(&fb));
    }

    let mut collision_set = HashSet::new();
    let mut results = Vec::new();
    for _ in 0..5 {
        let name = sanitize_media_filename(Some("report.pdf"), 10, "pdf", 20, &mut collision_set);
        assert!(name.encode_utf16().count() <= 20);
        assert!(!is_windows_reserved_name(&name));
        results.push(name);
    }
    let unique_lower: HashSet<String> = results.iter().map(|s| s.to_ascii_lowercase()).collect();
    assert_eq!(unique_lower.len(), 5, "5 collisions must produce 5 unique filenames");
}

#[tokio::test]
async fn e2e_f5_non_sibling_appdata_process_guard_matches_sync_and_export_options() {
    use std::sync::Arc;
    use std::time::Duration;
    use tg_archive_lib::discovery::{
        DiscoveryProcessInfo, ProcessGuard, ProcessGuardConfig, resolve_roaming_appdata_dir,
    };
    use tg_archive_lib::telegram::{build_export_acquire_options, build_sync_acquire_options};
    use tokio_util::sync::CancellationToken;

    let dir = TempArtifactsDir::new("f5-appdata");
    let fake_appdata = dir.path().join("Roaming");
    let default_tdata = fake_appdata.join("Telegram Desktop").join("tdata");
    fs::create_dir_all(&default_tdata).expect("create synthetic default tdata");
    fs::write(default_tdata.join("key_datas"), b"synthetic-default").expect("write key_datas");

    let non_sibling_exe = dir
        .path()
        .join("ProgramFiles")
        .join("Telegram Desktop")
        .join("Telegram.exe");
    fs::create_dir_all(non_sibling_exe.parent().unwrap()).expect("create program dir");
    fs::write(&non_sibling_exe, b"").expect("write dummy exe");

    let client = ClientWithAccounts {
        id: "client_default".to_string(),
        display_name: "桌面客户端默认".to_string(),
        tdata_path: default_tdata.to_string_lossy().into_owned(),
        exe_path: Some(non_sibling_exe.to_string_lossy().into_owned()),
        launch_args: Vec::new(),
        proxy: ProxyConfig::default(),
        auto_restart_client: false,
        running_pid: Some(5151),
        passcode_locked: false,
        passcode_unlocked: true,
        accounts: Vec::new(),
    };

    let sync_opts = build_sync_acquire_options(&client, false);
    let export_opts = build_export_acquire_options(&client, false);
    assert_eq!(sync_opts.appdata_dir, resolve_roaming_appdata_dir());
    assert_eq!(export_opts.appdata_dir, resolve_roaming_appdata_dir());
    if cfg!(windows) {
        assert!(sync_opts.appdata_dir.is_some());
        assert!(export_opts.appdata_dir.is_some());
    }

    let proc_info = DiscoveryProcessInfo {
        pid: 5151,
        name: "Telegram.exe".to_string(),
        exe_path: Some(non_sibling_exe.clone()),
        cmd: vec![non_sibling_exe.to_string_lossy().into_owned()],
        cwd: None,
    };

    let closer = Arc::new(ImmediateWindowCloser(std::sync::Mutex::new(vec![5151])));
    let launcher = Arc::new(RecordingLauncher::default());
    let guard = ProcessGuard::with_deps(
        Arc::new(StaticInspector(vec![proc_info])),
        closer,
        launcher.clone(),
        ProcessGuardConfig {
            wm_close_timeout: Duration::from_millis(50),
            end_session_timeout: Duration::from_millis(50),
            poll_interval: Duration::from_millis(5),
            tcp_drain_delay: Duration::from_millis(5),
        },
    );

    let mut confirm_opts = sync_opts.clone();
    confirm_opts.appdata_dir = Some(fake_appdata.clone());
    let confirm_err = guard
        .acquire(confirm_opts, CancellationToken::new())
        .await
        .err()
        .expect("must detect non-sibling Telegram.exe via appdata_dir");
    assert!(matches!(
        confirm_err,
        AppError::ClientRunningConfirmationRequired { ref pids, .. } if pids == &vec![5151]
    ));

    let mut close_opts = build_export_acquire_options(&client, true);
    close_opts.appdata_dir = Some(fake_appdata);
    {
        let lease = guard
            .acquire(close_opts, CancellationToken::new())
            .await
            .expect("acquire with force_close=true");
        assert!(lease.was_client_closed());
    }
    let launched = launcher.0.lock().unwrap_or_else(|p| p.into_inner());
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].exe_path, non_sibling_exe);
}

