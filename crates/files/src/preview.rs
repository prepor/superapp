//! Bounded universal file preview loader shared by `files.card` and Mail attachment viewing.
//!
//! Enforces strict memory/CPU caps:
//! - Text / code / Markdown: first 64 KiB (`TEXT_PREVIEW_MAX`), NUL byte check in first 8 KiB.
//! - Images: PNG / JPEG / WebP / GIF <= 20 MiB (`IMAGE_PREVIEW_MAX`), sniffed by magic bytes.
//! - PDFs: <= 64 MiB (`PDF_PREVIEW_MAX`), parsed once into `PdfDocCache`.
//! - Media (Video / Audio): recognized by extension, hands real path to platform player.
//! - Archives (`.zip`, `.tar`, `.tar.gz`, `.tgz`): bounded read-only listing of <= 200 entries
//!   with compressed-read cap (never writes to disk, zip-bomb safe).

use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::read::GzDecoder;
use superapp_core::{
    ArchiveEntryRow, FileCardAttachmentMeta, FileCardData, FileEntry, FileFingerprint, FileKind,
    FileViewerContent, ViewerFitMode, display_basename, is_markdown_name, media_kind_of_name,
    parse_markdown_to_rich_doc,
};

use crate::disk::Disk;
use crate::path::mime_of_name;
use crate::pdf::{PDF_PREVIEW_MAX_BYTES, PdfDocCache};

pub const TEXT_PREVIEW_MAX: usize = 64 * 1024;
pub const IMAGE_PREVIEW_MAX: usize = 20 * 1024 * 1024;
pub const ARCHIVE_MAX_ENTRIES: usize = 200;
/// Cap raw tar/gz decompression read while listing entries so crafted archives cannot OOM.
const ARCHIVE_SCAN_MAX_BYTES: u64 = 16 * 1024 * 1024;

static NEXT_MEDIA_ID: AtomicU64 = AtomicU64::new(1);

/// Decodes a raster image (PNG/JPEG/WebP/GIF <= 20 MiB) safely off-thread with strict pixel &
/// allocation limits and downsamples it so its longest edge never exceeds `max_edge` (e.g. 2048px),
/// returning `(width, height, rgba_bytes)`. Prevents GPUI's non-evicting `img(PathBuf)` asset
/// loader from leaking unbounded full-resolution bitmaps and Metal atlas tiles!
pub fn decode_image_preview_rgba(
    disk: &dyn Disk,
    real_path: &Path,
    max_edge: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = disk.read_file(real_path, IMAGE_PREVIEW_MAX + 1)?;
    if bytes.len() > IMAGE_PREVIEW_MAX {
        return Err("Image exceeds 20 MB inline preview limit".into());
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("image read error: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader
        .decode()
        .map_err(|e| format!("image decode error: {e}"))?;
    let max_edge = max_edge.clamp(64, 4096);
    let resized = if decoded.width() > max_edge || decoded.height() > max_edge {
        decoded.resize(max_edge, max_edge, image::imageops::FilterType::Triangle)
    } else {
        decoded
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return Err("image has zero dimensions".into());
    }
    Ok((w, h, rgba.into_raw()))
}

/// Magic-byte sniff for raster image formats & PDFs regardless of misleading file extensions.
pub fn sniff_magic_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some("image/gif");
    }
    if bytes.len() >= 5 && bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    None
}

/// Result of loading a file card (allowing fingerprint-verified unchanged cards to skip re-parse).
pub enum CardLoadOutcome {
    Unchanged,
    Loaded(Box<FileCardData>),
}

/// Checks `existing_fingerprint` first; if unchanged on disk, returns `CardLoadOutcome::Unchanged`
/// so open PDFs (`doc_id`) and playing media (`media_id`) never churn on unrelated dir changes.
pub fn load_file_card_checked(
    disk: &dyn Disk,
    pdf_cache: &PdfDocCache,
    display_path: &str,
    real_path: &Path,
    attachment_meta: Option<&FileCardAttachmentMeta>,
    existing_fingerprint: Option<FileFingerprint>,
    revision: u64,
) -> CardLoadOutcome {
    if let Some(prev_fp) = existing_fingerprint
        && let Ok(Some(now_fp)) = disk.file_fingerprint(real_path)
        && now_fp == prev_fp
    {
        return CardLoadOutcome::Unchanged;
    }
    CardLoadOutcome::Loaded(Box::new(load_file_card(
        disk,
        pdf_cache,
        display_path,
        real_path,
        attachment_meta,
        revision,
    )))
}

