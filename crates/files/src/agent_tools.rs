//! Agent-callable filesystem tool executors (`files.list`, `files.read`, `files.mkdir`,
//! `files.rename`, `files.move`, `files.copy`, `files.trash`, `files.write`).
//!
//! Runs through `FilesEngine`'s `Disk` capability so every write enforces the exact same
//! atomic non-overwriting safety invariants and refreshes open UI panels immediately.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use superapp_core::{
    FileKind, display_basename, display_join, display_parent, is_display_root,
    normalize_opaque_display_path, validate_entry_name,
};

use crate::path::{
    mime_of_name, try_real_path_with_home, unique_same_dir_copy_name,
};
use crate::pdf::{PDF_PREVIEW_MAX_BYTES, PdfDocCache};
use crate::preview::{IMAGE_PREVIEW_MAX, TEXT_PREVIEW_MAX, sniff_magic_mime, try_peek_archive};
use crate::runner::{FilesEngine, FilesEvent, UndoRecord};

const MAX_LIST_ENTRIES: usize = 500;
const MAX_AGENT_WRITE_BYTES: usize = 1024 * 1024;
const MAX_NATIVE_PDF_BYTES: usize = 15 * 1024 * 1024;

/// Optional native media block attached to an agent tool response (image or PDF document).
#[derive(Clone, Debug)]
pub struct AgentFileMediaRef {
    pub path: String,
    pub mime_type: String,
    pub filename: String,
    /// `"image"` or `"document"`.
    pub block_kind: String,
}

/// Unified return value of any `files.*` agent tool invocation.
#[derive(Clone, Debug)]
pub struct AgentFileToolOutcome {
    pub json_output: Value,
    pub summary_label: String,
    pub media_refs: Vec<AgentFileMediaRef>,
}

/// Dispatches one canonical `files.*` action against `engine` (unrestricted / already approved).
pub fn execute_files_tool(
    engine: &FilesEngine,
    action_name: &str,
    input: &Value,
) -> Result<AgentFileToolOutcome, String> {
    execute_files_tool_with_policy(engine, action_name, input, false, None)
}

/// Dispatches one canonical `files.*` action against `engine` with descriptor-bound policy
/// verification: when `require_non_sensitive_read` is `true` (AutoRun without explicit user
/// approval), `files.read` and `files.list` resolve the canonical path of the **opened file/dir
/// descriptor** (`F_GETPATH` / `/proc/self/fd`) and fail closed if it resolves to any sensitive
/// path, eliminating symlink-swap TOCTOU races between the approval gate and execution.
pub fn execute_files_tool_with_policy(
    engine: &FilesEngine,
    action_name: &str,
    input: &Value,
    require_non_sensitive_read: bool,
    app_data_dir: Option<&Path>,
) -> Result<AgentFileToolOutcome, String> {
    match action_name {
        "files.list" => tool_list(engine, input, require_non_sensitive_read, app_data_dir),
        "files.read" => tool_read(engine, input, require_non_sensitive_read, app_data_dir),
        "files.mkdir" => tool_mkdir(engine, input),
        "files.rename" => tool_rename(engine, input),
        "files.move" => tool_move(engine, input),
        "files.copy" => tool_copy(engine, input),
        "files.trash" => tool_trash(engine, input),
        "files.write" => tool_write(engine, input),
        other => Err(format!("unknown files action: {other}")),
    }
}

/// Canonicalizes `real` if it exists, or canonicalizes the deepest existing ancestor and rejoins
/// the non-existent tail components (so `files.write` creating a new file inside a symlinked
/// directory still displays and classifies the true resolved OS target!).
fn canonicalize_with_existing_ancestor(real: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(real) {
        return c;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = real;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(mut base) = std::fs::canonicalize(parent) {
            for seg in tail.into_iter().rev() {
                base.push(seg);
            }
            return base;
        }
        if parent == cur {
            break;
        }
        cur = parent;
    }
    real.to_path_buf()
}

/// Resolves an opaque agent path to its real OS path string for transparent approval display
/// (preserving literal inner `~`, trailing spaces, and resolving symlink targets AND symlinked
/// parent directories even when the final target does not exist yet).
pub fn resolve_display_to_real_for_approval(home: &Path, raw: &str) -> String {
    match try_real_path_with_home(home, raw) {
        Ok(real) => canonicalize_with_existing_ancestor(&real)
            .to_string_lossy()
            .into_owned(),
        Err(_) => raw.to_string(),
    }
}

