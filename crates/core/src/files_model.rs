//! Pure domain data models for the Superapp v2 Files app, shared Universal File Viewer,
//! in-app Files Picker, Files clipboard, background write runs, and Files-scoped undo.
//!
//! Zero OS/I/O dependencies — shared identically by `superapp-core`, `superapp-files`,
//! `superapp-agents`, `superapp-desktop`, and `superapp-android-jni`.

use std::collections::HashMap;

use crate::ui::RichDoc;

/// Coarse semantic file classification used by `@kind:`, file cards, and viewer dispatch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FileKind {
    Directory,
    Image,
    Text,
    Pdf,
    Video,
    Audio,
    Archive,
    #[default]
    Other,
}

impl FileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Directory => "dir",
            Self::Image => "image",
            Self::Text => "text",
            Self::Pdf => "pdf",
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Archive => "archive",
            Self::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Directory => "Folder",
            Self::Image => "Image",
            Self::Text => "Text",
            Self::Pdf => "PDF",
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Archive => "Archive",
            Self::Other => "File",
        }
    }

    pub fn from_name(name: &str, is_dir: bool) -> Self {
        if is_dir {
            return Self::Directory;
        }
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "heif" | "bmp" | "svg" | "ico"
            | "tif" | "tiff" => Self::Image,
            "pdf" => Self::Pdf,
            "mp4" | "m4v" | "mov" | "webm" | "mkv" => Self::Video,
            "mp3" | "m4a" | "aac" | "wav" | "flac" | "ogg" | "oga" | "opus" => Self::Audio,
            "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" => Self::Archive,
            "txt" | "md" | "markdown" | "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs"
            | "py" | "go" | "java" | "kt" | "kts" | "swift" | "c" | "h" | "cc" | "cpp" | "hpp"
            | "cs" | "rb" | "php" | "sh" | "zsh" | "bash" | "fish" | "toml" | "yaml" | "yml"
            | "json" | "jsonl" | "xml" | "html" | "htm" | "css" | "scss" | "sql" | "csv" | "tsv"
            | "ini" | "cfg" | "conf" | "env" | "log" | "lock" | "dockerfile" | "makefile"
            | "gradle" | "nix" | "lua" | "zig" | "ex" | "exs" | "erl" | "hs" | "ml" | "tla"
            | "tex" | "rst" | "org" | "diff" | "patch" | "gitignore" | "editorconfig" => Self::Text,
            _ => {
                let lower = name.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "readme" | "license" | "makefile" | "dockerfile" | "justfile" | "procfile"
                        | ".gitignore" | ".env" | ".zshrc" | ".bashrc" | ".gitconfig"
                ) {
                    Self::Text
                } else {
                    Self::Other
                }
            }
        }
    }

    pub fn from_name_and_mime(name: &str, mime: &str, is_dir: bool) -> Self {
        if is_dir {
            return Self::Directory;
        }
        let by_name = Self::from_name(name, false);
        if by_name != Self::Other {
            return by_name;
        }
        let m = mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if m == "application/pdf" {
            Self::Pdf
        } else if m.starts_with("image/") {
            Self::Image
        } else if m.starts_with("video/") {
            Self::Video
        } else if m.starts_with("audio/") {
            Self::Audio
        } else if m.starts_with("text/")
            || matches!(
                m.as_str(),
                "application/json" | "application/xml" | "application/yaml" | "application/javascript"
            )
        {
            Self::Text
        } else if matches!(
            m.as_str(),
            "application/zip" | "application/gzip" | "application/x-tar" | "application/x-gzip"
        ) {
            Self::Archive
        } else {
            Self::Other
        }
    }
}

/// Directory listing sort order (directories are ALWAYS grouped before files).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FileSort {
    #[default]
    NameAsc,
    ModifiedDesc,
    SizeDesc,
    NameDesc,
}