/// Loads full metadata + bounded preview content for a `files.card` panel (disk file or attachment).
pub fn load_file_card(
    disk: &dyn Disk,
    pdf_cache: &PdfDocCache,
    display_path: &str,
    real_path: &Path,
    attachment_meta: Option<&FileCardAttachmentMeta>,
    revision: u64,
) -> FileCardData {
    let fingerprint = disk.file_fingerprint(real_path).ok().flatten();
    let stat_res = disk.stat(real_path);
    let entry_opt = match stat_res {
        Ok(e) => e,
        Err(err) => {
            return FileCardData {
                display_path: display_path.to_string(),
                real_path: real_path.to_string_lossy().into_owned(),
                entry: None,
                mime_type: attachment_meta
                    .map(|m| m.mime_type.clone())
                    .unwrap_or_else(|| "application/octet-stream".into()),
                is_markdown: false,
                markdown_rich: None,
                viewer: FileViewerContent::Error { message: err },
                revision,
                fingerprint: None,
            };
        }
    };

    let Some(mut entry) = entry_opt else {
        return FileCardData {
            display_path: display_path.to_string(),
            real_path: real_path.to_string_lossy().into_owned(),
            entry: None,
            mime_type: attachment_meta
                .map(|m| m.mime_type.clone())
                .unwrap_or_else(|| "application/octet-stream".into()),
            is_markdown: false,
            markdown_rich: None,
            viewer: FileViewerContent::Empty {
                message: "Not there any more".into(),
            },
            revision,
            fingerprint: None,
        };
    };

    // Preserve attachment's friendly filename/MIME when viewing cached mail attachment files.
    if let Some(att) = attachment_meta
        && !att.filename.is_empty()
    {
        entry.name = att.filename.clone();
        entry.kind = FileKind::from_name_and_mime(&att.filename, &att.mime_type, entry.is_dir);
    }

    let name = if entry.name.is_empty() {
        display_basename(display_path).to_string()
    } else {
        entry.name.clone()
    };
    let mut mime = attachment_meta
        .map(|m| m.mime_type.clone())
        .filter(|m| !m.is_empty() && m != "application/octet-stream")
        .unwrap_or_else(|| mime_of_name(&name).to_string());

    if entry.broken_symlink {
        return FileCardData {
            display_path: display_path.to_string(),
            real_path: real_path.to_string_lossy().into_owned(),
            entry: Some(entry),
            mime_type: mime,
            is_markdown: false,
            markdown_rich: None,
            viewer: FileViewerContent::Error {
                message: "Broken symbolic link — target does not exist".into(),
            },
            revision,
            fingerprint: None,
        };
    }

    if entry.is_dir {
        return FileCardData {
            display_path: display_path.to_string(),
            real_path: real_path.to_string_lossy().into_owned(),
            entry: Some(entry),
            mime_type: "inode/directory".into(),
            is_markdown: false,
            markdown_rich: None,
            viewer: FileViewerContent::Empty {
                message: "Folder".into(),
            },
            revision,
            fingerprint,
        };
    }

    // 1. Video / Audio inline player (handed by real path, never read into RAM).
    if let Some(media_kind) = media_kind_of_name(&name) {
        let media_id = NEXT_MEDIA_ID.fetch_add(1, Ordering::Relaxed);
        return FileCardData {
            display_path: display_path.to_string(),
            real_path: real_path.to_string_lossy().into_owned(),
            entry: Some(entry),
            mime_type: mime,
            is_markdown: false,
            markdown_rich: None,
            viewer: FileViewerContent::Media {
                media_id,
                local_path: real_path.to_string_lossy().into_owned(),
                kind: media_kind,
                aspect_ratio: None,
                playing: false,
                position_ms: 0,
                duration_ms: None,
                error: None,
            },
            revision,
            fingerprint,
        };
    }

    // Sniff first 32 bytes to detect real format even when extension lies (e.g. PNG named .jpg).
    let header = disk.read_file(real_path, 32).unwrap_or_default();
    let magic = sniff_magic_mime(&header);
    if let Some(m) = magic {
        mime = m.to_string();
    }

    let effective_kind = match magic {
        Some("application/pdf") => FileKind::Pdf,
        Some(m) if m.starts_with("image/") => FileKind::Image,
        _ => entry.kind,
    };
    entry.kind = effective_kind;

    // 2. PDF viewer via hayro (<= 64 MiB).
    if effective_kind == FileKind::Pdf {
        if entry.size_bytes > PDF_PREVIEW_MAX_BYTES as u64 {
            return card_with_viewer(
                display_path,
                real_path,
                entry,
                mime,
                false,
                None,
                FileViewerContent::Error {
                    message: "PDF is too large to preview (64 MB maximum)".into(),
                },
                revision,
                fingerprint,
            );
        }
        let viewer = match disk.read_file(real_path, PDF_PREVIEW_MAX_BYTES + 1) {
            Ok(bytes) if bytes.len() > PDF_PREVIEW_MAX_BYTES => FileViewerContent::Error {
                message: "PDF is too large to preview (64 MB maximum)".into(),
            },
            Ok(bytes) => match pdf_cache.open_bytes_with_source(
                bytes,
                real_path.exists().then(|| real_path.to_path_buf()),
            ) {
                Ok((doc_id, pages)) => FileViewerContent::Pdf {
                    doc_id,
                    local_path: real_path.to_string_lossy().into_owned(),
                    page_count: pages.len(),
                    pages,
                    fit_mode: ViewerFitMode::FitWidth,
                    current_page: 0,
                    scroll_request_seq: 0,
                    copy_progress: None,
                },
                Err(message) => FileViewerContent::Error { message },
            },
            Err(message) => FileViewerContent::Error { message },
        };
        return card_with_viewer(
            display_path,
            real_path,
            entry,
            mime,
            false,
            None,
            viewer,
            revision,
            fingerprint,
        );
    }

    // 3. Raster image preview (PNG / JPEG / WebP / GIF <= 20 MiB).
    if effective_kind == FileKind::Image && matches!(
        magic,
        Some("image/png" | "image/jpeg" | "image/webp" | "image/gif")
    ) {
        if entry.size_bytes > IMAGE_PREVIEW_MAX as u64 {
            return card_with_viewer(
                display_path,
                real_path,
                entry,
                mime,
                false,
                None,
                FileViewerContent::Error {
                    message: "Image exceeds 20 MB preview limit; use Open to view in system app".into(),
                },
                revision,
                fingerprint,
            );
        }
        // Read only header bytes (64 KiB) for image dimensions instead of pulling 20 MiB into RAM!
        let (pixel_width, pixel_height) = disk
            .read_file(real_path, 64 * 1024)
            .ok()
            .and_then(|b| imagesize::blob_size(&b).ok())
            .or_else(|| imagesize::size(real_path).ok())
            .map(|d| (d.width as u32, d.height as u32))
            .unwrap_or((0, 0));
        return card_with_viewer(
            display_path,
            real_path,
            entry,
            mime,
            false,
            None,
            FileViewerContent::Image {
                local_path: real_path.to_string_lossy().into_owned(),
                pixel_width,
                pixel_height,
                fit_mode: ViewerFitMode::FitPage,
            },
            revision,
            fingerprint,
        );
    }

    // 4. Archive peek (`.zip`, `.tar`, `.tar.gz`, `.tgz`).
    if effective_kind == FileKind::Archive
        && let Some(viewer) = try_peek_archive(disk, real_path, &name, entry.size_bytes)
    {
        return card_with_viewer(
            display_path,
            real_path,
            entry,
            mime,
            false,
            None,
            viewer,
            revision,
            fingerprint,
        );
    }

    // 5. Text / Code / Markdown (or small unknown files without NUL bytes).
    let try_text = effective_kind == FileKind::Text
        || (effective_kind == FileKind::Other && entry.size_bytes <= TEXT_PREVIEW_MAX as u64);
    if try_text {
        match disk.read_file(real_path, TEXT_PREVIEW_MAX + 1) {
            Ok(bytes) => {
                let sample_len = bytes.len().min(8192);
                let has_nul = bytes[..sample_len].contains(&0);
                if !has_nul {
                    let truncated = bytes.len() > TEXT_PREVIEW_MAX || entry.size_bytes > TEXT_PREVIEW_MAX as u64;
                    let slice = &bytes[..bytes.len().min(TEXT_PREVIEW_MAX)];
                    let content = String::from_utf8_lossy(slice).into_owned();
                    let is_md = is_markdown_name(&name);
                    let md_rich = if is_md {
                        Some(parse_markdown_to_rich_doc(&content))
                    } else {
                        None
                    };
                    let ext = name
                        .rsplit_once('.')
                        .map(|(_, e)| e.to_ascii_lowercase())
                        .unwrap_or_default();
                    let monospace = !matches!(ext.as_str(), "txt" | "md" | "markdown");
                    let total_bytes = entry.size_bytes.max(slice.len() as u64);
                    return card_with_viewer(
                        display_path,
                        real_path,
                        entry,
                        mime,
                        is_md,
                        md_rich,
                        FileViewerContent::Text {
                            content,
                            monospace,
                            truncated_at: truncated.then_some(slice.len() as u64),
                            total_bytes,
                        },
                        revision,
                        fingerprint,
                    );
                }
            }
            Err(message) => {
                return card_with_viewer(
                    display_path,
                    real_path,
                    entry,
                    mime,
                    false,
                    None,
                    FileViewerContent::Error { message },
                    revision,
                    fingerprint,
                );
            }
        }
    }

    card_with_viewer(
        display_path,
        real_path,
        entry,
        mime,
        false,
        None,
        FileViewerContent::Empty {
            message: "No inline preview available — press Open to launch with the system app".into(),
        },
        revision,
        fingerprint,
    )
}

