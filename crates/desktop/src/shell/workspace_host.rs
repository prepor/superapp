//! Desktop (`SuperappShell`) workspace layout & scroll persistence host:
//! - Captures live GPUI scroll offsets (`panel_scrolls`, `list_scrolls`, `agent_scroll_state`,
//!   zoomed image/PDF pan handles), active editor cursors, and live terminal CWDs.
//! - Preserves unconsumed pending scroll offsets for inactive Loci / closed Sidebars so
//!   unvisited panels never lose their saved scroll positions across repeated restarts.
//! - Applies deferred scroll restoration cleanly after async engine hydration + GPUI prepaint,
//!   immediately yielding to any user scroll/navigation input.
//! - Persists locally to `superapp.db` (`workspace_state`) on exit (`Cmd+Q` & macOS
//!   `on_app_quit`), window deactivate (`Cmd+Tab` away), and debounced after workspace edits.

use std::collections::{HashMap, HashSet};
#[cfg(feature = "test-harness")]
use std::path::PathBuf;
use std::time::Duration;

use gpui::{Context, point, px};
use superapp_core::{
    HostWorkspaceCapture, LiveEnginesExpected, PanelId, PanelState, RestoredHostState,
    SavedListScroll, SavedPanelScroll,
};

use crate::text_input::TextCursorState;

use super::SuperappShell;

/// Debounce delay for crash-resilient background workspace saves after state mutations.
const WORKSPACE_SAVE_DEBOUNCE_MS: u64 = 2000;

#[derive(Clone, Debug)]
pub(super) struct PendingDesktopScroll {
    pub(super) saved: SavedPanelScroll,
    pub(super) body_done: bool,
    pub(super) lists_done: HashSet<String>,
}

impl PendingDesktopScroll {
    fn from_saved(saved: SavedPanelScroll) -> Self {
        let body_done = saved.body_y <= 0.0 && saved.body_x <= 0.0 && saved.at_bottom.is_none();
        Self {
            saved,
            body_done,
            lists_done: HashSet::new(),
        }
    }

    fn is_complete(&self) -> bool {
        self.body_done
            && self
                .saved
                .lists
                .iter()
                .all(|(lid, ls)| ls.offset_y <= 0.0 || self.lists_done.contains(lid))
    }
}

impl SuperappShell {
    pub(super) fn expected_live_engines(&self) -> LiveEnginesExpected {
        #[cfg(feature = "test-harness")]
        if let Some(over) = self.test_expected_live_engines {
            return over;
        }
        LiveEnginesExpected {
            mail: self.mail_engine.is_some(),
            notes: self.notes_engine.is_some(),
            calendar: self.calendar_engine.is_some(),
            rss: self.rss_engine.is_some(),
            agents: self.agent_engine.is_some(),
            custom_panels: self.custom_panel_engine.is_some(),
            files: self.files_engine.is_some(),
            sql: self.mail_engine.is_some()
                || self.agent_engine.is_some()
                || self.rss_engine.is_some(),
        }
    }

    pub(super) fn seed_restored_host_state(&mut self, restored: RestoredHostState) {
        let mut pending = self.pending_scroll_restores.borrow_mut();
        pending.clear();
        for (pid, scroll) in restored.panel_scrolls {
            let entry = PendingDesktopScroll::from_saved(scroll);
            if !entry.is_complete() {
                pending.insert(pid, entry);
            }
        }
        drop(pending);

        for (pid, (anchor, head)) in restored.editor_cursors {
            self.saved_editor_cursors.insert(
                pid,
                TextCursorState {
                    anchor,
                    head,
                    ..TextCursorState::default()
                },
            );
        }
    }

    /// Cancels any pending deferred scroll restoration for `panel_id` once the user explicitly
    /// scrolls or navigates that panel, so restored offsets never fight live user input.
    pub(super) fn cancel_pending_scroll_restore(&self, panel_id: PanelId) {
        self.pending_scroll_restores.borrow_mut().remove(&panel_id);
    }

    /// Returns `Some(at_bottom)` when `panel_id` is a restored chat/transcript panel (`agent.session`
    /// or `tg.chat`) whose deferred scroll restore has not finished yet.
    pub(super) fn pending_chat_at_bottom_override(&self, panel_id: PanelId) -> Option<bool> {
        let pending = self.pending_scroll_restores.borrow();
        let entry = pending.get(&panel_id)?;
        if entry.body_done {
            return None;
        }
        entry.saved.at_bottom
    }

