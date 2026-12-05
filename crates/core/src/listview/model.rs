//! Public `ListView` data models, filter tag definitions, and source row builders.

use std::collections::HashMap;

use crate::ui::{NavTarget, Tone};

/// Normalizes text destined for single-line `ListView` slots (`title`, `subtitle`, `meta`,
/// `badge`, `cells`) by collapsing line breaks, tabs, and control characters into single ASCII
/// spaces. GPUI's `.truncate()` splits unconditionally on hard `\n` breaks even with
/// `whitespace_nowrap()`, which would otherwise expand a fixed-height list row vertically and
/// clip its title row off the top edge.
pub fn sanitize_single_line(s: &str) -> String {
    if !s.chars().any(|c| {
        matches!(c, '\n' | '\r' | '\t' | '\u{0085}' | '\u{2028}' | '\u{2029}') || c.is_control()
    }) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TagKind {
    Bool,
    /// Toggle switch that affects source generation (e.g., `@hidden` shows dot-files);
    /// matches all rows at filter evaluation time whether written `@tag` or `@not:tag`.
    Switch,
    Valued { suggestions: Vec<String> },
    /// Numeric comparison tag supporting `=`, `>`, `>=`, `<`, `<=`, `:` and optional byte suffixes
    /// (`b`, `kb`, `mb`, `gb`).
    Numeric,
    /// Calendar date comparison tag supporting `=`, `:`, `>`, `>=`, `<`, `<=` with
    /// `YYYY-MM-DD`, `DD.MM.YYYY`, `YYYY-MM`, `YYYY`, `today`, or `yesterday`.
    Date,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FilterTagDef {
    pub name: String,
    pub description: String,
    pub kind: TagKind,
}

impl FilterTagDef {
    pub fn boolean(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            kind: TagKind::Bool,
        }
    }

    pub fn valued(
        name: impl Into<String>,
        description: impl Into<String>,
        suggestions: Vec<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            kind: TagKind::Valued { suggestions },
        }
    }

    pub fn switch(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            kind: TagKind::Switch,
        }
    }

    pub fn numeric(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            kind: TagKind::Numeric,
        }
    }

    pub fn date(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            kind: TagKind::Date,
        }
    }
}

/// Source row fed into `ListState::project(...)`. Supports standard 2-line rows,
/// checkable rows (`checked: Some(...)`), and tabular multi-column rows (`cells`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListRow {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    pub badge: Option<(String, Tone)>,
    pub unread: bool,
    pub starred: bool,
    /// Optional completion state (unifies Checklists right into ListView).
    pub checked: Option<bool>,
    /// Optional multi-column cells (unifies SQL/Data Tables right into ListView).
    pub cells: Vec<String>,
    /// Optional per-cell SQL `NULL` flags matching `cells` (avoids confusing `NULL` with literal `"NULL"`).
    pub cell_nulls: Vec<bool>,
    pub target: Option<NavTarget>,
    pub search_blob: String,
    pub bool_tags: Vec<String>,
    pub field_tags: HashMap<String, Vec<String>>,
    /// Optional section group header (e.g. `"Mon, Dec 7"` in Calendar Agenda).
    pub section_header: Option<String>,
    /// Numeric values keyed by tag name (e.g. `"size"` -> file size in bytes).
    pub numeric_tags: HashMap<String, i64>,
    /// Calendar dates (`YYYYMMDD`, e.g. `20261204`) keyed by tag name (e.g. `"modified"`).
    pub date_tags: HashMap<String, i32>,
    /// When `true`, an authoritative server query already evaluated the active filter for this row
    /// (keeps syntax errors & autocomplete intact without dropping matches from clipped preview cells).
    pub server_matched: bool,
    /// When `true`, row ordering is authoritative (e.g., live SQL `ORDER BY`), so client-side
    /// plain-text relevance re-sorting is skipped to prevent flicker during live filter debouncing.
    pub server_ordered: bool,
}