/// Evaluates whether a resolved real OS path is sensitive relative to `home` / `app_data_dir`.
fn classify_sensitive_real_path(
    home: &Path,
    real: &Path,
    canonical: &Path,
    app_data_dir: Option<&Path>,
) -> Option<String> {
    let home_canon = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());

    // 1. Check Superapp's own app data directory (`superapp.db`, `mail.db`, sync tokens, etc.).
    if let Some(app_dir) = app_data_dir {
        let app_canon = std::fs::canonicalize(app_dir).unwrap_or_else(|_| app_dir.to_path_buf());
        if canonical.starts_with(&app_canon) || real.starts_with(app_dir) {
            return Some("Targets Superapp's private application data directory".into());
        }
    }

    // Check every candidate path (both lexical and symlink-resolved canonical) against denylist.
    for candidate in [real, canonical] {
        // 2. Outside home directory (e.g. `/etc/passwd`, `/var/...`, `/private/...`).
        if !candidate.starts_with(&home_canon) && !candidate.starts_with(home) {
            return Some(format!(
                "Path resolves outside your home directory ({})",
                candidate.display()
            ));
        }

        // 3. Sensitive subdirectories & dotfiles anywhere along the relative path under home.
        let rel = candidate
            .strip_prefix(&home_canon)
            .or_else(|_| candidate.strip_prefix(home))
            .unwrap_or(candidate);
        let rel_str = rel.to_string_lossy().to_ascii_lowercase();
        let sensitive_prefixes = [
            ".ssh",
            ".aws",
            ".gnupg",
            ".gpg",
            ".kube",
            ".docker",
            ".netrc",
            ".npmrc",
            ".pypirc",
            ".git-credentials",
            ".config/gcloud",
            ".config/gh",
            "library/keychains",
            "library/cookies",
            "library/application support/dev.superapp",
            "library/application support/google/chrome",
            "library/safari",
        ];
        for pref in sensitive_prefixes {
            if rel_str == pref || rel_str.starts_with(&format!("{pref}/")) {
                return Some(format!("Targets sensitive location (~/{pref})"));
            }
        }

        // 4. Sensitive filenames anywhere in the tree (`.env`, private keys, credential/DB files).
        if let Some(fname) = candidate.file_name().and_then(|s| s.to_str()) {
            let fl = fname.to_ascii_lowercase();
            if fl == ".env"
                || fl.starts_with(".env.")
                || fl.ends_with(".pem")
                || fl.ends_with(".key")
                || fl.ends_with(".p12")
                || fl.ends_with(".pfx")
                || fl.ends_with(".kdbx")
                || fl.starts_with("id_rsa")
                || fl.starts_with("id_ed25519")
                || fl.starts_with("id_ecdsa")
                || fl.contains("credentials")
                || fl.contains("secret")
                || fl == "superapp.db"
                || fl == "mail.db"
                || fl == "master.key"
            {
                return Some(format!("Targets sensitive file “{fname}”"));
            }
        }
    }
    None
}

/// Returns `Some(reason)` when a `files.read` or `files.list` target accesses a sensitive path
/// (outside `$HOME`, credentials/SSH/keychain directories, Superapp's own DB/app-data directory,
/// or secret files like `.env*`, `*.pem`, `*.key`, `id_rsa*`) that MUST escalate from `AutoRun`
/// to `AskApproval`.
pub fn classify_sensitive_read_path(
    home: &Path,
    raw_path: &str,
    app_data_dir: Option<&Path>,
) -> Option<String> {
    let real = match try_real_path_with_home(home, raw_path) {
        Ok(p) => p,
        Err(_) => return Some("Path is malformed or escapes home".into()),
    };
    let canonical = canonicalize_with_existing_ancestor(&real);
    classify_sensitive_real_path(home, &real, &canonical, app_data_dir)
}

fn req_str<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing required string argument `{key}`"))
}

/// Reads an opaque path argument WITHOUT trimming whitespace so filenames ending in spaces work.
fn req_path_str<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing required string argument `{key}`"))
}

fn norm_path(raw: &str) -> Result<String, String> {
    normalize_opaque_display_path(raw)
        .ok_or_else(|| format!("“{raw}” is not a valid path (must start with `~` or `/`)"))
}

fn tool_list(
    engine: &FilesEngine,
    input: &Value,
    require_non_sensitive_read: bool,
    app_data_dir: Option<&Path>,
) -> Result<AgentFileToolOutcome, String> {
    let dir_raw = req_path_str(input, "dir")?;
    let dir = norm_path(dir_raw)?;
    let include_hidden = input
        .get("include_hidden")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let disk = engine.disk();
    let home = disk.home_dir();
    let real = try_real_path_with_home(&home, &dir)?;

    let mut entries = if !disk.is_virtual_mem_disk() {
        #[cfg(unix)]
        {
            list_dir_fd_verified(
                &home,
                &real,
                require_non_sensitive_read,
                app_data_dir,
            )?
        }
        #[cfg(not(unix))]
        {
            if require_non_sensitive_read
                && let Some(reason) = classify_sensitive_read_path(&home, &dir, app_data_dir)
            {
                return Err(format!("Refused AutoRun list: {reason}"));
            }
            disk.list_dir(&real)?
        }
    } else {
        if require_non_sensitive_read
            && let Some(reason) = classify_sensitive_read_path(&home, &dir, app_data_dir)
        {
            return Err(format!("Refused AutoRun list: {reason}"));
        }
        disk.list_dir(&real)?
    };
    if !include_hidden {
        entries.retain(|e| !e.hidden);
    }
    let total_count = entries.len();
    let truncated = total_count > MAX_LIST_ENTRIES;
    entries.truncate(MAX_LIST_ENTRIES);

    let rows: Vec<Value> = entries
        .iter()
        .map(|e| {
            json!({
                "name": e.name,
                "path": e.path,
                "is_dir": e.is_dir,
                "is_symlink": e.is_symlink,
                "symlink_target": e.symlink_target,
                "kind": e.kind.as_str(),
                "size_bytes": e.size_bytes,
                "modified": e.modified_label,
                "modified_secs": e.modified_secs,
            })
        })
        .collect();

    Ok(AgentFileToolOutcome {
        json_output: json!({
            "dir": dir,
            "total_count": total_count,
            "returned_count": rows.len(),
            "truncated": truncated,
            "entries": rows,
        }),
        summary_label: format!("Listed {dir} ({} entries)", rows.len()),
        media_refs: Vec::new(),
    })
}