impl FileSort {
    pub fn cycle(self) -> Self {
        match self {
            Self::NameAsc => Self::ModifiedDesc,
            Self::ModifiedDesc => Self::SizeDesc,
            Self::SizeDesc => Self::NameDesc,
            Self::NameDesc => Self::NameAsc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NameAsc => "Name ↑",
            Self::ModifiedDesc => "Modified ↓",
            Self::SizeDesc => "Size ↓",
            Self::NameDesc => "Name ↓",
        }
    }
}

/// One entry inside a directory listing or file card header.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FileEntry {
    pub name: String,
    /// Display-normalized path (`~/Downloads/report.pdf` or `/tmp/foo`).
    pub path: String,
    pub is_dir: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub is_symlink: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub symlink_target: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub broken_symlink: bool,
    pub size_bytes: u64,
    /// Unix timestamp in seconds (0 if unavailable).
    pub modified_secs: i64,
    /// Formatted date label (`dd.mm.yyyy`) for tabular column and date filtering.
    pub modified_label: String,
    /// Canonical UTC calendar day (`YYYYMMDD`, e.g. `20261204`) for exact `@modified` comparisons.
    #[cfg_attr(feature = "serde", serde(default))]
    pub modified_ymd: i32,
    pub kind: FileKind,
    #[cfg_attr(feature = "serde", serde(default))]
    pub hidden: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub read_only: bool,
}

impl FileEntry {
    /// Display name wearing a trailing `/` for directories (and subtle `↗` for symlinks).
    pub fn display_name(&self) -> String {
        let mut s = if self.is_dir {
            format!("{}/", self.name)
        } else {
            self.name.clone()
        };
        if self.is_symlink {
            s.push_str(" ↗");
        }
        s
    }
}

/// Cached directory listing hydrated from `FilesEngine`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FilesDirListing {
    pub dir_path: String,
    pub real_path: String,
    pub entries: Vec<FileEntry>,
    pub loading: bool,
    pub error: Option<String>,
    pub storage_permission_required: bool,
    pub revision: u64,
}

/// Internal Files app clipboard operation (never touches OS clipboard).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FilesClipboardOp {
    Copy,
    Move,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FilesClipboard {
    pub op: FilesClipboardOp,
    /// Display paths (`~/…` or `/…`) currently held.
    pub paths: Vec<String>,
}

/// Disk write operation enqueued to `FilesEngine`'s sequential background runner.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FilesOpKind {
    MakeDir {
        dir: String,
        name: String,
    },
    Rename {
        path: String,
        new_name: String,
    },
    Copy {
        sources: Vec<String>,
        dest_dir: String,
    },
    Move {
        sources: Vec<String>,
        dest_dir: String,
    },
    Delete {
        paths: Vec<String>,
        /// Must be `true` on platforms without OS Trash (Android) after explicit confirmation.
        #[cfg_attr(feature = "serde", serde(default))]
        confirmed_permanent: bool,
    },
}

/// Live progress snapshot of the currently running background Files job.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FilesRunProgress {
    pub run_id: u64,
    pub op_label: String,
    pub completed: usize,
    pub total: usize,
    pub current_name: String,
}

/// Completion outcome emitted when a background Files run finishes or is cancelled.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FilesRunOutcome {
    pub run_id: u64,
    pub origin_panel_id: u64,
    pub origin_path: String,
    pub op_summary: String,
    pub succeeded: usize,
    pub failed: Vec<(String, String)>,
    pub cancelled: bool,
    pub dropped_queued: usize,
    pub renamed: Option<(String, String)>,
    pub deleted_paths: Vec<String>,
    pub created_dir: Option<String>,
    pub clear_clipboard_if_move_of: Option<Vec<String>>,
    /// Exact source display paths that actually completed during a Move run (for partial clipboard pruning).
    #[cfg_attr(feature = "serde", serde(default))]
    pub moved_sources: Vec<String>,
    pub undo: FilesUndoState,
}

/// Result of asynchronously resolving a typed `Go to` path against the live filesystem.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GoToResolution {
    Directory(String),
    File(String),
    Error(String),
}

/// Stat fingerprint used to keep cached `FileCardData` (`doc_id` / `media_id`) stable
/// when unrelated files change in the same parent directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FileFingerprint {
    pub dev: u64,
    pub ino: u64,
    pub size_bytes: u64,
    pub modified_secs: i64,
    pub modified_nanos: u32,
}

