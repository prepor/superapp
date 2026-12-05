//! Superapp v2 Desktop Shell library (GPUI).
//!
//! Exposed as a library crate so integration tests (`crates/desktop/tests/suite.rs`) can mount
//! the real `SuperappShell` inside GPUI's `VisualTestContext` with injected `ShellDeps`.

pub mod fonts;
pub mod list_widget;
pub mod macos;
pub mod media_player;
pub mod macos_media;
pub mod overlays;
pub mod overview;
pub mod render_agent;
pub mod render_calendar;
pub mod render_custom;
pub mod render_files;
pub mod render_rich;
pub mod render_terminal;
pub mod render_ui;
pub mod scaled;
pub mod selectable;
pub mod shell;
pub mod terminal_glyphs;
#[cfg(feature = "test-harness")]
pub mod test_probe;
pub mod text_input;
pub mod theme;

#[cfg(feature = "test-harness")]
pub use crate::render_rich::{ImageViewState, classify_image_view_state};
#[cfg(feature = "test-harness")]
pub use crate::shell::deps::RecordingOsHooks;
pub use crate::shell::deps::{
    AgentRuntimeMode, AnimMode, CalendarRuntimeMode, CustomPanelRuntimeMode, FilesRuntimeMode,
    MailRuntimeMode, NotesRuntimeMode, OsHooks, ProductionOsHooks, RssRuntimeMode, ShellDeps,
    SyncRuntimeMode, TerminalRuntimeMode,
};
pub use crate::shell::SuperappShell;
#[cfg(feature = "test-harness")]
pub use crate::test_probe::{
    DesktopTestProbe, FrameProbeSnapshot, ProbedCodeCopyButton, ProbedListRow, ProbedRichImage,
    ProbedSelectableLink,
};
