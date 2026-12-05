//! Stateful `ListView` cursor, anchor range marking, post-mutation retention,
//! directional removal advance, and row projection.

use std::collections::{BTreeSet, HashMap};

use crate::ui::NavTarget;

use super::autocomplete::compute_autocomplete_items;
use super::model::{
    AutocompleteItem, FilterTagDef, ListRow, ListViewModel, ProjectedRow, TagKind,
    sanitize_single_line,
};
use super::query::{FilterTerm, parse_filter, plain_text_relevance};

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
    /// Used when an item is archived/removed to advance cursor & preview in travel direction.
    pub last_move_dir: i8,
    pub retained_key: Option<String>,
    pub marks: BTreeSet<String>,
    /// Anchor key & base marks before an active Shift+Arrow range walk so
    /// reversing direction shrinks and deselects cleanly.
    pub range_anchor_key: Option<String>,
    range_base_marks: Option<BTreeSet<String>>,
    /// Cached row summaries for marked rows so server-paginated/filtered lists (`server_ordered`)
    /// preserve the Hidden Marks Band, `marked_count`, and `Clear (N)` across page/filter changes.
    marked_snapshots: HashMap<String, ListRow>,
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
            marked_snapshots: HashMap::new(),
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

    fn reset_after_filter_change(&mut self) {
        self.retained_key = None;
        self.cursor_index = 0;
        self.autocomplete_selected = 0;
        self.range_anchor_key = None;
        self.range_base_marks = None;
    }

    pub fn set_filter(&mut self, next: String) {
        if self.filter_text != next {
            self.filter_text = next;
            self.reset_after_filter_change();
        }
    }

    pub fn push_filter_str(&mut self, text: &str) {
        if !text.is_empty() {
            self.filter_text.push_str(text);
            self.reset_after_filter_change();
        }
    }

    pub fn pop_filter_char(&mut self) {
        if self.filter_text.pop().is_some() {
            self.reset_after_filter_change();
        }
    }

    pub fn clear_filter(&mut self) {
        self.set_filter(String::new());
    }

    pub fn marked_count(&self) -> usize {
        self.marks.len()
    }

    fn sync_marked_snapshots(&mut self, rows: &[ListRow]) {
        self.marked_snapshots.retain(|k, _| self.marks.contains(k));
        for row in rows {
            if self.marks.contains(&row.key) {
                self.marked_snapshots.insert(row.key.clone(), row.clone());
            }
        }
    }

    pub fn live_marked_count(&self, rows: &[ListRow]) -> usize {
        let on_page = rows.iter().filter(|r| self.marks.contains(&r.key)).count();
        let off_page = self
            .marks
            .iter()
            .filter(|k| {
                !rows.iter().any(|r| r.key == **k)
                    && self
                        .marked_snapshots
                        .get(*k)
                        .is_some_and(|snap| snap.server_ordered)
            })
            .count();
        on_page + off_page
    }

    pub fn has_marks(&self) -> bool {
        !self.marks.is_empty()
    }

    pub fn clear_marks(&mut self) -> usize {
        let n = self.marks.len();
        self.marks.clear();
        self.marked_snapshots.clear();
        self.range_anchor_key = None;
        self.range_base_marks = None;
        n
    }

    pub fn toggle_mark_key(&mut self, key: &str) -> bool {
        self.range_base_marks = None;
        if self.marks.contains(key) {
            self.marks.remove(key);
            self.marked_snapshots.remove(key);
            false
        } else {
            self.marks.insert(key.to_string());
            self.range_anchor_key = Some(key.to_string());
            true
        }
    }

    pub fn toggle_mark_key_in_rows(&mut self, key: &str, rows: &[ListRow]) -> bool {
        let added = self.toggle_mark_key(key);
        self.sync_marked_snapshots(rows);
        added
    }

    /// Resolves action target keys: live marked rows when any marked row still exists,
    /// otherwise falls back cleanly to the current cursor row (preventing ghost marks
    /// from blocking single-row actions).
    pub fn action_target_keys(&self, rows: &[ListRow], tags: &[FilterTagDef]) -> Vec<String> {
        let live_marked: Vec<String> = rows
            .iter()
            .filter(|r| self.marks.contains(&r.key))
            .map(|r| r.key.clone())
            .collect();
        if !live_marked.is_empty() {
            return live_marked;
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
        let all_visible_marked =
            !view.rows.is_empty() && view.rows.iter().all(|r| self.marks.contains(&r.key));
        if all_visible_marked {
            for r in &view.rows {
                self.marks.remove(&r.key);
            }
            self.sync_marked_snapshots(rows);
            (false, self.live_marked_count(rows))
        } else {
            for r in &view.rows {
                self.marks.insert(r.key.clone());
            }
            self.sync_marked_snapshots(rows);
            (true, self.live_marked_count(rows))
        }
    }

    /// Toggles mark on the current cursor row (`Space`: marks if unmarked, unmarks if marked).
    pub fn toggle_mark_cursor(
        &mut self,
        rows: &[ListRow],
        tags: &[FilterTagDef],
    ) -> Option<(String, bool)> {
        let view = self.project(rows, tags);
        let cur = view.rows.iter().find(|r| r.is_cursor)?;
        let key = cur.key.clone();
        self.cursor_key = Some(key.clone());
        let added = self.toggle_mark_key_in_rows(&key, rows);
        Some((key, added))
    }

    /// Moves cursor by `delta`. With `extend_marks` (`Shift+Arrow`), performs true
    /// anchor-based range marking so reversing back over the anchor deselects rows.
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
        let max_idx = (view.rows.len() - 1) as isize;
        let next_idx = (cur_idx as isize).saturating_add(delta).clamp(0, max_idx) as usize;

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
            self.sync_marked_snapshots(rows);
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
            self.toggle_mark_key_in_rows(key, rows);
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
            self.sync_marked_snapshots(rows);
        } else {
            // Plain click selects only the clicked row and clears prior multi-selection marks.
            self.marks.clear();
            self.marked_snapshots.clear();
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
            self.marked_snapshots.remove(k);
        }
        self.range_base_marks = None;
        self.retained_key = None;

        if view.rows.is_empty() {
            self.cursor_key = None;
            self.cursor_index = 0;
            return None;
        }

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

        let post_removal_index = |pre_idx: usize| -> usize {
            (0..pre_idx)
                .filter(|&i| !removed.contains(view.rows[i].key.as_str()))
                .count()
        };

        // If the cursor itself wasn't removed, stay on it with updated post-removal index.
        if !removed.contains(view.rows[anchor_idx].key.as_str()) {
            let stay = &view.rows[anchor_idx];
            self.cursor_key = Some(stay.key.clone());
            self.cursor_index = post_removal_index(anchor_idx);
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
            self.cursor_index = post_removal_index(ni);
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

    /// Retains the active visible cursor row (resolving initial row 0 OR a fallback
    /// row when the previous `cursor_key` was hidden by a new filter) so an in-place
    /// mutation keeps the acted-on row gently visible until the cursor moves.
    pub fn retain_cursor_for(&mut self, rows: &[ListRow], tags: &[FilterTagDef]) {
        if self.filter_text.trim().is_empty() {
            return;
        }
        if let Some(resolved) = self.cursor_key_resolved(rows, tags) {
            self.cursor_key = Some(resolved.clone());
            self.retained_key = Some(resolved);
        }
    }

    /// Retains a specific key (e.g. a thread mutated from its Preview/child panel)
    /// when a filter is active so it doesn't vanish abruptly before cursor movement.
    pub fn retain_key(&mut self, key: &str) {
        if !self.filter_text.trim().is_empty() {
            self.retained_key = Some(key.to_string());
        }
    }

    pub fn autocomplete_items(&self, tags: &[FilterTagDef]) -> Vec<AutocompleteItem> {
        compute_autocomplete_items(&self.filter_text, self.filter_focused, tags)
    }

    pub fn step_autocomplete(&mut self, delta: isize, tags: &[FilterTagDef]) -> bool {
        let items = self.autocomplete_items(tags);
        if items.is_empty() {
            return false;
        }
        let max_idx = (items.len() - 1) as isize;
        let next = (self.autocomplete_selected as isize)
            .saturating_add(delta)
            .clamp(0, max_idx) as usize;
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
        if let Some(prefix_start) = self.filter_text.len().checked_sub(pick.replacement_prefix.len())
            && self.filter_text.is_char_boundary(prefix_start)
        {
            self.filter_text.truncate(prefix_start);
            self.filter_text.push_str(&pick.insert_text);
            self.reset_after_filter_change();
            return true;
        }
        false
    }

    pub fn project(&self, rows: &[ListRow], tags: &[FilterTagDef]) -> ListViewModel {
        let parsed = parse_filter(&self.filter_text, tags, self.filter_focused);

        let mut visible: Vec<(&ListRow, bool)> = Vec::new();
        let mut hidden_marked: Vec<&ListRow> = Vec::new();

        for row in rows {
            let matches = if row.server_matched {
                true
            } else {
                parsed.terms.iter().all(|term| term.matches(row))
            };
            if matches {
                visible.push((row, false));
            } else if self.retained_key.as_deref() == Some(row.key.as_str()) {
                visible.push((row, true));
            } else if self.marks.contains(&row.key) {
                hidden_marked.push(row);
            }
        }

        // Include off-page / server-filtered-out marked rows from `marked_snapshots` for
        // server-paginated lists (`server_ordered`) so the Hidden Marks Band, `marked_count`,
        // and `Clear (N)` stay consistent across SQL pagination and server filter changes.
        for key in &self.marks {
            if !rows.iter().any(|r| r.key == *key)
                && let Some(snap) = self.marked_snapshots.get(key)
                && snap.server_ordered
            {
                hidden_marked.push(snap);
            }
        }

        let plain_terms: Vec<&str> = parsed
            .terms
            .iter()
            .filter_map(|t| match t {
                FilterTerm::Text(q) => Some(q.as_str()),
                _ => None,
            })
            .collect();
        if !plain_terms.is_empty()
            && !visible.iter().any(|(r, _)| r.server_matched || r.server_ordered)
        {
            visible.sort_by_cached_key(|(row, _)| plain_text_relevance(row, &plain_terms));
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
                title: sanitize_single_line(&r.title),
                subtitle: sanitize_single_line(&r.subtitle),
                meta: sanitize_single_line(&r.meta),
                badge: r
                    .badge
                    .as_ref()
                    .map(|(label, tone)| (sanitize_single_line(label), *tone)),
                unread: r.unread,
                starred: r.starred,
                checked: r.checked,
                cells: r.cells.iter().map(|c| sanitize_single_line(c)).collect(),
                cell_nulls: r.cell_nulls.clone(),
                target: r.target.clone(),
                is_cursor: resolved_cursor_idx == Some(idx),
                is_marked: self.marks.contains(&r.key),
                is_retained: *is_retained,
                section_header: r.section_header.as_deref().map(sanitize_single_line),
            })
            .collect();

        let projected_hidden: Vec<ProjectedRow> = hidden_marked
            .iter()
            .map(|r| ProjectedRow {
                key: r.key.clone(),
                title: sanitize_single_line(&r.title),
                subtitle: sanitize_single_line(&r.subtitle),
                meta: sanitize_single_line(&r.meta),
                badge: r
                    .badge
                    .as_ref()
                    .map(|(label, tone)| (sanitize_single_line(label), *tone)),
                unread: r.unread,
                starred: r.starred,
                checked: r.checked,
                cells: r.cells.iter().map(|c| sanitize_single_line(c)).collect(),
                cell_nulls: r.cell_nulls.clone(),
                target: r.target.clone(),
                is_cursor: false,
                is_marked: true,
                is_retained: false,
                section_header: None,
            })
            .collect();

        let live_marks = self.live_marked_count(rows);
        let autocomplete = self.autocomplete_items(tags);
        let ac_sel = self
            .autocomplete_selected
            .min(autocomplete.len().saturating_sub(1));

        ListViewModel {
            id: self.id.clone(),
            placeholder: self.placeholder.clone(),
            columns: self.columns.clone(),
            column_weights: Vec::new(),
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
                    TagKind::Bool | TagKind::Switch => format!("@{}", t.name),
                    TagKind::Valued { .. } | TagKind::Date => format!("@{}:", t.name),
                    TagKind::Numeric => format!("@{}>", t.name),
                })
                .collect(),
        }
    }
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

        ls.step_cursor(1, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 2);
        ls.step_cursor(1, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 3);

        ls.step_cursor(-1, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 2);
        assert!(!ls.marks.contains("r3"));

        ls.toggle_mark_cursor(&rows, &tags);
        assert!(!ls.marks.contains("r2"));
        assert!(ls.marks.contains("r1"));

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

        ls.select_by_key("r1", false, true, &rows, &tags);
        ls.select_by_key("r2", false, true, &rows, &tags);
        assert_eq!(ls.marks.len(), 2);

        ls.select_by_key("r3", false, false, &rows, &tags);
        assert_eq!(ls.marks.len(), 0);
        let vm = ls.project(&rows, &tags);
        assert_eq!(vm.rows.iter().filter(|r| r.is_cursor).count(), 1);
        assert!(vm.rows.iter().find(|r| r.key == "r3").unwrap().is_cursor);
        assert!(!vm.rows.iter().find(|r| r.key == "r1").unwrap().is_marked);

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
    fn ghost_marks_fall_back_to_cursor_in_action_target_keys() {
        let tags = sample_tags();
        let rows = sample_rows();
        let mut ls = ListState::new("test", "Filter...");

        ls.toggle_mark_key("deleted-ghost-key");
        assert_eq!(ls.live_marked_count(&rows), 0);
        let targets = ls.action_target_keys(&rows, &tags);
        assert_eq!(targets, vec!["r1".to_string()]);
    }

    #[test]
    fn retain_cursor_for_works_on_initial_row_before_movement() {
        let tags = sample_tags();
        let mut rows = sample_rows();
        let mut ls = ListState::new("test", "Filter...");
        ls.set_filter("@unread".into());

        // Cursor starts at row 0 with cursor_key == None
        ls.retain_cursor_for(&rows, &tags);
        // Simulate marking r1 as read
        rows[0].bool_tags.retain(|t| t != "unread");
        let vm = ls.project(&rows, &tags);
        assert!(vm.rows.iter().any(|r| r.key == "r1" && r.is_retained));
    }

    #[test]
    fn directional_advance_past_removed_updates_post_removal_index() {
        let tags = sample_tags();
        let rows = sample_rows(); // r1, r2, r3
        let mut ls = ListState::new("test", "Filter...");

        // Moving down to r2 -> archiving r2 advances DOWN to r3 (post-removal index = 1!)
        ls.step_cursor(1, false, &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r2"));
        assert_eq!(ls.last_move_dir, 1);
        ls.advance_past_removed(&["r2".into()], &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r3"));
        assert_eq!(ls.cursor_index, 1);

        // Moving up from r3 to r2 -> archiving r2 advances UP to r1
        ls.step_cursor(-1, false, &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r2"));
        assert_eq!(ls.last_move_dir, -1);
        ls.advance_past_removed(&["r2".into()], &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r1"));
        assert_eq!(ls.cursor_index, 0);

        // At top edge moving up -> archiving r1 falls back forward to r2
        ls.advance_past_removed(&["r1".into()], &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r2"));
        assert_eq!(ls.cursor_index, 0);

        // Removing every row clears cursor cleanly
        ls.advance_past_removed(&["r1".into(), "r2".into(), "r3".into()], &rows, &tags);
        assert_eq!(ls.cursor_key, None);
        assert_eq!(ls.cursor_index, 0);
    }

    #[test]
    fn push_and_pop_filter_match_set_filter_reset_parity() {
        let tags = sample_tags();
        let rows = sample_rows();
        let mut ls = ListState::new("test", "Filter...");
        ls.step_cursor(1, true, &rows, &tags);
        assert!(ls.range_anchor_key.is_some());

        ls.push_filter_str("v2");
        assert!(ls.range_anchor_key.is_none());
        assert_eq!(ls.cursor_index, 0);

        ls.step_cursor(1, true, &rows, &tags);
        ls.pop_filter_char();
        assert!(ls.range_anchor_key.is_none());
    }

    #[test]
    fn retain_cursor_for_resolves_hidden_stale_cursor_to_visible_fallback() {
        let tags = sample_tags();
        let rows = sample_rows(); // r1 (unread), r2 (read), r3 (unread)
        let mut ls = ListState::new("test", "Filter...");

        // Move cursor onto r2 (unstarred), then apply @starred so r2 is hidden and visible cursor falls back to r1
        ls.step_cursor(1, false, &rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r2"));
        ls.set_filter("@starred".to_string());

        ls.retain_cursor_for(&rows, &tags);
        assert_eq!(ls.cursor_key.as_deref(), Some("r1"));
        assert_eq!(ls.retained_key.as_deref(), Some("r1"));
    }

    #[test]
    fn generic_plain_text_ranking_prioritizes_title_and_fields_over_blob_and_preserves_ties() {
        let tags = sample_tags();
        let rows = vec![
            // Matches only in body/blob (listed first in source order)
            ListRow::new("blob_first", "Weekly Notes")
                .subtitle("Alice")
                .search_blob("We should check messages in the archive later"),
            // Matches in subtitle word boundary
            ListRow::new("sub_match", "Inbox Cleanup")
                .subtitle("Review messages from Q4"),
            // Matches in structured field_tag exactly
            ListRow::new("field_exact", "Thread Archive")
                .subtitle("Background sync")
                .with_field_tag("from", "messages")
                .search_blob("messages"),
            // Title word-boundary match (after underscore)
            ListRow::new("word_boundary", "mail_messages"),
            // Title prefix match
            ListRow::new("prefix", "messages_fts"),
            // Exact title match (listed last in source order!)
            ListRow::new("exact", "messages"),
            // Second blob match to verify stable source order within the same tier
            ListRow::new("blob_second", "Release Checklist")
                .subtitle("Bob")
                .search_blob("Verify messages delivery"),
        ];

        let mut ls = ListState::new("generic-rank", "Filter...");
        ls.set_filter("messages".into());
        let vm = ls.project(&rows, &tags);
        let keys: Vec<&str> = vm.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "exact",
                "prefix",
                "word_boundary",
                "field_exact",
                "sub_match",
                "blob_first",
                "blob_second",
            ]
        );
        // Cursor starts on the #1 ranked row ("exact")
        assert!(vm.rows[0].is_cursor);

        // Tag-only filters keep source order untouched (no plain-text re-ranking)
        ls.set_filter("@from:messages".into());
        let vm_tag = ls.project(&rows, &tags);
        assert_eq!(vm_tag.rows.len(), 1);
        assert_eq!(vm_tag.rows[0].key, "field_exact");

        // Server-matched rows preserve authoritative server ORDER BY untouched
        let server_rows: Vec<ListRow> = rows.into_iter().map(|r| r.server_matched(true)).collect();
        ls.set_filter("messages".into());
        let vm_srv = ls.project(&server_rows, &tags);
        assert_eq!(vm_srv.rows[0].key, "blob_first");
        assert_eq!(vm_srv.rows[5].key, "exact");
    }

    #[test]
    fn server_paginated_off_page_marks_persist_in_hidden_marked_band() {
        let tags = sample_tags();
        let page1 = vec![
            ListRow::new("pk:1", "Row One").server_ordered(true),
            ListRow::new("pk:2", "Row Two").server_ordered(true),
        ];
        let page2 = vec![ListRow::new("pk:3", "Row Three").server_ordered(true)];

        let mut ls = ListState::new("sql-page", "Filter...");
        ls.toggle_mark_cursor(&page1, &tags);
        assert_eq!(ls.live_marked_count(&page1), 1);

        // Moving to page 2 (or filtering to 0 rows) keeps pk:1 visible in hidden_marked and marked_count == 1!
        let vm_p2 = ls.project(&page2, &tags);
        assert_eq!(vm_p2.marked_count, 1);
        assert_eq!(vm_p2.hidden_marked.len(), 1);
        assert_eq!(vm_p2.hidden_marked[0].key, "pk:1");

        let vm_empty = ls.project(&[], &tags);
        assert_eq!(vm_empty.marked_count, 1);
        assert_eq!(vm_empty.hidden_marked.len(), 1);

        ls.clear_marks();
        let vm_cleared = ls.project(&page2, &tags);
        assert_eq!(vm_cleared.marked_count, 0);
        assert!(vm_cleared.hidden_marked.is_empty());
    }

    #[test]
    fn project_sanitizes_multiline_row_fields_to_single_line() {
        let tags = sample_tags();
        let rows = vec![
            ListRow::new("r1", "Translate\r\nDHL")
                .subtitle("Here's the DHL email in English:\n\n---\n\n**Subject:** Package\u{2028}arrived")
                .meta("Opus 5.5\n· 20:12")
                .badge("waiting\tapproval", crate::ui::Tone::Strong)
                .cells(vec!["col1\nline2".into(), "plain value".into()])
                .with_bool_tag("unread", true),
            ListRow::new("r2", "Hidden\nMarked")
                .subtitle("Line 1\n\nLine 2"),
        ];
        let mut ls = ListState::new("agents", "Filter...");
        ls.toggle_mark_key("r2");
        ls.set_filter("@unread".into());

        let vm = ls.project(&rows, &tags);
        assert_eq!(vm.rows.len(), 1);
        let r = &vm.rows[0];
        assert_eq!(r.title, "Translate DHL");
        assert_eq!(
            r.subtitle,
            "Here's the DHL email in English: --- **Subject:** Package arrived"
        );
        assert_eq!(r.meta, "Opus 5.5 · 20:12");
        assert_eq!(
            r.badge.as_ref().map(|(l, _)| l.as_str()),
            Some("waiting approval")
        );
        assert_eq!(r.cells, vec!["col1 line2", "plain value"]);

        assert_eq!(vm.hidden_marked.len(), 1);
        assert_eq!(vm.hidden_marked[0].title, "Hidden Marked");
        assert_eq!(vm.hidden_marked[0].subtitle, "Line 1 Line 2");
    }
}
