use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use grammers_client::media::Media;
use grammers_session::types::{PeerId, PeerRef};
use grammers_tl_types as tl;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::history::ResolvedTargetPeer;
use super::media::{
    MediaDownloadDriver, PendingMediaDownload, download_media_jobs_concurrent,
};
use super::takeout::{HistoryPageParams, HistoryRpcDriver, TakeoutReject, TakeoutSession};
use super::*;
use crate::models::MediaPolicy;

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

#[tokio::test]
async fn media_download_retries_multiple_short_flood_waits_up_to_limit() {
    struct FlakyFloodDownloader {
        attempts: AtomicUsize,
        fail_times: usize,
    }

    impl MediaDownloadDriver for FlakyFloodDownloader {
        async fn download_media_to_path(
            &self,
            _media: &Media,
            part_path: &Path,
        ) -> Result<(), String> {
            let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
            if attempt < self.fail_times {
                return Err("FLOOD_WAIT_0".to_string());
            }
            tokio::fs::write(part_path, b"recovered-payload")
                .await
                .map_err(|e| e.to_string())
        }
    }

    let tmp = TempDir::new().expect("temp dir");
    let media_dir = tmp.path().join("media");
    fs::create_dir_all(&media_dir).expect("create media dir");

    let raw_media = make_raw_doc_media(701, "retry.pdf", 17);
    let media = Media::from_raw(raw_media).expect("parse media");

    // 2 consecutive FLOOD_WAIT errors should succeed on attempt #3 (within MAX_FLOOD_WAIT_ATTEMPTS = 3)
    let downloader = Arc::new(FlakyFloodDownloader {
        attempts: AtomicUsize::new(0),
        fail_times: 2,
    });
    let sem = Arc::new(Semaphore::new(2));
    let cancel = CancellationToken::new();
    let final_path = media_dir.join("1_retry.pdf");
    let outcomes = download_media_jobs_concurrent(
        &downloader,
        &sem,
        &media_dir,
        vec![PendingMediaDownload {
            msg_idx: 0,
            att_idx: 0,
            global_att_idx: 0,
            downloadable: media,
            final_path: final_path.clone(),
            rel_path: "media/1_retry.pdf".to_string(),
        }],
        &cancel,
        |_| {},
    )
    .await
    .expect("concurrent download");

    assert_eq!(downloader.attempts.load(Ordering::SeqCst), 3);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].result.as_deref(), Ok("media/1_retry.pdf"));
    assert_eq!(fs::read(&final_path).expect("read final"), b"recovered-payload");
}
