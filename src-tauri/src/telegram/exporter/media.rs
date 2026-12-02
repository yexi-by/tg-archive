use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use grammers_client::Client;
use grammers_client::media::Media;
use grammers_tl_types as tl;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, AppResult, sanitize_error_message};
use crate::models::MediaPolicy;

use super::super::client_factory::run_cancellable;
use super::{
    MAX_FLOOD_WAIT_ATTEMPTS, MAX_FLOOD_WAIT_RETRY_SECS, cancellable_sleep, parse_flood_wait_seconds,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaClass {
    Photo,
    ImageDocument,
    DocumentFile,
    Video,
    Audio,
    Sticker,
    NonDownloadable,
}

/// Evaluates whether a media attachment should be downloaded under `policy` and `max_file_size_mb`.
pub fn should_download_media(
    policy: MediaPolicy,
    class: MediaClass,
    size_bytes: Option<u64>,
    max_file_size_mb: u32,
) -> Result<(), &'static str> {
    if class == MediaClass::NonDownloadable {
        return Err("non_downloadable");
    }
    if policy == MediaPolicy::MetadataOnly {
        return Err("metadata_only");
    }

    let allowed = match policy {
        MediaPolicy::All => true,
        MediaPolicy::DocumentsAndImages => {
            matches!(
                class,
                MediaClass::Photo | MediaClass::ImageDocument | MediaClass::DocumentFile
            )
        }
        MediaPolicy::ImagesOnly => {
            matches!(class, MediaClass::Photo | MediaClass::ImageDocument)
        }
        MediaPolicy::DocumentsOnly => {
            matches!(class, MediaClass::DocumentFile | MediaClass::ImageDocument)
        }
        MediaPolicy::MetadataOnly => false,
    };
    if !allowed {
        return Err("policy_excluded");
    }

    if max_file_size_mb > 0 {
        let max_bytes = u64::from(max_file_size_mb).saturating_mul(1024 * 1024);
        if size_bytes.is_some_and(|s| s > max_bytes) {
            return Err("exceeds_max_file_size");
        }
    }

    Ok(())
}

pub(super) struct ParsedMediaInfo {
    pub(super) class: MediaClass,
    pub(super) kind_label: &'static str,
    pub(super) original_filename: Option<String>,
    pub(super) mime_type: Option<String>,
    pub(super) size_bytes: Option<u64>,
    pub(super) default_ext: &'static str,
    pub(super) downloadable: Option<Media>,
}

pub(super) fn inspect_message_media(raw: tl::enums::MessageMedia) -> Option<ParsedMediaInfo> {
    let media = Media::from_raw(raw)?;
    match &media {
        Media::Photo(photo) => {
            let valid = matches!(photo.raw.photo, Some(tl::enums::Photo::Photo(_)));
            let size_bytes = photo.size().map(|s| s as u64);
            Some(ParsedMediaInfo {
                class: MediaClass::Photo,
                kind_label: "photo",
                original_filename: None,
                mime_type: Some("image/jpeg".to_string()),
                size_bytes,
                default_ext: "jpg",
                downloadable: valid.then_some(media),
            })
        }
        Media::Sticker(sticker) => {
            let info = extract_document_metadata(&sticker.document);
            Some(ParsedMediaInfo {
                class: MediaClass::Sticker,
                kind_label: "sticker",
                original_filename: info.filename,
                mime_type: info.mime_type,
                size_bytes: info.size_bytes,
                default_ext: if info.is_animated { "tgs" } else { "webp" },
                downloadable: info.valid.then_some(media),
            })
        }
        Media::Document(doc) => {
            let info = extract_document_metadata(doc);
            let mime_lower = info
                .mime_type
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            let class = if info.is_animated || info.has_video {
                MediaClass::Video
            } else if info.has_audio || info.has_voice {
                MediaClass::Audio
            } else if mime_lower.starts_with("image/") {
                MediaClass::ImageDocument
            } else {
                MediaClass::DocumentFile
            };
            let kind_label = match class {
                MediaClass::Video => "video",
                MediaClass::Audio => "audio",
                MediaClass::ImageDocument => "image",
                _ => "document",
            };
            let default_ext = default_ext_for_mime(&mime_lower, class);
            Some(ParsedMediaInfo {
                class,
                kind_label,
                original_filename: info.filename,
                mime_type: info.mime_type,
                size_bytes: info.size_bytes,
                default_ext,
                downloadable: info.valid.then_some(media),
            })
        }
        Media::WebPage(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "webpage",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "txt",
            downloadable: None,
        }),
        Media::Contact(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "contact",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "vcf",
            downloadable: None,
        }),
        Media::Poll(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "poll",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "json",
            downloadable: None,
        }),
        Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "location",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "json",
            downloadable: None,
        }),
        Media::Dice(_) => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "dice",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "txt",
            downloadable: None,
        }),
        _ => Some(ParsedMediaInfo {
            class: MediaClass::NonDownloadable,
            kind_label: "other",
            original_filename: None,
            mime_type: None,
            size_bytes: None,
            default_ext: "bin",
            downloadable: None,
        }),
    }
}