/// Pins `real` via `O_DIRECTORY`, verifies its opened-FD canonical path against the sensitive-path
/// policy BEFORE reading any directory entry, and lists strictly from that pinned FD!
#[cfg(unix)]
fn list_dir_fd_verified(
    home: &Path,
    real: &Path,
    require_non_sensitive: bool,
    app_data_dir: Option<&Path>,
) -> Result<Vec<superapp_core::FileEntry>, String> {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    let c_dir = CString::new(real.as_os_str().as_bytes())
        .map_err(|_| format!("invalid NUL byte in path {}", real.display()))?;
    let dfd = unsafe { libc::open(c_dir.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if dfd < 0 {
        return Err(format!("{}: {}", real.display(), std::io::Error::last_os_error()));
    }
    if require_non_sensitive {
        let Some(fd_canon) = crate::disk::open_fd_canonical_path(dfd) else {
            unsafe { libc::close(dfd); }
            return Err("Refused AutoRun list: could not verify opened directory descriptor".into());
        };
        if let Some(reason) = classify_sensitive_real_path(home, real, &fd_canon, app_data_dir) {
            unsafe { libc::close(dfd); }
            return Err(format!("Refused AutoRun list: {reason}"));
        }
    }
    let raw_dir = unsafe { libc::fdopendir(dfd) };
    if raw_dir.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(dfd); }
        return Err(format!("{}: {err}", real.display()));
    }
    struct Guard(*mut libc::DIR);
    impl Drop for Guard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { libc::closedir(self.0); }
            }
        }
    }
    let guard = Guard(raw_dir);
    let dir_fd = unsafe { libc::dirfd(guard.0) };

    let mut out = Vec::new();
    loop {
        let ent = unsafe { libc::readdir(guard.0) };
        if ent.is_null() {
            break;
        }
        let cname = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
        let bytes = cname.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let name = String::from_utf8_lossy(bytes).into_owned();
        let mut lst: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(dir_fd, cname.as_ptr(), &mut lst, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            continue;
        }
        let is_symlink = (lst.st_mode & libc::S_IFMT) == libc::S_IFLNK;
        let symlink_target = if is_symlink {
            let mut lbuf = vec![0u8; 4096];
            let n = unsafe {
                libc::readlinkat(dir_fd, cname.as_ptr(), lbuf.as_mut_ptr().cast(), lbuf.len())
            };
            if n >= 0 {
                lbuf.truncate(n as usize);
                Some(String::from_utf8_lossy(&lbuf).into_owned())
            } else {
                None
            }
        } else {
            None
        };
        let (st, broken_symlink) = if is_symlink {
            let mut tst: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstatat(dir_fd, cname.as_ptr(), &mut tst, 0) } == 0 {
                (tst, false)
            } else {
                (lst, true)
            }
        } else {
            (lst, false)
        };
        let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let size_bytes = if is_dir { 0 } else { st.st_size.max(0) as u64 };
        #[allow(clippy::unnecessary_cast)]
        let modified_secs = st.st_mtime as i64;
        let (modified_label, modified_ymd) = superapp_core::format_unix_date_utc(modified_secs);
        let child_real = real.join(std::ffi::OsStr::from_bytes(bytes));
        let display_path = crate::path::display_path_with_home(home, &child_real);
        out.push(superapp_core::FileEntry {
            kind: FileKind::from_name(&name, is_dir),
            hidden: name.starts_with('.'),
            read_only: (st.st_mode & 0o222) == 0,
            name,
            path: display_path,
            is_dir,
            is_symlink,
            symlink_target,
            broken_symlink,
            size_bytes,
            modified_secs,
            modified_label,
            modified_ymd,
        });
    }
    superapp_core::sort_file_entries(&mut out, superapp_core::FileSort::NameAsc);
    Ok(out)
}

