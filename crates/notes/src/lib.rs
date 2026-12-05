//! Shared local-first, E2EE-synced plain-Markdown Notes engine for Superapp v2.
//!
//! Consumed identically by macOS GPUI (`superapp-desktop`) and Android Galaxy Fold 8
//! (`superapp-android-jni`):
//! - [`db::NotesDb`]: Unified `superapp.db` migrations (`app_migrations('notes') = 1`),
//!   atomic `SyncTx` CRUD (`LwwColumns`), optimistic revision CAS, FTS5 search & dirty rebuild.
//! - [`engine::NotesEngine`]: Background Tokio worker managing coalesced debounced autosaves,
//!   flush-on-close & shutdown barriers, FIFO `after_local_writes` fence, `SyncEngine` wakeups,
//!   Trash Undo alert timers, and Agent tool execution.

pub mod db;
pub mod engine;

pub use db::{
    NOTES_APP_MIGRATION_VERSION, NoteReadPage, NotesDb, NotesDbError, NotesDbResult,
    NotesToolOutcome, execute_notes_tool_on_db,
};
pub use engine::{NotesEngine, NotesEvent};
