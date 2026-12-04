//! On-demand mail attachment reader for `mail.read_attachment(message_id, attachment_id, offset)`.
//!
//! - Reuses local cached attachment files when present; downloads on demand from Fastmail JMAP
//!   or Gmail REST when not cached yet (if mail credentials are available).
//! - UTF-8 / UTF-16 text files (`.txt`, `.md`, `.csv`, `.json`, `.xml`, `.html`, source code):
//!   returns paginated UTF-8 chunks up to 64 KiB with `truncated` and `next_offset`.
//! - Images (`png`, `jpeg`, `webp`, `gif`): returns image dimensions + local path as a
//!   [`StoredMediaRef`] so Anthropic receives a native `image` block.
//! - PDFs (`application/pdf`, <= 20 MiB): returns PDF metadata + local path as a
//!   [`StoredMediaRef`] so Anthropic receives a native `document` block (reads text, tables,
//!   and scanned pages directly without external OCR/PDF crates!).

use std::path::Path;
use std::sync::Arc;

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use superapp_core::MailProviderKind;
use superapp_mail::{CredentialStore, MailDb, StoredAccountRow, gmail, jmap};

use crate::db::StoredMediaRef;

const MAX_TEXT_CHUNK_BYTES: usize = 64 * 1024;
const MAX_TEXT_FILE_BYTES: usize = 32 * 1024 * 1024;
/// Matches Anthropic's per-request media budget (`anthropic.rs`) so we never report
/// a PDF as "attached natively" only for the request encoder to drop it.
const MAX_PDF_BYTES: usize = 15 * 1024 * 1024;

pub struct AttachmentReadOutcome {
    pub json_output: Value,
    pub media_refs: Vec<StoredMediaRef>,
    pub summary_label: String,
}