/// Autocomplete suggestion shown under the `Go to` path input.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PathCompletionItem {
    pub value: String,
    pub label: String,
    pub detail: String,
    pub is_dir: bool,
}

/// One breadcrumb segment above a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PathCrumb {
    pub label: String,
    pub path: String,
}

/// Active inline mode of `Brick::PathBar`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PathBarMode {
    #[default]
    Breadcrumbs,
    GoTo {
        input: String,
        completions: Vec<PathCompletionItem>,
        selected: usize,
    },
    NewDir {
        input: String,
    },
    Rename {
        input: String,
        select_all_once: bool,
    },
    ConfirmDelete {
        paths: Vec<String>,
        summary: String,
    },
}

/// Reusable semantic brick for directory breadcrumbs, `Go to` completion, inline rename / new-dir
/// prompts, refusal lines, Android permanent-delete confirmation, and storage permission prompts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PathBarModel {
    pub panel_id: u64,
    pub crumbs: Vec<PathCrumb>,
    pub sort_label: Option<String>,
    pub hidden_shown: bool,
    pub mode: PathBarMode,
    pub status_message: Option<String>,
    pub status_is_error: bool,
    pub permission_required: bool,
}

/// Fit/zoom mode shared across Image and PDF viewers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ViewerFitMode {
    #[default]
    FitPage,
    FitWidth,
    /// Explicit zoom percentage (`25..=400`).
    ZoomPercent(u16),
}

impl ViewerFitMode {
    pub fn zoom_in(self) -> Self {
        let cur = match self {
            Self::FitPage | Self::FitWidth => 100,
            Self::ZoomPercent(p) => p,
        };
        let next = match cur {
            ..=49 => 50,
            50..=74 => 75,
            75..=99 => 100,
            100..=124 => 125,
            125..=149 => 150,
            150..=199 => 200,
            200..=299 => 300,
            _ => 400,
        };
        Self::ZoomPercent(next)
    }

    pub fn zoom_out(self) -> Self {
        let cur = match self {
            Self::FitPage | Self::FitWidth => 100,
            Self::ZoomPercent(p) => p,
        };
        let next = match cur {
            301.. => 300,
            201..=300 => 200,
            151..=200 => 150,
            126..=150 => 125,
            101..=125 => 100,
            76..=100 => 75,
            51..=75 => 50,
            _ => 25,
        };
        Self::ZoomPercent(next)
    }

    pub fn label(self) -> String {
        match self {
            Self::FitPage => "Fit".into(),
            Self::FitWidth => "Fit width".into(),
            Self::ZoomPercent(p) => format!("{p}%"),
        }
    }
}

/// Physical dimensions of one PDF page in PDF points (after page rotation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PdfPageDim {
    pub width_pt: u32,
    pub height_pt: u32,
}

/// Clickable link annotation target extracted from a PDF page.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PdfLinkTarget {
    Url(String),
    Page(usize),
}

/// Clickable link box in normalized `[0..10000]` page coordinates (`left, top, right, bottom`)
/// so `Eq` holds cleanly without float NaN hazards.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PdfLinkBox {
    pub left_bp: u16,
    pub top_bp: u16,
    pub right_bp: u16,
    pub bottom_bp: u16,
    pub target: PdfLinkTarget,
}

