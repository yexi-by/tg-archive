use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;

use tg_archive_lib::formatter::agent_bundle::{
    AttachmentStatus, BundleAttachment, BundleConfig, BundleDialogData, BundleMessage,
    ExportBundleWriter, SpeakerInfo, sanitize_media_filename,
};
use tg_archive_lib::models::{
    AccountSlot, ChatType, DialogItem, ExportRunSummary, MediaPolicy,
};

struct ProbeArgs {
    out_dir: PathBuf,
    tz_offset_minutes: i32,
    reserved_title: bool,
}

fn parse_args() -> Result<ProbeArgs, String> {
    let mut out_dir: Option<PathBuf> = None;
    let mut tz_offset_minutes: i32 = 480;
    let mut reserved_title = false;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --out".to_string())?;
                out_dir = Some(PathBuf::from(val));
            }
            "--tz-offset" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --tz-offset".to_string())?;
                tz_offset_minutes = val
                    .parse::<i32>()
                    .map_err(|e| format!("invalid --tz-offset '{val}': {e}"))?;
            }
            "--reserved-title" => {
                reserved_title = true;
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    let out_dir = out_dir.ok_or_else(|| "missing required --out <dir>".to_string())?;
    Ok(ProbeArgs {
        out_dir,
        tz_offset_minutes,
        reserved_title,
    })
}

fn build_speakers() -> BTreeMap<i64, SpeakerInfo> {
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
    speakers.insert(
        100_001_002,
        SpeakerInfo {
            user_id: 100_001_002,
            name: "Bob".to_string(),
            username: Some("bob_eng".to_string()),
            is_bot: false,
            speaker_type: "user".to_string(),
            rank: None,
        },
    );
    speakers
}