struct DocumentMetadata {
    valid: bool,
    filename: Option<String>,
    pub(super) mime_type: Option<String>,
    pub(super) size_bytes: Option<u64>,
    is_animated: bool,
    has_video: bool,
    has_audio: bool,
    has_voice: bool,
}

fn extract_document_metadata(doc: &grammers_client::media::Document) -> DocumentMetadata {
    let Some(tl::enums::Document::Document(raw_doc)) = doc.raw.document.as_ref() else {
        return DocumentMetadata {
            valid: false,
            filename: None,
            mime_type: None,
            size_bytes: None,
            is_animated: false,
            has_video: false,
            has_audio: false,
            has_voice: false,
        };
    };

    let mut filename = None;
    let mut is_animated = false;
    let mut has_video = false;
    let mut has_audio = false;
    let mut has_voice = false;

    for attr in &raw_doc.attributes {
        match attr {
            tl::enums::DocumentAttribute::Filename(f) if !f.file_name.trim().is_empty() => {
                filename = Some(f.file_name.clone());
            }
            tl::enums::DocumentAttribute::Animated => is_animated = true,
            tl::enums::DocumentAttribute::Video(_) => has_video = true,
            tl::enums::DocumentAttribute::Audio(a) => {
                if a.voice {
                    has_voice = true;
                } else {
                    has_audio = true;
                }
            }
            _ => {}
        }
    }

    DocumentMetadata {
        valid: true,
        filename,
        mime_type: (!raw_doc.mime_type.is_empty()).then(|| raw_doc.mime_type.clone()),
        size_bytes: u64::try_from(raw_doc.size).ok(),
        is_animated,
        has_video,
        has_audio,
        has_voice,
    }
}

fn default_ext_for_mime(mime_lower: &str, class: MediaClass) -> &'static str {
    match mime_lower {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        "video/mp4" => "mp4",
        "audio/ogg" => "ogg",
        "audio/mpeg" => "mp3",
        "text/plain" => "txt",
        _ => match class {
            MediaClass::Photo | MediaClass::ImageDocument => "jpg",
            MediaClass::Video => "mp4",
            MediaClass::Audio => "ogg",
            MediaClass::Sticker => "webp",
            _ => "bin",
        },
    }
}

pub fn is_complete_file_on_disk(path: &Path, expected_size: Option<u64>) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    match expected_size {
        Some(exp) => meta.len() == exp,
        None => meta.len() > 0,
    }
}

pub(super) struct PendingMediaDownload {
    pub(super) msg_idx: usize,
    pub(super) att_idx: usize,
    pub(super) global_att_idx: usize,
    pub(super) downloadable: Media,
    pub(super) final_path: PathBuf,
    pub(super) rel_path: String,
}

pub(super) struct MediaDownloadOutcome {
    pub(super) msg_idx: usize,
    pub(super) att_idx: usize,
    pub(super) global_att_idx: usize,
    pub(super) result: Result<String, String>,
}

