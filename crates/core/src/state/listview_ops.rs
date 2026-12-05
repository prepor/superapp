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
            if Some(pid) != except && panel.blur_all_filters() {
                blurred = true;
            }
        }
        blurred
    }

    pub fn blur_list_filter(&mut self, panel_id: PanelId) -> bool {
        self.panels
            .get_mut(&panel_id)
            .is_some_and(|p| p.blur_all_filters())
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
        if let Some(pid) = self.focused_panel_id() {
            self.clear_notes_list_delete_confirms(pid);
            if let Some(p) = self.panels.get_mut(&pid)
                && let Some(ls) = p.list_state_mut()
            {
                ls.push_filter_str(text);
            }
            self.request_sql_live_filter_if_needed(pid);
            self.request_notes_search_if_needed(pid);
            self.request_rss_live_filter_if_needed(pid);
        }
    }

    pub fn list_filter_backspace(&mut self) {
        if let Some(pid) = self.focused_panel_id() {
            if let Some(p) = self.panels.get_mut(&pid)
                && let Some(ls) = p.list_state_mut()
            {
                ls.pop_filter_char();
            }
            self.request_sql_live_filter_if_needed(pid);
            self.request_notes_search_if_needed(pid);
            self.request_rss_live_filter_if_needed(pid);
        }
    }

    pub fn set_list_filter_text(&mut self, panel_id: PanelId, text: String) {
        self.focus_panel(panel_id);
        self.clear_notes_list_delete_confirms(panel_id);
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.set_filter(text);
            ls.filter_focused = true;
        }
        self.request_sql_live_filter_if_needed(panel_id);
        self.request_notes_search_if_needed(panel_id);
        self.request_rss_live_filter_if_needed(panel_id);
    }

    pub fn list_filter_clear(&mut self, panel_id: PanelId) {
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.clear_filter();
            ls.blur_filter();
        }
        self.request_sql_live_filter_if_needed(panel_id);
        self.request_notes_search_if_needed(panel_id);
        self.request_rss_live_filter_if_needed(panel_id);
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
        self.request_sql_live_filter_if_needed(panel_id);
        self.request_notes_search_if_needed(panel_id);
        self.request_rss_live_filter_if_needed(panel_id);
    }

    pub fn list_autocomplete_step(&mut self, delta: isize) -> bool {
        let Some(pid) = self.focused_panel_id() else {
            return false;
        };
        let tags = self
            .panels
            .get(&pid)
            .and_then(|p| p.list_source(&self.store, &self.effects, &self.history))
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
            .and_then(|p| p.list_source(&self.store, &self.effects, &self.history))
            .map(|(_, tags)| tags)
            .unwrap_or_default();
        let accepted = self
            .panels
            .get_mut(&panel_id)
            .and_then(|p| p.list_state_mut())
            .is_some_and(|ls| ls.accept_autocomplete(index, &tags));
        if accepted {
            self.request_sql_live_filter_if_needed(panel_id);
            self.request_notes_search_if_needed(panel_id);
            self.request_rss_live_filter_if_needed(panel_id);
        }
        accepted
    }

    pub fn move_focused_selection(&mut self, delta: isize, extend_marks: bool) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        self.clear_notes_list_delete_confirms(pid);
        let in_sidebar = self.is_focus_in_sidebar();
        let target = {
            let store = &self.store;
            let effects = &self.effects;
            let history = &self.history;
            self.panels
                .get_mut(&pid)
                .and_then(|p| p.move_selection(delta, extend_marks, store, effects, history))
        };
        // In Main stage, walking a list automatically previews the selected item and
        // immediately marks focused mail threads Read optimistically (except Shift-extend multi-select).
        // In Sidebar (1 panel at a time), walking moves cursor without replacing the list;
        // pressing Enter or clicking opens the child in-place inside the sidebar.
        if !in_sidebar
            && let Some(target) = target
        {
            let mail_tid = (target.kind == "mail.thread").then(|| target.arg.clone());
            let rss_aid = (target.kind == "rss.article").then(|| target.arg.clone());
            if let Some(ref tid) = mail_tid {
                self.note_active_thread_changed(tid);
            }
            if let Some(ref aid) = rss_aid {
                self.note_active_rss_article_changed(aid);
            }
            self.open_child_from(pid, target, true);
            if !extend_marks
                && !self.is_fullscreen()
                && let Some(ref tid) = mail_tid
            {
                self.mark_thread_read(tid);
            }
            // RSS keyboard-walk preview defers mark-seen to the 650ms smart dwell timer so rapid
            // arrow stepping never wipes unread articles; arm dwell when user has interacted.
            if !extend_marks
                && !self.is_fullscreen()
                && rss_aid.is_some()
                && self.has_user_interacted
            {
                let now = self.last_clock_ms;
                self.schedule_rss_auto_read_dwell(now);
            }
        }
        if matches!(
            self.panels.get(&pid).map(|p| &p.state),
            Some(PanelState::CustomPanel { .. })
        ) {
            self.emit_custom_panel_list_select(pid);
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
        self.click_listview_row_in_list(
            panel_id,
            None,
            None,
            row_key,
            shift_range,
            cmd_toggle,
            open_focused,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn click_listview_row_in_list(
        &mut self,
        panel_id: PanelId,
        list_id: Option<&str>,
        expected_generation: Option<u64>,
        row_key: &str,
        shift_range: bool,
        cmd_toggle: bool,
        open_focused: bool,
    ) {
        let is_custom = matches!(
            self.panels.get(&panel_id).map(|p| &p.state),
            Some(PanelState::CustomPanel { .. })
        );
        if is_custom {
            if let Some(exp_gen) = expected_generation {
                let live_gen = self
                    .store
                    .custom_snapshots
                    .get(&panel_id.0)
                    .map(|s| s.generation)
                    .unwrap_or(0);
                if exp_gen == 0 || live_gen != exp_gen {
                    return;
                }
            }
            if let Some(lid) = list_id
                && !self.activate_custom_panel_list(panel_id, lid, expected_generation)
            {
                return;
            }
        }
        self.blur_all_list_filters(None);
        self.focus_panel_internal(panel_id, true, cmd_toggle || shift_range);
        self.clear_notes_list_delete_confirms(panel_id);
        let in_sidebar = self.is_focus_in_sidebar();
        let target = {
            let store = &self.store;
            let effects = &self.effects;
            let history = &self.history;
            self.panels.get_mut(&panel_id).and_then(|p| {
                p.select_list_key(row_key, shift_range, cmd_toggle, store, effects, history)
            })
        };
        if cmd_toggle || shift_range {
            return;
        }
        if let Some(target) = target {
            let mail_tid = (target.kind == "mail.thread").then(|| target.arg.clone());
            let rss_aid = (target.kind == "rss.article").then(|| target.arg.clone());
            if let Some(ref tid) = mail_tid {
                self.note_active_thread_changed(tid);
            }
            if let Some(ref aid) = rss_aid {
                self.note_active_rss_article_changed(aid);
            }
            if in_sidebar {
                self.open_child_from(panel_id, target, false);
            } else {
                self.open_child_from(panel_id, target, !open_focused);
            }
            if !self.is_fullscreen()
                && let Some(ref tid) = mail_tid
            {
                self.mark_thread_read(tid);
            }
            if (!self.is_fullscreen() || open_focused || in_sidebar)
                && let Some(ref aid) = rss_aid
            {
                self.mark_rss_article_seen(aid);
            }
        } else {
            let panel_state = self.panels.get(&panel_id).map(|p| &p.state);
            let is_custom = matches!(panel_state, Some(PanelState::CustomPanel { .. }));
            let is_history = matches!(panel_state, Some(PanelState::NavHistoryLog { .. }));
            let is_rss_add_feed = matches!(panel_state, Some(PanelState::RssAddFeed { .. }));
            if is_rss_add_feed {
                self.run_panel_action(panel_id, "rss.add_feed.pick");
                return;
            }
            if is_custom {
                // Verify the clicked `row_key` actually exists in the active list's current
                // visible projection and became the resolved cursor (rejecting queued clicks on
                // rows removed from the snapshot even if raw `cursor_key` still held that key).
                let valid_visible_click = self.panels.get(&panel_id).is_some_and(|p| {
                    let Some(ls) = p.list_state() else {
                        return false;
                    };
                    let Some((rows, tags)) = p.list_source(&self.store, &self.effects, &self.history)
                    else {
                        return false;
                    };
                    let view = ls.project(&rows, &tags);
                    view.rows
                        .iter()
                        .any(|r| r.key == row_key && r.is_cursor)
                });
                if !valid_visible_click {
                    return;
                }
                self.emit_custom_panel_list_select(panel_id);
            }
            if open_focused {
                if is_custom {
                    self.run_panel_action(panel_id, "list.open");
                } else if is_history {
                    self.run_panel_action(panel_id, "history.jump");
                } else {
                    self.run_panel_action(panel_id, "milestone.toggle_task");
                }
            }
        }
    }

    pub fn toggle_listview_mark_key(&mut self, panel_id: PanelId, row_key: &str) {
        self.blur_all_list_filters(None);
        self.focus_panel(panel_id);
        self.clear_notes_list_delete_confirms(panel_id);
        let rows = self
            .panels
            .get(&panel_id)
            .and_then(|p| p.list_source(&self.store, &self.effects, &self.history))
            .map(|(r, _)| r)
            .unwrap_or_default();
        if let Some(p) = self.panels.get_mut(&panel_id)
            && let Some(ls) = p.list_state_mut()
        {
            ls.toggle_mark_key_in_rows(row_key, &rows);
        }
    }

    /// Spacebar: toggles mark on cursor row (marks if unmarked, unmarks if already marked).
    pub fn trigger_space_action(&mut self) {
        let Some(pid) = self.focused_panel_id() else {
            return;
        };
        self.clear_notes_list_delete_confirms(pid);
        if let Some((rows, tags)) = self
            .panels
            .get(&pid)
            .and_then(|p| p.list_source(&self.store, &self.effects, &self.history))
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
        self.clear_notes_list_delete_confirms(pid);
        if let Some((rows, tags)) = self
            .panels
            .get(&pid)
            .and_then(|p| p.list_source(&self.store, &self.effects, &self.history))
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
            .and_then(|p| p.current_selection_target(&self.store, &self.effects, &self.history));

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
                if let Some(t) = target.as_ref()
                    && t.kind == "rss.article"
                {
                    self.mark_rss_article_seen(&t.arg);
                }
                return;
            }
        }

        if let Some(target) = target {
            let rss_aid = (target.kind == "rss.article").then(|| target.arg.clone());
            if let Some(ref aid) = rss_aid {
                self.note_active_rss_article_changed(aid);
            }
            self.open_child_from(pid, target, false);
            if let Some(ref aid) = rss_aid {
                self.mark_rss_article_seen(aid);
            }
        } else if matches!(
            self.panels.get(&pid).map(|p| &p.state),
            Some(PanelState::RssAddFeed { choices, .. }) if !choices.is_empty()
        ) {
            self.run_panel_action(pid, "rss.add_feed.pick");
        } else if matches!(
            self.panels.get(&pid).map(|p| &p.state),
            Some(PanelState::RssAddFeed { .. })
        ) {
            self.run_panel_action(pid, "rss.add_feed.submit");
        } else if matches!(
            self.panels.get(&pid).map(|p| &p.state),
            Some(PanelState::RssImport { .. })
        ) {
            self.run_panel_action(pid, "rss.import.submit");
        } else if matches!(
            self.panels.get(&pid).map(|p| &p.state),
            Some(PanelState::CustomPanel { .. })
        ) {
            self.run_panel_action(pid, "list.open");
        } else if matches!(
            self.panels.get(&pid).map(|p| &p.state),
            Some(PanelState::CustomPanelDetail { .. })
        ) {
            self.run_panel_action(pid, "custom_panel.open_live");
        } else if matches!(
            self.panels.get(&pid).map(|p| &p.state),
            Some(PanelState::NavHistoryLog { .. })
        ) {
            self.run_panel_action(pid, "history.jump");
        } else if !is_list_panel && self.run_focused_shortcut("⏎", false) {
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
        if action_id == "agent.send" {
            self.send_agent_composer(panel_id);
            return;
        }
        if action_id == "agent.add_context" {
            self.toggle_composer_picker(panel_id, None);
            return;
        }
        if action_id == "files.pick_choose" {
            self.files_pick_choose(panel_id);
            return;
        }
        if action_id == "files.media_toggle" {
            self.files_toggle_media_play(panel_id);
            return;
        }
        if action_id == "draft.attach"
            && matches!(
                self.panels.get(&panel_id).map(|p| &p.state),
                Some(PanelState::MailDraft {
                    sent: false,
                    restore_state: crate::apps::DraftRestoreState::Ready,
                    ..
                })
            )
        {
            self.open_files_picker(panel_id);
            return;
        }
        if action_id == "draft.attach_clipboard" {
            self.files_attach_clipboard_to_draft(panel_id);
            return;
        }
        // Preserve the panel's original pre-fullscreen width while maximized so exiting
        // Fullscreen always restores its exact saved width.
        if (action_id == "width.narrow" || action_id == "width.widen")
            && self.active_fullscreen_panel() == Some(panel_id)
        {
            return;
        }

        // If `Run Panel` is triggered from `custom.panel_detail` that was opened via `Code`
        // directly from the already-open live `custom.<slug>` parent, focus that parent cleanly
        // instead of spawning a duplicate live instance beside it.
        if action_id == "custom_panel.open_live"
            && let Some(PanelState::CustomPanelDetail { slug }) =
                self.panels.get(&panel_id).map(|p| &p.state)
            && let Some(parent) = self.parent_panel_of(panel_id)
            && let Some(parent_inst) = self.panels.get(&parent)
            && parent_inst.key.kind == crate::custom_panel_model::custom_panel_kind(slug)
            && parent_inst.key.arg.is_empty()
        {
            self.fullscreen_panel = None;
            self.focus_panel(parent);
            return;
        }

        // Notes creation, conflict resolution, & panel-local Undo/Redo (must run through ShellState).
        if action_id == "notes.new" {
            let _ = self.create_and_open_note_from(Some(panel_id));
            return;
        }
        if matches!(
            action_id,
            "notes.conflict_keep_mine" | "notes.conflict_take_remote"
        ) {
            self.resolve_note_conflict(panel_id, action_id == "notes.conflict_keep_mine");
            return;
        }
        if matches!(action_id, "draft.undo" | "draft.redo")
            && matches!(
                self.panels.get(&panel_id).map(|p| &p.state),
                Some(PanelState::NotesEditor { .. })
            )
        {
            self.commit_note_undo_or_redo(panel_id, action_id == "draft.redo");
            return;
        }

        // Snapshot parent list rows BEFORE mutating store so child-side archive/delete actions
        // (e.g. `thread.archive`) can advance the parent list & preview in `last_move_dir`.
        let parent_id = self.parent_panel_of(panel_id);
        let parent_list_before = parent_id.and_then(|pid| {
            self.panels
                .get(&pid)
                .and_then(|p| p.list_source(&self.store, &self.effects, &self.history))
        });
        let was_focused = self.focused_panel_id() == Some(panel_id);

        // Preserve non-last expanded messages before manual Mark Read (`m`) clears `m.unread`.
        if self.store.mail_live_mode {
            if action_id == "thread.toggle_read" {
                if let Some(PanelState::MailThread { thread_id, .. }) =
                    self.panels.get(&panel_id).map(|p| &p.state)
                {
                    let tid = thread_id.clone();
                    if self.is_thread_unread(&tid) {
                        self.preserve_unread_expanded_from_store(&tid);
                    }
                }
            } else if action_id == "inbox.batch_read"
                && let Some((rows, tags)) = self
                    .panels
                    .get(&panel_id)
                    .and_then(|p| p.list_source(&self.store, &self.effects, &self.history))
                && let Some(ls) = self.panels.get(&panel_id).and_then(|p| p.list_state())
            {
                let targets = ls.action_target_keys(&rows, &tags);
                let any_unread = self
                    .store
                    .mail
                    .threads
                    .iter()
                    .any(|t| targets.contains(&t.id) && t.unread);
                if any_unread {
                    for tid in targets {
                        self.preserve_unread_expanded_from_store(&tid);
                    }
                }
            }
        }

        let eff_w = self.effective_panel_width_units(panel_id);
        let outcome = if let Some(panel) = self.panels.get_mut(&panel_id) {
            panel.execute_action_with_width(
                action_id,
                &mut self.store,
                &self.effects,
                &self.history,
                eff_w,
            )
        } else {
            return;
        };

        // When a preview-child shortcut (e.g. `⇧R` Rename or `⇧D` ConfirmDelete on Android)
        // opens an inline PathBar prompt on a non-focused child, promote/focus it immediately so
        // typing and Enter target that child rather than the parent directory list.
        if !was_focused
            && matches!(
                self.panels.get(&panel_id).map(|p| &p.state),
                Some(PanelState::FilesCard {
                    path_bar: crate::files_model::PathBarMode::Rename { .. }
                        | crate::files_model::PathBarMode::ConfirmDelete { .. },
                    ..
                }) | Some(PanelState::FilesDir {
                    path_bar: crate::files_model::PathBarMode::Rename { .. }
                        | crate::files_model::PathBarMode::ConfirmDelete { .. },
                    ..
                })
            )
        {
            self.focus_panel(panel_id);
        }

        let mut discarded_draft_ids: Vec<String> = Vec::new();
        let mut trashed_note_ids: Vec<String> = Vec::new();
        let mut perm_deleted_note_ids: Vec<String> = Vec::new();
        let mut emptied_notes_trash = false;
        for eff in outcome.emitted {
            if matches!(
                eff,
                Effect::SqlLoadTablePage { .. }
                    | Effect::SqlLoadRowDetail { .. }
                    | Effect::NotesFlush { .. }
                    | Effect::NotesLoad { .. }
                    | Effect::NotesSaveBody { .. }
                    | Effect::NotesSearch { .. }
                    | Effect::RssQueryArticles { .. }
                    | Effect::RssLoadArticle { .. }
            ) {
                self.effects.push_ephemeral(eff);
                continue;
            }
            let is_notes_structural = matches!(
                eff,
                Effect::NotesTrash { .. }
                    | Effect::NotesRestore { .. }
                    | Effect::NotesPermanentDelete { .. }
                    | Effect::NotesEmptyTrash { .. }
            );
            if let Effect::NotesTrash { ref note_ids } = eff {
                trashed_note_ids.extend(note_ids.iter().cloned());
            } else if let Effect::NotesPermanentDelete { ref note_ids } = eff {
                perm_deleted_note_ids.extend(note_ids.iter().cloned());
            } else if let Effect::NotesEmptyTrash { ref note_ids } = eff {
                perm_deleted_note_ids.extend(note_ids.iter().cloned());
                emptied_notes_trash = true;
            }
            let rss_unsub_ids = match &eff {
                Effect::RssSetFeedsSubscribed {
                    feed_ids,
                    subscribed: false,
                } if !feed_ids.is_empty() => Some(feed_ids.clone()),
                _ => None,
            };
            let opt_unread = match &eff {
                Effect::MailSetFlags {
                    thread_ids,
                    unread: Some(u),
                    ..
                } => Some((thread_ids.clone(), *u)),
                _ => None,
            };
            let opt_folder = match &eff {
                Effect::MailMoveFolder {
                    thread_ids, folder, ..
                } => Some((thread_ids.clone(), *folder)),
                _ => None,
            };
            let opt_deleted = match &eff {
                Effect::MailPermanentDelete { thread_ids, .. } => Some(thread_ids.clone()),
                _ => None,
            };
            let opt_discard_draft = match &eff {
                Effect::MailDiscardDraft {
                    draft_id,
                    remote_draft_id,
                    ..
                } => Some((draft_id.clone(), remote_draft_id.clone())),
                _ => None,
            };
            let opt_save_draft = match &eff {
                Effect::MailSaveDraft { draft } => Some((**draft).clone()),
                _ => None,
            };
            let opt_queue_send = match &eff {
                Effect::MailQueueSend { draft, .. } => Some((**draft).clone()),
                _ => None,
            };
            let eid = self.effects.push(eff);
            if is_notes_structural && self.store.notes_live_mode {
                self.store.notes_in_flight_mutations.insert(eid);
            }
            if let Some((tids, u)) = opt_unread {
                for tid in tids {
                    self.optimistic_unread.insert(tid, (u, eid));
                }
            }
            if let Some((tids, f)) = opt_folder {
                for tid in tids {
                    self.optimistic_folder.insert(tid, (f, eid));
                }
            }
            if let Some(tids) = opt_deleted {
                for tid in tids {
                    self.optimistic_deleted.insert(tid, eid);
                }
            }
            if let Some((did, rdid)) = opt_discard_draft {
                discarded_draft_ids.push(did.clone());
                self.optimistic_saved_drafts.remove(&did);
                self.optimistic_discarded_drafts.insert(did, (rdid, eid));
            }
            if let Some(draft) = opt_save_draft {
                self.record_optimistic_saved_draft(draft, eid);
            }
            if let Some(draft) = opt_queue_send {
                self.optimistic_saved_drafts.remove(&draft.id);
                self.upsert_store_draft(draft);
            }
            if let Some(feed_ids) = rss_unsub_ids {
                let n = feed_ids.len();
                let noun = if n == 1 { "feed" } else { "feeds" };
                let now_ms = self.last_clock_ms;
                self.push_rss_undo_alert(
                    format!("Unsubscribed from {n} {noun}"),
                    super::GlobalAlertAction::UndoRssUnsubscribe { feed_ids },
                    now_ms,
                );
            }
        }
        // Close any *other* open `MailDraft` panels editing a draft that was just discarded
        // (e.g. discarded from its parent Thread or from the Drafts folder), clearing `dirty`
        // first so `close_panel` never fires a trailing `MailSaveDraft`.
        if !discarded_draft_ids.is_empty() {
            let stale_draft_pids: Vec<PanelId> = self
                .panels
                .iter()
                .filter_map(|(&pid, p)| {
                    if pid != panel_id
                        && let PanelState::MailDraft { draft, .. } = &p.state
                        && discarded_draft_ids.contains(&draft.id)
                    {
                        Some(pid)
                    } else {
                        None
                    }
                })
                .collect();
            for stale_pid in stale_draft_pids {
                if let Some(p) = self.panels.get_mut(&stale_pid)
                    && let PanelState::MailDraft { dirty, sent, .. } = &mut p.state
                {
                    *dirty = false;
                    *sent = true;
                }
                self.close_panel_preserving_terminals(stale_pid);
            }
        }

        if !trashed_note_ids.is_empty() {
            self.push_notes_trash_undo_alert(trashed_note_ids.clone());
            // Keep `panel_id` (or its direct preview child if advancing) intact until the
            // ActionEffect step below finishes, while closing any other open editors of these notes.
            let skip = if matches!(
                self.panels.get(&panel_id).map(|p| &p.state),
                Some(PanelState::NotesEditor { .. })
            ) {
                Some(panel_id)
            } else {
                self.child_panel_of(panel_id).map(|(cid, _)| cid)
            };
            self.close_open_note_editors(&trashed_note_ids, skip);
        }
        if !perm_deleted_note_ids.is_empty() || emptied_notes_trash {
            self.global_alerts.retain(|a| {
                !matches!(a.action, super::GlobalAlertAction::RestoreTrashedNotes { .. })
            });
            let skip = if matches!(
                self.panels.get(&panel_id).map(|p| &p.state),
                Some(PanelState::NotesEditor { .. })
            ) {
                Some(panel_id)
            } else {
                self.child_panel_of(panel_id).map(|(cid, _)| cid)
            };
            if !perm_deleted_note_ids.is_empty() {
                self.close_open_note_editors(&perm_deleted_note_ids, skip);
            }
        }

        if action_id == "avail.use_time" {
            self.sync_calendar_draft_panels_from_store();
        }
        // Track explicit Mark Unread so dwell/focus auto-read never immediately flips it back to Read.
        if action_id == "thread.toggle_read" {
            if let Some(PanelState::MailThread { thread_id, .. }) =
                self.panels.get(&panel_id).map(|p| &p.state)
            {
                let tid = thread_id.clone();
                if self.is_thread_unread(&tid) {
                    self.manual_unread_thread = Some(tid);
                } else if self.manual_unread_thread.as_deref() == Some(tid.as_str()) {
                    self.manual_unread_thread = None;
                }
            }
        } else if action_id == "inbox.batch_read" {
            let cur_tid = self
                .panels
                .get(&panel_id)
                .and_then(|p| p.list_state())
                .and_then(|ls| ls.cursor_key.clone());
            if let Some(tid) = cur_tid {
                if self.is_thread_unread(&tid) {
                    self.manual_unread_thread = Some(tid);
                } else if self.manual_unread_thread.as_deref() == Some(tid.as_str()) {
                    self.manual_unread_thread = None;
                }
            }
        } else if action_id == "rss.article.toggle_unread" {
            if let Some(PanelState::RssArticle { article_id, .. }) =
                self.panels.get(&panel_id).map(|p| &p.state)
            {
                let aid = article_id.clone();
                if self.is_rss_article_unseen(&aid) {
                    self.manual_unread_rss_article = Some(aid);
                    self.pending_rss_auto_read = None;
                } else if self.manual_unread_rss_article.as_deref() == Some(aid.as_str()) {
                    self.manual_unread_rss_article = None;
                }
            }
        } else if action_id == "rss.article.toggle_media" {
            self.pending_media_toggle_panel = Some(panel_id);
        } else if action_id == "rss.toggle_unread" {
            let cur_aid = self
                .panels
                .get(&panel_id)
                .and_then(|p| p.list_state())
                .and_then(|ls| ls.cursor_key.clone());
            if let Some(aid) = cur_aid {
                if self.is_rss_article_unseen(&aid) {
                    self.manual_unread_rss_article = Some(aid);
                    self.pending_rss_auto_read = None;
                } else if self.manual_unread_rss_article.as_deref() == Some(aid.as_str()) {
                    self.manual_unread_rss_article = None;
                }
            }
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
                    // Never clobber an active draft composer when archiving threads from Inbox,
                    // but DO advance the preview when batch-discarding drafts inside the Drafts folder.
                    let preserve_draft_composer = matches!(
                        self.panels.get(&child_id).map(|p| &p.state),
                        Some(PanelState::MailDraft { .. })
                    ) && action_id != "inbox.batch_discard_drafts";
                    if !preserve_draft_composer {
                        if let Some(target) = next_target {
                            if in_main {
                                let mail_tid =
                                    (target.kind == "mail.thread").then(|| target.arg.clone());
                                let rss_aid =
                                    (target.kind == "rss.article").then(|| target.arg.clone());
                                if let Some(ref tid) = mail_tid {
                                    self.note_active_thread_changed(tid);
                                }
                                if let Some(ref aid) = rss_aid {
                                    self.note_active_rss_article_changed(aid);
                                }
                                self.open_child_from(panel_id, target, true);
                                if let Some(ref tid) = mail_tid {
                                    self.mark_thread_read(tid);
                                }
                            } else {
                                // In Sidebar, close stale archived/deleted child rather than leaving it attached.
                                self.close_panel_preserving_terminals(child_id);
                            }
                        } else {
                            self.close_panel_preserving_terminals(child_id);
                        }
                    }
                }
            }
            ActionEffect::ItemRemoved { key } => {
                if let (Some(pid), Some((rows_before, tags))) = (parent_id, parent_list_before)
                    && rows_before.iter().any(|r| r.key == key)
                {
                    let next_target = self
                        .panels
                        .get_mut(&pid)
                        .and_then(|p| p.list_state_mut())
                        .and_then(|ls| ls.advance_past_removed(&[key], &rows_before, &tags));
                    if let Some(target) = next_target {
                        let mail_tid =
                            (target.kind == "mail.thread").then(|| target.arg.clone());
                        if let Some(ref tid) = mail_tid {
                            self.note_active_thread_changed(tid);
                        }
                        self.open_child_from(pid, target, !was_focused);
                        if let Some(ref tid) = mail_tid {
                            self.mark_thread_read(tid);
                        }
                    } else {
                        self.close_panel_preserving_terminals(panel_id);
                    }
                } else {
                    self.close_panel_preserving_terminals(panel_id);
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
            ActionEffect::CloseSelf => {
                self.close_panel_preserving_terminals(panel_id);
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
            ActionEffect::JumpHistory(idx) => {
                self.nav_jump_to(idx);
            }
            ActionEffect::NavBack => {
                self.nav_back();
            }
            ActionEffect::NavForward => {
                self.nav_forward();
            }
        }
        self.sync_files_panels();
    }

    pub fn run_focused_shortcut(&mut self, key: &str, shift: bool) -> bool {
        let normalized = match key {
            "backspace" | "delete" => "⌫",
            other => other,
        };
        let has_marks = self.focused_has_marks();
        if shift {
            let wanted_shift = if normalized == "⌫" {
                "⇧⌫".to_string()
            } else if normalized == "!" {
                "!".to_string()
            } else {
                format!("⇧{}", normalized.to_uppercase())
            };
            // 1. Explicit shifted shortcuts on the focused panel (e.g. `⇧R` Sync, `⇧A` Accounts, `!` Spam).
            if let Some(fid) = self.focused_panel_id()
                && let Some(view) = self.panel_view(fid)
                && let Some(act) = view
                    .actions
                    .iter()
                    .find(|a| a.enabled && a.shortcut.as_deref() == Some(wanted_shift.as_str()))
            {
                let aid = act.id.clone();
                self.run_panel_action(fid, &aid);
                return true;
            }
            // 1b. Direct Calendar view shortcut `⇧M` (Month) without cluttering the Bottom Action Bar.
            if wanted_shift == "⇧M"
                && let Some(fid) = self.focused_panel_id()
                && self.panels.get(&fid).is_some_and(|p| {
                    matches!(
                        p.state,
                        crate::apps::PanelState::CalendarGrid { .. }
                            | crate::apps::PanelState::CalendarAgenda { .. }
                            | crate::apps::PanelState::CalendarMonth { .. }
                    )
                })
            {
                self.run_panel_action(fid, "cal.view_month");
                return true;
            }
            // 2. Preview actions are unavailable during multiselection.
            if has_marks {
                return false;
            }
            if let Some(prev_id) = self.preview_panel_id()
                && let Some(view) = self.panel_view(prev_id)
                && let Some(act) = view.actions.iter().find(|a| {
                    a.enabled
                        && (a.preview_shortcut.as_deref() == Some(wanted_shift.as_str())
                            || a.preview_shortcut.as_deref() == Some(normalized))
                })
            {
                let aid = act.id.clone();
                self.run_panel_action(prev_id, &aid);
                return true;
            }
            return false;
        }

        // Unshifted key: check focused panel first (`⏎`, `/`, `c`, `g`, or batch `e`/`m`/`r`/`u`/`!`/`⌫` when marks > 0).
        if let Some(fid) = self.focused_panel_id()
            && let Some(view) = self.panel_view(fid)
            && let Some(act) = view.actions.iter().find(|a| {
                a.enabled
                    && a.shortcut.as_deref().is_some_and(|sc| {
                        sc == normalized
                            || (sc.len() == 1
                                && normalized.len() == 1
                                && sc.eq_ignore_ascii_case(normalized))
                    })
            })
        {
            let aid = act.id.clone();
            self.run_panel_action(fid, &aid);
            return true;
        }

        // Direct Calendar view/density shortcuts (`1`..`7`, `w` Week, `a` Agenda) without
        // cluttering the Bottom Action Bar (non-conflicting with `calendar.event` preview keys).
        if let Some(fid) = self.focused_panel_id()
            && self.panels.get(&fid).is_some_and(|p| {
                matches!(
                    p.state,
                    crate::apps::PanelState::CalendarGrid { .. }
                        | crate::apps::PanelState::CalendarAgenda { .. }
                        | crate::apps::PanelState::CalendarMonth { .. }
                )
            })
        {
            let cal_action = match normalized {
                "1" => Some("cal.days_1"),
                "2" => Some("cal.days_2"),
                "3" => Some("cal.days_3"),
                "4" => Some("cal.days_4"),
                "5" => Some("cal.days_5"),
                "6" => Some("cal.days_6"),
                "7" | "w" => Some("cal.days_7"),
                "a" => Some("cal.view_agenda"),
                _ => None,
            };
            if let Some(aid) = cal_action {
                self.run_panel_action(fid, aid);
                return true;
            }
        }

        // When NOT multiselecting, dispatch non-conflicting unshifted preview shortcuts directly
        // (`r` Reply, `a` Reply All, `f` Forward, `e` Archive, `⌫` Trash, `m` Unread, `!` Spam, `o` Open HTML, `x` Unsubscribe).
        if !has_marks {
            if let Some(prev_id) = self.preview_panel_id()
                && let Some(view) = self.panel_view(prev_id)
                && let Some(act) = view
                    .actions
                    .iter()
                    .find(|a| a.enabled && a.preview_shortcut.as_deref() == Some(normalized))
            {
                let aid = act.id.clone();
                self.run_panel_action(prev_id, &aid);
                return true;
            }
            // Single-panel fallback (e.g. Cover screen / no preview open): still allow triage keys on Inbox/Drafts.
            if matches!(normalized, "e" | "m" | "!" | "⌫")
                && let Some(fid) = self.focused_panel_id()
                && let Some(crate::apps::PanelState::MailInbox { folder, .. }) =
                    self.panels.get(&fid).map(|p| &p.state)
            {
                let fallback_id = if *folder == crate::mail_model::MailFolder::Drafts {
                    if normalized == "⌫" {
                        "inbox.batch_discard_drafts"
                    } else {
                        ""
                    }
                } else {
                    match normalized {
                        "e" => "inbox.batch_archive",
                        "m" => "inbox.batch_read",
                        "!" => "inbox.batch_spam",
                        "⌫" => "inbox.batch_trash",
                        _ => "",
                    }
                };
                if !fallback_id.is_empty() {
                    self.run_panel_action(fid, fallback_id);
                    return true;
                }
            }
            // Single-row RSS triage fallback (`r` Mark Read anytime when not multiselecting, and `u`
            // Toggle Unread when no preview panel is open, e.g. Fullscreen or mobile Cover).
            if matches!(normalized, "r" | "u")
                && let Some(fid) = self.focused_panel_id()
                && matches!(
                    self.panels.get(&fid).map(|p| &p.state),
                    Some(crate::apps::PanelState::RssArticles { .. })
                )
            {
                let fallback_id = if normalized == "r" {
                    "rss.mark_read"
                } else {
                    "rss.toggle_unread"
                };
                self.run_panel_action(fid, fallback_id);
                return true;
            }
        }
        false
    }

    // -------------------------------------------------------------------------
    // Local Panel Undo / Redo & Isolated Clipboard Effects
    // -------------------------------------------------------------------------

    pub fn dispatch_local_undo(&mut self) {
        if let Some(fid) = self.focused_panel_id() {
            match self.panels.get(&fid).map(|p| &p.state) {
                Some(PanelState::NotesEditor { .. }) => {
                    self.commit_note_undo_or_redo(fid, false);
                    return;
                }
                Some(
                    PanelState::FilesDir {
                        pick_asker_id: None,
                        ..
                    } | PanelState::FilesCard {
                        pick_asker_id: None,
                        attachment: None,
                        ..
                    },
                ) => {
                    if self.store.files.undo.can_undo {
                        self.effects
                            .push(Effect::FilesUndo { origin_panel_id: fid.0 });
                    }
                    return;
                }
                _ => {}
            }
            if let Some(p) = self.panels.get_mut(&fid) {
                p.local_undo();
            }
        }
    }

    pub fn dispatch_local_redo(&mut self) {
        if let Some(fid) = self.focused_panel_id() {
            match self.panels.get(&fid).map(|p| &p.state) {
                Some(PanelState::NotesEditor { .. }) => {
                    self.commit_note_undo_or_redo(fid, true);
                    return;
                }
                Some(
                    PanelState::FilesDir {
                        pick_asker_id: None,
                        ..
                    } | PanelState::FilesCard {
                        pick_asker_id: None,
                        attachment: None,
                        ..
                    },
                ) => {
                    if self.store.files.undo.can_redo {
                        self.effects
                            .push(Effect::FilesRedo { origin_panel_id: fid.0 });
                    }
                    return;
                }
                _ => {}
            }
            if let Some(p) = self.panels.get_mut(&fid) {
                p.local_redo();
            }
        }
    }

    pub fn edit_focused_text(&mut self, next: String) {
        if let Some(fid) = self.focused_panel_id() {
            if matches!(
                self.panels.get(&fid).map(|p| &p.state),
                Some(PanelState::NotesEditor { .. })
            ) {
                let end = next.len();
                let now_ms = self.logical_now_ms;
                self.edit_note_text_with_cursor(fid, next, end, end, now_ms, false);
                return;
            }
            if let Some(p) = self.panels.get_mut(&fid) {
                p.set_editor_text(next);
            }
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
        if matches!(
            self.panels.get(&panel_id).map(|p| &p.state),
            Some(PanelState::NotesEditor { .. })
        ) {
            let end = next.len();
            let now_ms = self.logical_now_ms;
            return self.edit_note_text_with_cursor(panel_id, next, end, end, now_ms, false);
        }
        self.panels
            .get_mut(&panel_id)
            .is_some_and(|p| p.set_editor_text(next))
    }

    /// Atomically focuses `panel_id` (if present) and commits editor text with optional
    /// before/after UTF-8 cursor offsets (used by Android JNI for caret-aware undo!).
    #[allow(clippy::too_many_arguments)]
    pub fn edit_panel_text_with_cursor(
        &mut self,
        panel_id: PanelId,
        next: String,
        before_anchor: Option<usize>,
        before_head: Option<usize>,
        anchor: usize,
        head: usize,
        now_ms: u64,
    ) -> bool {
        if self.locate_panel(panel_id).is_none() {
            return false;
        }
        if self.focused_panel_id() != Some(panel_id) {
            self.focus_panel(panel_id);
        }
        if matches!(
            self.panels.get(&panel_id).map(|p| &p.state),
            Some(PanelState::NotesEditor { .. })
        ) {
            return self.edit_note_text_with_cursor_range(
                panel_id,
                next,
                before_anchor,
                before_head,
                anchor,
                head,
                now_ms,
                false,
            );
        }
        self.panels
            .get_mut(&panel_id)
            .is_some_and(|p| p.set_editor_text(next))
    }

    pub fn copy_focused_context_effect(&mut self) {
        if let Some(pid) = self.focused_panel_id() {
            self.copy_panel_context_effect(pid);
        }
    }

    pub fn copy_panel_context_effect(&mut self, panel_id: PanelId) {
        self.flush_panel_note_only(panel_id);
        if let Some(ctx) = self.build_panel_context(panel_id) {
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