fn run_probe(args: ProbeArgs) -> Result<serde_json::Value, String> {
    fs::create_dir_all(&args.out_dir)
        .map_err(|e| format!("failed to create output dir: {e}"))?;

    let started_at = 1_764_547_000_i64;
    let finished_at = 1_764_547_180_i64;
    let config = BundleConfig {
        run_id: "run_probe_01".to_string(),
        started_at,
        start_ts: Some(1_764_500_000),
        end_ts: Some(1_764_547_200),
        incremental: true,
        media_policy: MediaPolicy::DocumentsAndImages,
        max_file_size_mb: 50,
        export_markdown: true,
        export_jsonl: true,
        output_dir: args.out_dir,
        timezone_offset_minutes: args.tz_offset_minutes,
    };

    let mut writer =
        ExportBundleWriter::new(config).map_err(|e| format!("ExportBundleWriter::new failed: {e}"))?;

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

    let dialog1_title = if args.reserved_title {
        "CON".to_string()
    } else {
        "项目讨论群".to_string()
    };
    let dialog1 = DialogItem {
        account_id: acc1.id.clone(),
        peer_id: 500_001,
        title: dialog1_title,
        username: Some("project_discussion".to_string()),
        chat_type: ChatType::PrivateGroup,
        folders: vec!["常用群组".to_string(), "项目归档".to_string()],
        last_message_at: 1_764_540_300,
        last_message_preview: "请查看 notes.pdf".to_string(),
        unread_count: 0,
        synced_at: 1_764_547_200,
    };

    let layout1 = writer
        .allocate_dialog_layout(&acc1, &dialog1)
        .map_err(|e| format!("allocate dialog1 layout failed: {e}"))?;

    let mut used_names1 = HashSet::new();
    let raw_media1 = if args.reserved_title {
        "CON.pdf"
    } else {
        "notes.pdf"
    };
    let media1_name =
        sanitize_media_filename(Some(raw_media1), 101, "pdf", layout1.media_max_units, &mut used_names1);
    let media1_rel = format!("media/{media1_name}");

    let long_xlsx_name = if args.reserved_title {
        format!(
            "{}report.xlsx",
            "long_archive_document_segment_".repeat(8)
        )
    } else {
        "diagram.png".to_string()
    };
    let media2_default_ext = if args.reserved_title { "xlsx" } else { "png" };
    let media2_name = sanitize_media_filename(
        Some(&long_xlsx_name),
        102,
        media2_default_ext,
        layout1.media_max_units,
        &mut used_names1,
    );
    let media2_rel = format!("media/{media2_name}");

    let att1 = BundleAttachment {
        msg_id: 101,
        attachment_index: 0,
        kind: "document".to_string(),
        original_filename: Some(raw_media1.to_string()),
        mime_type: Some("application/pdf".to_string()),
        size_bytes: Some(42),
        status: AttachmentStatus::Downloaded,
        reason: None,
        rel_path: Some(media1_rel.clone()),
    };
    let att2 = BundleAttachment {
        msg_id: 102,
        attachment_index: 0,
        kind: if args.reserved_title {
            "document".to_string()
        } else {
            "photo".to_string()
        },
        original_filename: Some(if args.reserved_title {
            "report.xlsx".to_string()
        } else {
            "diagram.png".to_string()
        }),
        mime_type: Some(if args.reserved_title {
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string()
        } else {
            "image/png".to_string()
        }),
        size_bytes: Some(36),
        status: AttachmentStatus::Downloaded,
        reason: None,
        rel_path: Some(media2_rel.clone()),
    };
    let att3 = BundleAttachment {
        msg_id: 103,
        attachment_index: 0,
        kind: "video".to_string(),
        original_filename: Some("archive.zip".to_string()),
        mime_type: Some("application/zip".to_string()),
        size_bytes: Some(1_048_576),
        status: AttachmentStatus::Skipped,
        reason: Some("policy_excluded".to_string()),
        rel_path: None,
    };

    // Intentionally supply unsorted timestamps so ExportBundleWriter sorts chronologically.
    let messages1 = vec![
        BundleMessage {
            msg_id: 102,
            timestamp: 1_764_540_200,
            sender_id: Some(100_001_002),
            sender_name: Some("Bob".to_string()),
            sender_username: Some("bob_eng".to_string()),
            sender_rank: None,
            reply_to_msg_id: Some(101),
            reply_snippet: Some("请查看 notes.pdf 文档".to_string()),
            fwd_from: None,
            edited_at: None,
            topic_id: None,
            topic_title: None,
            text: "收到，已核对附件内容。".to_string(),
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
            text: "请查看 notes.pdf 文档".to_string(),
            is_service: false,
            service_action: None,
            attachments: vec![att1.clone()],
        },
        BundleMessage {
            msg_id: 103,
            timestamp: 1_764_540_300,
            sender_id: Some(100_001_001),
            sender_name: Some("Alice".to_string()),
            sender_username: Some("alice_dev".to_string()),
            sender_rank: None,
            reply_to_msg_id: None,
            reply_snippet: None,
            fwd_from: None,
            edited_at: Some(1_764_540_330),
            topic_id: None,
            topic_title: None,
            text: "附件归档说明已更新。".to_string(),
            is_service: false,
            service_action: None,
            attachments: vec![att3.clone()],
        },
    ];

    let speakers = build_speakers();
    let data1 = BundleDialogData {
        account: acc1,
        dialog: dialog1,
        messages: messages1,
        speakers: speakers.clone(),
        attachments: vec![att1, att2, att3],
        watermark_before_msg_id: Some(90),
        watermark_after_msg_id: Some(103),
    };

    writer
        .write_dialog_bundle(&layout1, &data1)
        .map_err(|e| format!("write_dialog_bundle 1 failed: {e}"))?;
    fs::write(
        layout1.media_dir.join(&media1_name),
        b"%PDF-1.4\n% synthetic placeholder bytes\n",
    )
    .map_err(|e| format!("write placeholder media1 failed: {e}"))?;
    fs::write(
        layout1.media_dir.join(&media2_name),
        b"synthetic-placeholder-media-2\n",
    )
    .map_err(|e| format!("write placeholder media2 failed: {e}"))?;

    let dialog2_title = if args.reserved_title {
        "项目讨论群 / CON? 超长示例标题_Alpha_Beta_Gamma_Delta_0123456789".to_string()
    } else {
        "研发同步群".to_string()
    };
    let dialog2 = DialogItem {
        account_id: acc2.id.clone(),
        peer_id: -100_200_300_400,
        title: dialog2_title,
        username: Some("engineering_sync".to_string()),
        chat_type: ChatType::Supergroup,
        folders: vec!["技术频道".to_string()],
        last_message_at: 1_764_541_000,
        last_message_preview: "同步本周研发进度".to_string(),
        unread_count: 1,
        synced_at: 1_764_547_200,
    };

    let layout2 = writer
        .allocate_dialog_layout(&acc2, &dialog2)
        .map_err(|e| format!("allocate dialog2 layout failed: {e}"))?;

    let att4 = BundleAttachment {
        msg_id: 201,
        attachment_index: 0,
        kind: "document".to_string(),
        original_filename: Some("changelog.txt".to_string()),
        mime_type: Some("text/plain".to_string()),
        size_bytes: Some(512),
        status: AttachmentStatus::MetadataOnly,
        reason: Some("metadata_only".to_string()),
        rel_path: None,
    };
    let messages2 = vec![BundleMessage {
        msg_id: 201,
        timestamp: 1_764_541_000,
        sender_id: Some(100_001_002),
        sender_name: Some("Bob".to_string()),
        sender_username: Some("bob_eng".to_string()),
        sender_rank: None,
        reply_to_msg_id: None,
        reply_snippet: None,
        fwd_from: None,
        edited_at: None,
        topic_id: Some(7),
        topic_title: Some("General".to_string()),
        text: "同步本周研发进度，详见 changelog.txt。".to_string(),
        is_service: false,
        service_action: None,
        attachments: vec![att4.clone()],
    }];
    let data2 = BundleDialogData {
        account: acc2,
        dialog: dialog2,
        messages: messages2,
        speakers,
        attachments: vec![att4],
        watermark_before_msg_id: None,
        watermark_after_msg_id: Some(201),
    };
    writer
        .write_dialog_bundle(&layout2, &data2)
        .map_err(|e| format!("write_dialog_bundle 2 failed: {e}"))?;

    let run_summary = ExportRunSummary {
        run_id: "run_probe_01".to_string(),
        started_at,
        finished_at,
        output_dir: writer.bundle_root().to_string_lossy().into_owned(),
        total_dialogs: 2,
        exported_dialogs: 2,
        failed_dialogs: 0,
        total_messages: 4,
        total_media: 2,
        status: "completed".to_string(),
        errors: Vec::new(),
    };
    let summary_path = writer
        .finalize_summary(&run_summary)
        .map_err(|e| format!("finalize_summary failed: {e}"))?;

    Ok(serde_json::json!({
        "bundle_root": writer.bundle_root().to_string_lossy(),
        "summary_path": summary_path.to_string_lossy(),
        "dialogs": [
            {
                "rel_path": layout1.rel_dir,
                "manifest_path": layout1.manifest_path.to_string_lossy(),
                "markdown_path": layout1.markdown_path.to_string_lossy(),
                "jsonl_path": layout1.jsonl_path.to_string_lossy(),
                "media_files": [media1_rel, media2_rel],
            },
            {
                "rel_path": layout2.rel_dir,
                "manifest_path": layout2.manifest_path.to_string_lossy(),
                "markdown_path": layout2.markdown_path.to_string_lossy(),
                "jsonl_path": layout2.jsonl_path.to_string_lossy(),
                "media_files": [],
            }
        ]
    }))
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(err) => {
            eprintln!("bundle_probe argument error: {err}");
            process::exit(2);
        }
    };

    match run_probe(args) {
        Ok(json) => {
            println!("{json}");
        }
        Err(err) => {
            eprintln!("bundle_probe execution error: {err}");
            process::exit(1);
        }
    }
}