fn tool_read(
    engine: &FilesEngine,
    input: &Value,
    require_non_sensitive_read: bool,
    app_data_dir: Option<&Path>,
) -> Result<AgentFileToolOutcome, String> {
    let path_raw = req_path_str(input, "path")?;
    let path = norm_path(path_raw)?;
    let offset = input
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let disk = engine.disk();
    let home = disk.home_dir();
    let real = try_real_path_with_home(&home, &path)?;
    let name = display_basename(&path).to_string();

    // On real filesystems, open the target descriptor ONCE, verify sensitivity on the OPENED
    // descriptor's canonical OS path (`F_GETPATH` / `/proc/self/fd`), read all data directly from
    // that FD, and stage media refs directly from that FD into an immutable private file!
    if !disk.is_virtual_mem_disk() {
        return tool_read_real_fd(
            &home,
            &path,
            &real,
            &name,
            offset,
            require_non_sensitive_read,
            app_data_dir,
        );
    }

    if require_non_sensitive_read
        && let Some(reason) = classify_sensitive_read_path(&home, &path, app_data_dir)
    {
        return Err(format!("Refused AutoRun read: {reason}"));
    }
    let entry = disk
        .stat(&real)?
        .ok_or_else(|| format!("“{path}” does not exist"))?;
    if entry.is_dir {
        return Err(format!("“{path}” is a directory — use `files.list` instead"));
    }
    let header = disk.read_file(&real, 32).unwrap_or_default();
    let magic = sniff_magic_mime(&header);
    let mime = magic.unwrap_or_else(|| mime_of_name(&name));

    // 1. PDF: <= 15 MiB -> native Anthropic `document` block; 15–64 MiB -> hayro paginated text!
    if magic == Some("application/pdf") || entry.kind == FileKind::Pdf {
        if entry.size_bytes > PDF_PREVIEW_MAX_BYTES as u64 {
            return Err(format!("PDF “{name}” exceeds the 64 MiB limit"));
        }
        let bytes = disk.read_file(&real, PDF_PREVIEW_MAX_BYTES + 1)?;
        let (text, next_offset, truncated, total_pages) =
            PdfDocCache::extract_all_text_paginated(bytes, offset, TEXT_PREVIEW_MAX)?;
        return Ok(AgentFileToolOutcome {
            json_output: json!({
                "path": path,
                "filename": name,
                "mime_type": "application/pdf",
                "format": "pdf_text",
                "total_pages": total_pages,
                "offset": offset,
                "next_offset": next_offset,
                "truncated": truncated,
                "content": text,
            }),
            summary_label: format!("Read PDF text {name} ({total_pages} pages)"),
            media_refs: Vec::new(),
        });
    }

    // 2. Raster image (PNG / JPEG / WebP / GIF <= 20 MiB)
    if let Some(img_mime) = magic.filter(|m| {
        matches!(
            *m,
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        )
    }) {
        if entry.size_bytes > IMAGE_PREVIEW_MAX as u64 {
            return Err(format!("Image “{name}” exceeds the 20 MiB limit"));
        }
        let dims = disk
            .read_file(&real, 64 * 1024)
            .ok()
            .and_then(|b| imagesize::blob_size(&b).ok())
            .map(|d| (d.width, d.height));
        return Ok(AgentFileToolOutcome {
            json_output: json!({
                "path": path,
                "filename": name,
                "mime_type": img_mime,
                "size_bytes": entry.size_bytes,
                "width": dims.map(|d| d.0),
                "height": dims.map(|d| d.1),
                "format": "image",
                "note": "Image attached natively in this tool result.",
            }),
            summary_label: format!("Read image {name}"),
            media_refs: Vec::new(),
        });
    }

    // 3. Archive peek
    if entry.kind == FileKind::Archive
        && let Some(superapp_core::FileViewerContent::Archive {
            format_label,
            total_entries,
            truncated,
            entries,
        }) = try_peek_archive(disk.as_ref(), &real, &name, entry.size_bytes)
    {
        let rows: Vec<Value> = entries
            .into_iter()
            .map(|e| json!({"path": e.path, "is_dir": e.is_dir, "size_bytes": e.size_bytes}))
            .collect();
        return Ok(AgentFileToolOutcome {
            json_output: json!({
                "path": path,
                "filename": name,
                "format": "archive",
                "archive_kind": format_label,
                "total_entries": total_entries,
                "truncated": truncated,
                "entries": rows,
            }),
            summary_label: format!("Inspected archive {name} ({total_entries} entries)"),
            media_refs: Vec::new(),
        });
    }

    // 4. Text / Code paginated read (64 KiB chunks via seek — O(chunk) instead of O(offset)!)
    let max_file_scan = 32 * 1024 * 1024;
    if offset > max_file_scan {
        return Err("offset exceeds 32 MiB text scan limit".into());
    }
    let probe = disk.read_file(&real, 8192)?;
    if probe.contains(&0) {
        return Ok(AgentFileToolOutcome {
            json_output: json!({
                "path": path,
                "filename": name,
                "mime_type": mime,
                "kind": entry.kind.as_str(),
                "size_bytes": entry.size_bytes,
                "format": "binary",
                "note": "Binary file (not UTF-8 text).",
            }),
            summary_label: format!("Stat binary {name}"),
            media_refs: Vec::new(),
        });
    }

    let chunk_bytes = disk.read_file_range(&real, offset as u64, TEXT_PREVIEW_MAX + 1)?;
    let has_more_bytes = chunk_bytes.len() > TEXT_PREVIEW_MAX;
    let take_len = chunk_bytes.len().min(TEXT_PREVIEW_MAX);
    let content = String::from_utf8_lossy(&chunk_bytes[..take_len]).into_owned();
    let next_offset = offset.saturating_add(take_len);
    let truncated = has_more_bytes || (entry.size_bytes as usize) > next_offset;
    Ok(AgentFileToolOutcome {
        json_output: json!({
            "path": path,
            "filename": name,
            "mime_type": mime,
            "size_bytes": entry.size_bytes,
            "format": "text",
            "offset": offset,
            "next_offset": next_offset,
            "truncated": truncated,
            "content": content,
        }),
        summary_label: format!("Read {name} ({take_len} bytes)"),
        media_refs: Vec::new(),
    })
}

