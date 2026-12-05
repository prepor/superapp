//! Desktop-only Ghostty VT + PTY engine for Superapp v2.
//!
//! Strictly excluded from `superapp-core`, `superapp-agents`, and `superapp-android-jni`
//! so Android Galaxy Fold 8 builds keep zero Zig/PTY dependencies.

mod engine;
mod links;
mod palette;
mod process;
mod search;
mod session;

pub use engine::{
    CellMark, EngineMode, FrameCell, FrameCursor, FrameRow, MAX_CONTEXT_EXCERPT_BYTES,
    MAX_READ_BYTES, MAX_SCROLLBACK_BYTES, MouseGeometry, ScrollbarInfo, TerminalContextExcerpt,
    TerminalEngine, TerminalFrame, TerminalReadOutput,
};
pub use libghostty_vt::key::{Key as VtKey, Mods as VtMods};
pub use libghostty_vt::mouse::{
    Action as VtMouseAction, Button as VtMouseButton, Position as VtMousePosition,
};
pub use libghostty_vt::render::CursorVisualStyle;
pub use libghostty_vt::style::{RgbColor, Underline};
pub use links::{HoveredLink, LinkSpan, is_allowed_url, link_at_in_frame};
pub use palette::{
    LIGHT_BG_FOCUSED, LIGHT_BG_UNFOCUSED, LIGHT_CURSOR, LIGHT_FG, LIGHT_MATCH_BG,
    LIGHT_SELECTION_BG, light_ansi_palette,
};
pub use session::{
    FastCopyResult, SessionMetadata, SessionSnapshot, TerminalExecPoll, TerminalExecStarted,
    TerminalInspectInfo, TerminalManager, TerminalSession,
};
