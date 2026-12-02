use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};
use grammers_tl_types as tl;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, AppResult};
use crate::formatter::{BundleMessage, SpeakerInfo};
use crate::models::{AccountSlot, ChatType, DialogItem};

use super::super::active_filter::{classify_peer_chat_type, compute_boundary_probe_offset_date};
use super::super::client_factory::{TelegramSessionHandle, run_cancellable};
use super::takeout::{HistoryPageParams, HistoryRpcDriver, TakeoutSession};
use super::{
    HISTORY_PAGE_LIMIT, MAX_ARCHIVE_DIALOGS_LIMIT, MAX_FLOOD_WAIT_ATTEMPTS,
    MAX_FLOOD_WAIT_RETRY_SECS, REPLY_FETCH_CHUNK_SIZE, REPLY_SNIPPET_MAX_CHARS, cancellable_sleep,
    fallback_dialog_item, invoke_cancellable_flood, now_unix_ts, parse_flood_wait_seconds,
};

#[derive(Debug, Clone)]
pub(super) struct ResolvedTargetPeer {
    pub(super) peer_ref: PeerRef,
    pub(super) dialog: DialogItem,
}

pub(super) async fn resolve_account_peers(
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
        let mut flood_attempts = 0usize;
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
                Err(AppError::Telegram(msg)) if flood_attempts < MAX_FLOOD_WAIT_ATTEMPTS => {
                    if let Some(wait_secs) = parse_flood_wait_seconds(&msg)
                        && wait_secs <= MAX_FLOOD_WAIT_RETRY_SECS
                    {
                        flood_attempts += 1;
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

pub(super) async fn resolve_from_archived_dialogs(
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

pub(super) struct CollectedMessage {
    pub(super) bundle: BundleMessage,
    pub(super) raw_media: Option<tl::enums::MessageMedia>,
}

pub(super) struct CollectedHistory {
    pub(super) messages: Vec<CollectedMessage>,
    pub(super) speakers: BTreeMap<i64, SpeakerInfo>,
    pub(super) max_exported_msg_id: Option<i32>,
    pub(super) max_exported_ts: Option<i64>,
}

#[derive(Default)]
pub(super) struct PeerDirectory {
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
pub(super) async fn collect_dialog_history<D: HistoryRpcDriver>(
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

pub(super) fn tl_peer_to_bot_api_id(peer: &tl::enums::Peer) -> Option<i64> {
    match peer {
        tl::enums::Peer::User(u) => PeerId::user(u.user_id).and_then(PeerId::bot_api_dialog_id),
        tl::enums::Peer::Chat(c) => PeerId::chat(c.chat_id).and_then(PeerId::bot_api_dialog_id),
        tl::enums::Peer::Channel(c) => {
            PeerId::channel(c.channel_id).and_then(PeerId::bot_api_dialog_id)
        }
    }
}

pub(super) fn raw_message_timestamp(msg: &tl::enums::Message) -> i64 {
    match msg {
        tl::enums::Message::Empty(_) => 0,
        tl::enums::Message::Message(m) => i64::from(m.date),
        tl::enums::Message::Service(s) => i64::from(s.date),
    }
}

pub(super) fn user_display_name(user: &tl::enums::User) -> String {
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

pub(super) fn user_username(user: &tl::enums::User) -> Option<String> {
    match user {
        tl::enums::User::Empty(_) => None,
        tl::enums::User::User(u) => u
            .username
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    }
}

pub(super) fn chat_display_info(chat: &tl::enums::Chat) -> (String, Option<String>, ChatType) {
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

pub(super) fn collapse_ws(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn truncate_chars(s: &str, max_chars: usize) -> String {
    for (count, (idx, _)) in s.char_indices().enumerate() {
        if count == max_chars {
            let mut out = s[..idx].to_string();
            out.push('…');
            return out;
        }
    }
    s.to_string()
}