#[allow(clippy::too_many_arguments)]
fn card_with_viewer(
    display_path: &str,
    real_path: &Path,
    entry: FileEntry,
    mime_type: String,
    is_markdown: bool,
    markdown_rich: Option<superapp_core::RichDoc>,
    viewer: FileViewerContent,
    revision: u64,
    fingerprint: Option<FileFingerprint>,
) -> FileCardData {
    FileCardData {
        display_path: display_path.to_string(),
        real_path: real_path.to_string_lossy().into_owned(),
        entry: Some(entry),
        mime_type,
        is_markdown,
        markdown_rich,
        viewer,
        revision,
        fingerprint,
    }
}

pub fn try_peek_archive(
    disk: &dyn Disk,
    real_path: &Path,
    name: &str,
    size_bytes: u64,
) -> Option<FileViewerContent> {
    let lower = name.to_ascii_lowercase();
    if size_bytes > ARCHIVE_SCAN_MAX_BYTES * 2 {
        return Some(FileViewerContent::Empty {
            message: "Archive is too large to inspect inline — press Open to extract".into(),
        });
    }
    let cap = if lower.ends_with(".zip") {
        (ARCHIVE_SCAN_MAX_BYTES * 2) as usize
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") || lower.ends_with(".tar") {
        ARCHIVE_SCAN_MAX_BYTES as usize
    } else {
        return None;
    };
    let bytes = disk.read_file(real_path, cap).ok()?;
    try_peek_archive_bytes(&bytes, name)
}