pub async fn read_mail_attachment(
    db_path: &Path,
    attachments_dir: &Path,
    mail_creds: Option<&Arc<dyn CredentialStore>>,
    message_id: &str,
    attachment_id: &str,
    offset: usize,
) -> Result<AttachmentReadOutcome, String> {
    let (account_id, remote_mid, part_id, filename, mime_type, existing_local) = {
        let conn = superapp_storage::open_ro(db_path).map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT m.account_id, m.remote_message_id, a.part_id, a.filename, a.mime_type, a.local_path
             FROM attachments a
             JOIN messages m ON m.id = a.message_id
             WHERE a.message_id = ?1 AND a.id = ?2",
            params![message_id, attachment_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()
        .map_err(|e| format!("attachment lookup failed: {e}"))?
        .ok_or_else(|| {
            format!(
                "Attachment '{attachment_id}' on message '{message_id}' was not found in attachments table."
            )
        })?
    };

    let local_path = if let Some(lp) = existing_local.filter(|p| Path::new(p).exists()) {
        lp
    } else {
        download_and_cache_attachment(
            db_path,
            attachments_dir,
            mail_creds,
            &account_id,
            message_id,
            &remote_mid,
            attachment_id,
            &part_id,
            &filename,
            &mime_type,
        )
        .await?
    };

    let bytes = std::fs::read(&local_path)
        .map_err(|e| format!("failed to read cached attachment '{filename}': {e}"))?;
    let total_bytes = bytes.len();
    let lower_name = filename.to_ascii_lowercase();
    let lower_mime = mime_type.to_ascii_lowercase();

    let magic_mime = crate::anthropic::sniff_media_magic(&bytes);

    // 1. PDF -> native Anthropic `document` block (verified by %PDF- magic bytes!).
    if magic_mime == Some("application/pdf") {
        if total_bytes > MAX_PDF_BYTES {
            return Err(format!(
                "PDF '{filename}' is {:.1} MiB, exceeding the 15 MiB native document limit.",
                total_bytes as f64 / (1024.0 * 1024.0)
            ));
        }
        return Ok(AttachmentReadOutcome {
            json_output: json!({
                "filename": filename,
                "mime_type": "application/pdf",
                "size_bytes": total_bytes,
                "format": "pdf_document",
                "note": "PDF attached natively as a document block in this tool result. Read its pages, tables, and text directly."
            }),
            media_refs: vec![StoredMediaRef {
                path: local_path,
                mime_type: "application/pdf".into(),
                filename: filename.clone(),
                block_kind: "document".into(),
                message_id: Some(message_id.to_string()),
                attachment_id: Some(attachment_id.to_string()),
            }],
            summary_label: format!("Read PDF · {filename}"),
        });
    }
    if lower_mime == "application/pdf" || lower_name.ends_with(".pdf") {
        return Err(format!(
            "Attachment '{filename}' is labeled PDF but does not start with a valid %PDF- header."
        ));
    }

    // 2. Image -> native Anthropic `image` block (magic bytes FIRST, decoded to verify valid image!).
    if let Some(img_mime) = magic_mime.filter(|m| m.starts_with("image/")) {
        let img = image::load_from_memory(&bytes).map_err(|e| {
            format!("Image attachment '{filename}' ({img_mime}) could not be decoded: {e}")
        })?;
        let dims = (img.width(), img.height());
        return Ok(AttachmentReadOutcome {
            json_output: json!({
                "filename": filename,
                "mime_type": img_mime,
                "size_bytes": total_bytes,
                "width": dims.0,
                "height": dims.1,
                "format": "image",
                "note": "Image attached natively in this tool result. Inspect it visually."
            }),
            media_refs: vec![StoredMediaRef {
                path: local_path,
                mime_type: img_mime.to_string(),
                filename: filename.clone(),
                block_kind: "image".into(),
                message_id: Some(message_id.to_string()),
                attachment_id: Some(attachment_id.to_string()),
            }],
            summary_label: format!("View image · {filename}"),
        });
    }
    if lower_mime.starts_with("image/")
        || [".png", ".jpg", ".jpeg", ".webp", ".gif", ".heic", ".heif", ".bmp", ".tiff"]
            .iter()
            .any(|ext| lower_name.ends_with(ext))
    {
        return Err(format!(
            "Image attachment '{filename}' ({mime_type}) is not a valid PNG, JPEG, WebP, or GIF image."
        ));
    }

    // 3. Text / CSV / JSON / XML / Markdown / code -> paginated UTF-8 / UTF-16 text!
    if is_textual_attachment(&bytes, &lower_mime, &lower_name) {
        if total_bytes > MAX_TEXT_FILE_BYTES {
            return Err(format!(
                "Text attachment '{filename}' is {:.1} MiB (limit 32 MiB).",
                total_bytes as f64 / (1024.0 * 1024.0)
            ));
        }
        let decoded = decode_text_bytes(&bytes);
        let full_len = decoded.len();
        let start = clamp_char_boundary(&decoded, offset.min(full_len));
        let end = clamp_char_boundary(&decoded, (start + MAX_TEXT_CHUNK_BYTES).min(full_len));
        let chunk = &decoded[start..end];
        let truncated = end < full_len;
        return Ok(AttachmentReadOutcome {
            json_output: json!({
                "filename": filename,
                "mime_type": mime_type,
                "size_bytes": total_bytes,
                "offset": start,
                "next_offset": if truncated { Some(end) } else { None::<usize> },
                "truncated": truncated,
                "text": chunk,
            }),
            media_refs: Vec::new(),
            summary_label: format!("Read text · {filename}"),
        });
    }

    Err(format!(
        "Unsupported attachment format for '{filename}' ({mime_type}, {total_bytes} bytes). Supported: PDF, PNG/JPEG/WebP/GIF images, and text/CSV/JSON/Markdown/HTML files."
    ))
}

#[allow(clippy::too_many_arguments)]
async fn download_and_cache_attachment(
    db_path: &Path,
    attachments_dir: &Path,
    mail_creds: Option<&Arc<dyn CredentialStore>>,
    account_id: &str,
    message_id: &str,
    remote_mid: &str,
    attachment_id: &str,
    part_id: &str,
    filename: &str,
    mime_type: &str,
) -> Result<String, String> {
    let creds = mail_creds
        .ok_or_else(|| format!("Attachment '{filename}' is not cached locally and mail download credentials are unavailable."))?;
    let acc: StoredAccountRow = {
        let db = MailDb::open(db_path).map_err(|e| e.to_string())?;
        db.get_account(account_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("mail account '{account_id}' not found"))?
    };

    let bytes = match acc.provider {
        MailProviderKind::Fastmail => {
            let secret = creds
                .get(account_id)
                .map_err(|e| format!("Fastmail credential error: {e}"))?
                .ok_or_else(|| "Fastmail API token missing".to_string())?;
            let superapp_mail::StoredSecret::FastmailToken { token } = secret else {
                return Err("Fastmail API token missing".to_string());
            };
            jmap::download_jmap_blob(&acc, &token, part_id, filename, mime_type).await?
        }
        MailProviderKind::Gmail => {
            let secret = creds
                .get(account_id)
                .map_err(|e| format!("Gmail credential error: {e}"))?
                .ok_or_else(|| "Gmail credentials missing".to_string())?;
            let superapp_mail::StoredSecret::GmailOAuth { access_token, .. } = secret else {
                return Err("Gmail access token missing — sync Mail once to refresh".to_string());
            };
            let (data, _refreshed_id) = gmail::download_attachment_with_refresh(
                &acc,
                &access_token,
                remote_mid,
                part_id,
                None,
                Some(filename),
            )
            .await?;
            data
        }
    };

    let _ = std::fs::create_dir_all(attachments_dir);
    let safe_name: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .take(80)
        .collect();
    let dest = attachments_dir.join(format!("{}_{}", attachment_id.replace(['/', ':', '\\'], "_"), safe_name));
    std::fs::write(&dest, &bytes).map_err(|e| format!("failed to cache attachment: {e}"))?;
    let dest_str = dest.to_string_lossy().into_owned();
    if let Ok(db) = MailDb::open(db_path) {
        let _ = db.set_attachment_local_path(message_id, attachment_id, Some(&dest_str));
    }
    Ok(dest_str)
}

fn is_textual_attachment(bytes: &[u8], lower_mime: &str, lower_name: &str) -> bool {
    if lower_mime.starts_with("text/")
        || matches!(
            lower_mime,
            "application/json" | "application/xml" | "application/javascript" | "application/csv"
        )
        || [
            ".txt", ".md", ".csv", ".tsv", ".json", ".xml", ".html", ".htm", ".yaml", ".yml",
            ".toml", ".log", ".rs", ".py", ".js", ".ts", ".kt", ".sql", ".ics",
        ]
        .iter()
        .any(|ext| lower_name.ends_with(ext))
    {
        return true;
    }
    // Heuristic: UTF-8 without NUL bytes.
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

fn decode_text_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(stripped).into_owned()
}

fn clamp_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}
