//! Minimal Universal Semantic UI Language for Superapp v2 — Composable UI Bricks.
//!
//! Applications compose a small, semantic set of reusable bricks (extensible
//! whenever a genuine general-purpose need arises). Current core bricks:
//! 1. `Header`   — Windows Phone light display heading + optional inline stats
//! 2. `ListView` — The universal collection brick (lists, tables, checklists, search, marks, preview)
//! 3. `Meta`     — Structured key/value attributes with optional navigable child links
//! 4. `Text`     — Unified selectable text brick (prose, subheadings, quotes, code/SQL, callouts)
//! 5. `Feed`     — Chronological attributed entries (messages, transcripts, activity)
//! 6. `Editor`   — Live editable surface backed by panel-local Cmd+Z / Cmd+Shift+Z undo

use crate::listview::ListViewModel;

/// Semantic priority tone. True monochrome is used everywhere by default;
/// `Alert` and `Signal` are reserved strictly for genuinely important markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Tone {
    /// Pure neutral monochrome (default for 95%+ of the UI).
    Neutral,
    /// Emphasized monochrome ink (stronger contrast, still monochrome).
    Strong,
    /// Subtle signal accent (reserved ONLY for unread / live-attention dot).
    Signal,
    /// Surgical Vermilion accent (reserved ONLY for errors, destructive verbs, urgent alerts).
    Alert,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NavTarget {
    pub kind: String,
    pub arg: String,
    pub label: String,
}

impl NavTarget {
    pub fn new(kind: impl Into<String>, arg: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            arg: arg.into(),
            label: label.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InlineStat {
    pub label: String,
    pub value: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MetaEntry {
    pub key: String,
    pub value: String,
    pub link: Option<NavTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TextKind {
    Body,
    Subheading,
    Quote,
    Code {
        language: String,
        caption: Option<String>,
    },
    Callout(Tone),
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TextRunBlock {
    pub kind: TextKind,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FeedEntry {
    pub id: String,
    pub author: String,
    pub role: Option<String>,
    pub timestamp: String,
    pub body: String,
    pub emphasized: bool,
}

/// The 6 minimal, composable bricks of the Superapp v2 Universal UI Language.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Brick {
    /// 1. Typography-led panel title (eyebrow + Windows Phone light display title + optional inline stats).
    Header {
        eyebrow: Option<String>,
        title: String,
        stats: Vec<InlineStat>,
    },
    /// 2. Universal collection brick (standard lists, multi-column tables, and checkable lists).
    ListView(ListViewModel),
    /// 3. Key-value structured metadata strip with optional child links.
    Meta(Vec<MetaEntry>),
    /// 4. Unified selectable text brick (prose, quotes, subheadings, code/SQL blocks, callouts).
    Text(Vec<TextRunBlock>),
    /// 5. Chronological message / event feed with selectable content.
    Feed(Vec<FeedEntry>),
    /// 6. Live editable text surface wired to panel-local undo/redo.
    Editor {
        label: String,
        content: String,
        placeholder: String,
        status: String,
        can_undo: bool,
        can_redo: bool,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UiDocument {
    pub bricks: Vec<Brick>,
}

impl UiDocument {
    pub fn new(bricks: Vec<Brick>) -> Self {
        Self { bricks }
    }
}