pub use crate::ui::MediaKind;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ArchiveEntryRow {
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

/// Content rendered inside `Brick::FileViewer`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FileViewerContent {
    Loading {
        label: String,
    },
    Error {
        message: String,
    },
    Empty {
        message: String,
    },
    Text {
        content: String,
        monospace: bool,
        truncated_at: Option<u64>,
        total_bytes: u64,
    },
    Image {
        local_path: String,
        pixel_width: u32,
        pixel_height: u32,
        fit_mode: ViewerFitMode,
    },
    Pdf {
        doc_id: u64,
        local_path: String,
        page_count: usize,
        pages: Vec<PdfPageDim>,
        fit_mode: ViewerFitMode,
        current_page: usize,
        #[cfg_attr(feature = "serde", serde(default))]
        scroll_request_seq: u64,
        copy_progress: Option<String>,
    },
    Media {
        media_id: u64,
        local_path: String,
        kind: MediaKind,
        /// Natural `(width, height)` once reported by decoder; `None` defaults to 16:9 for Video.
        aspect_ratio: Option<(u32, u32)>,
        playing: bool,
        position_ms: u64,
        duration_ms: Option<u64>,
        error: Option<String>,
    },
    Archive {
        format_label: String,
        total_entries: usize,
        truncated: bool,
        entries: Vec<ArchiveEntryRow>,
    },
}

/// Reusable semantic Universal File Viewer brick (`files.card` + Mail attachments).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FileViewerModel {
    pub panel_id: u64,
    pub source_path: String,
    pub is_attachment: bool,
    pub content: FileViewerContent,
}

/// Metadata attached when `files.card` opens in Mail Attachment Mode.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FileCardAttachmentMeta {
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub message_id: Option<String>,
    pub draft_id: Option<String>,
}

/// Cached file card state hydrated from `FilesEngine`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FileCardData {
    pub display_path: String,
    pub real_path: String,
    pub entry: Option<FileEntry>,
    pub mime_type: String,
    pub is_markdown: bool,
    pub markdown_rich: Option<RichDoc>,
    pub viewer: FileViewerContent,
    pub revision: u64,
    #[cfg_attr(feature = "serde", serde(default))]
    pub fingerprint: Option<FileFingerprint>,
}

/// Caller panel receiving paths chosen via in-app Files Picker Mode.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PickerTarget {
    MailDraft { panel_id: u64, draft_id: String },
}

/// Specification of what a Files Picker panel is asking the user to choose.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PickerErrand {
    pub target: PickerTarget,
    pub verb_label: String,
    pub allow_files: bool,
    pub allow_dirs: bool,
    pub allow_multiple: bool,
    pub max_file_bytes: Option<u64>,
}

/// Summary of Files-scoped undo/redo availability from `FilesEngine`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FilesUndoState {
    pub can_undo: bool,
    pub can_redo: bool,
    pub undo_label: Option<String>,
    pub redo_label: Option<String>,
    /// `true` on macOS (OS Trash available); `false` on Android (confirmation-gated permanent delete).
    pub trash_supported: bool,
}

/// Runtime Files hydration state owned inside `DemoStore`.
#[derive(Clone, Debug)]
pub struct FilesHydration {
    pub dirs: HashMap<String, FilesDirListing>,
    pub cards: HashMap<String, FileCardData>,
    pub clipboard: Option<FilesClipboard>,
    pub active_run: Option<FilesRunProgress>,
    pub undo: FilesUndoState,
    pub storage_permission_granted: bool,
    pub last_browsed_dir: String,
    pub active_media_panel: Option<u64>,
    pub write_counter: u64,
    /// Global reset revision (bumped only on live-mode switch, permission change, or wildcard rescan).
    pub global_reset_rev: u64,
    /// Per-directory revision map preventing unrelated directory writes from reloading every panel.
    pub dir_revisions: HashMap<String, u64>,
    /// In-flight directory listing requests (`panel_id -> (dir_path, target_rev, request_id)`).
    pub in_flight_dirs: HashMap<u64, (String, u64, u64)>,
    /// In-flight file card requests (`panel_id -> (path, target_rev, request_id)`).
    pub in_flight_cards: HashMap<u64, (String, u64, u64)>,
    pub live_mode: bool,
}

impl FilesHydration {
    /// Returns the effective target revision for `dir`, factoring in global resets.
    pub fn dir_rev(&self, dir: &str) -> u64 {
        self.dir_revisions
            .get(dir)
            .copied()
            .unwrap_or(0)
            .max(self.global_reset_rev)
    }
}