/// Descriptor-bound `files.read` on real filesystems: opens the regular file ONCE (`O_NONBLOCK` +
/// `fstat`), verifies the **opened descriptor's canonical OS path** against the sensitive-path
/// denylist when `require_non_sensitive` is set, reads all bytes directly from that descriptor,
/// and stages native PDF/image media refs directly from that descriptor into an immutable private
/// file so post-gate symlink swaps can NEVER leak sensitive files!
fn tool_read_real_fd(
    home: &Path,
    display_path: &str,
    real: &Path,
    name: &str,
    offset: usize,
    require_non_sensitive: bool,
    app_data_dir: Option<&Path>,
) -> Result<AgentFileToolOutcome, String> {
    let mut file = crate::disk::open_regular_for_read(real, false)?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", real.display()))?;
    let size_bytes = meta.len();

    #[cfg(unix)]
    if require_non_sensitive {
        use std::os::fd::AsRawFd;
        let Some(fd_canon) = crate::disk::open_fd_canonical_path(file.as_raw_fd()) else {
            return Err("Refused AutoRun read: could not verify opened file descriptor".into());
        };
        if let Some(reason) = classify_sensitive_real_path(home, real, &fd_canon, app_data_dir) {
            return Err(format!("Refused AutoRun read: {reason}"));
        }
    }
    #[cfg(not(unix))]
    if require_non_sensitive
        && let Some(reason) = classify_sensitive_read_path(home, display_path, app_data_dir)
    {
        return Err(format!("Refused AutoRun read: {reason}"));
    }

    let kind = FileKind::from_name(name, false);
    let mut probe = Vec::new();
    file.by_ref()
        .take(8192)
        .read_to_end(&mut probe)
        .map_err(|e| format!("{}: {e}", real.display()))?;
    let magic = sniff_magic_mime(&probe);
    let mime = magic.unwrap_or_else(|| mime_of_name(name));
    let stage_dir = app_data_dir
        .map(|d| d.join("agent_staged_media"))
        .unwrap_or_else(|| std::env::temp_dir().join("superapp-agent-staged-media"));

    // 1. PDF
    if magic == Some("application/pdf") || kind == FileKind::Pdf {
        if size_bytes <= MAX_NATIVE_PDF_BYTES as u64 {
            file.seek(SeekFrom::Start(0))
                .map_err(|e| format!("{}: {e}", real.display()))?;
            let (staged_path, staged_bytes) = crate::disk::stage_from_open_file_bounded(
                &mut file,
                &stage_dir,
                name,
                MAX_NATIVE_PDF_BYTES as u64,
            )?;
            return Ok(AgentFileToolOutcome {
                json_output: json!({
                    "path": display_path,
                    "filename": name,
                    "mime_type": "application/pdf",
                    "size_bytes": staged_bytes,
                    "format": "pdf_document",
                    "note": "PDF attached natively as a document block in this tool result.",
                }),
                summary_label: format!("Read PDF {name}"),
                media_refs: vec![AgentFileMediaRef {
                    path: staged_path.to_string_lossy().into_owned(),
                    mime_type: "application/pdf".into(),
                    filename: name.to_string(),
                    block_kind: "document".into(),
                }],
            });
        }
        if size_bytes > PDF_PREVIEW_MAX_BYTES as u64 {
            return Err(format!("PDF “{name}” exceeds the 64 MiB limit"));
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("{}: {e}", real.display()))?;
        let mut bytes = Vec::new();
        file.take((PDF_PREVIEW_MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("{}: {e}", real.display()))?;
        if bytes.len() > PDF_PREVIEW_MAX_BYTES {
            return Err(format!("PDF “{name}” exceeds the 64 MiB limit"));
        }
        let (text, next_offset, truncated, total_pages) =
            PdfDocCache::extract_all_text_paginated(bytes, offset, TEXT_PREVIEW_MAX)?;
        return Ok(AgentFileToolOutcome {
            json_output: json!({
                "path": display_path,
                "filename": name,
                "mime_type": "application/pdf",
                "format": "pdf_text",
                "total_pages": total_pages,
                "offset": offset,
                "next_offset": next_offset,
                "truncated": truncated,
                "content": text,
            }),
            summary_label: format!("Read PDF text {name} ({total_pages} pages)"),
            media_refs: Vec::new(),
        });
    }

    // 2. Raster image (PNG / JPEG / WebP / GIF <= 20 MiB) -> staged immutable copy from open FD!
    if let Some(img_mime) = magic.filter(|m| {
        matches!(
            *m,
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        )
    }) {
        if size_bytes > IMAGE_PREVIEW_MAX as u64 {
            return Err(format!("Image “{name}” exceeds the 20 MiB limit"));
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("{}: {e}", real.display()))?;
        let mut hdr = Vec::new();
        file.by_ref()
            .take(64 * 1024)
            .read_to_end(&mut hdr)
            .map_err(|e| format!("{}: {e}", real.display()))?;
        let dims = imagesize::blob_size(&hdr).ok().map(|d| (d.width, d.height));
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("{}: {e}", real.display()))?;
        let (staged_path, staged_bytes) = crate::disk::stage_from_open_file_bounded(
            &mut file,
            &stage_dir,
            name,
            IMAGE_PREVIEW_MAX as u64,
        )?;
        return Ok(AgentFileToolOutcome {
            json_output: json!({
                "path": display_path,
                "filename": name,
                "mime_type": img_mime,
                "size_bytes": staged_bytes,
                "width": dims.map(|d| d.0),
                "height": dims.map(|d| d.1),
                "format": "image",
                "note": "Image attached natively in this tool result.",
            }),
            summary_label: format!("Read image {name}"),
            media_refs: vec![AgentFileMediaRef {
                path: staged_path.to_string_lossy().into_owned(),
                mime_type: img_mime.into(),
                filename: name.to_string(),
                block_kind: "image".into(),
            }],
        });
    }

    // 3. Archive peek (read bounded bytes directly from already-opened FD)
    if kind == FileKind::Archive && size_bytes <= 64 * 1024 * 1024 {
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("{}: {e}", real.display()))?;
        let mut raw_archive = Vec::new();
        let _ = file.by_ref().take(64 * 1024 * 1024 + 1).read_to_end(&mut raw_archive);
        if raw_archive.len() <= 64 * 1024 * 1024
            && let Some(superapp_core::FileViewerContent::Archive {
                format_label,
                total_entries,
                truncated,
                entries,
            }) = crate::preview::try_peek_archive_bytes(&raw_archive, name)
        {
            let rows: Vec<Value> = entries
                .into_iter()
                .map(|e| json!({"path": e.path, "is_dir": e.is_dir, "size_bytes": e.size_bytes}))
                .collect();
            return Ok(AgentFileToolOutcome {
                json_output: json!({
                    "path": display_path,
                    "filename": name,
                    "format": "archive",
                    "archive_kind": format_label,
                    "total_entries": total_entries,
                    "truncated": truncated,
                    "entries": rows,
                }),
                summary_label: format!("Inspected archive {name} ({total_entries} entries)"),
                media_refs: Vec::new(),
            });
        }
    }

    // 4. Text / Code paginated read directly from already-opened FD
    let max_file_scan = 32 * 1024 * 1024;
    if offset > max_file_scan {
        return Err("offset exceeds 32 MiB text scan limit".into());
    }
    if probe.contains(&0) {
        return Ok(AgentFileToolOutcome {
            json_output: json!({
                "path": display_path,
                "filename": name,
                "mime_type": mime,
                "kind": kind.as_str(),
                "size_bytes": size_bytes,
                "format": "binary",
                "note": "Binary file (not UTF-8 text).",
            }),
            summary_label: format!("Stat binary {name}"),
            media_refs: Vec::new(),
        });
    }

    file.seek(SeekFrom::Start(offset as u64))
        .map_err(|e| format!("{}: {e}", real.display()))?;
    let mut chunk_bytes = Vec::new();
    file.take((TEXT_PREVIEW_MAX + 1) as u64)
        .read_to_end(&mut chunk_bytes)
        .map_err(|e| format!("{}: {e}", real.display()))?;
    let has_more_bytes = chunk_bytes.len() > TEXT_PREVIEW_MAX;
    let take_len = chunk_bytes.len().min(TEXT_PREVIEW_MAX);
    let content = String::from_utf8_lossy(&chunk_bytes[..take_len]).into_owned();
    let next_offset = offset.saturating_add(take_len);
    let truncated = has_more_bytes || (size_bytes as usize) > next_offset;
    Ok(AgentFileToolOutcome {
        json_output: json!({
            "path": display_path,
            "filename": name,
            "mime_type": mime,
            "size_bytes": size_bytes,
            "format": "text",
            "offset": offset,
            "next_offset": next_offset,
            "truncated": truncated,
            "content": content,
        }),
        summary_label: format!("Read {name} ({take_len} bytes)"),
        media_refs: Vec::new(),
    })
}