impl ListRow {
    pub fn new(key: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            subtitle: String::new(),
            meta: String::new(),
            badge: None,
            unread: false,
            starred: false,
            checked: None,
            cells: Vec::new(),
            cell_nulls: Vec::new(),
            target: None,
            search_blob: String::new(),
            bool_tags: Vec::new(),
            field_tags: HashMap::new(),
            section_header: None,
            numeric_tags: HashMap::new(),
            date_tags: HashMap::new(),
            server_matched: false,
            server_ordered: false,
        }
    }

    pub fn subtitle(mut self, s: impl Into<String>) -> Self {
        self.subtitle = s.into();
        self
    }

    pub fn meta(mut self, m: impl Into<String>) -> Self {
        self.meta = m.into();
        self
    }

    pub fn badge(mut self, label: impl Into<String>, tone: Tone) -> Self {
        self.badge = Some((label.into(), tone));
        self
    }

    pub fn unread(mut self, unread: bool) -> Self {
        self.unread = unread;
        self
    }

    pub fn starred(mut self, starred: bool) -> Self {
        self.starred = starred;
        self
    }

    pub fn checked(mut self, done: bool) -> Self {
        self.checked = Some(done);
        self
    }

    pub fn cells(mut self, cells: Vec<String>) -> Self {
        self.cells = cells;
        self
    }

    pub fn cell_nulls(mut self, nulls: Vec<bool>) -> Self {
        self.cell_nulls = nulls;
        self
    }

    pub fn server_matched(mut self, matched: bool) -> Self {
        self.server_matched = matched;
        self
    }

    pub fn server_ordered(mut self, ordered: bool) -> Self {
        self.server_ordered = ordered;
        self
    }

    pub fn section_header(mut self, header: impl Into<String>) -> Self {
        self.section_header = Some(header.into());
        self
    }

    pub fn target(mut self, target: NavTarget) -> Self {
        self.target = Some(target);
        self
    }

    pub fn search_blob(mut self, blob: impl Into<String>) -> Self {
        self.search_blob = blob.into();
        self
    }

    pub fn with_bool_tag(mut self, tag: impl Into<String>, active: bool) -> Self {
        if active {
            self.bool_tags.push(tag.into().to_lowercase());
        }
        self
    }

    pub fn with_field_tag(mut self, tag: impl Into<String>, value: impl Into<String>) -> Self {
        self.field_tags
            .entry(tag.into().to_lowercase())
            .or_default()
            .push(value.into());
        self
    }

    pub fn with_numeric_tag(mut self, tag: impl Into<String>, value: i64) -> Self {
        self.numeric_tags.insert(tag.into().to_lowercase(), value);
        self
    }

    pub fn with_date_tag(mut self, tag: impl Into<String>, ymd: i32) -> Self {
        if ymd > 0 {
            self.date_tags.insert(tag.into().to_lowercase(), ymd);
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AutocompleteItem {
    pub display: String,
    pub detail: String,
    pub replacement_prefix: String,
    pub insert_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProjectedRow {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    pub badge: Option<(String, Tone)>,
    pub unread: bool,
    pub starred: bool,
    pub checked: Option<bool>,
    pub cells: Vec<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub cell_nulls: Vec<bool>,
    pub target: Option<NavTarget>,
    pub is_cursor: bool,
    pub is_marked: bool,
    pub is_retained: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub section_header: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ListViewModel {
    pub id: String,
    pub placeholder: String,
    pub columns: Vec<String>,
    /// Optional proportional column weights in hundredths (`100` = `1.0x`), aligned with `columns`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub column_weights: Vec<u16>,
    pub filter_text: String,
    pub filter_focused: bool,
    pub filter_errors: Vec<String>,
    pub autocomplete: Vec<AutocompleteItem>,
    pub autocomplete_selected: usize,
    pub total_count: usize,
    pub matched_count: usize,
    pub marked_count: usize,
    pub rows: Vec<ProjectedRow>,
    pub hidden_marked: Vec<ProjectedRow>,
    pub available_tags: Vec<String>,
}