impl Default for FilesHydration {
    fn default() -> Self {
        Self {
            dirs: HashMap::new(),
            cards: HashMap::new(),
            clipboard: None,
            active_run: None,
            undo: FilesUndoState {
                can_undo: false,
                can_redo: false,
                undo_label: None,
                redo_label: None,
                trash_supported: cfg!(target_os = "macos"),
            },
            storage_permission_granted: !cfg!(target_os = "android"),
            last_browsed_dir: "~".into(),
            active_media_panel: None,
            write_counter: 0,
            global_reset_rev: 0,
            dir_revisions: HashMap::new(),
            in_flight_dirs: HashMap::new(),
            in_flight_cards: HashMap::new(),
            live_mode: false,
        }
    }
}

/// Formats byte sizes cleanly (`640 B`, `84 KB`, `1.2 MB`, `2.4 GB`).
pub fn fmt_file_size(bytes: u64) -> String {
    let b = bytes as f64;
    let unit = |v: f64, u: &str| {
        if v < 10.0 {
            format!("{v:.1} {u}")
        } else {
            format!("{v:.0} {u}")
        }
    };
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        unit(b / 1024.0, "KB")
    } else if bytes < 1024 * 1024 * 1024 {
        unit(b / (1024.0 * 1024.0), "MB")
    } else {
        unit(b / (1024.0 * 1024.0 * 1024.0), "GB")
    }
}

/// Display path breadcrumb segments (returns at most the last `max_crumbs` ancestors).
pub fn display_crumbs(dir: &str, max_crumbs: usize) -> Vec<PathCrumb> {
    let mut out = Vec::new();
    let mut acc = String::new();
    if dir.starts_with('/') {
        acc.push('/');
        out.push(PathCrumb {
            label: "/".into(),
            path: "/".into(),
        });
    }
    for seg in dir.split('/').filter(|s| !s.is_empty()) {
        if acc.is_empty() {
            acc.push_str(seg);
        } else if acc == "/" {
            acc = format!("/{seg}");
        } else {
            acc = format!("{acc}/{seg}");
        }
        out.push(PathCrumb {
            label: seg.to_string(),
            path: acc.clone(),
        });
    }
    if out.is_empty() {
        out.push(PathCrumb {
            label: "~".into(),
            path: "~".into(),
        });
    }
    if out.len() > max_crumbs {
        out.drain(..out.len() - max_crumbs);
    }
    out
}

/// Normalizes a **user-typed** path from the `Go to` bar (`~/` or `/`), trimming outer
/// whitespace and applying Emacs-style root restart (`//` -> `/`, `/~` -> `~`).
///
/// NEVER apply this to filesystem-derived listing paths, agent tool paths, or DnD paths —
/// use [`normalize_opaque_display_path`] for those so literal `~` segments, `~$` Office lock
/// files, and filenames with trailing spaces are preserved verbatim.
pub fn normalize_user_path_input(typed: &str) -> Option<String> {
    let mut t = typed.trim();
    let restart = [t.rfind("//"), t.rfind("/~")].into_iter().flatten().max();
    if let Some(i) = restart {
        t = &t[i + 1..];
    }
    normalize_opaque_display_path(t)
}

/// Strictly normalizes an **opaque** display path (`~`, `~/…`, or `/…`) without trimming
/// whitespace and without applying Emacs `//` or `/~` root restart.
///
/// - Leading `~` expands to home ONLY when the path is exact `"~"` or starts with `"~/"`.
/// - Literal inner segments named `"~"`, `"~$Report.docx"`, or names with trailing spaces
///   (e.g. `"~/report.txt "`) are preserved verbatim.
/// - Returns `None` for empty/relative paths, NUL bytes, or `".."` escaping above `"~"`.
pub fn normalize_opaque_display_path(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let (root, rest) = if raw == "~" {
        ("~", "")
    } else if let Some(r) = raw.strip_prefix("~/") {
        ("~", r)
    } else if raw.starts_with('/') {
        ("/", raw)
    } else {
        return None;
    };
    let mut segs: Vec<&str> = Vec::new();
    for seg in rest.split('/').filter(|s| !s.is_empty()) {
        match seg {
            "." => {}
            ".." => {
                if segs.pop().is_none() && root == "~" {
                    return None;
                }
            }
            s => segs.push(s),
        }
    }
    let mut acc = root.to_string();
    for s in segs {
        if acc == "/" {
            acc = format!("/{s}");
        } else {
            acc = format!("{acc}/{s}");
        }
    }
    Some(acc)
}

