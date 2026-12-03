//! `ListView` filter/autocomplete lifecycle, selection, marks, panel actions,
//! shortcuts, local undo dispatch, and isolated clipboard effects.

use crate::apps::{ActionEffect, PanelState};
use crate::effects::Effect;
use crate::panel::PanelId;

use super::ShellState;

impl ShellState {
    pub fn blur_all_list_filters(&mut self, except: Option<PanelId>) -> bool {
        let mut blurred = false;
        for (&pid, panel) in &mut self.panels {
            if Some(pid) != except
                && let Some(ls) = panel.list_state_mut()
                && ls.filter_focused
            {
                ls.blur_filter();
                blurred = true;
            }
        }
        blurred
    }

    pub fn blur_list_filter(&mut self, panel_id: PanelId) -> bool {
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
            && ls.filter_focused
        {
            ls.blur_filter();
            return true;
        }
        false
    }

    pub fn is_focused_filter_active(&self) -> bool {
        self.focused_panel_id()
            .and_then(|pid| self.panels.get(&pid))
            .is_some_and(|p| p.is_filter_focused())
    }

    pub fn focus_list_filter(&mut self, panel_id: PanelId) -> bool {
        self.focus_panel(panel_id);
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.focus_filter();
            return true;
        }
        false
    }

    pub fn blur_focused_list_filter(&mut self) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        self.blur_list_filter(pid)
    }

    pub fn list_filter_type(&mut self, text: &str) {
        if let Some(pid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&pid)
            && let Some(ls) = p.list_state_mut()
        {
            ls.push_filter_str(text);
        }
    }

    pub fn list_filter_backspace(&mut self) {
        if let Some(pid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&pid)
            && let Some(ls) = p.list_state_mut()
        {
            ls.pop_filter_char();
        }
    }

    pub fn set_list_filter_text(&mut self, panel_id: PanelId, text: String) {
        self.focus_panel(panel_id);
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.set_filter(text);
            ls.filter_focused = true;
        }
    }

    pub fn list_filter_clear(&mut self, panel_id: PanelId) {
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.clear_filter();
            ls.blur_filter();
        }
    }

    pub fn list_filter_insert_tag(&mut self, panel_id: PanelId, tag: &str) {
        self.focus_panel(panel_id);
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.focus_filter();
            if !ls.filter_text.is_empty() && !ls.filter_text.ends_with(' ') {
                ls.push_filter_str(" ");
            }
            ls.push_filter_str(tag);
            if !tag.ends_with(':') {
                ls.push_filter_str(" ");
            }
        }
    }

    pub fn list_autocomplete_step(&mut self, delta: isize) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        let tags = self
            .panels
            .get(&pid)
            .and_then(|p| p.list_source(&self.store, &self.effects))
            .map(|(_, tags)| tags)
            .unwrap_or_default();
        self.panels
            .get_mut(&pid)
            .and_then(|p| p.list_state_mut())
            .is_some_and(|ls| ls.step_autocomplete(delta, &tags))
    }

    pub fn list_autocomplete_accept(&mut self, panel_id: PanelId, index: Option<usize>) -> bool {
        let tags = self
            .panels
            .get(&panel_id)
            .and_then(|p| p.list_source(&self.store, &self.effects))
            .map(|(_, tags)| tags)
            .unwrap_or_default();
        self.panels
            .get_mut(&panel_id)
            .and_then(|p| p.list_state_mut())
            .is_some_and(|ls| ls.accept_autocomplete(index, &tags))
    }

    pub fn move_focused_selection(&mut self, delta: isize, extend_marks: bool) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        let in_sidebar = self.is_focus_in_sidebar();
        let target = {
            let store = &self.store;
            let effects = &self.effects;
            self.panels
                .get_mut(&pid)
                .and_then(|p| p.move_selection(delta, extend_marks, store, effects))
        };
        // In Main stage, walking a list automatically previews the selected item.
        // In Sidebar (1 panel at a time), walking moves cursor without replacing the list;
        // pressing Enter or clicking opens the child in-place inside the sidebar.
        if !in_sidebar
            && let Some(target) = target
        {
            self.open_child_from(pid, target, true);
        }
    }

    pub fn click_listview_row(
        &mut self,
        panel_id: PanelId,
        row_key: &str,
        shift_range: bool,
        cmd_toggle: bool,
        open_focused: bool,
    ) {
        self.blur_all_list_filters(None);
        self.focus_panel(panel_id);
        let in_sidebar = self.is_focus_in_sidebar();
        let target = {
            let store = &self.store;
            let effects = &self.effects;
            self.panels
                .get_mut(&panel_id)
                .and_then(|p| p.select_list_key(row_key, shift_range, cmd_toggle, store, effects))
        };
        if cmd_toggle || shift_range {
            return;
        }
        if let Some(target) = target {
            if in_sidebar {
                self.open_child_from(panel_id, target, false);
            } else {
                self.open_child_from(panel_id, target, !open_focused);
            }
        } else if open_focused {
            self.run_panel_action(panel_id, "milestone.toggle_task");
        }
    }

    pub fn toggle_listview_mark_key(&mut self, panel_id: PanelId, row_key: &str) {
        self.blur_all_list_filters(None);
        self.focus_panel(panel_id);
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.toggle_mark_key(row_key);
        }
    }

    /// Spacebar: toggles mark on cursor row (marks if unmarked, unmarks if already marked).
    pub fn trigger_space_action(&mut self) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        if let Some((rows, tags)) = self
            .panels
            .get(&pid)
            .and_then(|p| p.list_source(&self.store, &self.effects))
            && let Some(ls) = self.panels.get_mut(&pid).and_then(|p| p.list_state_mut())
        {
            ls.toggle_mark_cursor(&rows, &tags);
        }
    }

    /// `Cmd+A` in a ListView: toggles mark-all / deselect-all on matching rows.
    pub fn toggle_mark_all_in_focused_list(&mut self) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        if let Some((rows, tags)) = self
            .panels
            .get(&pid)
            .and_then(|p| p.list_source(&self.store, &self.effects))
            && let Some(ls) = self.panels.get_mut(&pid).and_then(|p| p.list_state_mut())
        {
            ls.toggle_mark_all_matching(&rows, &tags);
            return true;
        }
        false
    }

    pub fn clear_marks_in_list(&mut self, panel_id: PanelId) -> bool {
        if let Some(ls) = self
            .panels
            .get_mut(&panel_id)
            .and_then(|p| p.list_state_mut())
            && ls.has_marks()
        {
            ls.clear_marks();
            return true;
        }
        false
    }

    pub fn clear_marks_in_focused_list(&mut self) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        self.clear_marks_in_list(pid)
    }

    pub fn trigger_primary_open(&mut self) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        let is_list_panel = self
            .panels
            .get(&pid)
            .is_some_and(|p| p.list_state().is_some());
        let target = self
            .panels
            .get(&pid)
            .and_then(|p| p.current_selection_target(&self.store, &self.effects));

        // Only promote an existing Preview if it matches the list's current cursor target
        // (or if this panel is NOT a list panel, e.g. a Meta panel that spawned a preview).
        // When a list is filtered to 0 matches (`target == None`), never promote a stale preview.
        if let Some(prev_id) = self.preview_panel_id() {
            let preview_matches = match (&target, self.panels.get(&prev_id)) {
                (Some(t), Some(inst)) => inst.key.kind == t.kind && inst.key.arg == t.arg,
                (None, _) => !is_list_panel,
                _ => false,
            };
            if preview_matches && self.promote_preview() {
                return;
            }
        }

        if let Some(target) = target {
            self.open_child_from(pid, target, false);
        } else {
            // Checkable task list: Enter toggles completion.
            self.run_panel_action(pid, "milestone.toggle_task");
        }
    }

    pub fn run_panel_action(&mut self, panel_id: PanelId, action_id: &str) {
        if action_id == "list.filter" {
            self.focus_list_filter(panel_id);
            return;
        }

        // Snapshot parent list rows BEFORE mutating store so child-side archive/delete actions
        // (e.g. `thread.archive`) can advance the parent list & preview in `last_move_dir`.
        let parent_id = self.parent_panel_of(panel_id);
        let parent_list_before = parent_id.and_then(|pid| {
            self.panels
                .get(&pid)
                .and_then(|p| p.list_source(&self.store, &self.effects))
        });
        let was_focused = self.focused_panel_id() == Some(panel_id);

        let outcome = if let Some(panel) = self.panels.get_mut(&panel_id) {
            panel.execute_action(action_id, &mut self.store, &self.effects)
        } else {
            return;
        };

        for eff in outcome.emitted {
            self.effects.push(eff);
        }

        match outcome.effect_action {
            ActionEffect::None => {}
            ActionEffect::OpenChild { target, preview } => {
                self.open_child_from(panel_id, target, preview);
            }
            ActionEffect::AdvancePreview(next_target) => {
                let in_main = self
                    .locate_panel(panel_id)
                    .is_some_and(|(_, side, _)| side.is_none());
                if let Some((child_id, _)) = self.child_panel_of(panel_id) {
                    // Never clobber an active draft composer when archiving threads from Inbox.
                    let is_draft = matches!(
                        self.panels.get(&child_id).map(|p| &p.state),
                        Some(PanelState::MailDraft { .. })
                    );
                    if !is_draft {
                        if let Some(target) = next_target {
                            if in_main {
                                self.open_child_from(panel_id, target, true);
                            } else {
                                // In Sidebar, close stale archived/deleted child rather than leaving it attached.
                                self.close_panel(child_id);
                            }
                        } else {
                            self.close_panel(child_id);
                        }
                    }
                }
            }
            ActionEffect::ItemRemoved { key } => {
                if let (Some(pid), Some((rows_before, tags))) = (parent_id, parent_list_before) {
                    let next_target = self
                        .panels
                        .get_mut(&pid)
                        .and_then(|p| p.list_state_mut())
                        .and_then(|ls| ls.advance_past_removed(&[key], &rows_before, &tags));
                    if let Some(target) = next_target {
                        self.open_child_from(pid, target, !was_focused);
                    } else {
                        self.close_panel(panel_id);
                    }
                } else {
                    self.close_panel(panel_id);
                }
            }
            ActionEffect::ItemMutated { key } => {
                if let Some(pid) = parent_id
                    && let Some(ls) = self
                        .panels
                        .get_mut(&pid)
                        .and_then(|p| p.list_state_mut())
                {
                    ls.retain_key(&key);
                }
            }
            ActionEffect::RetryEffect(eid) => {
                if self.effects.retry(eid).is_some() {
                    self.global_alerts
                        .retain(|a| a.related_effect_id != Some(eid));
                }
            }
            ActionEffect::RetryAllFailedEffects => {
                if self.effects.retry_all_failed() > 0 {
                    self.global_alerts
                        .retain(|a| a.related_effect_id.is_none());
                }
            }
            ActionEffect::SimulateSyncError => {
                self.simulate_sync_error();
            }
        }
    }

    pub fn run_focused_shortcut(&mut self, key: &str, shift: bool) -> bool {
        if shift {
            if let Some(prev_id) = self.preview_panel_id()
                && let Some(view) = self.panel_view(prev_id)
            {
                let wanted = format!("⇧{}", key.to_uppercase());
                if let Some(act) = view
                    .actions
                    .iter()
                    .find(|a| a.enabled && a.preview_shortcut.as_deref() == Some(wanted.as_str()))
                {
                    let aid = act.id.clone();
                    self.run_panel_action(prev_id, &aid);
                    return true;
                }
            }
            return false;
        }

        if let Some(fid) = self.focused_panel_id()
            && let Some(view) = self.panel_view(fid)
            && let Some(act) = view
                .actions
                .iter()
                .find(|a| a.enabled && a.shortcut.as_deref() == Some(key))
        {
            let aid = act.id.clone();
            self.run_panel_action(fid, &aid);
            return true;
        }
        false
    }

    // -------------------------------------------------------------------------
    // Local Panel Undo / Redo & Isolated Clipboard Effects
    // -------------------------------------------------------------------------

    pub fn dispatch_local_undo(&mut self) {
        if let Some(fid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&fid)
        {
            p.local_undo();
        }
    }

    pub fn dispatch_local_redo(&mut self) {
        if let Some(fid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&fid)
        {
            p.local_redo();
        }
    }

    pub fn edit_focused_text(&mut self, next: String) {
        if let Some(fid) = self.focused_panel_id()
            && let Some(p) = self.panels.get_mut(&fid)
        {
            p.set_editor_text(next);
        }
    }

    /// Atomically focuses `panel_id` (if present) and commits editor text in one transition.
    pub fn edit_panel_text(&mut self, panel_id: PanelId, next: String) -> bool {
        if self.locate_panel(panel_id).is_none() {
            return false;
        }
        if self.focused_panel_id() != Some(panel_id) {
            self.focus_panel(panel_id);
        }
        self.panels
            .get_mut(&panel_id)
            .is_some_and(|p| p.set_editor_text(next))
    }

    pub fn copy_focused_context_effect(&mut self) {
        if let Some(ctx) = self.focused_context() {
            let md = ctx.to_markdown();
            self.effects.push(Effect::CopyToClipboard {
                label: format!("Context: {}", ctx.title),
                text: md,
            });
        }
    }

    pub fn emit_copy_text(&mut self, text: String) {
        let len = text.chars().count();
        self.effects.push(Effect::CopyToClipboard {
            label: format!("{} chars", len),
            text,
        });
    }
}