pub(crate) fn try_peek_archive_bytes(bytes: &[u8], name: &str) -> Option<FileViewerContent> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".zip") {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
        let total = archive.len();
        let mut entries = Vec::with_capacity(total.min(ARCHIVE_MAX_ENTRIES));
        for i in 0..total.min(ARCHIVE_MAX_ENTRIES) {
            if let Ok(file) = archive.by_index_raw(i) {
                entries.push(ArchiveEntryRow {
                    path: file.name().to_string(),
                    is_dir: file.is_dir(),
                    size_bytes: file.size(),
                });
            }
        }
        return Some(FileViewerContent::Archive {
            format_label: "ZIP archive".into(),
            total_entries: total,
            truncated: total > ARCHIVE_MAX_ENTRIES,
            entries,
        });
    }
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") || lower.ends_with(".tar") {
        let is_gz = lower.ends_with(".gz") || lower.ends_with(".tgz");
        let mut entries = Vec::new();
        let mut total = 0usize;
        if is_gz {
            let dec = GzDecoder::new(Cursor::new(bytes)).take(ARCHIVE_SCAN_MAX_BYTES);
            let mut tar = tar::Archive::new(dec);
            if let Ok(iter) = tar.entries() {
                for item in iter.flatten() {
                    total += 1;
                    if entries.len() < ARCHIVE_MAX_ENTRIES {
                        let p = item
                            .path()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let is_dir = item.header().entry_type().is_dir();
                        let sz = item.header().size().unwrap_or(0);
                        entries.push(ArchiveEntryRow {
                            path: p,
                            is_dir,
                            size_bytes: sz,
                        });
                    }
                    if total >= ARCHIVE_MAX_ENTRIES + 500 {
                        break;
                    }
                }
            }
        } else {
            let mut tar = tar::Archive::new(Cursor::new(bytes));
            if let Ok(iter) = tar.entries() {
                for item in iter.flatten() {
                    total += 1;
                    if entries.len() < ARCHIVE_MAX_ENTRIES {
                        let p = item
                            .path()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let is_dir = item.header().entry_type().is_dir();
                        let sz = item.header().size().unwrap_or(0);
                        entries.push(ArchiveEntryRow {
                            path: p,
                            is_dir,
                            size_bytes: sz,
                        });
                    }
                    if total >= ARCHIVE_MAX_ENTRIES + 500 {
                        break;
                    }
                }
            }
        }
        return Some(FileViewerContent::Archive {
            format_label: if is_gz { "Gzipped tar archive" } else { "Tar archive" }.into(),
            total_entries: total,
            truncated: total > ARCHIVE_MAX_ENTRIES,
            entries,
        });
    }
    None
}