    /// Returns `true` when at least one mounted panel has a pending scroll restore whose content
    /// has finished async hydration AND whose GPUI scroll handle has been measured by prepaint.
    pub(super) fn has_ready_measured_pending_scroll_restore(&self) -> bool {
        let pending = self.pending_scroll_restores.borrow();
        if pending.is_empty() {
            return false;
        }
        let expected = self.expected_live_engines();
        let body_scrolls = self.panel_scrolls.borrow();
        let list_scrolls = self.list_scrolls.borrow();
        for (&pid, entry) in pending.iter() {
            if !self.state.is_panel_content_ready(pid, &expected) {
                continue;
            }
            if !entry.body_done
                && let Some(h) = body_scrolls.get(&pid)
                && f32::from(h.bounds().size.height) > 0.0
            {
                return true;
            }
            for (lid, ls) in &entry.saved.lists {
                if ls.offset_y > 0.0
                    && !entry.lists_done.contains(lid)
                    && let Some(lh) = list_scrolls.get(&(pid, lid.clone()))
                {
                    let base = &lh.0.borrow().base_handle;
                    if f32::from(base.bounds().size.height) > 0.0 {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Applies all ready, post-prepaint pending scroll offsets and notifies GPUI once if any
    /// handle moved. Invoked via `cx.defer` from the trailing post-prepaint canvas observer.
    pub(super) fn apply_ready_pending_scroll_restores(&mut self, cx: &mut Context<Self>) {
        if self.pending_scroll_restores.borrow().is_empty() {
            return;
        }
        let expected = self.expected_live_engines();
        let mut moved_any = false;
        let mut completed_pids = Vec::new();

        {
            let mut pending = self.pending_scroll_restores.borrow_mut();
            let body_scrolls = self.panel_scrolls.borrow();
            let list_scrolls = self.list_scrolls.borrow();
            let viewer_cache = self.viewer_cache.borrow();
            let mut agent_scrolls = self.agent_scroll_state.borrow_mut();

            for (&pid, entry) in pending.iter_mut() {
                if !self.state.panels.contains_key(&pid) {
                    completed_pids.push(pid);
                    continue;
                }
                if !self.state.is_panel_content_ready(pid, &expected) {
                    continue;
                }

                // 1. Body / transcript vertical scroll (+ zoomed image/PDF horizontal pan)
                if !entry.body_done
                    && let Some(handle) = body_scrolls.get(&pid)
                {
                    let vp_h: f32 = handle.bounds().size.height.into();
                    if vp_h > 0.0 {
                        let max_h: f32 = handle.max_offset().height.into();
                        let cur_y: f32 = handle.offset().y.into();
                        let user_already_scrolled = cur_y.abs() > 0.5;

                        if entry.saved.at_bottom == Some(true) {
                            Self::scroll_handle_to_bottom(handle);
                            if let Some(st) = agent_scrolls.get_mut(&pid) {
                                st.at_bottom = true;
                                st.measured = true;
                                st.last_offset_y = handle.offset().y.into();
                                st.scrolled_to_bottom_last_frame = true;
                            }
                            moved_any = true;
                        } else if !user_already_scrolled {
                            let target = entry.saved.body_y.clamp(0.0, max_h.max(0.0));
                            if target > 0.5 || entry.saved.at_bottom == Some(false) {
                                handle.set_offset(point(px(0.0), px(-target)));
                                if let Some(st) = agent_scrolls.get_mut(&pid) {
                                    st.at_bottom = false;
                                    st.measured = true;
                                    st.last_offset_y = -target;
                                    st.scrolled_to_bottom_last_frame = false;
                                }
                                moved_any = true;
                            }
                        }

                        if entry.saved.body_x > 0.5 {
                            if let Some(img_h) = viewer_cache.image_scrolls.borrow().get(&pid.0) {
                                let max_x: f32 = img_h.max_offset().width.into();
                                let cur_img_y: f32 = img_h.offset().y.into();
                                let tx = entry.saved.body_x.clamp(0.0, max_x.max(0.0));
                                img_h.set_offset(point(px(-tx), px(cur_img_y)));
                                moved_any = true;
                            }
                            if let Some(pdf_h) = viewer_cache.pdf_hscrolls.borrow().get(&pid.0) {
                                let max_x: f32 = pdf_h.max_offset().width.into();
                                let tx = entry.saved.body_x.clamp(0.0, max_x.max(0.0));
                                pdf_h.set_offset(point(px(-tx), px(0.0)));
                                moved_any = true;
                            }
                        }

                        entry.body_done = true;
                    }
                }

                // 2. Per-ListView uniform list scroll
                for (lid, ls) in &entry.saved.lists {
                    if ls.offset_y <= 0.0 || entry.lists_done.contains(lid) {
                        continue;
                    }
                    if let Some(lh) = list_scrolls.get(&(pid, lid.clone())) {
                        let base = &lh.0.borrow().base_handle;
                        let vp_h: f32 = base.bounds().size.height.into();
                        if vp_h > 0.0 {
                            let max_h: f32 = base.max_offset().height.into();
                            let cur_y: f32 = base.offset().y.into();
                            if cur_y.abs() <= 0.5 {
                                let target = ls.offset_y.clamp(0.0, max_h.max(0.0));
                                if target > 0.5 {
                                    base.set_offset(point(px(0.0), px(-target)));
                                    moved_any = true;
                                }
                            }
                            entry.lists_done.insert(lid.clone());
                        }
                    }
                }

                if entry.is_complete() {
                    completed_pids.push(pid);
                }
            }

            for pid in completed_pids {
                pending.remove(&pid);
            }
        }

        if moved_any {
            cx.notify();
        }
    }

    /// Captures live desktop scroll handles, chat bottom-pin states, active editor cursors,
    /// and live terminal CWDs for workspace persistence — falling back to unconsumed pending
    /// restored scroll offsets for any unvisited panels so inactive loci never lose scroll state.
    pub(super) fn capture_host_workspace_state(&self) -> HostWorkspaceCapture {
        let mut capture = HostWorkspaceCapture::default();
        let pending = self.pending_scroll_restores.borrow();
        let body_scrolls = self.panel_scrolls.borrow();
        let list_scrolls = self.list_scrolls.borrow();
        let agent_scrolls = self.agent_scroll_state.borrow();
        let viewer_cache = self.viewer_cache.borrow();
        let img_scrolls = viewer_cache.image_scrolls.borrow();
        let pdf_hscrolls = viewer_cache.pdf_hscrolls.borrow();

        for (&pid, panel) in &self.state.panels {
            let pend = pending.get(&pid);
            let mut scroll = SavedPanelScroll::default();

            // Body vertical + horizontal scroll
            let body_measured = body_scrolls
                .get(&pid)
                .is_some_and(|h| f32::from(h.bounds().size.height) > 0.0);
            if body_measured && pend.is_none_or(|p| p.body_done) {
                if let Some(h) = body_scrolls.get(&pid) {
                    let off_y: f32 = h.offset().y.into();
                    scroll.body_y = (-off_y).max(0.0);
                }
                if let Some(img_h) = img_scrolls.get(&pid.0)
                    && f32::from(img_h.bounds().size.width) > 0.0
                {
                    let off_x: f32 = img_h.offset().x.into();
                    scroll.body_x = (-off_x).max(0.0);
                } else if let Some(pdf_h) = pdf_hscrolls.get(&pid.0)
                    && f32::from(pdf_h.bounds().size.width) > 0.0
                {
                    let off_x: f32 = pdf_h.offset().x.into();
                    scroll.body_x = (-off_x).max(0.0);
                }
            } else if let Some(p) = pend {
                scroll.body_y = p.saved.body_y;
                scroll.body_x = p.saved.body_x;
            }

            // Chat bottom-pin flag (`agent.session`)
            let is_chat_panel = matches!(panel.state, PanelState::AgentConversation { .. });
            if is_chat_panel {
                if let Some(p) = pend
                    && !p.body_done
                {
                    scroll.at_bottom = p.saved.at_bottom;
                } else if body_measured
                    && let Some(h) = body_scrolls.get(&pid)
                {
                    let max_h: f32 = h.max_offset().height.into();
                    let off_y: f32 = h.offset().y.into();
                    let dist = (max_h + off_y).max(0.0);
                    let at_bot = if let Some(st) = agent_scrolls.get(&pid)
                        && st.measured
                    {
                        st.at_bottom
                    } else {
                        max_h <= 1.0 || dist <= 4.0
                    };
                    scroll.at_bottom = Some(at_bot);
                }
            }

            // Per-ListView uniform list scrolls
            let mut captured_lists: HashMap<String, SavedListScroll> = HashMap::new();
            if let Some(p) = pend {
                for (lid, ls) in &p.saved.lists {
                    if !p.lists_done.contains(lid) && !ls.is_default() {
                        captured_lists.insert(lid.clone(), ls.clone());
                    }
                }
            }
            for ((lpid, lid), lh) in list_scrolls.iter() {
                if *lpid != pid {
                    continue;
                }
                let pending_unapplied = pend.is_some_and(|p| {
                    !p.lists_done.contains(lid)
                        && p.saved.lists.iter().any(|(k, ls)| k == lid && ls.offset_y > 0.0)
                });
                if pending_unapplied {
                    continue;
                }
                let base = &lh.0.borrow().base_handle;
                if f32::from(base.bounds().size.height) > 0.0 {
                    let off_y: f32 = base.offset().y.into();
                    let offset_y = (-off_y).max(0.0);
                    if offset_y > 0.0 {
                        captured_lists.insert(
                            lid.clone(),
                            SavedListScroll {
                                offset_y,
                                first_item_index: 0,
                                first_item_offset: 0.0,
                            },
                        );
                    }
                }
            }
            if !captured_lists.is_empty() {
                let mut pairs: Vec<(String, SavedListScroll)> =
                    captured_lists.into_iter().collect();
                pairs.sort_by(|a, b| a.0.cmp(&b.0));
                scroll.lists = pairs;
            }

            let sanitized = scroll.sanitized();
            if !sanitized.is_default() {
                capture.panel_scrolls.insert(pid, sanitized);
            }

            // Live terminal CWD (queried directly from TerminalManager before shutdown!)
            if let PanelState::Terminal { session_id, .. } = &panel.state
                && let Some(ref mgr) = self.terminal_manager
                && let Some(sess) = mgr.get(session_id)
            {
                let cwd = sess
                    .inspect()
                    .ok()
                    .map(|i| i.cwd.to_string_lossy().into_owned())
                    .unwrap_or_else(|| sess.snapshot().meta.cwd.to_string_lossy().into_owned());
                if !cwd.is_empty() {
                    capture.terminal_cwds.insert(pid, cwd);
                }
            }
        }

        // Editor cursors (NotesEditor)
        for (&pid, cur) in &self.saved_editor_cursors {
            capture.editor_cursors.insert(pid, (cur.anchor, cur.head));
        }
        if let Some(fid) = self.editing_panel
            && self.state.panels.contains_key(&fid)
        {
            let cur = self.editor_cursor.borrow();
            capture.editor_cursors.insert(fid, (cur.anchor, cur.head));
        }

        capture
    }

    /// Enqueues any dirty Mail or Calendar drafts to their engines right before saving workspace
    /// state on blur or quit.
    pub(super) fn flush_dirty_drafts_for_save(&mut self, cx: &mut Context<Self>) {
        let mut flushed = false;
        if self.state.has_dirty_live_drafts() && self.state.enqueue_dirty_draft_autosaves() > 0 {
            flushed = true;
        }
        if self.state.enqueue_dirty_calendar_draft_saves() > 0 {
            flushed = true;
        }
        if flushed {
            self.flush_effects(cx);
        }
    }

    /// Captures the workspace snapshot in memory on the UI thread and hands the SQLite write off
    /// to the serialized background writer thread so window blur (`Cmd+Tab`) and debounced saves
    /// never block GPUI frames on SQLite lock contention.
    pub(super) fn save_workspace_state_async(&mut self) {
        let Some(db_path) = self.workspace_state_db.clone() else {
            return;
        };
        let host = self.capture_host_workspace_state();
        let snap = self.state.export_workspace_snapshot(&host);
        superapp_storage::global_workspace_writer().enqueue(db_path, snap);
    }

    /// Captures and durably persists the current workspace layout, panel states, and scroll
    /// positions via the serialized writer with a bounded wait (2s) so Cmd+Q, Dock/OS quit
    /// (`on_app_quit`), and tests wait for durability without risking an infinite hang on DB lock.
    pub(super) fn save_workspace_state_now(&mut self) {
        let Some(db_path) = self.workspace_state_db.clone() else {
            return;
        };
        let host = self.capture_host_workspace_state();
        let snap = self.state.export_workspace_snapshot(&host);
        superapp_storage::global_workspace_writer().save_and_wait(
            db_path,
            snap,
            Some(Duration::from_secs(2)),
        );
    }

    /// Schedules a fixed-window (~2s) coalesced background workspace save when persistence is
    /// enabled (`workspace_state_db.is_some()`). Does NOT reset its deadline on continuous traffic
    /// so busy mail/agent streams can never starve crash-resilience saves.
    pub(super) fn schedule_debounced_workspace_save(&mut self, cx: &mut Context<Self>) {
        if self.workspace_state_db.is_none()
            || self.workspace_save_scheduled
            || self.workspace_saved_on_quit
        {
            return;
        }
        self.workspace_save_scheduled = true;
        self._workspace_save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(WORKSPACE_SAVE_DEBOUNCE_MS))
                .await;
            let _ = this.update(cx, |shell, _cx| {
                shell.workspace_save_scheduled = false;
                shell._workspace_save_task = None;
                if !shell.workspace_saved_on_quit {
                    shell.save_workspace_state_async();
                }
            });
        }));
    }

    /// Refreshes local FTS5 filters for any restored `MailInbox` panels right after `MailEngine`
    /// completes its first hydration.
    pub(super) fn refresh_restored_mail_fts(&mut self) {
        let pids: Vec<PanelId> = self
            .state
            .panels
            .iter()
            .filter_map(|(&pid, p)| match &p.state {
                PanelState::MailInbox { list, .. } if !list.filter_text.trim().is_empty() => {
                    Some(pid)
                }
                _ => None,
            })
            .collect();
        for pid in pids {
            self.refresh_mail_fts(pid);
        }
    }

    /// Refreshes local FTS5 filters for any restored Calendar panels right after `CalendarEngine`
    /// completes its first hydration.
    pub(super) fn refresh_restored_calendar_fts(&mut self) {
        let pids: Vec<PanelId> = self
            .state
            .panels
            .iter()
            .filter_map(|(&pid, p)| match &p.state {
                PanelState::CalendarGrid { filter_text, .. }
                | PanelState::CalendarMonth { filter_text, .. }
                    if !filter_text.trim().is_empty() =>
                {
                    Some(pid)
                }
                PanelState::CalendarAgenda { list, .. } if !list.filter_text.trim().is_empty() => {
                    Some(pid)
                }
                _ => None,
            })
            .collect();
        for pid in pids {
            self.refresh_calendar_fts(pid);
        }
    }

    #[cfg(feature = "test-harness")]
    pub fn save_workspace_state_for_test(&mut self) {
        self.save_workspace_state_now();
    }

    #[cfg(feature = "test-harness")]
    pub fn set_panel_scroll_y_for_test(&self, id: PanelId, scroll_top_px: f32) {
        self.cancel_pending_scroll_restore(id);
        let handle = self.panel_scroll_handle(id);
        handle.set_offset(point(px(0.0), px(-scroll_top_px.max(0.0))));
    }

    #[cfg(feature = "test-harness")]
    pub fn set_list_scroll_y_for_test(&self, id: PanelId, scroll_top_px: f32) {
        self.cancel_pending_scroll_restore(id);
        let handle = self.list_scroll_handle(id);
        handle
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.0), px(-scroll_top_px.max(0.0))));
    }

    #[cfg(feature = "test-harness")]
    pub fn workspace_state_db_path(&self) -> Option<&PathBuf> {
        self.workspace_state_db.as_ref()
    }

    #[cfg(feature = "test-harness")]
    pub fn set_test_expected_live_engines(&mut self, expected: Option<LiveEnginesExpected>) {
        self.test_expected_live_engines = expected;
    }

    #[cfg(feature = "test-harness")]
    pub fn has_pending_scroll_restore_for_test(&self, id: PanelId) -> bool {
        self.pending_scroll_restores.borrow().contains_key(&id)
    }
}