pub(super) trait MediaDownloadDriver: Send + Sync {
    fn download_media_to_path(
        &self,
        media: &Media,
        part_path: &Path,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

pub(super) struct LiveMediaDownloader {
    pub(super) client: Client,
}

impl MediaDownloadDriver for LiveMediaDownloader {
    async fn download_media_to_path(&self, media: &Media, part_path: &Path) -> Result<(), String> {
        self.client
            .download_media(media, part_path)
            .await
            .map_err(|e| sanitize_error_message(&e.to_string()))
    }
}

pub(super) async fn download_media_jobs_concurrent<M, F>(
    downloader: &Arc<M>,
    semaphore: &Arc<Semaphore>,
    media_dir: &Path,
    jobs: Vec<PendingMediaDownload>,
    cancel: &CancellationToken,
    mut on_downloaded: F,
) -> AppResult<Vec<MediaDownloadOutcome>>
where
    M: MediaDownloadDriver + 'static,
    F: FnMut(u64),
{
    let mut join_set = JoinSet::new();
    let mut part_paths = Vec::with_capacity(jobs.len());

    for job in jobs {
        let sem = Arc::clone(semaphore);
        let downloader_clone = Arc::clone(downloader);
        let cancel_clone = cancel.clone();
        let part_path = media_dir.join(format!("p{:x}.part", job.global_att_idx));
        part_paths.push(part_path.clone());

        join_set.spawn(async move {
            let permit = tokio::select! {
                biased;
                _ = cancel_clone.cancelled() => return Err(AppError::Cancelled),
                res = sem.acquire_owned() => match res {
                    Ok(p) => p,
                    Err(_) => return Err(AppError::Internal("media semaphore closed".to_string())),
                }
            };
            let _permit = permit;

            if cancel_clone.is_cancelled() {
                return Err(AppError::Cancelled);
            }

            let mut flood_attempts = 0usize;
            let download_res = loop {
                match run_cancellable(&cancel_clone, async {
                    downloader_clone
                        .download_media_to_path(&job.downloadable, &part_path)
                        .await
                        .map_err(AppError::Telegram)
                })
                .await
                {
                    Ok(()) => break Ok(()),
                    Err(AppError::Cancelled) => {
                        let _ = tokio::fs::remove_file(&part_path).await;
                        return Err(AppError::Cancelled);
                    }
                    Err(AppError::Telegram(msg)) if flood_attempts < MAX_FLOOD_WAIT_ATTEMPTS => {
                        if let Some(secs) = parse_flood_wait_seconds(&msg)
                            && secs <= MAX_FLOOD_WAIT_RETRY_SECS
                        {
                            flood_attempts += 1;
                            cancellable_sleep(Duration::from_secs(secs.max(1)), &cancel_clone)
                                .await?;
                            continue;
                        }
                        break Err(msg);
                    }
                    Err(other) => break Err(sanitize_error_message(&other.to_string())),
                }
            };

            let outcome_result = match download_res {
                Ok(()) => {
                    if job.final_path.exists() {
                        let _ = tokio::fs::remove_file(&job.final_path).await;
                    }
                    match tokio::fs::rename(&part_path, &job.final_path).await {
                        Ok(()) => Ok(job.rel_path),
                        Err(e) => {
                            let _ = tokio::fs::remove_file(&part_path).await;
                            Err(format!("download_failed: {}", sanitize_error_message(&e.to_string())))
                        }
                    }
                }
                Err(err_msg) => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    Err(format!("download_failed: {err_msg}"))
                }
            };

            Ok(MediaDownloadOutcome {
                msg_idx: job.msg_idx,
                att_idx: job.att_idx,
                global_att_idx: job.global_att_idx,
                result: outcome_result,
            })
        });
    }

    let mut outcomes = Vec::new();
    let mut downloaded_count = 0u64;

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                join_set.abort_all();
                while join_set.join_next().await.is_some() {}
                for p in &part_paths {
                    let _ = tokio::fs::remove_file(p).await;
                }
                return Err(AppError::Cancelled);
            }
            next = join_set.join_next() => {
                let Some(joined) = next else {
                    break;
                };
                match joined {
                    Ok(Ok(outcome)) => {
                        if outcome.result.is_ok() {
                            downloaded_count += 1;
                            on_downloaded(downloaded_count);
                        }
                        outcomes.push(outcome);
                    }
                    Ok(Err(AppError::Cancelled)) => {
                        join_set.abort_all();
                        while join_set.join_next().await.is_some() {}
                        for p in &part_paths {
                            let _ = tokio::fs::remove_file(p).await;
                        }
                        return Err(AppError::Cancelled);
                    }
                    Ok(Err(err)) => return Err(err),
                    Err(join_err) if !join_err.is_cancelled() => {
                        return Err(AppError::Internal(format!("media task panicked: {join_err}")));
                    }
                    Err(_) => {}
                }
            }
        }
    }

    Ok(outcomes)
}
