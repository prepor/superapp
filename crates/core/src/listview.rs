//! Universal reusable ListView brick engine.
//!
//! Powers every collection in Superapp v2: Mail, Files, Contacts, Notes,
//! Backlinks, Roadmap, Checklists (via `checked: Option<bool>`), SQL Tables,
//! SQL Query Rows (via `columns` + `cells`), and Agent Sessions.
//!
//! Capabilities:
//! - Free-text + structured `@tag` / `@tag:value` / `@not:tag` filtering
//! - Live `@` autocomplete & non-destructive error diagnostics
//! - Stable-key cursor with retained-row support
//! - Keyboard-complete multi-selection & deselection:
//!   - `Space` toggles mark on cursor row (mark & unmark!)
//!   - `Shift+↑/↓` anchor-based range selection (reversing direction deselects!)
//!   - `Cmd+A` toggles mark-all / deselect-all on matching rows
//!   - `Esc` clears all marks immediately
//! - Hidden-marked-rows band (marked items hidden by active filter stay selected)
//! - Automatic live Preview on cursor movement & row selection

use std::collections::{BTreeSet, HashMap};

use crate::ui::{NavTarget, Tone};

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TagKind {
    Bool,
    Valued { suggestions: Vec<String> },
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
    /// Optional completion state (unifies Checklists right into ListView!).
    pub checked: Option<bool>,
    /// Optional multi-column cells (unifies SQL/Data Tables right into ListView!).
    pub cells: Vec<String>,
    pub target: Option<NavTarget>,
    pub search_blob: String,
    pub bool_tags: Vec<String>,
    pub field_tags: HashMap<String, Vec<String>>,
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
            target: None,
            search_blob: String::new(),
            bool_tags: Vec::new(),
            field_tags: HashMap::new(),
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
    pub target: Option<NavTarget>,
    pub is_cursor: bool,
    pub is_marked: bool,
    pub is_retained: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ListViewModel {
    pub id: String,
    pub placeholder: String,
    pub columns: Vec<String>,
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

/// Reusable state owned by any list / table / checklist panel.
#[derive(Clone, Debug)]
pub struct ListState {
    pub id: String,
    pub placeholder: String,
    pub columns: Vec<String>,
    pub filter_text: String,
    pub filter_focused: bool,
    pub autocomplete_selected: usize,
    pub cursor_key: Option<String>,
    pub cursor_index: usize,
    /// Last movement direction in this list (`+1` = downward, `-1` = upward).
    /// Used when an item is archived/removed to advance cursor & preview in the user's travel direction.
    pub last_move_dir: i8,
    pub retained_key: Option<String>,
    pub marks: BTreeSet<String>,
    /// Anchor key & base marks before an active Shift+Arrow range walk so
    /// reversing direction shrinks and deselects cleanly!
    pub range_anchor_key: Option<String>,
    range_base_marks: Option<BTreeSet<String>>,
}

impl ListState {
    pub fn new(id: impl Into<String>, placeholder: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            placeholder: placeholder.into(),
            columns: Vec::new(),
            filter_text: String::new(),
            filter_focused: false,
            autocomplete_selected: 0,
            cursor_key: None,
            cursor_index: 0,
            last_move_dir: 1,
            retained_key: None,
            marks: BTreeSet::new(),
            range_anchor_key: None,
            range_base_marks: None,
        }
    }

    pub fn with_columns(mut self, columns: Vec<String>) -> Self {
        self.columns = columns;
        self
    }

    pub fn focus_filter(&mut self) {
        self.filter_focused = true;
        self.autocomplete_selected = 0;
    }

    pub fn blur_filter(&mut self) {
        self.filter_focused = false;
        self.autocomplete_selected = 0;
    }

    pub fn set_filter(&mut self, next: String) {
        if self.filter_text != next {
            self.filter_text = next;
            self.retained_key = None;
            self.cursor_index = 0;
            self.autocomplete_selected = 0;
            self.range_anchor_key = None;
            self.range_base_marks = None;
        }
    }

    pub fn push_filter_str(&mut self, text: &str) {
        self.filter_text.push_str(text);
        self.retained_key = None;
        self.autocomplete_selected = 0;
    }

    pub fn pop_filter_char(&mut self) {
        self.filter_text.pop();
        self.retained_key = None;
        self.autocomplete_selected = 0;
    }

    pub fn clear_filter(&mut self) {
        self.set_filter(String::new());
    }

    pub fn marked_count(&self) -> usize {
        self.marks.len()
    }

    pub fn has_marks(&self) -> bool {
        !self.marks.is_empty()
    }

    pub fn clear_marks(&mut self) -> usize {
        let n = self.marks.len();
        self.marks.clear();
        self.range_anchor_key = None;
        self.range_base_marks = None;
        n
    }

    pub fn toggle_mark_key(&mut self, key: &str) -> bool {
        self.range_base_marks = None;
        if self.marks.contains(key) {
            self.marks.remove(key);
            false
        } else {
            self.marks.insert(key.to_string());
            self.range_anchor_key = Some(key.to_string());
            true
        }
    }

    pub fn action_target_keys(&self, rows: &[ListRow], tags: &[FilterTagDef]) -> Vec<String> {
        if !self.marks.is_empty() {
            return rows
                .iter()
                .filter(|r| self.marks.contains(&r.key))
                .map(|r| r.key.clone())
                .collect();
        }
        let view = self.project(rows, tags);
        view.rows
            .iter()
            .find(|r| r.is_cursor)
            .map(|r| vec![r.key.clone()])
            .unwrap_or_default()
    }

    /// Toggles mark-all on matching rows: if every visible row is already marked,
    /// unmarks them (keyboard deselect-all!), otherwise marks all visible rows.
    pub fn toggle_mark_all_matching(&mut self, rows: &[ListRow], tags: &[FilterTagDef]) -> (bool, usize) {
        self.range_base_marks = None;
        let view = self.project(rows, tags);
        let all_visible_marked = !view.rows.is_empty()
            && view.rows.iter().all(|r| self.marks.contains(&r.key));
        if all_visible_marked {
            for r in &view.rows {
                self.marks.remove(&r.key);
            }
            (false, self.marks.len())
        } else {
            for r in &view.rows {
                self.marks.insert(r.key.clone());
            }
            (true, self.marks.len())
        }
    }

    /// Toggles mark on the current cursor row (`Space`: marks if unmarked, unmarks if marked!).
    pub fn toggle_mark_cursor(&mut self, rows: &[ListRow], tags: &[FilterTagDef]) -> Option<(String, bool)> {
        let view = self.project(rows, tags);
        let cur = view.rows.iter().find(|r| r.is_cursor)?;
        let key = cur.key.clone();
        let added = self.toggle_mark_key(&key);
        Some((key, added))
    }

    /// Moves cursor by `delta`. With `extend_marks` (`Shift+Arrow`), performs true
    /// anchor-based range marking so reversing back over the anchor deselects rows!
    pub fn step_cursor(
        &mut self,
        delta: isize,
        extend_marks: bool,
        rows: &[ListRow],
        tags: &[FilterTagDef],
    ) -> Option<NavTarget> {
        let view = self.project(rows, tags);
        if view.rows.is_empty() {
            return None;
        }
        let cur_idx = view.rows.iter().position(|r| r.is_cursor).unwrap_or(0);
        if delta > 0 {
            self.last_move_dir = 1;
        } else if delta < 0 {
            self.last_move_dir = -1;
        }
        let next_idx = (cur_idx as isize + delta).clamp(0, (view.rows.len() - 1) as isize) as usize;

        if extend_marks {
            if self.range_base_marks.is_none() {
                self.range_anchor_key = Some(view.rows[cur_idx].key.clone());
                self.range_base_marks = Some(self.marks.clone());
            }
            let anchor_idx = self
                .range_anchor_key
                .as_deref()
                .and_then(|ak| view.rows.iter().position(|r| r.key == ak))
                .unwrap_or(cur_idx);
            let mut next_marks = self.range_base_marks.clone().unwrap_or_default();
            if next_idx != anchor_idx {
                let lo = anchor_idx.min(next_idx);
                let hi = anchor_idx.max(next_idx);
                for r in &view.rows[lo..=hi] {
                    next_marks.insert(r.key.clone());
                }
            }
            self.marks = next_marks;
        } else {
            self.range_base_marks = None;
        }

        let landing = &view.rows[next_idx];
        self.cursor_key = Some(landing.key.clone());
        self.cursor_index = next_idx;
        if self.retained_key.as_deref() != Some(landing.key.as_str()) {
            self.retained_key = None;
        }
        landing.target.clone()
    }

    pub fn select_by_key(
        &mut self,
        key: &str,
        shift_range: bool,
        cmd_toggle: bool,
        rows: &[ListRow],
        tags: &[FilterTagDef],
    ) -> Option<NavTarget> {
        let view = self.project(rows, tags);
        let prev_idx = view.rows.iter().position(|r| r.is_cursor);
        let target_idx = view.rows.iter().position(|r| r.key == key)?;
        if let Some(pi) = prev_idx {
            if target_idx > pi {
                self.last_move_dir = 1;
            } else if target_idx < pi {
                self.last_move_dir = -1;
            }
        }

        if cmd_toggle {
            self.toggle_mark_key(key);
        } else if shift_range {
            if self.range_base_marks.is_none() {
                if self.range_anchor_key.is_none() {
                    self.range_anchor_key = view
                        .rows
                        .iter()
                        .find(|r| r.is_cursor)
                        .map(|r| r.key.clone())
                        .or_else(|| Some(key.to_string()));
                }
                self.range_base_marks = Some(self.marks.clone());
            }
            let anchor_idx = self
                .range_anchor_key
                .as_deref()
                .and_then(|ak| view.rows.iter().position(|r| r.key == ak))
                .or_else(|| view.rows.iter().position(|r| r.is_cursor))
                .unwrap_or(target_idx);
            let mut next_marks = self.range_base_marks.clone().unwrap_or_default();
            let lo = anchor_idx.min(target_idx);
            let hi = anchor_idx.max(target_idx);
            for r in &view.rows[lo..=hi] {
                next_marks.insert(r.key.clone());
            }
            self.marks = next_marks;
        } else {
            // Plain click selects only the clicked row and clears prior multi-selection marks.
            self.marks.clear();
            self.range_anchor_key = Some(key.to_string());
            self.range_base_marks = None;
        }

        let landing = &view.rows[target_idx];
        self.cursor_key = Some(landing.key.clone());
        self.cursor_index = target_idx;
        if self.retained_key.as_deref() != Some(landing.key.as_str()) {
            self.retained_key = None;
        }
        landing.target.clone()
    }

    /// Advances the cursor past one or more removed/archived keys in `self.last_move_dir`
    /// (`+1` = next surviving row below, fallback above; `-1` = previous surviving row above,
    /// fallback below). Clears removed keys from marks and returns the next row's `NavTarget`.
    pub fn advance_past_removed(
        &mut self,
        removed_keys: &[String],
        rows_before: &[ListRow],
        tags: &[FilterTagDef],
    ) -> Option<NavTarget> {
        let view = self.project(rows_before, tags);
        let removed: BTreeSet<&str> = removed_keys.iter().map(String::as_str).collect();
        for k in removed_keys {
            self.marks.remove(k);
        }
        self.range_base_marks = None;
        self.retained_key = None;

        if view.rows.is_empty() {
            self.cursor_key = None;
            self.cursor_index = 0;
            return None;
        }

        // Anchor from the removed item (if cursor is among removed) or current cursor index.
        let anchor_idx = self
            .cursor_key
            .as_deref()
            .and_then(|ck| view.rows.iter().position(|r| r.key == ck))
            .or_else(|| {
                if self.last_move_dir < 0 {
                    view.rows
                        .iter()
                        .position(|r| removed.contains(r.key.as_str()))
                } else {
                    view.rows
                        .iter()
                        .rposition(|r| removed.contains(r.key.as_str()))
                }
            })
            .unwrap_or(self.cursor_index.min(view.rows.len() - 1));

        // If the cursor itself wasn't removed, stay on it.
        if !removed.contains(view.rows[anchor_idx].key.as_str()) {
            let stay = &view.rows[anchor_idx];
            self.cursor_key = Some(stay.key.clone());
            self.cursor_index = anchor_idx;
            return stay.target.clone();
        }

        let pick_forward = || {
            ((anchor_idx + 1)..view.rows.len())
                .find(|&i| !removed.contains(view.rows[i].key.as_str()))
        };
        let pick_backward = || {
            (0..anchor_idx)
                .rev()
                .find(|&i| !removed.contains(view.rows[i].key.as_str()))
        };

        let next_idx = if self.last_move_dir < 0 {
            pick_backward().or_else(pick_forward)
        } else {
            pick_forward().or_else(pick_backward)
        };

        if let Some(ni) = next_idx {
            let landing = &view.rows[ni];
            self.cursor_key = Some(landing.key.clone());
            self.cursor_index = ni;
            landing.target.clone()
        } else {
            self.cursor_key = None;
            self.cursor_index = 0;
            None
        }
    }

    pub fn cursor_target(&self, rows: &[ListRow], tags: &[FilterTagDef]) -> Option<NavTarget> {
        let view = self.project(rows, tags);
        view.rows
            .iter()
            .find(|r| r.is_cursor)
            .and_then(|r| r.target.clone())
    }

    pub fn cursor_key_resolved(&self, rows: &[ListRow], tags: &[FilterTagDef]) -> Option<String> {
        let view = self.project(rows, tags);
        view.rows
            .iter()
            .find(|r| r.is_cursor)
            .map(|r| r.key.clone())
    }

    pub fn retain_cursor(&mut self) {
        if self.cursor_key.is_some() && !self.filter_text.trim().is_empty() {
            self.retained_key = self.cursor_key.clone();
        }
    }

    pub fn autocomplete_items(&self, tags: &[FilterTagDef]) -> Vec<AutocompleteItem> {
        if !self.filter_focused {
            return Vec::new();
        }
        let token = trailing_token(&self.filter_text);
        if !token.starts_with('@') {
            return Vec::new();
        }
        let body = &token[1..];
        let mut out = Vec::new();

        if let Some(neg_prefix) = body.strip_prefix("not:") {
            let needle = neg_prefix.to_lowercase();
            for def in tags {
                if def.name.to_lowercase().starts_with(&needle) {
                    out.push(AutocompleteItem {
                        display: format!("@not:{}", def.name),
                        detail: format!("Exclude {}", def.description.to_lowercase()),
                        replacement_prefix: token.to_string(),
                        insert_text: format!("@not:{} ", def.name),
                    });
                }
            }
            return out.into_iter().take(8).collect();
        }

        if let Some((tag_name, val_part)) = body.split_once(':') {
            let tag_lower = tag_name.to_lowercase();
            let val_lower = val_part.trim_matches('"').to_lowercase();
            if let Some(def) = tags.iter().find(|t| t.name.to_lowercase() == tag_lower)
                && let TagKind::Valued { suggestions } = &def.kind
            {
                for s in suggestions {
                    if val_lower.is_empty() || s.to_lowercase().contains(&val_lower) {
                        let formatted = if s.contains(' ') {
                            format!("@{}:\"{}\" ", def.name, s)
                        } else {
                            format!("@{}:{} ", def.name, s)
                        };
                        out.push(AutocompleteItem {
                            display: format!("@{}:{}", def.name, s),
                            detail: def.description.clone(),
                            replacement_prefix: token.to_string(),
                            insert_text: formatted,
                        });
                    }
                }
            }
            return out.into_iter().take(8).collect();
        }

        let needle = body.to_lowercase();
        for def in tags {
            if needle.is_empty() || def.name.to_lowercase().starts_with(&needle) {
                let (display, insert) = match &def.kind {
                    TagKind::Bool => (format!("@{}", def.name), format!("@{} ", def.name)),
                    TagKind::Valued { .. } => (format!("@{}:", def.name), format!("@{}:", def.name)),
                };
                out.push(AutocompleteItem {
                    display,
                    detail: def.description.clone(),
                    replacement_prefix: token.to_string(),
                    insert_text: insert,
                });
            }
        }
        if needle.is_empty() || "not".starts_with(&needle) {
            out.push(AutocompleteItem {
                display: "@not:".into(),
                detail: "Negate a tag".into(),
                replacement_prefix: token.to_string(),
                insert_text: "@not:".into(),
            });
        }
        out.into_iter().take(8).collect()
    }

    pub fn step_autocomplete(&mut self, delta: isize, tags: &[FilterTagDef]) -> bool {
        let items = self.autocomplete_items(tags);
        if items.is_empty() {
            return false;
        }
        let next = (self.autocomplete_selected as isize + delta)
            .clamp(0, (items.len() - 1) as isize) as usize;
        self.autocomplete_selected = next;
        true
    }

    pub fn accept_autocomplete(&mut self, index: Option<usize>, tags: &[FilterTagDef]) -> bool {
        let items = self.autocomplete_items(tags);
        if items.is_empty() {
            return false;
        }
        let idx = index
            .unwrap_or(self.autocomplete_selected)
            .min(items.len() - 1);
        let pick = &items[idx];
        if let Some(prefix_start) = self.filter_text.len().checked_sub(pick.replacement_prefix.len()) {
            self.filter_text.truncate(prefix_start);
            self.filter_text.push_str(&pick.insert_text);
            self.autocomplete_selected = 0;
            self.retained_key = None;
            return true;
        }
        false
    }

    pub fn project(&self, rows: &[ListRow], tags: &[FilterTagDef]) -> ListViewModel {
        let parsed = parse_filter(&self.filter_text, tags, self.filter_focused);

        let mut visible: Vec<(&ListRow, bool)> = Vec::new();
        let mut hidden_marked: Vec<&ListRow> = Vec::new();

        for row in rows {
            let matches = parsed.terms.iter().all(|term| term.matches(row));
            if matches {
                visible.push((row, false));
            } else if self.retained_key.as_deref() == Some(row.key.as_str()) {
                visible.push((row, true));
            } else if self.marks.contains(&row.key) {
                hidden_marked.push(row);
            }
        }

        let resolved_cursor_idx = if visible.is_empty() {
            None
        } else if let Some(ck) = self.cursor_key.as_deref() {
            visible
                .iter()
                .position(|(r, _)| r.key == ck)
                .or_else(|| Some(self.cursor_index.min(visible.len() - 1)))
        } else {
            Some(self.cursor_index.min(visible.len() - 1))
        };

        let projected_rows: Vec<ProjectedRow> = visible
            .iter()
            .enumerate()
            .map(|(idx, (r, is_retained))| ProjectedRow {
                key: r.key.clone(),
                title: r.title.clone(),
                subtitle: r.subtitle.clone(),
                meta: r.meta.clone(),
                badge: r.badge.clone(),
                unread: r.unread,
                starred: r.starred,
                checked: r.checked,
                cells: r.cells.clone(),
                target: r.target.clone(),
                is_cursor: resolved_cursor_idx == Some(idx),
                is_marked: self.marks.contains(&r.key),
                is_retained: *is_retained,
            })
            .collect();

        let projected_hidden: Vec<ProjectedRow> = hidden_marked
            .iter()
            .map(|r| ProjectedRow {
                key: r.key.clone(),
                title: r.title.clone(),
                subtitle: r.subtitle.clone(),
                meta: r.meta.clone(),
                badge: r.badge.clone(),
                unread: r.unread,
                starred: r.starred,
                checked: r.checked,
                cells: r.cells.clone(),
                target: r.target.clone(),
                is_cursor: false,
                is_marked: true,
                is_retained: false,
            })
            .collect();

        let live_marks = rows.iter().filter(|r| self.marks.contains(&r.key)).count();
        let autocomplete = self.autocomplete_items(tags);
        let ac_sel = self
            .autocomplete_selected
            .min(autocomplete.len().saturating_sub(1));

        ListViewModel {
            id: self.id.clone(),
            placeholder: self.placeholder.clone(),
            columns: self.columns.clone(),
            filter_text: self.filter_text.clone(),
            filter_focused: self.filter_focused,
            filter_errors: parsed.errors,
            autocomplete,
            autocomplete_selected: ac_sel,
            total_count: rows.len(),
            matched_count: visible.iter().filter(|(_, ret)| !*ret).count(),
            marked_count: live_marks,
            rows: projected_rows,
            hidden_marked: projected_hidden,
            available_tags: tags
                .iter()
                .map(|t| match t.kind {
                    TagKind::Bool => format!("@{}", t.name),
                    TagKind::Valued { .. } => format!("@{}:", t.name),
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug)]
enum FilterTerm {
    Text(String),
    BoolTag { name: String, negated: bool },
    FieldTag { name: String, needle: String, negated: bool },
}

impl FilterTerm {
    fn matches(&self, row: &ListRow) -> bool {
        match self {
            FilterTerm::Text(q) => {
                row.title.to_lowercase().contains(q)
                    || row.subtitle.to_lowercase().contains(q)
                    || row.meta.to_lowercase().contains(q)
                    || row.search_blob.to_lowercase().contains(q)
                    || row.cells.iter().any(|c| c.to_lowercase().contains(q))
            }
            FilterTerm::BoolTag { name, negated } => {
                let present = row.bool_tags.iter().any(|t| t == name);
                if *negated { !present } else { present }
            }
            FilterTerm::FieldTag {
                name,
                needle,
                negated,
            } => {
                let matched = row
                    .field_tags
                    .get(name)
                    .map(|vals| vals.iter().any(|v| v.to_lowercase().contains(needle)))
                    .unwrap_or(false);
                if *negated { !matched } else { matched }
            }
        }
    }
}

struct ParsedFilter {
    terms: Vec<FilterTerm>,
    errors: Vec<String>,
}

fn parse_filter(input: &str, tags: &[FilterTagDef], is_typing: bool) -> ParsedFilter {
    let tokens = tokenize_filter(input);
    let mut terms = Vec::new();
    let mut errors = Vec::new();
    let token_count = tokens.len();

    for (idx, raw) in tokens.into_iter().enumerate() {
        let is_last_unfinished = is_typing && idx + 1 == token_count && !input.ends_with(' ');
        if let Some(rest) = raw.strip_prefix('@') {
            if rest.is_empty() {
                if !is_last_unfinished {
                    errors.push("Incomplete `@` tag".into());
                }
                continue;
            }
            if let Some(neg_rest) = rest.strip_prefix("not:") {
                if neg_rest.is_empty() {
                    if !is_last_unfinished {
                        errors.push("Expected tag after `@not:`".into());
                    }
                    continue;
                }
                if let Some((tag_name, val)) = neg_rest.split_once(':') {
                    let name = tag_name.to_lowercase();
                    if is_known_tag(&name, tags) {
                        terms.push(FilterTerm::FieldTag {
                            name,
                            needle: val.trim_matches('"').to_lowercase(),
                            negated: true,
                        });
                    } else if !is_last_unfinished {
                        errors.push(format!("Unknown tag `@{}`", tag_name));
                    }
                } else {
                    let name = neg_rest.to_lowercase();
                    if is_known_tag(&name, tags) {
                        terms.push(FilterTerm::BoolTag {
                            name,
                            negated: true,
                        });
                    } else if !is_last_unfinished {
                        errors.push(format!("Unknown tag `@{}`", neg_rest));
                    }
                }
                continue;
            }

            if let Some((tag_name, val)) = rest.split_once(':') {
                let name = tag_name.to_lowercase();
                let needle = val.trim_matches('"').to_lowercase();
                if needle.is_empty() {
                    if !is_last_unfinished {
                        errors.push(format!("Expected value after `@{}:`", tag_name));
                    }
                    continue;
                }
                if is_known_tag(&name, tags) {
                    terms.push(FilterTerm::FieldTag {
                        name,
                        needle,
                        negated: false,
                    });
                } else if !is_last_unfinished {
                    errors.push(format!("Unknown tag `@{}`", tag_name));
                }
            } else {
                let name = rest.to_lowercase();
                if let Some(def) = tags.iter().find(|t| t.name.to_lowercase() == name) {
                    match def.kind {
                        TagKind::Bool => terms.push(FilterTerm::BoolTag {
                            name,
                            negated: false,
                        }),
                        TagKind::Valued { .. } => {
                            if !is_last_unfinished {
                                errors.push(format!("`@{}` requires a value", def.name));
                            }
                        }
                    }
                } else if !is_last_unfinished {
                    errors.push(format!("Unknown tag `@{}`", rest));
                }
            }
        } else {
            let clean = raw.trim_matches('"').to_lowercase();
            if !clean.is_empty() {
                terms.push(FilterTerm::Text(clean));
            }
        }
    }

    ParsedFilter { terms, errors }
}

fn is_known_tag(name: &str, tags: &[FilterTagDef]) -> bool {
    tags.iter().any(|t| t.name.to_lowercase() == name)
}

fn tokenize_filter(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn trailing_token(input: &str) -> &str {
    if input.ends_with(char::is_whitespace) {
        return "";
    }
    input
        .rsplit_once(char::is_whitespace)
        .map(|(_, tail)| tail)
        .unwrap_or(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tags() -> Vec<FilterTagDef> {
        vec![
            FilterTagDef::boolean("unread", "Unread items"),
            FilterTagDef::boolean("starred", "Starred items"),
            FilterTagDef::valued("from", "Sender", vec!["Elena".into(), "Marcus".into()]),
        ]
    }

    fn sample_rows() -> Vec<ListRow> {
        vec![
            ListRow::new("r1", "v2 UI Language")
                .subtitle("Elena Rostova")
                .with_bool_tag("unread", true)
                .with_bool_tag("starred", true)
                .with_field_tag("from", "Elena Rostova"),
            ListRow::new("r2", "GPUI Metal Rendering")
                .subtitle("Marcus Chen")
                .with_bool_tag("unread", true)
                .with_field_tag("from", "Marcus Chen"),
            ListRow::new("r3", "Linear Locus")
                .subtitle("Soren Lindqvist")
                .with_bool_tag("starred", true)
                .with_field_tag("from", "Soren Lindqvist"),
        ]
    }

    #[test]
    fn shift_arrow_extends_and_reversing_deselects_cleanly() {
        let tags = sample_tags();
        let rows = sample_rows();
        let mut ls = ListState::new("test", "Filter...");

        // Start at r1, Shift+Down twice selects r1, r2, r3
        ls.step_cursor(1, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 2);
        ls.step_cursor(1, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 3);

        // Shift+Up reverses toward anchor r1 -> deselects r3!
        ls.step_cursor(-1, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 2);
        assert!(!ls.marks.contains("r3"));

        // Space toggles current cursor (r2) off!
        ls.toggle_mark_cursor(&rows, &tags);
        assert!(!ls.marks.contains("r2"));
        assert!(ls.marks.contains("r1"));

        // Cmd+A marks all, second Cmd+A deselects all!
        let (all_on, count) = ls.toggle_mark_all_matching(&rows, &tags);
        assert!(all_on && count == 3);
        let (all_on_2, count_2) = ls.toggle_mark_all_matching(&rows, &tags);
        assert!(!all_on_2 && count_2 == 0);
    }

    #[test]
    fn shift_arrow_back_to_anchor_clears_to_zero_marks() {
        let tags = sample_tags();
        let rows = sample_rows();
        let mut ls = ListState::new("test", "Filter...");

        // Starting from 0 marks: Shift+Down marks r1 & r2, Shift+Up returns to 0 marks!
        ls.step_cursor(1, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 2);
        ls.step_cursor(-1, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 0);
        assert_eq!(ls.cursor_key.as_deref(), Some("r1"));
    }

    #[test]
    fn plain_click_clears_marks_and_moves_cursor_cleanly() {
        let tags = sample_tags();
        let rows = sample_rows();
        let mut ls = ListState::new("test", "Filter...");

        // Cmd+Click marks r1 and r2
        ls.select_by_key("r1", false, true, &rows, &tags);
        ls.select_by_key("r2", false, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 2);

        // Plain click on r3 clears prior multi-selection marks and leaves only r3 as cursor!
        ls.select_by_key("r3", false, false, &rows, &tags);
        assert_eq!(ls.marks.len(), 0);
        let vm = ls.project(&rows, &tags);
        assert_eq!(vm.rows.iter().filter(|r| r.is_cursor).count(), 1);
        assert!(vm.rows.iter().find(|r| r.key == "r3").unwrap().is_cursor);
        assert!(!vm.rows.iter().find(|r| r.key == "r1").unwrap().is_marked);

        // Shift+Click extends from anchor r3 to r1, then shrinks cleanly to r2..=r3
        ls.select_by_key("r1", true, false, &rows, &tags);
        assert_eq!(ls.marks.len(), 3);
        ls.select_by_key("r2", true, false, &rows, &tags);
        assert_eq!(ls.marks.len(), 2);
        assert!(!ls.marks.contains("r1"));
    }

    #[test]
    fn filter_marks_hidden_band_and_autocomplete_work() {
        let tags = sample_tags();
        let rows = sample_rows();
        let mut ls = ListState::new("test", "Filter...");

        ls.toggle_mark_key("r3");
        ls.toggle_mark_key("r1");
        ls.set_filter("@unread".into());

        let vm = ls.project(&rows, &tags);
        assert_eq!(vm.matched_count, 2);
        assert_eq!(vm.hidden_marked.len(), 1);
        assert_eq!(vm.hidden_marked[0].key, "r3");

        ls.focus_filter();
        ls.set_filter("@from:el".into());
        assert!(ls.accept_autocomplete(Some(0), &tags));
        assert_eq!(ls.filter_text, "@from:Elena ");
    }

    #[test]
    fn directional_advance_past_removed_respects_last_move_dir() {
        let tags = sample_tags();
        let rows = sample_rows(); // r1, r2, r3
        let mut ls = ListState::new("test", "Filter...");

        // Moving down to r2 -> archiving r2 advances DOWN to r3
        ls.step_cursor(1, false, &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r2"));
        assert_eq!(ls.last_move_dir, 1);
        ls.advance_past_removed(&["r2".into()], &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r3"));

        // Moving up from r3 to r2 -> archiving r2 advances UP to r1
        ls.step_cursor(-1, false, &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r2"));
        assert_eq!(ls.last_move_dir, -1);
        ls.advance_past_removed(&["r2".into()], &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r1"));

        // At top edge moving up -> archiving r1 falls back forward to r2
        ls.advance_past_removed(&["r1".into()], &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r2"));
    }
}