/// Strict opaque display path normalizer (alias of [`normalize_opaque_display_path`]).
/// For interactive `Go to` bar parsing with Emacs root restart, call [`normalize_user_path_input`].
pub fn normalize_display_path(raw: &str) -> Option<String> {
    normalize_opaque_display_path(raw)
}

/// Last path segment (or `~` / `/` for roots).
pub fn display_basename(path: &str) -> &str {
    if path == "/" || path == "~" {
        return path;
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/";
    }
    trimmed.rsplit_once('/').map_or(trimmed, |(_, n)| n)
}

/// Parent directory in display spelling (`None` for roots `~` and `/`).
pub fn display_parent(path: &str) -> Option<String> {
    let trimmed = if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    };
    if trimmed == "~" || trimmed == "/" {
        return None;
    }
    trimmed
        .rsplit_once('/')
        .map(|(p, _)| if p.is_empty() { "/".into() } else { p.into() })
}

/// Joins a display directory and a single child segment.
pub fn display_join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else if dir == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", dir.trim_end_matches('/'), name)
    }
}

/// True when `path` normalizes to one of the two protected roots (`~` or `/`).
pub fn is_display_root(path: &str) -> bool {
    match normalize_opaque_display_path(path) {
        Some(norm) => norm == "~" || norm == "/",
        None => matches!(path.trim(), "~" | "/" | "~/"),
    }
}

/// Validates a single filename segment for `New dir` and `Rename`, returning the trimmed name.
pub fn validate_entry_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Name cannot be empty".into());
    }
    if trimmed.contains('/') || trimmed.contains('\0') {
        return Err("A name is not a path".into());
    }
    if matches!(trimmed, "." | "..") {
        return Err(format!("“{trimmed}” is not a valid name"));
    }
    Ok(trimmed.to_string())
}

/// Returns whether a filename extension is Markdown.
pub fn is_markdown_name(name: &str) -> bool {
    name.rsplit_once('.')
        .map(|(_, e)| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown"))
        .unwrap_or(false)
}

/// Returns whether a filename extension is playable inline as video or audio.
pub fn media_kind_of_name(name: &str) -> Option<MediaKind> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" | "mov" | "webm" | "mkv" => Some(MediaKind::Video),
        "mp3" | "m4a" | "aac" | "wav" | "flac" | "ogg" | "oga" | "opus" => Some(MediaKind::Audio),
        _ => None,
    }
}

/// Formats Unix seconds as `(dd.mm.yyyy, YYYYMMDD)` in UTC without external chrono dependencies.
pub fn format_unix_date_utc(secs: i64) -> (String, i32) {
    if secs <= 0 {
        return ("—".into(), 0);
    }
    let days = secs.div_euclid(86_400);
    // Howard Hinnant's civil_from_days algorithm (exact proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as i32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as i32;
    let year = (if m <= 2 { y + 1 } else { y }) as i32;
    (
        format!("{d:02}.{m:02}.{year:04}"),
        year * 10_000 + m * 100 + d,
    )
}

/// Sorts directory entries in-place: directories always first, then by `FileSort` (with case-folded
/// name tie-breaking so order is deterministic across platforms).
pub fn sort_file_entries(entries: &mut [FileEntry], sort: FileSort) {
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| match sort {
            FileSort::NameAsc => a
                .name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name)),
            FileSort::NameDesc => b
                .name
                .to_lowercase()
                .cmp(&a.name.to_lowercase())
                .then_with(|| b.name.cmp(&a.name)),
            FileSort::ModifiedDesc => b
                .modified_secs
                .cmp(&a.modified_secs)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            FileSort::SizeDesc => b
                .size_bytes
                .cmp(&a.size_bytes)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        })
    });
}