fn tool_mkdir(engine: &FilesEngine, input: &Value) -> Result<AgentFileToolOutcome, String> {
    let path = norm_path(req_path_str(input, "path")?)?;
    if is_display_root(&path) {
        return Err(format!("“{path}” is a root directory"));
    }
    let path_bg = path.clone();
    engine.run_serialized_write(move |eng| {
        let disk = eng.disk();
        let real = try_real_path_with_home(&disk.home_dir(), &path_bg)?;
        disk.make_dir(&real)?;
        if let Ok(Some(id)) = disk.file_id(&real) {
            eng.push_undo_records(
                format!("Create folder “{}”", display_basename(&path_bg)),
                vec![UndoRecord::MakeDir {
                    display_path: path_bg.clone(),
                    real_path: real,
                    id,
                }],
            );
        }
        let wc = eng.bump_write_counter();
        let touched = display_parent(&path_bg).into_iter().collect();
        eng.push_event(FilesEvent::AgentMutated {
            renamed: None,
            trashed: None,
            touched_dirs: touched,
            write_counter: wc,
        });
        Ok(())
    })?;
    Ok(AgentFileToolOutcome {
        json_output: json!({ "path": path, "created": true }),
        summary_label: format!("Created folder {path}"),
        media_refs: Vec::new(),
    })
}

fn tool_rename(engine: &FilesEngine, input: &Value) -> Result<AgentFileToolOutcome, String> {
    let path = norm_path(req_path_str(input, "path")?)?;
    let name = validate_entry_name(req_str(input, "name")?)?;
    if is_display_root(&path) {
        return Err(format!("“{path}” is a root directory"));
    }
    let parent = display_parent(&path).ok_or_else(|| "cannot rename root".to_string())?;
    let new_path = display_join(&parent, &name);
    if new_path == path {
        return Ok(AgentFileToolOutcome {
            json_output: json!({ "from": path, "to": new_path, "unchanged": true }),
            summary_label: format!("Unchanged {path}"),
            media_refs: Vec::new(),
        });
    }
    let path_bg = path.clone();
    let new_path_bg = new_path.clone();
    let parent_bg = parent.clone();
    engine.run_serialized_write(move |eng| {
        let disk = eng.disk();
        let home = disk.home_dir();
        let from_real = try_real_path_with_home(&home, &path_bg)?;
        let to_real = try_real_path_with_home(&home, &new_path_bg)?;
        disk.move_path(&from_real, &to_real)?;
        if let Ok(Some(id)) = disk.file_id(&to_real) {
            eng.push_undo_records(
                format!(
                    "Rename “{}” → “{}”",
                    display_basename(&path_bg),
                    display_basename(&new_path_bg)
                ),
                vec![UndoRecord::Rename {
                    from_display: path_bg.clone(),
                    from_real,
                    to_display: new_path_bg.clone(),
                    to_real,
                    id,
                }],
            );
        }
        let wc = eng.bump_write_counter();
        eng.push_event(FilesEvent::AgentMutated {
            renamed: Some((path_bg, new_path_bg)),
            trashed: None,
            touched_dirs: vec![parent_bg],
            write_counter: wc,
        });
        Ok(())
    })?;
    Ok(AgentFileToolOutcome {
        json_output: json!({ "from": path, "to": new_path }),
        summary_label: format!("Renamed → {new_path}"),
        media_refs: Vec::new(),
    })
}

fn tool_move(engine: &FilesEngine, input: &Value) -> Result<AgentFileToolOutcome, String> {
    let path = norm_path(req_path_str(input, "path")?)?;
    let dest_dir = norm_path(req_path_str(input, "dest_dir")?)?;
    if is_display_root(&path) {
        return Err(format!("“{path}” is a root directory"));
    }
    let base = display_basename(&path);
    let to_path = display_join(&dest_dir, base);
    let path_bg = path.clone();
    let to_path_bg = to_path.clone();
    let dest_dir_bg = dest_dir.clone();
    engine.run_serialized_write(move |eng| {
        let disk = eng.disk();
        let home = disk.home_dir();
        let from_real = try_real_path_with_home(&home, &path_bg)?;
        let to_real = try_real_path_with_home(&home, &to_path_bg)?;
        disk.move_path(&from_real, &to_real)?;
        if let Ok(Some(id)) = disk.file_id(&to_real) {
            eng.push_undo_records(
                format!("Move “{}”", display_basename(&path_bg)),
                vec![UndoRecord::Move {
                    from_display: path_bg.clone(),
                    from_real,
                    to_display: to_path_bg.clone(),
                    to_real,
                    id,
                }],
            );
        }
        let wc = eng.bump_write_counter();
        let mut touched = vec![dest_dir_bg];
        if let Some(p) = display_parent(&path_bg) {
            touched.push(p);
        }
        eng.push_event(FilesEvent::AgentMutated {
            renamed: Some((path_bg, to_path_bg)),
            trashed: None,
            touched_dirs: touched,
            write_counter: wc,
        });
        Ok(())
    })?;
    Ok(AgentFileToolOutcome {
        json_output: json!({ "from": path, "to": to_path }),
        summary_label: format!("Moved → {to_path}"),
        media_refs: Vec::new(),
    })
}

