//! Pure platform- and UI-agnostic domain models for the Superapp v2 Terminal app.
//!
//! `superapp-core` holds zero PTY, VT, or Zig dependencies. macOS Desktop hydrates
//! [`TerminalRuntimeMeta`] from `superapp-terminal`; Android disables local terminals
//! (`store.terminal_supported = false`) and renders a clean monochrome desktop-only card.

/// Bounded plain-text excerpt captured for `PanelContext` (`Cmd+I` / `Shift+Cmd+I` / `Shift+Cmd+A`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TerminalExcerpt {
    /// True when the excerpt comes from the user's active text selection; false for output tail.
    pub is_selection: bool,
    pub truncated: bool,
    pub password_input: bool,
    pub text: String,
}

/// Live runtime metadata pushed from the desktop `TerminalHost` into `ShellState::store.terminals`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TerminalRuntimeMeta {
    pub session_id: String,
    pub title: String,
    pub foreground_command: String,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub finished: bool,
    pub status: Option<String>,
    pub found: Option<(usize, usize)>,
    pub password_input: bool,
    pub context_excerpt: Option<TerminalExcerpt>,
}

impl TerminalRuntimeMeta {
    pub fn initial(session_id: impl Into<String>, cwd: Option<&str>) -> Self {
        Self {
            session_id: session_id.into(),
            title: "shell".into(),
            foreground_command: "shell".into(),
            cwd: cwd.unwrap_or("~").to_string(),
            cols: 80,
            rows: 24,
            finished: false,
            status: None,
            found: None,
            password_input: false,
            context_excerpt: None,
        }
    }

    /// True if any user-visible metadata field differs (used to avoid needless `PanelView` cache invalidations).
    pub fn visual_eq(&self, other: &Self) -> bool {
        self.session_id == other.session_id
            && self.title == other.title
            && self.foreground_command == other.foreground_command
            && self.cwd == other.cwd
            && self.cols == other.cols
            && self.rows == other.rows
            && self.finished == other.finished
            && self.status == other.status
            && self.found == other.found
            && self.password_input == other.password_input
    }
}

/// Mounted terminal panel descriptor reconciled by the desktop `TerminalHost`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalMountSpec {
    pub panel_id: crate::panel::PanelId,
    pub session_id: String,
    pub cwd: Option<String>,
}

/// Semantic brick payload rendered by Desktop (`render_terminal.rs`) and Android (fallback card).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TerminalBrickModel {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub finished: bool,
    pub status: Option<String>,
    pub find_open: bool,
    pub find_query: String,
    pub find_focused: bool,
    pub find_matches: Option<(usize, usize)>,
    pub desktop_supported: bool,
    /// Deterministic lines shown in headless/demo mode (unused when real GPUI VT grid paints).
    #[cfg_attr(feature = "serde", serde(default))]
    pub demo_lines: Vec<String>,
}

/// Formats a path concisely for Launcher subtitles & Meta displays (collapsing only the
/// injected `home_dir` prefix, never reading process environment or filesystem inside `core`).
pub fn shorten_terminal_cwd(cwd: &str, home_dir: Option<&str>) -> String {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return "~".into();
    }
    if let Some(home) = home_dir {
        let home_clean = home.trim_end_matches('/');
        if !home_clean.is_empty() {
            if trimmed == home_clean {
                return "~".into();
            }
            if let Some(rest) = trimmed.strip_prefix(home_clean)
                && rest.starts_with('/')
            {
                return format!("~{rest}");
            }
        }
    }
    trimmed.to_string()
}
