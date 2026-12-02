//! Universal UI Language IR for Superapp v2.
//!
//! Apps express their interfaces exclusively through this small, composable
//! vocabulary of semantic blocks. The shell owns typography, spacing, default
//! text selection, focus presentation, and footer action rendering.

use crate::listview::ListViewModel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Primary,
    Preview,
    Positive,
    Warning,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
pub struct StatItem {
    pub label: String,
    pub value: String,
    pub detail: Option<String>,
    pub tone: Tone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetaEntry {
    pub key: String,
    pub value: String,
    pub link: Option<NavTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProseKind {
    Lead,
    Body,
    Quote,
    Subheading,
    Callout(Tone),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProseParagraph {
    pub kind: ProseKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    pub badge: Option<(String, Tone)>,
    pub unread: bool,
    pub starred: bool,
    pub target: Option<NavTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckItem {
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub checked: bool,
    pub tag: Option<(String, Tone)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRow {
    pub id: String,
    pub cells: Vec<String>,
    pub target: Option<NavTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineEntry {
    pub id: String,
    pub author: String,
    pub role: Option<String>,
    pub timestamp: String,
    pub body: String,
    pub tone: Tone,
}

/// Core semantic blocks of the Superapp v2 Universal UI Language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// Windows Phone-inspired typographic header: eyebrow + display title + optional subtitle.
    Hero {
        eyebrow: Option<String>,
        title: String,
        subtitle: Option<String>,
    },
    /// Large light numerals paired with tracked micro-labels.
    StatStrip(Vec<StatItem>),
    /// Structured metadata strip (key/value pairs, optionally opening a child panel).
    MetaGrid(Vec<MetaEntry>),
    /// Selectable reading paragraphs (lead, prose, quotes, callouts).
    Prose(Vec<ProseParagraph>),
    /// Universal reusable ListView: search, `@tag` filtering + autocomplete,
    /// multi-selection marks, hidden-marks band, and live preview.
    ListView(ListViewModel),
    /// Interactive checklist (supports local undo/redo when owned by a mutable panel).
    Checklist {
        id: String,
        items: Vec<CheckItem>,
        selected: usize,
    },
    /// Structured data table with row navigation.
    Table {
        id: String,
        columns: Vec<String>,
        rows: Vec<TableRow>,
        selected: usize,
    },
    /// Monospace selectable code / SQL / structured payload block.
    Code {
        language: String,
        caption: Option<String>,
        content: String,
    },
    /// Editable text surface wired to the panel's local undo/redo stack.
    Editor {
        label: String,
        content: String,
        placeholder: String,
        status: String,
        can_undo: bool,
        can_redo: bool,
    },
    /// Chronological conversation / event stream.
    Timeline(Vec<TimelineEntry>),
    /// Subtle structural divider with optional tracked section label.
    Divider { label: Option<String> },
}

/// A rendered document emitted by any Panel in the universal UI language.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UiDocument {
    pub blocks: Vec<Block>,
}

impl UiDocument {
    pub fn new(blocks: Vec<Block>) -> Self {
        Self { blocks }
    }
}
