//! Shared Superapp v2 Files Engine (`superapp-files`):
//! - Atomic non-overwriting `Disk` & `RealDisk` (macOS + Android/Linux) + deterministic `MemDisk`
//! - Sequential background write runner with cooperative cancellation and `(dev, ino)` undo/redo
//! - Per-directory non-recursive FS watcher (`FSEvents` on macOS, `inotify` on Android/Linux)
//! - Bounded universal preview loader (Text/Code/Markdown, Images, Archives, Media)
//! - Pure-Rust `hayro` PDF parser, rasterizer (96 MiB LRU), text extractor (8 MiB LRU), and links
//! - macOS Ogg/Opus software decoder (Android `MediaPlayer` decodes Opus natively)
//! - All 8 `files.*` Agent tools

pub mod agent_tools;
pub mod demo;
pub mod disk;
pub mod opus;
pub mod path;
pub mod pdf;
pub mod preview;
pub mod runner;
pub mod watcher;

pub use agent_tools::{
    AgentFileMediaRef, AgentFileToolOutcome, classify_sensitive_read_path, execute_files_tool,
    execute_files_tool_with_policy, resolve_display_to_real_for_approval,
};
pub use demo::build_demo_disk;
#[cfg(unix)]
pub use disk::open_fd_canonical_path;
pub use disk::{
    Disk, FileId, IdOpError, MemDisk, RealDisk, open_regular_for_read, read_regular_file_bounded,
    stage_from_open_file_bounded, stage_regular_file_bounded,
};
pub use path::{
    default_home_dir, display_path_with_home, mime_of_name, parse_typed_path_with_home,
    real_path_with_home, try_real_path_with_home, unique_same_dir_copy_name,
};
pub use pdf::{
    PDF_BITMAP_CACHE_BYTES, PDF_COPY_MAX_BYTES, PDF_PREVIEW_MAX_BYTES, PdfDoc, PdfDocCache,
    PdfRenderedPage, PdfTextAnchor, PdfTextGlyph, PdfTextPage,
};
pub use preview::{
    IMAGE_PREVIEW_MAX, TEXT_PREVIEW_MAX, decode_image_preview_rgba, load_file_card,
    sniff_magic_mime,
};
pub use runner::{FilesEngine, FilesEvent};
pub use watcher::DirWatcher;