fn tool_copy(engine: &FilesEngine, input: &Value) -> Result<AgentFileToolOutcome, String> {
    let path = norm_path(req_path_str(input, "path")?)?;
    let dest_dir = norm_path(req_path_str(input, "dest_dir")?)?;
    if is_display_root(&path) {
        return Err(format!("“{path}” is a root directory"));
    }
    let path_bg = path.clone();
    let dest_dir_bg = dest_dir.clone();
    let to_path = engine.run_serialized_write(move |eng| {
        let disk = eng.disk();
        let home = disk.home_dir();
        let base = display_basename(&path_bg);
        let same_dir = display_parent(&path_bg).as_deref() == Some(dest_dir_bg.as_str());
        let dst_name = if same_dir {
            unique_same_dir_copy_name(&dest_dir_bg, base, |cand| {
                try_real_path_with_home(&home, cand)
                    .ok()
                    .and_then(|r| disk.stat(&r).ok().flatten())
                    .is_some()
            })
        } else {
            base.to_string()
        };
        let to_path = display_join(&dest_dir_bg, &dst_name);
        let src_real = try_real_path_with_home(&home, &path_bg)?;
        let dst_real = try_real_path_with_home(&home, &to_path)?;
        disk.copy_path(&src_real, &dst_real)?;
        if disk.trash_supported()
            && let Ok(Some(id)) = disk.file_id(&dst_real)
        {
            eng.push_undo_records(
                format!("Copy “{}”", display_basename(&path_bg)),
                vec![UndoRecord::Copy {
                    src_display: path_bg,
                    src_real,
                    dst_display: to_path.clone(),
                    dst_real,
                    id,
                }],
            );
        }
        let wc = eng.bump_write_counter();
        eng.push_event(FilesEvent::AgentMutated {
            renamed: None,
            trashed: None,
            touched_dirs: vec![dest_dir_bg],
            write_counter: wc,
        });
        Ok(to_path)
    })?;
    Ok(AgentFileToolOutcome {
        json_output: json!({ "from": path, "to": to_path }),
        summary_label: format!("Copied → {to_path}"),
        media_refs: Vec::new(),
    })
}

fn tool_trash(engine: &FilesEngine, input: &Value) -> Result<AgentFileToolOutcome, String> {
    let path = norm_path(req_path_str(input, "path")?)?;
    if is_display_root(&path) {
        return Err(format!("“{path}” is a root directory"));
    }
    let path_bg = path.clone();
    let (trashed_to, permanent) = engine.run_serialized_write(move |eng| {
        let disk = eng.disk();
        let home = disk.home_dir();
        let real = try_real_path_with_home(&home, &path_bg)?;
        let (trashed_to, permanent) = if disk.trash_supported() {
            let t = disk.trash(&real)?;
            if let Ok(Some(id)) = disk.file_id(&t) {
                eng.push_undo_records(
                    format!("Move to Trash “{}”", display_basename(&path_bg)),
                    vec![UndoRecord::TrashDelete {
                        orig_display: path_bg.clone(),
                        orig_real: real,
                        trash_real: t.clone(),
                        id,
                    }],
                );
            }
            (Some(t.to_string_lossy().into_owned()), false)
        } else {
            // On Android, AskApproval card explicitly states PERMANENT DELETE before execution.
            disk.permanent_delete(&real)?;
            (None, true)
        };
        let wc = eng.bump_write_counter();
        let touched = display_parent(&path_bg).into_iter().collect();
        eng.push_event(FilesEvent::AgentMutated {
            renamed: None,
            trashed: Some(path_bg),
            touched_dirs: touched,
            write_counter: wc,
        });
        Ok((trashed_to, permanent))
    })?;
    Ok(AgentFileToolOutcome {
        json_output: json!({
            "path": path,
            "permanent": permanent,
            "trash_path": trashed_to,
        }),
        summary_label: if permanent {
            format!("Deleted permanently {path}")
        } else {
            format!("Moved to Trash {path}")
        },
        media_refs: Vec::new(),
    })
}

fn tool_write(engine: &FilesEngine, input: &Value) -> Result<AgentFileToolOutcome, String> {
    let path = norm_path(req_path_str(input, "path")?)?;
    let text = input
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required string argument `text`".to_string())?;
    let create_only = input
        .get("create_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if is_display_root(&path) {
        return Err(format!("“{path}” is a root directory"));
    }
    if text.len() > MAX_AGENT_WRITE_BYTES {
        return Err(format!(
            "text exceeds the 1 MiB limit for `files.write` ({} bytes)",
            text.len()
        ));
    }
    let path_bg = path.clone();
    let bytes = text.as_bytes().to_vec();
    let byte_len = bytes.len();
    engine.run_serialized_write(move |eng| {
        let disk = eng.disk();
        let real: PathBuf = try_real_path_with_home(&disk.home_dir(), &path_bg)?;
        disk.replace_file(&real, None, &bytes, create_only)?;
        let wc = eng.bump_write_counter();
        let touched = display_parent(&path_bg).into_iter().collect();
        eng.push_event(FilesEvent::AgentMutated {
            renamed: None,
            trashed: None,
            touched_dirs: touched,
            write_counter: wc,
        });
        Ok(())
    })?;
    Ok(AgentFileToolOutcome {
        json_output: json!({
            "path": path,
            "bytes_written": byte_len,
        }),
        summary_label: format!("Wrote {path} ({byte_len} bytes)"),
        media_refs: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::build_demo_disk;
    use std::sync::Arc;

    #[test]
    fn all_eight_agent_tools_work_end_to_end() {
        let disk = build_demo_disk(true);
        let eng = FilesEngine::start_with_disk(disk, false, Arc::new(|| {}));

        let listed = execute_files_tool(&eng, "files.list", &json!({"dir": "~"})).unwrap();
        assert!(!listed.json_output["entries"].as_array().unwrap().is_empty());

        let read_md = execute_files_tool(&eng, "files.read", &json!({"path": "~/README.md"})).unwrap();
        assert!(read_md.json_output["content"].as_str().unwrap().contains("Superapp Files"));

        let read_zip = execute_files_tool(&eng, "files.read", &json!({"path": "~/Downloads/bundle.zip"})).unwrap();
        assert_eq!(read_zip.json_output["format"], "archive");

        execute_files_tool(&eng, "files.mkdir", &json!({"path": "~/Scratch"})).unwrap();
        execute_files_tool(
            &eng,
            "files.write",
            &json!({"path": "~/Scratch/a.txt", "text": "hello world", "create_only": true}),
        )
        .unwrap();
        execute_files_tool(
            &eng,
            "files.rename",
            &json!({"path": "~/Scratch/a.txt", "name": "b.txt"}),
        )
        .unwrap();
        execute_files_tool(
            &eng,
            "files.copy",
            &json!({"path": "~/Scratch/b.txt", "dest_dir": "~/Scratch"}),
        )
        .unwrap();
        execute_files_tool(
            &eng,
            "files.move",
            &json!({"path": "~/Scratch/b copy.txt", "dest_dir": "~/Documents"}),
        )
        .unwrap();
        execute_files_tool(
            &eng,
            "files.trash",
            &json!({"path": "~/Documents/b copy.txt"}),
        )
        .unwrap();

        // Agent writes serialize through FilesEngine AND push undo records on macOS!
        assert!(eng.undo_state().can_undo, "agent trash on macOS must push an Undo record");

        eng.shutdown();
    }

    #[test]
    fn agent_paths_defeat_tilde_spoofing_and_classify_sensitive_reads() {
        let home = Path::new("/Users/tester");
        let app_dir = Path::new("/Users/tester/Library/Application Support/dev.superapp.v2");

        // `/tmp/cache/~/.zshrc` MUST resolve literally (with symlinked `/tmp` ancestor canonicalized),
        // NEVER to `$HOME/.zshrc`!
        let resolved = resolve_display_to_real_for_approval(home, "/tmp/cache/~/.zshrc");
        let expected_tmp = std::fs::canonicalize("/tmp")
            .unwrap_or_else(|_| PathBuf::from("/tmp"))
            .join("cache/~/.zshrc");
        assert_eq!(resolved, expected_tmp.to_string_lossy());
        assert!(!resolved.contains("/Users/tester"));

        // Sensitive reads MUST escalate to AskApproval!
        assert!(classify_sensitive_read_path(home, "~/.ssh/id_ed25519", Some(app_dir)).is_some());
        assert!(classify_sensitive_read_path(home, "~/.aws/credentials", Some(app_dir)).is_some());
        assert!(classify_sensitive_read_path(home, "~/project/.env", Some(app_dir)).is_some());
        assert!(classify_sensitive_read_path(home, "/etc/passwd", Some(app_dir)).is_some());
        assert!(
            classify_sensitive_read_path(
                home,
                "~/Library/Application Support/dev.superapp.v2/superapp.db",
                Some(app_dir)
            )
            .is_some()
        );

        // Normal workspace/document reads inside home stay AutoRun!
        assert!(classify_sensitive_read_path(home, "~/Documents/notes.md", Some(app_dir)).is_none());

        // Real-disk FD-bound AutoRun check: symlink inside home pointing to `~/.ssh/id_rsa`
        // MUST be refused at the opened descriptor when `require_non_sensitive = true`!
        #[cfg(unix)]
        {
            let tmp = tempfile::tempdir().unwrap();
            let real_home = std::fs::canonicalize(tmp.path()).unwrap();
            let ssh_dir = real_home.join(".ssh");
            let docs_dir = real_home.join("Documents");
            std::fs::create_dir_all(&ssh_dir).unwrap();
            std::fs::create_dir_all(&docs_dir).unwrap();
            let secret = ssh_dir.join("id_rsa");
            std::fs::write(&secret, b"PRIVATE KEY").unwrap();
            let decoy = docs_dir.join("innocent.txt");
            std::os::unix::fs::symlink(&secret, &decoy).unwrap();

            let disk = std::sync::Arc::new(crate::disk::RealDisk::with_home(real_home.clone()));
            let eng = FilesEngine::start_with_disk(disk, false, std::sync::Arc::new(|| {}));
            let err = execute_files_tool_with_policy(
                &eng,
                "files.read",
                &json!({"path": "~/Documents/innocent.txt"}),
                true,
                None,
            )
            .unwrap_err();
            assert!(
                err.contains("Refused AutoRun read"),
                "expected FD-bound sensitive refusal, got: {err}"
            );
            eng.shutdown();
        }
    }
}
